//! Out-of-band delivery for incoming calls.
//!
//! The call manager reports its lifecycle through [`CallNote`]s; this worker
//! turns them into
//!
//! * one FCM `call_incoming` data message per Android device of every invitee,
//!   and `call_ended` as soon as the invite is handled or the call is over;
//! * an urgent Web Push *series* (immediately, then ~5 s and ~10 s later, with
//!   tags `call-<id>-1/2/3`) for browsers/PWAs without a live socket. The
//!   series stops the moment the invite is answered, declined or cancelled.
//!
//! Nothing here runs when nobody is ringing, and nothing blocks a socket.

use crate::call::CallNote;
use crate::fcm;
use crate::federation::{self, CallEndPayload};
use crate::webpush::{BlindPushPayload, PushOutcome, SendOptions, WebPushSubscription};
use crate::AppState;
use messeger_shared::{now_ms, CallDto, CallKind, CallParticipantState};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

/// Default Web Push schedule for a ringing call (milliseconds after the start).
pub const DEFAULT_SCHEDULE_MS: [u64; 3] = [0, 5_000, 10_000];

/// Run until the channel closes. Started by `spawn_call_push`.
pub async fn run(state: Arc<AppState>, mut rx: UnboundedReceiver<CallNote>) {
    // (call_id, user_id) -> cancels that invitee's Web Push series.
    let mut ringing: HashMap<(String, String), CancellationToken> = HashMap::new();
    while let Some(note) = rx.recv().await {
        match note {
            CallNote::Started { call } => {
                let caller = caller_name(&state, &call);
                let has_video = call.kind == CallKind::Video;
                for participant in &call.participants {
                    if participant.user_id == call.initiator_id
                        || participant.state != CallParticipantState::Ringing
                    {
                        continue;
                    }
                    let cancel = CancellationToken::new();
                    ringing.insert(
                        (call.call_id.clone(), participant.user_id.clone()),
                        cancel.clone(),
                    );
                    spawn_ring(
                        state.clone(),
                        call.call_id.clone(),
                        call.chat_id.clone(),
                        participant.user_id.clone(),
                        caller.clone(),
                        has_video,
                        cancel,
                    );
                }
            }
            CallNote::Handled { call_id, user_id } => {
                if let Some(cancel) = ringing.remove(&(call_id.clone(), user_id.clone())) {
                    cancel.cancel();
                    // Stop the ringtone on every Android device of this user.
                    spawn_call_ended(state.clone(), call_id, user_id);
                }
            }
            CallNote::Ended { call, reason } => {
                // Stage 3B: a direct call with a shadow peer has no devices on
                // this node, so the peer's node has to be told explicitly that
                // the room is over (timeout, hangup, decline or disconnect).
                if let Some(peer_node) = call.peer_node_id.clone() {
                    let local_username = call
                        .participants
                        .iter()
                        .find(|participant| {
                            state
                                .db
                                .remote_node_id_for_user(&participant.user_id)
                                .ok()
                                .flatten()
                                .is_none()
                        })
                        .map(|participant| participant.username.clone());
                    if let Some(username) = local_username {
                        let payload = CallEndPayload {
                            sender_node_id: state.node.node_id().to_string(),
                            call_id: call.call_id.clone(),
                            chat_id: call.chat_id.clone(),
                            username,
                            node_id: state.node.node_id().to_string(),
                            reason: reason.clone(),
                        };
                        let state = state.clone();
                        tokio::spawn(async move {
                            if let Err(error) = federation::post_call_event(
                                &state,
                                &peer_node,
                                federation::EVENT_CALL_HANGUP,
                                &payload,
                            )
                            .await
                            {
                                info!(
                                    "[callpush] hangup {} -> {peer_node}: {error}",
                                    payload.call_id
                                );
                            }
                        });
                    }
                }
                let pending: Vec<(String, String)> = ringing
                    .keys()
                    .filter(|(id, _)| id == &call.call_id)
                    .cloned()
                    .collect();
                for key in pending {
                    if let Some(cancel) = ringing.remove(&key) {
                        cancel.cancel();
                    }
                    info!(
                        "[callpush] stop id={} user={} reason={reason}",
                        key.0, key.1
                    );
                    spawn_call_ended(state.clone(), key.0, key.1);
                }
            }
        }
    }
}

