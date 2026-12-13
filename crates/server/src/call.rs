//! In-memory call rooms and WebRTC signalling router.
//!
//! The relay only learns who is in a call and forwards opaque SDP/ICE strings.
//! Media never touches the server, and a finished call leaves nothing on disk.
//!
//! Access rules are intentionally strict:
//! * only members of the chat may start a call;
//! * `CallIncoming` / routeable signals go **only** to the participants listed
//!   in the room, so a group member who was not ticked in `CallStartModal`
//!   can neither receive nor join the call.

use crate::db::{Db, DbError};
use crate::ws::Hub;
use messeger_shared::{
    now_ms, CallDto, CallKind, CallParticipantDto, CallParticipantState, CallSignal,
    ChatMemberRole, IceServerConfig, ServerEvent,
};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;
use tracing::info;

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("звонок не найден или уже завершён")]
    NotFound,
    #[error("вы не участник этого чата")]
    NotMember,
    #[error("выберите хотя бы одного участника")]
    NoInvitees,
    #[error("в этом чате уже идёт звонок")]
    ChatBusy,
    #[error("вы уже участвуете в другом звонке")]
    Busy,
    #[error("вас не приглашали в этот звонок")]
    NotInvited,
    #[error("только администратор группы может завершить звонок для всех")]
    NotAdmin,
    #[error("вы ещё не в звонке")]
    NotInCall,
    #[error("некорректный сигнал: {0}")]
    BadSignal(String),
    #[error("локальная БД: {0}")]
    Db(#[from] DbError),
}

impl CallError {
    /// Stable wire code shown by the UI (`busy`, `not_invited`, …).
    pub fn code(&self) -> &'static str {
        match self {
            CallError::NotFound => "call_not_found",
            CallError::NotMember => "not_a_member",
            CallError::NoInvitees => "no_invitees",
            CallError::ChatBusy => "chat_busy",
            CallError::Busy => "busy",
            CallError::NotInvited => "not_invited",
            CallError::NotAdmin => "not_admin",
            CallError::NotInCall => "not_in_call",
            CallError::BadSignal(_) => "bad_signal",
            CallError::Db(_) => "internal",
        }
    }
}

struct CallState {
    call: CallDto,
    created: Instant,
    is_group: bool,
}

/// Lifecycle notes for the push worker (`callpush`): who must be rung out of
/// band, and when every pending ring has to stop.
#[derive(Debug, Clone)]
pub enum CallNote {
    /// A room was created; invitees are ringing.
    Started { call: CallDto },
    /// A ringing invitee answered, declined or dropped off.
    Handled { call_id: String, user_id: String },
    /// The room is gone (cancelled, timed out, declined, hung up, ended).
    Ended { call: CallDto, reason: String },
}

#[derive(Default)]
struct CallNotes {
    tx: OnceLock<UnboundedSender<CallNote>>,
}

impl CallNotes {
    fn emit(&self, note: CallNote) {
        if let Some(tx) = self.tx.get() {
            let _ = tx.send(note);
        }
    }
}

#[derive(Default)]
pub struct CallManager {
    calls: Mutex<HashMap<String, CallState>>,
    notes: CallNotes,
}

impl CallManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, CallState>> {
        self.calls.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Connect the out-of-band push worker. Only the first call has an effect.
    pub fn attach_notes(&self, tx: UnboundedSender<CallNote>) {
        let _ = self.notes.tx.set(tx);
    }

    /// Number of live rooms (tests / diagnostics).
    pub fn active_count(&self) -> usize {
        self.lock().len()
    }