fn caller_name(state: &AppState, call: &CallDto) -> String {
    match state.db.user_by_id(&call.initiator_id) {
        Ok(Some(user)) if !user.display_name.trim().is_empty() => user.display_name,
        Ok(Some(user)) => user.username,
        _ => call
            .participant(&call.initiator_id)
            .map(|p| p.username.clone())
            .unwrap_or_default(),
    }
}

fn spawn_ring(
    state: Arc<AppState>,
    call_id: String,
    chat_id: String,
    user_id: String,
    caller: String,
    has_video: bool,
    cancel: CancellationToken,
) {
    if state.fcm.is_enabled() {
        let state = state.clone();
        let (call_id, chat_id, user_id, caller, cancel) = (
            call_id.clone(),
            chat_id.clone(),
            user_id.clone(),
            caller.clone(),
            cancel.clone(),
        );
        tokio::spawn(async move {
            if cancel.is_cancelled() {
                return;
            }
            let Ok(tokens) = state.db.push_tokens_for_user(&user_id) else {
                return;
            };
            let data = fcm::call_incoming_data(&call_id, &chat_id, &caller, has_video, now_ms());
            let dead = state
                .fcm
                .notify_devices(&tokens, &data, fcm::CALL_TTL_SECS)
                .await;
            drop_dead_tokens(&state, dead);
        });
    }

    if state.webpush.enabled() {
        tokio::spawn(web_series(
            state, call_id, chat_id, user_id, caller, has_video, cancel,
        ));
    }
}

async fn web_series(
    state: Arc<AppState>,
    call_id: String,
    chat_id: String,
    user_id: String,
    caller: String,
    has_video: bool,
    cancel: CancellationToken,
) {
    let schedule = if state.config.call_push_schedule_ms.is_empty() {
        DEFAULT_SCHEDULE_MS.to_vec()
    } else {
        state.config.call_push_schedule_ms.clone()
    };
    let started = tokio::time::Instant::now();
    for (index, offset) in schedule.iter().enumerate() {
        let due = started + Duration::from_millis(*offset);
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tokio::time::sleep_until(due) => {}
        }
        if cancel.is_cancelled() {
            return;
        }
        let attempt = index as u32 + 1;
        let Ok(rows) = state.db.web_push_for_user(&user_id) else {
            return;
        };
        for row in rows {
            if let Some(session) = row.session_id.as_deref() {
                if state.hub.is_session_online(session) {
                    continue;
                }
            }
            let sub = WebPushSubscription {
                id: row.id,
                endpoint: row.endpoint,
                p256dh: row.p256dh,
                auth: row.auth,
            };
            if row.wake_only {
                let state = state.clone();
                tokio::spawn(async move {
                    let outcome = state
                        .webpush
                        .send_wake(&state.db, &sub, crate::webpush::WakeKind::Call)
                        .await;
                    if outcome == PushOutcome::Gone {
                        let _ = state.db.delete_web_push_by_endpoint(&sub.endpoint);
                    }
                });
                continue;
            }
            let payload =
                BlindPushPayload::call_incoming(&call_id, &chat_id, &caller, has_video, attempt);
            let state = state.clone();
            tokio::spawn(async move {
                let outcome = state
                    .webpush
                    .send_with(&state.db, &sub, &payload, SendOptions::CALL)
                    .await;
                if outcome == PushOutcome::Gone {
                    let _ = state.db.delete_web_push_by_endpoint(&sub.endpoint);
                }
            });
        }
    }
}

fn spawn_call_ended(state: Arc<AppState>, call_id: String, user_id: String) {
    if !state.fcm.is_enabled() {
        return;
    }
    tokio::spawn(async move {
        let Ok(tokens) = state.db.push_tokens_for_user(&user_id) else {
            return;
        };
        let data = fcm::call_ended_data(&call_id, now_ms());
        let dead = state
            .fcm
            .notify_devices(&tokens, &data, fcm::CALL_TTL_SECS)
            .await;
        drop_dead_tokens(&state, dead);
    });
}

fn drop_dead_tokens(state: &AppState, dead: Vec<(String, String)>) {
    for (device_id, token) in dead {
        match state.db.delete_push_token_if(&device_id, &token) {
            Ok(true) => info!("[fcm] removed dead token device={device_id}"),
            Ok(false) => {}
            Err(e) => warn!("[fcm] could not remove dead token: {e}"),
        }
    }
}

/// Start the worker. Safe to call once per `AppState`.
pub fn spawn(state: Arc<AppState>) -> Option<tokio::task::JoinHandle<()>> {
    let rx = state
        .call_notes_rx
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()?;
    Some(tokio::spawn(run(state, rx)))
}