    /// Calls this user is currently joined to (used when a socket reconnects).
    pub fn snapshot_for(&self, user_id: &str) -> Vec<ServerEvent> {
        let calls = self.lock();
        calls
            .values()
            .filter_map(|state| match state.call.state_of(user_id) {
                Some(CallParticipantState::Joined) => Some(ServerEvent::CallUpdated {
                    call: state.call.clone(),
                }),
                Some(CallParticipantState::Ringing) => Some(ServerEvent::CallIncoming {
                    call: state.call.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// Create a room. The initiator is joined immediately; every invitee starts
    /// ringing and receives `CallIncoming` — nobody else does.
    pub fn start(
        &self,
        hub: &Hub,
        db: &Db,
        chat_id: &str,
        kind: CallKind,
        initiator_id: &str,
        invitee_ids: &[String],
    ) -> Result<CallDto, CallError> {
        let members = db.chat_member_keys(chat_id)?;
        let initiator = members
            .iter()
            .find(|m| m.user_id == initiator_id)
            .ok_or(CallError::NotMember)?;
        let is_group = db.chat_kind(chat_id)? == Some(messeger_shared::ChatKind::Group);

        let mut invitees: Vec<(String, String, ChatMemberRole)> = Vec::new();
        for id in invitee_ids {
            let id = id.trim();
            if id.is_empty() || id == initiator_id {
                continue;
            }
            let member = members
                .iter()
                .find(|m| m.user_id == id)
                .ok_or(CallError::NotMember)?;
            if !invitees.iter().any(|(existing, _, _)| existing == id) {
                invitees.push((member.user_id.clone(), member.username.clone(), member.role));
            }
        }
        if invitees.is_empty() {
            return Err(CallError::NoInvitees);
        }

        let mut calls = self.lock();
        prune_finished(&mut calls);
        for state in calls.values() {
            if state.call.chat_id == chat_id {
                return Err(CallError::ChatBusy);
            }
            if state.call.participants.iter().any(|p| {
                p.user_id == initiator_id
                    && matches!(
                        p.state,
                        CallParticipantState::Ringing | CallParticipantState::Joined
                    )
            }) {
                return Err(CallError::Busy);
            }
        }

        let call_id = uuid::Uuid::new_v4().to_string();
        let mut participants = Vec::with_capacity(invitees.len() + 1);
        participants.push(CallParticipantDto {
            user_id: initiator.user_id.clone(),
            username: initiator.username.clone(),
            state: CallParticipantState::Joined,
            role: initiator.role,
            muted: false,
            camera_on: kind == CallKind::Video,
            screen_sharing: false,
        });
        for (user_id, username, role) in &invitees {
            participants.push(CallParticipantDto {
                user_id: user_id.clone(),
                username: username.clone(),
                state: CallParticipantState::Ringing,
                role: *role,
                muted: false,
                camera_on: false,
                screen_sharing: false,
            });
        }
        let call = CallDto {
            call_id: call_id.clone(),
            chat_id: chat_id.to_string(),
            kind,
            initiator_id: initiator_id.to_string(),
            participants,
            started_at: now_ms(),
            ice_servers: Vec::new(),
            peer_node_id: None,
            peer_node_name: None,
        };

        let invited = invitees
            .iter()
            .map(|(_, name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join(",");
        info!(
            "[call] STARTED id={} chat={} kind={} by={} invited=[{}]",
            call_id, chat_id, kind, initiator.username, invited
        );

        let updated = ServerEvent::CallUpdated { call: call.clone() };
        hub.send(initiator_id, &updated);
        for (user_id, _, _) in &invitees {
            hub.send(user_id, &ServerEvent::CallIncoming { call: call.clone() });
        }

        calls.insert(
            call_id,
            CallState {
                call: call.clone(),
                created: Instant::now(),
                is_group,
            },
        );
        self.notes.emit(CallNote::Started { call: call.clone() });
        Ok(call)
    }

    /// Create a room with an explicit id and participant list. Used by the
    /// receiving node of a federated call: the remote caller is already
    /// `Joined`, the local callee starts `Ringing`, and the push worker gets the
    /// usual `Started` note. A second delivery of the same `call.offer` is
    /// idempotent and returns the existing room instead of duplicating it.
    #[allow(clippy::too_many_arguments)]
    pub fn start_prepared(
        &self,
        hub: &Hub,
        call_id: &str,
        chat_id: &str,
        kind: CallKind,
        participants: Vec<CallParticipantDto>,
        is_group: bool,
        ice_servers: Vec<IceServerConfig>,
        peer_node_id: Option<String>,
        peer_node_name: Option<String>,
    ) -> Result<CallDto, CallError> {
        let mut calls = self.lock();
        if let Some(state) = calls.get(call_id) {
            return Ok(state.call.clone());
        }
        prune_finished(&mut calls);
        for state in calls.values() {
            if state.call.chat_id == chat_id {
                return Err(CallError::ChatBusy);
            }
            if state.call.participants.iter().any(|p| {
                participants.iter().any(|q| {
                    q.user_id == p.user_id
                        && matches!(
                            p.state,
                            CallParticipantState::Ringing | CallParticipantState::Joined
                        )
                        && matches!(
                            q.state,
                            CallParticipantState::Ringing | CallParticipantState::Joined
                        )
                })
            }) {
                return Err(CallError::Busy);
            }
        }

        let call = CallDto {
            call_id: call_id.to_string(),
            chat_id: chat_id.to_string(),
            kind,
            initiator_id: participants
                .iter()
                .find(|p| p.state == CallParticipantState::Joined)
                .map(|p| p.user_id.clone())
                .unwrap_or_default(),
            participants,
            started_at: now_ms(),
            ice_servers,
            peer_node_id,
            peer_node_name,
        };
        info!(
            "[call] INCOMING id={} chat={} kind={}",
            call.call_id, call.chat_id, call.kind
        );
        for participant in &call.participants {
            match participant.state {
                CallParticipantState::Joined => {
                    hub.send(
                        &participant.user_id,
                        &ServerEvent::CallUpdated { call: call.clone() },
                    );
                }
                CallParticipantState::Ringing => {
                    hub.send(
                        &participant.user_id,
                        &ServerEvent::CallIncoming { call: call.clone() },
                    );
                }
                _ => {}
            }
        }
        calls.insert(
            call_id.to_string(),
            CallState {
                call: call.clone(),
                created: Instant::now(),
                is_group,
            },
        );
        self.notes.emit(CallNote::Started { call: call.clone() });
        Ok(call)
    }

    /// Add ephemeral ICE/TURN entries (and the peer node badge) to a live room
    /// and re-broadcast it. Both nodes append their own relay credentials, so
    /// the client can fall back to either peer through strict NAT/CGNAT.
    pub fn enrich(
        &self,
        hub: &Hub,
        call_id: &str,
        ice_servers: Vec<IceServerConfig>,
        peer: Option<(String, String)>,
    ) -> Option<CallDto> {
        let mut calls = self.lock();
        let state = calls.get_mut(call_id)?;
        for entry in ice_servers {
            if !state
                .call
                .ice_servers
                .iter()
                .any(|existing| existing == &entry)
            {
                state.call.ice_servers.push(entry);
            }
        }
        if let Some((node_id, node_name)) = peer {
            state.call.peer_node_id = Some(node_id);
            state.call.peer_node_name = Some(node_name);
        }
        let call = state.call.clone();
        drop(calls);
        broadcast_update(hub, &call);
        Some(call)
    }

    /// Apply a state transition reported by the peer's node. Unlike [`accept`]
    /// it never runs the local busy check: the other node already decided.
    pub fn remote_transition(
        &self,
        hub: &Hub,
        call_id: &str,
        user_id: &str,
        target: CallParticipantState,
    ) -> Result<CallDto, CallError> {
        let mut calls = self.lock();
        let was_ringing;
        let call = {
            let state = calls.get_mut(call_id).ok_or(CallError::NotFound)?;
            let participant = state
                .call
                .participants
                .iter_mut()
                .find(|p| p.user_id == user_id)
                .ok_or(CallError::NotInvited)?;
            match participant.state {
                CallParticipantState::Declined | CallParticipantState::Left => {
                    return Ok(state.call.clone())
                }
                previous => {
                    was_ringing = previous == CallParticipantState::Ringing;
                    participant.state = target;
                }
            }
            state.call.clone()
        };
        info!(
            "[call] REMOTE {:?} id={} user={}",
            target,
            call_id,
            username_of(&call, user_id)
        );
        broadcast_update(hub, &call);
        if was_ringing {
            self.notes.emit(CallNote::Handled {
                call_id: call_id.to_string(),
                user_id: user_id.to_string(),
            });
        }
        finish_if_done(&mut calls, hub, &self.notes, call_id);
        Ok(call)
    }

    /// Drop a room that never reached the peer (unreachable node). Nothing was
    /// queued, so the caller just stops ringing and sees the error.
    pub fn abort(&self, hub: &Hub, call_id: &str, reason: &str) -> Option<CallDto> {
        let mut calls = self.lock();
        end_call(&mut calls, hub, &self.notes, call_id, reason, None)
    }

    /// Copy of a live room, if it still exists.
    pub fn snapshot(&self, call_id: &str) -> Option<CallDto> {
        self.lock().get(call_id).map(|state| state.call.clone())
    }

    /// Live rooms this user currently participates in (ringing or joined).
    pub fn rooms_for_user(&self, user_id: &str) -> Vec<CallDto> {
        self.lock()
            .values()
            .filter(|state| {
                state.call.participants.iter().any(|p| {
                    p.user_id == user_id
                        && matches!(
                            p.state,
                            CallParticipantState::Ringing | CallParticipantState::Joined
                        )
                })
            })
            .map(|state| state.call.clone())
            .collect()
    }

    /// Accept an invite. Rejects anyone who is not a ringing participant and
    /// forces a `busy` decline when the user already sits in another call.
    pub fn accept(&self, hub: &Hub, call_id: &str, user_id: &str) -> Result<CallDto, CallError> {
        let mut calls = self.lock();
        let current = {
            let state = calls.get(call_id).ok_or(CallError::NotFound)?;
            state
                .call
                .participant(user_id)
                .map(|p| p.state)
                .ok_or(CallError::NotInvited)?
        };
        match current {
            CallParticipantState::Joined => {
                return Ok(calls.get(call_id).expect("checked above").call.clone())
            }
            CallParticipantState::Ringing => {}
            CallParticipantState::Declined | CallParticipantState::Left => {
                return Err(CallError::NotInvited)
            }
        }

        let busy = calls.iter().any(|(id, state)| {
            id != call_id
                && state
                    .call
                    .participants
                    .iter()
                    .any(|p| p.user_id == user_id && p.state == CallParticipantState::Joined)
        });
        if busy {
            let call = {
                let state = calls.get_mut(call_id).expect("checked above");
                if let Some(p) = state
                    .call
                    .participants
                    .iter_mut()
                    .find(|p| p.user_id == user_id)
                {
                    p.state = CallParticipantState::Declined;
                }
                state.call.clone()
            };
            info!(
                "[call] DECLINED id={} user={} reason=busy",
                call_id,
                username_of(&call, user_id)
            );
            broadcast_update(hub, &call);
            self.notes.emit(CallNote::Handled {
                call_id: call_id.to_string(),
                user_id: user_id.to_string(),
            });
            finish_if_done(&mut calls, hub, &self.notes, call_id);
            return Err(CallError::Busy);
        }

        let call = {
            let state = calls.get_mut(call_id).expect("checked above");
            if let Some(p) = state
                .call
                .participants
                .iter_mut()
                .find(|p| p.user_id == user_id)
            {
                p.state = CallParticipantState::Joined;
            }
            state.call.clone()
        };
        info!(
            "[call] JOINED id={} user={}",
            call_id,
            username_of(&call, user_id)
        );
        broadcast_update(hub, &call);
        self.notes.emit(CallNote::Handled {
            call_id: call_id.to_string(),
            user_id: user_id.to_string(),
        });
        Ok(call)
    }

    pub fn decline(&self, hub: &Hub, call_id: &str, user_id: &str) -> Result<CallDto, CallError> {
        self.transition(
            hub,
            call_id,
            user_id,
            CallParticipantState::Declined,
            "DECLINED",
        )
    }

    pub fn leave(&self, hub: &Hub, call_id: &str, user_id: &str) -> Result<CallDto, CallError> {
        self.transition(hub, call_id, user_id, CallParticipantState::Left, "LEFT")
    }

    /// End the call for everyone. Group chats require the caller to be the chat
    /// admin; direct chats allow either participant (same as hanging up).
    pub fn end(&self, hub: &Hub, db: &Db, call_id: &str, user_id: &str) -> Result<(), CallError> {
        let mut calls = self.lock();
        let state = calls.get(call_id).ok_or(CallError::NotFound)?;
        if state.call.participant(user_id).is_none() {
            return Err(CallError::NotInvited);
        }
        let is_group = state.is_group;
        let chat_id = state.call.chat_id.clone();
        let name = username_of(&state.call, user_id).to_string();

        if is_group {
            let role = db.chat_member_role(&chat_id, user_id)?;
            if role != Some(ChatMemberRole::Admin) {
                info!(
                    "[call] END_REJECTED id={} user={} reason=not_admin",
                    call_id, name
                );
                return Err(CallError::NotAdmin);
            }
            end_call(
                &mut calls,
                hub,
                &self.notes,
                call_id,
                "ended_by_admin",
                Some(name.as_str()),
            );
        } else {
            end_call(
                &mut calls,
                hub,
                &self.notes,
                call_id,
                "ended",
                Some(name.as_str()),
            );
        }
        Ok(())
    }

    /// Store and broadcast one participant's live mic/camera/screen flags.
    #[allow(clippy::too_many_arguments)]
    pub fn set_media(
        &self,
        hub: &Hub,
        call_id: &str,
        user_id: &str,
        muted: bool,
        camera_on: bool,
        screen_sharing: bool,
    ) -> Result<(), CallError> {
        let mut calls = self.lock();
        let state = calls.get_mut(call_id).ok_or(CallError::NotFound)?;
        let participant = state
            .call
            .participants
            .iter_mut()
            .find(|p| p.user_id == user_id)
            .ok_or(CallError::NotInvited)?;
        if participant.state != CallParticipantState::Joined {
            return Err(CallError::NotInCall);
        }
        participant.muted = muted;
        participant.camera_on = camera_on;
        participant.screen_sharing = screen_sharing;
        let active: Vec<String> = state
            .call
            .participants
            .iter()
            .filter(|p| p.state == CallParticipantState::Joined)
            .map(|p| p.user_id.clone())
            .collect();
        let event = ServerEvent::CallMediaState {
            call_id: call_id.to_string(),
            user_id: user_id.to_string(),
            muted,
            camera_on,
            screen_sharing,
        };
        drop(calls);
        for id in &active {
            hub.send(id, &event);
        }
        Ok(())
    }

    fn transition(
        &self,
        hub: &Hub,
        call_id: &str,
        user_id: &str,
        target: CallParticipantState,
        log_tag: &str,
    ) -> Result<CallDto, CallError> {
        let mut calls = self.lock();
        let was_ringing;
        let call = {
            let state = calls.get_mut(call_id).ok_or(CallError::NotFound)?;
            let participant = state
                .call
                .participants
                .iter_mut()
                .find(|p| p.user_id == user_id)
                .ok_or(CallError::NotInvited)?;
            match participant.state {
                // Already declined/left: idempotent, no new event is needed.
                CallParticipantState::Declined | CallParticipantState::Left => {
                    return Ok(state.call.clone())
                }
                previous => {
                    was_ringing = previous == CallParticipantState::Ringing;
                    participant.state = target;
                }
            }
            state.call.clone()
        };
        info!(
            "[call] {} id={} user={}",
            log_tag,
            call_id,
            username_of(&call, user_id)
        );
        broadcast_update(hub, &call);
        if was_ringing {
            self.notes.emit(CallNote::Handled {
                call_id: call_id.to_string(),
                user_id: user_id.to_string(),
            });
        }
        finish_if_done(&mut calls, hub, &self.notes, call_id);
        Ok(call)
    }

    /// Validate a signal and return it to the caller for routing. Both sides
    /// must be joined participants of the same room.
    pub fn signal(
        &self,
        call_id: &str,
        from_user_id: &str,
        to_user_id: &str,
        signal: &CallSignal,
    ) -> Result<CallSignal, CallError> {
        if from_user_id == to_user_id {
            return Err(CallError::BadSignal("нельзя отправить сигнал себе".into()));
        }
        let calls = self.lock();
        let state = calls.get(call_id).ok_or(CallError::NotFound)?;
        match state.call.state_of(from_user_id) {
            Some(CallParticipantState::Joined) => {}
            Some(_) => return Err(CallError::NotInCall),
            None => return Err(CallError::NotInvited),
        }
        match state.call.state_of(to_user_id) {
            Some(CallParticipantState::Joined) => {}
            Some(_) => {
                return Err(CallError::BadSignal(
                    "получатель ещё не подключился к звонку".into(),
                ))
            }
            None => return Err(CallError::NotInvited),
        }
        Ok(signal.clone())
    }

    /// A socket closed: mark every participant record Left and close rooms that
    /// are left without a real conversation. Called for initiator and invitees.
    pub fn on_disconnect(&self, hub: &Hub, user_id: &str) {
        let mut calls = self.lock();
        let rooms: Vec<String> = calls
            .iter()
            .filter(|(_, state)| {
                state.call.participants.iter().any(|p| {
                    p.user_id == user_id
                        && matches!(
                            p.state,
                            CallParticipantState::Ringing | CallParticipantState::Joined
                        )
                })
            })
            .map(|(id, _)| id.clone())
            .collect();

        for call_id in rooms {
            let call = {
                let Some(state) = calls.get_mut(&call_id) else {
                    continue;
                };
                let Some(participant) = state
                    .call
                    .participants
                    .iter_mut()
                    .find(|p| p.user_id == user_id)
                else {
                    continue;
                };
                participant.state = CallParticipantState::Left;
                state.call.clone()
            };
            info!(
                "[call] LEFT id={} user={} reason=disconnect",
                call_id,
                username_of(&call, user_id)
            );
            broadcast_update(hub, &call);
            self.notes.emit(CallNote::Handled {
                call_id: call_id.clone(),
                user_id: user_id.to_string(),
            });
            finish_if_done(&mut calls, hub, &self.notes, &call_id);
        }
    }

    /// Ring timeout sweep. Ends rooms where nobody (besides the initiator)
    /// answered within `timeout`.
    pub fn reap(&self, hub: &Hub, timeout: Duration) {
        if timeout.is_zero() {
            return;
        }
        let mut calls = self.lock();
        prune_finished(&mut calls);
        let expired: Vec<String> = calls
            .iter()
            .filter(|(_, state)| {
                state.created.elapsed() >= timeout
                    && state.call.count(CallParticipantState::Joined) <= 1
            })
            .map(|(id, _)| id.clone())
            .collect();
        for call_id in expired {
            end_call(&mut calls, hub, &self.notes, &call_id, "timeout", None);
        }
    }
}

fn username_of<'a>(call: &'a CallDto, user_id: &'a str) -> &'a str {
    call.participant(user_id)
        .map(|p| p.username.as_str())
        .unwrap_or(user_id)
}

fn broadcast_update(hub: &Hub, call: &CallDto) {
    let event = ServerEvent::CallUpdated { call: call.clone() };
    for participant in &call.participants {
        hub.send(&participant.user_id, &event);
    }
}

/// Drop rooms that have neither a joined participant nor anyone still ringing.
fn prune_finished(calls: &mut HashMap<String, CallState>) {
    calls.retain(|_, state| {
        state.call.count(CallParticipantState::Joined) > 0
            || state.call.count(CallParticipantState::Ringing) > 0
    });
}

/// End the room when the conversation cannot continue. Returns the ended call.
fn finish_if_done(
    calls: &mut HashMap<String, CallState>,
    hub: &Hub,
    notes: &CallNotes,
    call_id: &str,
) -> Option<CallDto> {
    let state = calls.get(call_id)?;
    let call = &state.call;
    let initiator_state = call.state_of(&call.initiator_id);
    let joined = call.count(CallParticipantState::Joined);
    let ringing = call.count(CallParticipantState::Ringing);
    let active = joined + ringing;
    let all_declined = call
        .participants
        .iter()
        .filter(|p| p.user_id != call.initiator_id)
        .all(|p| p.state == CallParticipantState::Declined);

    if state.is_group {
        // A group call survives as long as two people are still joined/ringing,
        // even if the initiator or the admin has left.
        if active >= 2 {
            return None;
        }
        let reason = if all_declined { "declined" } else { "left" };
        return end_call(calls, hub, notes, call_id, reason, None);
    }

    // Direct call: either side leaving or declining closes the room for both.
    if active >= 2 {
        return None;
    }
    let reason = if matches!(
        initiator_state,
        Some(CallParticipantState::Left) | Some(CallParticipantState::Declined)
    ) {
        "initiator_left"
    } else if all_declined {
        "declined"
    } else {
        "left"
    };
    end_call(calls, hub, notes, call_id, reason, None)
}

fn end_call(
    calls: &mut HashMap<String, CallState>,
    hub: &Hub,
    notes: &CallNotes,
    call_id: &str,
    reason: &str,
    by_admin: Option<&str>,
) -> Option<CallDto> {
    let state = calls.remove(call_id)?;
    match by_admin {
        Some(name) => info!(
            "[call] ENDED id={} by_admin={} reason={}",
            call_id, name, reason
        ),
        None => info!("[call] ENDED id={} reason={}", call_id, reason),
    }
    let event = ServerEvent::CallEnded {
        call_id: state.call.call_id.clone(),
        chat_id: state.call.chat_id.clone(),
        reason: reason.to_string(),
    };
    for participant in &state.call.participants {
        hub.send(&participant.user_id, &event);
    }
    notes.emit(CallNote::Ended {
        call: state.call.clone(),
        reason: reason.to_string(),
    });
    Some(state.call)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_dto_helpers_count_states() {
        let call = CallDto {
            call_id: "c".into(),
            chat_id: "chat".into(),
            kind: CallKind::Audio,
            initiator_id: "a".into(),
            participants: vec![
                CallParticipantDto {
                    user_id: "a".into(),
                    username: "alice".into(),
                    state: CallParticipantState::Joined,
                    role: ChatMemberRole::Admin,
                    muted: false,
                    camera_on: true,
                    screen_sharing: false,
                },
                CallParticipantDto {
                    user_id: "b".into(),
                    username: "bob".into(),
                    state: CallParticipantState::Ringing,
                    role: ChatMemberRole::Member,
                    muted: false,
                    camera_on: false,
                    screen_sharing: false,
                },
            ],
            started_at: 0,
            ice_servers: Vec::new(),
            peer_node_id: None,
            peer_node_name: None,
        };
        assert_eq!(call.count(CallParticipantState::Joined), 1);
        assert_eq!(call.count(CallParticipantState::Ringing), 1);
        assert_eq!(call.state_of("b"), Some(CallParticipantState::Ringing));
        assert_eq!(call.state_of("nobody"), None);
    }

    #[test]
    fn call_error_codes_are_stable() {
        assert_eq!(CallError::Busy.code(), "busy");
        assert_eq!(CallError::NotInvited.code(), "not_invited");
        assert_eq!(CallError::ChatBusy.code(), "chat_busy");
    }
}
