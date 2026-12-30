//! Stage 2A — server-to-server (S2S) federation between Svyaz nodes.
//!
//! Two nodes talk directly, without a central broker:
//!
//! * the canonical identity is always the Ed25519 `node_id`; a domain or
//!   `base_url` is only a transport address that [`discover`] re-validates
//!   against the signed `/api/node/info` on every first contact;
//! * every S2S request is signed with `node_identity.key` over a canonical
//!   `svyaz-s2s-v1` string (method, path+query, timestamp, nonce, body hash)
//!   and carries a timestamp plus a one-use nonce;
//! * trust is explicit: [`FederationMode::Allowlist`] accepts only peers an
//!   administrator approved, [`FederationMode::Open`] pins an unknown but
//!   signature-proven peer as `tofu`, and `blocked` always wins;
//! * delivery is asynchronous: [`spawn`] drains `federation_outbox` with
//!   exponential backoff, so a node that comes back online receives everything
//!   queued for it. `federation_inbox` keeps `(sender_node_id, event_id)`
//!   unique, which makes redelivery idempotent.
//!
//! The module is deliberately transport-only: it stores envelopes and
//! validates their sender, but the meaning of an event belongs to stage 2B.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use base64::Engine as _;
use messeger_shared::ratchet::{DeviceAddress, E2eeCapabilities, Payload, RatchetEnvelope};
use messeger_shared::{
    identity_bind_payload, now_ms, CallKind, CallSignal, ChatMemberDevice, DirectoryEntry,
    DirectoryResponse, E2eEnvelope, FederatedUserKeys, GroupCallParticipant, IceServerConfig,
    MediaKind, MigrationCert, NodeInfoResponse, PowStamp, UserDto, FEDERATION_MODE_ALLOWLIST,
    FEDERATION_MODE_OFF, FEDERATION_MODE_OPEN,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{info, warn};

use crate::db::{Db, DbError, DirectoryRow, FederationOutboxRow, FederationPeer};
use crate::node::{fingerprint_for_public_key, node_id_for_public_key, verify_signature};
use crate::{security, AppState};

// ---------------------------------------------------------------------------
// Policy and protocol constants
// ---------------------------------------------------------------------------

/// How an incoming S2S request is admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FederationMode {
    /// No federation endpoints at all (and no outbox worker).
    #[default]
    Off,
    /// Only peers with `trust_state = allowed` (approved by the administrator).
    Allowlist,
    /// Unknown peers are accepted after discovery and pinned as `tofu`.
    Open,
}

#[derive(Debug, Clone)]
pub struct FederationPolicy {
    pub policy: String,
    pub explicitly_configured: bool,
    pub rules: Vec<(String, String)>,
}

impl FederationPolicy {
    pub fn disabled_error(&self) -> FederationError {
        if self.explicitly_configured {
            FederationError::PolicyBlocked("disabled".into())
        } else {
            FederationError::Disabled
        }
    }
    pub fn mode(&self, legacy: FederationMode) -> FederationMode {
        match self.policy.as_str() {
            "disabled" | "off" => FederationMode::Off,
            "open" | "blocklist" => FederationMode::Open,
            "allowlist" => FederationMode::Allowlist,
            _ if !self.explicitly_configured => legacy,
            _ => FederationMode::Off,
        }
    }

    pub fn matches_rule(&self, node_id: &str, base_url: Option<&str>, kind: &str) -> bool {
        self.rules.iter().any(|(target, rule_type)| {
            rule_type == kind
                && (target.eq_ignore_ascii_case(node_id)
                    || base_url.is_some_and(|url| {
                        target.eq_ignore_ascii_case(url)
                            || Url::parse(url)
                                .ok()
                                .and_then(|parsed| parsed.host_str().map(str::to_owned))
                                .is_some_and(|host| target.eq_ignore_ascii_case(&host))
                    }))
        })
    }

    fn allows_outbound(&self, mode: FederationMode, peer: &FederationPeer) -> bool {
        if !mode.enabled()
            || peer.trust_state == TRUST_BLOCKED
            || self.matches_rule(&peer.node_id, Some(&peer.base_url), "block")
        {
            return false;
        }
        mode != FederationMode::Allowlist
            || if self.explicitly_configured {
                self.matches_rule(&peer.node_id, Some(&peer.base_url), "allow")
            } else {
                peer.trust_state == TRUST_ALLOWED
            }
    }
}

pub fn load_policy(state: &AppState) -> Result<FederationPolicy, FederationError> {
    let conn = state.db.conn();
    let loaded = crate::policies::read::<crate::policies::Policies>(&conn, "policies")?;
    let explicitly_configured = loaded.is_some();
    let rules = crate::policies::rules(&conn)?
        .into_iter()
        .map(|r| (r.target, r.rule_type))
        .collect();
    Ok(FederationPolicy {
        policy: loaded.map(|p| p.federation_policy).unwrap_or_default(),
        explicitly_configured,
        rules,
    })
}

impl FederationMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "off" | "0" | "false" | "no" => Ok(Self::Off),
            "allowlist" | "allow" | "allow_list" => Ok(Self::Allowlist),
            "open" | "public" | "1" | "true" | "yes" | "on" => Ok(Self::Open),
            other => Err(format!(
                "unknown SVYAZ_FEDERATION_MODE `{other}`: expected off, allowlist or open"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => FEDERATION_MODE_OFF,
            Self::Allowlist => FEDERATION_MODE_ALLOWLIST,
            Self::Open => FEDERATION_MODE_OPEN,
        }
    }

    pub fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Domain separator of the canonical S2S request payload (versioned).
pub const S2S_SIGNATURE_DOMAIN: &str = "svyaz-s2s-v1";
/// Accepted clock difference between the two nodes, seconds.
pub const S2S_TIMESTAMP_WINDOW_SECS: i64 = 300;
/// A nonce stays burned for at least the timestamp window.
pub const S2S_NONCE_TTL_MS: i64 = 600_000;
/// Accepted clock difference of a discovered `/api/node/info`, milliseconds.
pub const NODE_INFO_CLOCK_SKEW_MS: i64 = 10 * 60 * 1000;

pub const HEADER_NODE_ID: &str = "x-svyaz-node-id";
pub const HEADER_TIMESTAMP: &str = "x-svyaz-timestamp";
pub const HEADER_NONCE: &str = "x-svyaz-nonce";
pub const HEADER_SIGNATURE: &str = "x-svyaz-signature";
pub const HEADER_SENDER_URL: &str = "x-svyaz-sender-url";

pub const TRUST_ALLOWED: &str = "allowed";
pub const TRUST_TOFU: &str = "tofu";
pub const TRUST_BLOCKED: &str = "blocked";

pub const PING_PATH: &str = "/api/federation/v1/ping";
pub const EVENTS_PATH: &str = "/api/federation/v1/events";
pub const BLOBS_PATH: &str = "/api/federation/v1/blobs";
pub const DIRECTORY_PATH: &str = "/api/federation/v1/directory";

/// Stage 2C: how the recipient answered a first-contact message request.
pub const EVENT_DM_REQUEST_DECISION: &str = "dm.request_decision";
pub const REQUEST_DECISION_ACCEPTED: &str = "accepted";
pub const REQUEST_DECISION_DECLINED: &str = "declined";
/// Accepted clock difference of a first-contact proof of work, milliseconds.
pub const POW_CLOCK_SKEW_MS: i64 = 10 * 60 * 1000;

/// Stage 2B federated direct messages. The payload is opaque to the transport:
/// the E2E envelope inside is exactly what the sender's client produced, and a
/// node never decrypts, rewrites or drops it.
pub const EVENT_DM_MESSAGE: &str = "dm.message";
pub const EVENT_DM_RECEIPT: &str = "dm.receipt";

/// Stage 4A: a user moved to another node and presented a self-signed
/// `MigrationCert`. The payload carries only the certificate; the receiver
/// verifies it independently and rebinds the contact in place.
pub const EVENT_IDENTITY_MIGRATED: &str = "identity.migrated";
/// Peer → new home node of a migrated user: carries an established direct
/// chat over so the new node accepts messages without «Запросы» or PoW.
pub const EVENT_IDENTITY_CHAT_REBIND: &str = "identity.chat_rebind";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityMigratedPayload {
    pub sender_node_id: String,
    pub cert: MigrationCert,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityChatRebindPayload {
    pub sender_node_id: String,
    pub cert: MigrationCert,
    pub contact_username: String,
    #[serde(default)]
    pub contact_display_name: String,
    #[serde(default)]
    pub contact_avatar_hash: Option<String>,
    #[serde(default)]
    pub contact_identity_pubkey: Option<String>,
    #[serde(default)]
    pub contact_devices: Vec<ChatMemberDevice>,
    /// Local chat row id that carries the established E2EE history on the old
    /// node (for local-local DMs it is a random UUID, not the canonical fed id).
    #[serde(default)]
    pub local_chat_id: Option<String>,
}

/// One media reference carried by `dm.message`. Only metadata travels here; the
/// bytes stay on the sender's node until the recipient's node fetches them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FederatedMediaRef {
    pub media_id: String,
    pub kind: MediaKind,
    pub mime: String,
    pub size_bytes: i64,
    pub sha256: String,
    #[serde(default)]
    pub blake3: Option<String>,
    #[serde(default)]
    pub width: Option<i64>,
    #[serde(default)]
    pub height: Option<i64>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
}

/// `dm.message` payload. `sender_node_id` repeats the authenticated S2S header
/// on purpose: a node must reject any event whose payload claims a different
/// origin (anti-spoof), even if the signature itself is valid.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DmMessagePayload {
    pub sender_node_id: String,
    pub sender_username: String,
    #[serde(default)]
    pub sender_display_name: String,
    #[serde(default)]
    pub sender_avatar_hash: Option<String>,
    /// Stage 4A: portable identity of the sender, propagates the pin without an
    /// extra keys round trip.
    #[serde(default)]
    pub sender_identity_pubkey: Option<String>,
    pub recipient_username: String,
    pub chat_id: String,
    pub message_id: String,
    pub kind: String,
    pub created_at: i64,
    pub e2e: E2eEnvelope,
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    /// Sender's own devices, so the recipient can encrypt a reply without an
    /// extra round trip (and without asking the sender's node again).
    #[serde(default)]
    pub devices: Vec<ChatMemberDevice>,
    #[serde(default)]
    pub media: Option<FederatedMediaRef>,
    /// First-contact proof of work. Required while the peer's chat is still a
    /// message request; a node never accepts a stranger on a bare message.
    #[serde(default)]
    pub pow: Option<PowStamp>,
}

/// `dm.request_decision` payload: the recipient of a first-contact request tells
/// the initiator's node whether the chat is open or refused.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DmRequestDecisionPayload {
    pub sender_node_id: String,
    /// The decider (who received the request).
    pub sender_username: String,
    /// The initiator on the other node.
    pub recipient_username: String,
    pub chat_id: String,
    /// `accepted` | `declined`.
    pub decision: String,
}

/// `dm.receipt` payload. `message_id` is the last-read message id, not a seq:
/// sequence numbers are per-node and only meaningful locally.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DmReceiptPayload {
    pub sender_node_id: String,
    pub sender_username: String,
    pub recipient_username: String,
    pub chat_id: String,
    /// `delivered` | `read`.
    pub status: String,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub read_at: Option<i64>,
}

// ---------------------------------------------------------------------------
// Stage 3A — federated groups with the Owner-Node model
// ---------------------------------------------------------------------------
//
// Every federated group has exactly one `owner_node_id`. Membership, roles,
// metadata and the canonical message `seq` live on that node only. Other nodes
// keep a read-only projection and send their users' actions to the owner as
// `group.submit` / `group.leave` / `group.edit` / `group.reaction` events.
// Nothing in these payloads is plaintext message content: `e2e` is the opaque
// envelope produced by the sender's device.

pub const EVENT_GROUP_INVITE: &str = "group.invite";
pub const EVENT_GROUP_STATE_SYNC: &str = "group.state_sync";
pub const EVENT_GROUP_MEMBER_UPDATED: &str = "group.member_updated";
pub const EVENT_GROUP_KEY_DISTRIBUTION: &str = "group.key_distribution";
pub const EVENT_GROUP_SUBMIT: &str = "group.submit";
pub const EVENT_GROUP_FANOUT: &str = "group.fanout";
pub const EVENT_GROUP_LEAVE: &str = "group.leave";
pub const EVENT_GROUP_EDIT: &str = "group.edit";
pub const EVENT_GROUP_DELETE: &str = "group.delete_for_everyone";
pub const EVENT_GROUP_REACTION: &str = "group.reaction";
pub const EVENT_GROUP_READ_RECEIPT: &str = "group.read_receipt";

/// One member of a federated group as seen by the owner. `username` is always
/// the plain local name; `node_id` says where it lives. `devices` carries the
/// public keys the sender needs to wrap a message key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupMemberPayload {
    pub node_id: String,
    pub username: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub avatar_hash: Option<String>,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub devices: Vec<ChatMemberDevice>,
    /// Stage 4A: portable identity public key of the member, so the owner
    /// node can verify a later migration certificate for this member.
    #[serde(default)]
    pub identity_pubkey: Option<String>,
}

/// Full canonical state of a federated group. `group.invite` and
/// `group.state_sync` carry it; `group.member_updated` and
/// `group.key_distribution` carry it too, so a receiver always converges on the
/// owner's view instead of applying deltas it may have missed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupStatePayload {
    pub chat_id: String,
    pub owner_node_id: String,
    #[serde(default)]
    pub owner_node_name: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub is_channel: bool,
    #[serde(default)]
    pub comments_enabled: bool,
    pub created_at: i64,
    #[serde(default)]
    pub key_epoch: i64,
    /// Owner-issued snapshot sequence; zero denotes a legacy sender.
    #[serde(default)]
    pub revision: i64,
    /// Canonical name of the local user on the owner node that performs the
    /// action (the group creator, or the admin issuing a change).
    #[serde(default)]
    pub actor_username: String,
    pub members: Vec<GroupMemberPayload>,
}

/// A `group.submit` from a member's home node to the owner. `sender_node_id`
/// repeats the authenticated X-Svyaz-Node-Id and is checked byte for byte.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupSubmitPayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    pub sender_username: String,
    pub message_id: String,
    pub kind: String,
    pub created_at: i64,
    pub e2e: E2eEnvelope,
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    #[serde(default)]
    pub thread_root_id: Option<String>,
    /// Sender's own devices, so the owner can fan the envelope out without an
    /// extra round trip to the origin node.
    #[serde(default)]
    pub devices: Vec<ChatMemberDevice>,
    #[serde(default)]
    pub media: Option<FederatedMediaRef>,
    #[serde(default)]
    pub media_origin_node_id: Option<String>,
    #[serde(default)]
    pub media_origin_id: Option<String>,
}

/// Owner → every member node. `seq` is canonical: receivers store the message
/// with exactly this number, so all nodes agree on the order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupFanoutPayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub seq: i64,
    pub message_id: String,
    pub sender_node_id: String,
    pub sender_username: String,
    #[serde(default)]
    pub sender_display_name: String,
    #[serde(default)]
    pub sender_avatar_hash: Option<String>,
    pub kind: String,
    pub created_at: i64,
    #[serde(default)]
    pub e2e: Option<E2eEnvelope>,
    /// System lines generated by the owner (joins, kicks) carry plaintext here;
    /// they never contain user message content.
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    #[serde(default)]
    pub thread_root_id: Option<String>,
    #[serde(default)]
    pub media: Option<FederatedMediaRef>,
    #[serde(default)]
    pub media_origin_node_id: Option<String>,
    #[serde(default)]
    pub media_origin_id: Option<String>,
}

/// A membership request/notification: `action` is one of `added`, `removed`,
/// `role`, `request_add`, `request_remove`, `request_role`. `state` is the full
/// owner view after the change (or the desired change for a request).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupMemberUpdatedPayload {
    pub state: GroupStatePayload,
    /// `added` | `removed` | `role` | `request_add` | `request_remove` | `request_role`.
    pub action: String,
    /// Target member of the change (canonical owner representation).
    #[serde(default)]
    pub member: Option<GroupMemberPayload>,
    #[serde(default)]
    pub role: Option<String>,
}

/// A message lifecycle action routed through the owner. `action` is `edit`,
/// `delete`, `reaction` or `read`; the same struct is used for the member →
/// owner request and the owner → members broadcast.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupActionPayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    pub sender_username: String,
    pub action: String,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub e2e: Option<E2eEnvelope>,
    #[serde(default)]
    pub emoji: Option<String>,
    #[serde(default)]
    pub edited_at: Option<i64>,
    #[serde(default)]
    pub read_at: Option<i64>,
    #[serde(default)]
    pub read_seq: Option<i64>,
}

/// `group.leave`: a member's home node asks the owner to remove that local user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupLeavePayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    pub username: String,
}

// ---------------------------------------------------------------------------
// Stage 3B — fast call signalling and Owner-Node SFU rooms
// ---------------------------------------------------------------------------
//
// Call signalling is latency-sensitive and therefore never goes through
// `federation_outbox`: a node posts one signed request straight to the peer and
// fails fast when the peer is down. Nothing is retried behind the user's back.
// Only *media* stays peer-to-peer (1-on-1 WebRTC) or goes to the owner node's
// SFU (federated group calls); a node never proxies media.

/// Dedicated fast lane for [call.*] and `group_call.*` events. It shares the
/// Ed25519 request signature but skips `federation_inbox/outbox`.
pub const CALLS_PATH: &str = "/api/federation/v1/calls";

pub const EVENT_CALL_OFFER: &str = "call.offer";
pub const EVENT_CALL_RINGING: &str = "call.ringing";
pub const EVENT_CALL_ANSWER: &str = "call.answer";
pub const EVENT_CALL_SIGNAL: &str = "call.ice";
pub const EVENT_CALL_MEDIA_STATE: &str = "call.media_state";
pub const EVENT_CALL_REJECT: &str = "call.reject";
pub const EVENT_CALL_BUSY: &str = "call.busy";
pub const EVENT_CALL_HANGUP: &str = "call.hangup";

pub const EVENT_GROUP_CALL_CONFIG: &str = "group_call.config";
pub const EVENT_GROUP_CALL_JOIN: &str = "group_call.join";
pub const EVENT_GROUP_CALL_JOINED: &str = "group_call.joined";
pub const EVENT_GROUP_CALL_SDP: &str = "group_call.sdp";
pub const EVENT_GROUP_CALL_ICE: &str = "group_call.ice";
pub const EVENT_GROUP_CALL_RENEGOTIATE: &str = "group_call.renegotiate";
pub const EVENT_GROUP_CALL_MEDIA_STATE: &str = "group_call.media_state";
pub const EVENT_GROUP_CALL_STATE: &str = "group_call.state";
pub const EVENT_GROUP_CALL_LEAVE: &str = "group_call.leave";
pub const EVENT_GROUP_CALL_EVICT: &str = "group_call.evict";

/// Prefix of the synthetic SFU session id used for a participant whose device
/// lives on another node: `fed:<node_id>:<device_id>`. The owner node fills its
/// SFU with those ids and routes each outgoing SDP/ICE event back over S2S.
pub const FED_SESSION_PREFIX: &str = "fed:";

pub fn fed_session_id(node_id: &str, device_id: &str) -> String {
    format!("{FED_SESSION_PREFIX}{node_id}:{device_id}")
}

/// Split a synthetic session id back into `(node_id, device_id)`.
pub fn parse_fed_session_id(session_id: &str) -> Option<(&str, &str)> {
    session_id.strip_prefix(FED_SESSION_PREFIX)?.split_once(':')
}

/// `call.offer`: the caller node asks the callee node to start ringing. The
/// caller's ephemeral TURN entries ride along so the callee can relay through
/// the caller's node when a direct path is impossible.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallOfferPayload {
    pub sender_node_id: String,
    pub call_id: String,
    pub chat_id: String,
    pub caller_username: String,
    pub caller_node_id: String,
    #[serde(default)]
    pub caller_display_name: String,
    pub callee_username: String,
    pub kind: CallKind,
    #[serde(default)]
    pub ice_servers: Vec<IceServerConfig>,
}

/// `call.ringing`: the callee node accepted the offer and is waking its devices.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallRingingPayload {
    pub sender_node_id: String,
    pub call_id: String,
    pub chat_id: String,
    pub callee_username: String,
    pub callee_node_id: String,
}

/// `call.answer`: the callee picked up. Carries the callee's ephemeral TURN
/// entries so the caller can append them to its own ICE configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallAnswerPayload {
    pub sender_node_id: String,
    pub call_id: String,
    pub chat_id: String,
    pub callee_username: String,
    pub callee_node_id: String,
    pub caller_username: String,
    pub caller_node_id: String,
    #[serde(default)]
    pub ice_servers: Vec<IceServerConfig>,
}

/// `call.ice`: one opaque WebRTC signal (SDP offer/answer or a candidate)
/// relayed between the two nodes of a federated direct call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallSignalPayload {
    pub sender_node_id: String,
    pub call_id: String,
    pub chat_id: String,
    pub from_username: String,
    pub from_node_id: String,
    pub to_username: String,
    pub to_node_id: String,
    pub signal: CallSignal,
}

/// `call.media_state`: mic/camera/screen flags reported by the peer's device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallMediaStatePayload {
    pub sender_node_id: String,
    pub call_id: String,
    pub chat_id: String,
    pub from_username: String,
    pub from_node_id: String,
    pub to_username: String,
    pub to_node_id: String,
    pub muted: bool,
    pub camera_on: bool,
    pub screen_sharing: bool,
}

/// `call.reject` / `call.busy` / `call.hangup`: one side stopped participating.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallEndPayload {
    pub sender_node_id: String,
    pub call_id: String,
    pub chat_id: String,
    pub username: String,
    pub node_id: String,
    #[serde(default)]
    pub reason: String,
}

/// `group_call.config`: a member node asks the owner for ephemeral TURN/SFU
/// credentials before its client builds the peer connection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupCallConfigPayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    pub username: String,
}

/// `group_call.join`: a member's device wants into the owner's SFU room.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupCallJoinPayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    pub username: String,
    pub device_id: String,
    #[serde(default)]
    pub display_name: String,
    /// Optional SDP offer from a client that offered first; the SFU normally
    /// offers itself (ICE-Lite), so this is usually absent.
    #[serde(default)]
    pub sdp: Option<String>,
}

/// `group_call.joined`: the owner's answer to `group_call.join`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupCallJoinedPayload {
    pub chat_id: String,
    pub owner_node_id: String,
    #[serde(default)]
    pub owner_node_name: String,
    pub device_id: String,
    #[serde(default)]
    pub ice_servers: Vec<IceServerConfig>,
    #[serde(default)]
    pub participants: Vec<GroupCallParticipant>,
}

/// `group_call.sdp` / `group_call.renegotiate`: SFU SDP offer/answer for one
/// device, relayed between the owner node and the member's home node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupCallSdpPayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    #[serde(default)]
    pub username: String,
    pub device_id: String,
    pub sdp: String,
    /// `offer` | `answer`.
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupCallIcePayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    #[serde(default)]
    pub username: String,
    pub device_id: String,
    pub candidate: String,
}

/// `group_call.media_state`: a member's mic/camera/screen flags. The owner
/// applies them to the SFU and re-fans the participant snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupCallStatePayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    pub username: String,
    pub device_id: String,
    #[serde(default)]
    pub muted: Option<bool>,
    #[serde(default)]
    pub camera_on: Option<bool>,
    #[serde(default)]
    pub screen_sharing: Option<bool>,
    #[serde(default)]
    pub audio_level: Option<f32>,
}

/// Owner → every member node: the full SFU participant snapshot. Carries no
/// media, only routing/call state, so the whole federation shows the banner.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupCallSnapshotPayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    #[serde(default)]
    pub participants: Vec<GroupCallParticipant>,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupCallLeavePayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    #[serde(default)]
    pub username: String,
    pub device_id: String,
}

/// Owner → member node: this device was removed from the SFU room (kick, last
/// participant left, or an administrator ended the call).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupCallEvictPayload {
    pub chat_id: String,
    pub owner_node_id: String,
    pub sender_node_id: String,
    #[serde(default)]
    pub username: String,
    pub device_id: String,
    #[serde(default)]
    pub reason: String,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum FederationError {
    #[error("федерация выключена на этом узле")]
    Disabled,
    #[error("некорректный адрес узла: {0}")]
    InvalidUrl(String),
    #[error("адрес {0} не является публичным — исходящие S2S-запросы к нему запрещены")]
    PrivateAddress(String),
    #[error("сеть: {0}")]
    Network(String),
    #[error("узел {base_url} ответил ошибкой {status}")]
    BadStatus { base_url: String, status: u16 },
    #[error("узел {base_url} временно недоступен: {status}")]
    TemporaryStatus {
        base_url: String,
        status: u16,
        retry_ms: u64,
    },
    #[error("ответ /api/node/info не прошёл проверку: {0}")]
    InvalidNodeInfo(String),
    #[error("node_id не соответствует публичному ключу")]
    NodeIdMismatch,
    #[error("подпись узла недействительна")]
    BadSignature,
    #[error("часы узлов расходятся больше чем на 10 минут")]
    ClockSkew,
    #[error("узел {0} работает с выключенной федерацией")]
    FederationOff(String),
    #[error("federation_mode `{0}` не поддерживается")]
    InvalidFederationMode(String),
    #[error(
        "ключ узла по адресу {base_url} изменился: был {old_node_id} ({old_fingerprint}), \
         сейчас {new_node_id} ({new_fingerprint}) — подключение заблокировано"
    )]
    KeyChanged {
        base_url: String,
        old_node_id: String,
        old_fingerprint: String,
        new_node_id: String,
        new_fingerprint: String,
    },
    #[error("пир {0} заблокирован")]
    Blocked(String),
    #[error("узел {0} заблокирован политикой федерации")]
    PolicyBlocked(String),
    #[error("пир {0} не разрешён (режим allowlist)")]
    NotAllowed(String),
    #[error("незнакомый узел {0}: нужен X-Svyaz-Sender-Url для discovery")]
    UnknownPeer(String),
    #[error("отсутствует или испорчен заголовок {0}")]
    BadHeader(&'static str),
    #[error("timestamp запроса вне окна ±{0} секунд")]
    StaleTimestamp(i64),
    #[error("nonce уже использован (replay)")]
    Replayed,
    #[error("неизвестный пир {0}")]
    PeerNotFound(String),
    #[error("пользователь {0} не найден на узле-получателе")]
    UserNotFound(String),
    #[error("событие {0} заявляет отправителем другой узел")]
    SpoofedSender(String),
    #[error("событие группы заявляет владельцем другой узел")]
    SpoofedOwner(String),
    #[error("сертификат миграции не совпадает с закреплённым ключом личности")]
    IdentityMismatch,
    #[error("для контакта ещё не закреплён ключ личности — переезд нужно подтвердить вручную")]
    IdentityNotPinned,
    #[error("сертификат миграции устарел (replay/rollback)")]
    MigrationReplayed,
    #[error("новый узел не подтвердил владение ключом личности")]
    IdentityUnconfirmed,
    #[error("менять группу может только узел-владелец")]
    GroupOwnerRequired,
    #[error("пользователь {0} не является участником группы")]
    NotGroupMember(String),
    #[error("события типа `{0}` этап 2A не принимает")]
    UnsupportedEvent(String),
    #[error("для первого сообщения незнакомому собеседнику нужен proof-of-work")]
    PowRequired,
    #[error("proof-of-work отклонён: {0}")]
    PowInvalid(String),
    #[error("получатель принимает сообщения только от контактов или доверенных узлов")]
    RecipientPrivate,
    #[error("в ожидании решения по запросу можно отправить только одно сообщение")]
    RequestPending,
    #[error("удалённый узел {0} недоступен")]
    RemoteUnreachable(String),
    #[error("удалённый узел отклонил запрос: HTTP {status} {code}")]
    RemoteRejected { status: u16, code: String },
    #[error("внутренняя ошибка федерации: {0}")]
    Internal(String),
    #[error(transparent)]
    Db(#[from] DbError),
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// A verified remote node, ready to be stored as a peer.
#[derive(Debug, Clone)]
pub struct DiscoveredNode {
    pub node_id: String,
    pub public_key: String,
    pub fingerprint: String,
    pub base_url: String,
    pub node_name: String,
    pub info: NodeInfoResponse,
}

/// Normalise an operator/peer supplied address to `scheme://host[:port][/path]`
/// without a trailing slash. A bare domain becomes `https://<domain>`.
pub fn normalize_base_url(raw: &str) -> Result<String, FederationError> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(FederationError::InvalidUrl("пустой адрес".to_string()));
    }
    let candidate = if text.contains("://") {
        text.to_string()
    } else {
        format!("https://{text}")
    };
    let mut url = Url::parse(&candidate).map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(FederationError::InvalidUrl(format!(
            "схема `{}` не поддерживается",
            url.scheme()
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FederationError::InvalidUrl(
            "адрес не должен содержать логин/пароль".to_string(),
        ));
    }
    url.set_fragment(None);
    url.set_query(None);
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// Reject addresses that could reach the node's own host or the local network.
/// `allow_private` is the explicit development/test escape hatch
/// (`SVYAZ_FEDERATION_ALLOW_PRIVATE_NET=1`).
pub async fn ensure_public_address(url: &Url, allow_private: bool) -> Result<(), FederationError> {
    if allow_private {
        return Ok(());
    }
    let host = url
        .host_str()
        .ok_or_else(|| FederationError::InvalidUrl("адрес без хоста".to_string()))?;
    let lower = host.to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower == "metadata.google.internal"
    {
        return Err(FederationError::PrivateAddress(host.to_string()));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_private_ip(ip) {
            return Err(FederationError::PrivateAddress(host.to_string()));
        }
        return Ok(());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| FederationError::Network(format!("{host}: {e}")))?;
    let mut resolved = false;
    for addr in addrs {
        resolved = true;
        if is_private_ip(addr.ip()) {
            return Err(FederationError::PrivateAddress(addr.ip().to_string()));
        }
    }
    if !resolved {
        return Err(FederationError::Network(format!(
            "{host}: имя не разрешилось"
        )));
    }
    Ok(())
}

fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            // RFC1918/loopback/link-local plus CGNAT (100.64/10), which is
            // what container and carrier-grade networks use.
            let cgnat = octets[0] == 100 && (64..=127).contains(&octets[1]);
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || cgnat
        }
        IpAddr::V6(v6) => {
            let head = v6.segments()[0];
            // fc00::/7 (unique local) and fe80::/10 (link local) are written
            // out by hand: the `Ipv6Addr` helpers need Rust 1.84 and the
            // workspace still supports 1.80.
            v6.is_loopback()
                || v6.is_unspecified()
                || (head & 0xfe00) == 0xfc00
                || (head & 0xffc0) == 0xfe80
                || v6.is_multicast()
        }
    }
}

/// The HTTP client used for every outbound S2S call. Redirects are disabled:
/// otherwise a public peer could bounce the request into the local network
/// (the SSRF guard only sees the first URL). No cookie jar, no proxy reuse of
/// the caller's credentials.
pub fn http_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(format!("svyaz-server/{}", messeger_shared::SERVER_VERSION))
        .build()
}

/// Fetch and fully verify `<base_url>/api/node/info`.
///
/// The returned identity is derived from the signature, never from the URL:
/// the node id and fingerprint are recomputed from `public_key`, the Ed25519
/// signature is checked over the canonical payload, the answer must be fresh
/// (±10 minutes) and the remote node must have federation enabled.
pub async fn discover(
    http: &reqwest::Client,
    raw_base_url: &str,
    allow_private: bool,
) -> Result<DiscoveredNode, FederationError> {
    let base_url = normalize_base_url(raw_base_url)?;
    let url = Url::parse(&format!("{base_url}/api/node/info"))
        .map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    ensure_public_address(&url, allow_private).await?;
    let response = http
        .get(url)
        .send()
        .await
        .map_err(|e| FederationError::Network(e.to_string()))?;
    if !response.status().is_success() {
        return Err(FederationError::BadStatus {
            base_url,
            status: response.status().as_u16(),
        });
    }
    let info: NodeInfoResponse = response
        .json()
        .await
        .map_err(|e| FederationError::InvalidNodeInfo(format!("не JSON: {e}")))?;
    verify_node_info(&info)?;
    if let Some((_, home)) = base_url.rsplit_once("/bridge/") {
        if home != info.node_id {
            return Err(FederationError::NodeIdMismatch);
        }
    }
    if info.federation_mode == FEDERATION_MODE_OFF {
        return Err(FederationError::FederationOff(base_url));
    }
    Ok(DiscoveredNode {
        node_id: info.node_id.clone(),
        public_key: info.public_key.clone(),
        fingerprint: info.fingerprint.clone(),
        base_url,
        node_name: info.node_name.clone(),
        info,
    })
}

// ---------------------------------------------------------------------------

/// Verify a `/api/node/info` answer independent of the transport that fetched
/// it (discovery, tests, future federation of a node-info cache).
pub fn verify_node_info(info: &NodeInfoResponse) -> Result<(), FederationError> {
    let key_bytes = base64::engine::general_purpose::STANDARD
        .decode(info.public_key.trim())
        .map_err(|_| FederationError::InvalidNodeInfo("public_key: не base64".to_string()))?;
    let key: [u8; 32] = key_bytes
        .as_slice()
        .try_into()
        .map_err(|_| FederationError::InvalidNodeInfo("public_key: не 32 байта".to_string()))?;
    if node_id_for_public_key(&key) != info.node_id {
        return Err(FederationError::NodeIdMismatch);
    }
    if fingerprint_for_public_key(&key) != info.fingerprint.to_uppercase() {
        return Err(FederationError::InvalidNodeInfo(
            "отпечаток не соответствует ключу".to_string(),
        ));
    }
    if !verify_signature(&info.public_key, &info.signing_payload(), &info.signature) {
        return Err(FederationError::BadSignature);
    }
    if now_ms().abs_diff(info.timestamp) > NODE_INFO_CLOCK_SKEW_MS as u64 {
        return Err(FederationError::ClockSkew);
    }
    match info.federation_mode.as_str() {
        FEDERATION_MODE_OFF | FEDERATION_MODE_ALLOWLIST | FEDERATION_MODE_OPEN => Ok(()),
        other => Err(FederationError::InvalidFederationMode(other.to_string())),
    }
}

pub(crate) fn public_key_matches_node_id(public_key_b64: &str, node_id: &str) -> bool {
    base64::engine::general_purpose::STANDARD
        .decode(public_key_b64.trim())
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok())
        .map(|key| node_id_for_public_key(&key) == node_id)
        .unwrap_or(false)
}

/// Store a discovered peer, refusing to repoint an address to another key.
///
/// * same `base_url`, same key → refresh `node_name`/`last_seen`;
/// * same `node_id`, new `base_url` → the node moved, update the address and
///   keep the identity (explicit administrator action);
/// * same address, different key → [`FederationError::KeyChanged`], the caller
///   must resolve it by hand (delete the old peer first).
pub fn remember_discovered_peer(
    db: &Db,
    node: &DiscoveredNode,
    trust_state: &str,
    now: i64,
) -> Result<FederationPeer, FederationError> {
    if let Some(existing) = db.federation_peer_by_base_url(&node.base_url)? {
        if existing.node_id != node.node_id || existing.public_key != node.public_key {
            return Err(FederationError::KeyChanged {
                base_url: node.base_url.clone(),
                old_node_id: existing.node_id,
                old_fingerprint: existing.fingerprint,
                new_node_id: node.node_id.clone(),
                new_fingerprint: node.fingerprint.clone(),
            });
        }
    }
    if let Some(existing) = db.federation_peer_by_node_id(&node.node_id)? {
        if existing.public_key != node.public_key {
            return Err(FederationError::KeyChanged {
                base_url: node.base_url.clone(),
                old_node_id: existing.node_id,
                old_fingerprint: existing.fingerprint,
                new_node_id: node.node_id.clone(),
                new_fingerprint: node.fingerprint.clone(),
            });
        }
    }
    let peer = FederationPeer {
        node_id: node.node_id.clone(),
        public_key: node.public_key.clone(),
        fingerprint: node.fingerprint.clone(),
        base_url: node.base_url.clone(),
        node_name: node.node_name.clone(),
        trust_state: trust_state.to_string(),
        created_at: now,
        updated_at: now,
        last_seen_at: Some(now),
        last_error: None,
    };
    Ok(db.upsert_federation_peer(&peer)?)
}

/// Approve a peer by address (the administrator clicked “add”): discovery,
/// optional strict identity checks, then `allowed`.
pub async fn approve_peer(
    db: &Db,
    http: &reqwest::Client,
    allow_private: bool,
    request: &FederationAddPeerRequest,
    now: i64,
) -> Result<FederationPeer, FederationError> {
    let discovered = discover(http, &request.url, allow_private).await?;
    if let Some(expected) = request.expected_node_id.as_deref() {
        if expected.trim() != discovered.node_id {
            return Err(FederationError::InvalidNodeInfo(
                "node_id не совпал с ожидаемым".to_string(),
            ));
        }
    }
    if let Some(expected) = request.expected_fingerprint.as_deref() {
        if !expected
            .trim()
            .eq_ignore_ascii_case(&discovered.fingerprint)
        {
            return Err(FederationError::InvalidNodeInfo(
                "отпечаток не совпал с ожидаемым".to_string(),
            ));
        }
    }
    remember_discovered_peer(db, &discovered, TRUST_ALLOWED, now)
}

// ---------------------------------------------------------------------------
// S2S request signing
// ---------------------------------------------------------------------------

/// Header values of one signed S2S request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct S2sHeaders {
    pub node_id: String,
    pub timestamp: i64,
    pub nonce: String,
    pub signature: String,
    pub sender_url: String,
}

impl S2sHeaders {
    /// Attach every S2S header to a request builder.
    pub fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request
            .header(HEADER_NODE_ID, &self.node_id)
            .header(HEADER_TIMESTAMP, self.timestamp.to_string())
            .header(HEADER_NONCE, &self.nonce)
            .header(HEADER_SIGNATURE, &self.signature)
            .header(HEADER_SENDER_URL, &self.sender_url)
    }
}

/// `svyaz-s2s-v1\n<METHOD>\n<PATH_AND_QUERY>\n<TIMESTAMP>\n<NONCE>\n<BODY_BLAKE3_HEX>`.
pub fn canonical_s2s_payload(
    method: &str,
    path_and_query: &str,
    timestamp: i64,
    nonce: &str,
    body: &[u8],
) -> String {
    format!(
        "{S2S_SIGNATURE_DOMAIN}\n{}\n{}\n{}\n{}\n{}",
        method.to_ascii_uppercase(),
        path_and_query,
        timestamp,
        nonce,
        blake3::hash(body).to_hex()
    )
}

/// Sign a request with the current time.
pub fn sign_s2s_request(
    identity: &crate::node::NodeIdentity,
    method: &str,
    path_and_query: &str,
    body: &[u8],
    sender_url: &str,
) -> S2sHeaders {
    sign_s2s_at(
        identity,
        method,
        path_and_query,
        body,
        sender_url,
        now_ms() / 1000,
    )
}

/// Sign a request at an explicit timestamp (tests, clock-skew scenarios).
pub fn sign_s2s_at(
    identity: &crate::node::NodeIdentity,
    method: &str,
    path_and_query: &str,
    body: &[u8],
    sender_url: &str,
    timestamp: i64,
) -> S2sHeaders {
    let nonce = security::random_token(16);
    let payload = canonical_s2s_payload(method, path_and_query, timestamp, &nonce, body);
    S2sHeaders {
        node_id: identity.node_id(),
        timestamp,
        nonce,
        signature: identity.sign_url_safe(&payload),
        sender_url: sender_url.to_string(),
    }
}

/// One-use nonce memory. A replay of an already accepted `(node_id, nonce)`
/// pair is refused for at least the whole timestamp window.
#[derive(Debug, Default)]
pub struct ReplayGuard {
    seen: Mutex<HashMap<String, i64>>,
}

impl ReplayGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// `true` when this nonce was already accepted; expired entries are pruned
    /// opportunistically so a long-running node does not grow without bound.
    pub fn is_seen(&self, node_id: &str, nonce: &str, now: i64) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
        if seen.len() > 4096 {
            seen.retain(|_, expires_at| *expires_at > now);
        }
        seen.get(&nonce_key(node_id, nonce))
            .map(|expires_at| *expires_at > now)
            .unwrap_or(false)
    }

    /// Record a verified request. `false` means another request with the same
    /// `(node_id, nonce)` won the race or replayed it.
    pub fn accept(&self, node_id: &str, nonce: &str, now: i64, ttl_ms: i64) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
        if seen.len() > 4096 {
            seen.retain(|_, expires_at| *expires_at > now);
        }
        let key = nonce_key(node_id, nonce);
        if seen
            .get(&key)
            .map(|expires_at| *expires_at > now)
            .unwrap_or(false)
        {
            return false;
        }
        seen.insert(key, now.saturating_add(ttl_ms));
        true
    }
}

fn nonce_key(node_id: &str, nonce: &str) -> String {
    format!("{node_id}\n{nonce}")
}

// ---------------------------------------------------------------------------
// Incoming request verification
// ---------------------------------------------------------------------------

/// The sender after every check passed.
#[derive(Debug, Clone)]
pub struct VerifiedSender {
    pub node_id: String,
    pub public_key: String,
}

/// Shared runtime state of federation (HTTP client + replay memory).
#[derive(Debug)]
pub struct FederationState {
    pub http: reqwest::Client,
    replay: ReplayGuard,
}

impl FederationState {
    pub fn new() -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: http_client()?,
            replay: ReplayGuard::new(),
        })
    }

    pub fn replay_guard(&self) -> &ReplayGuard {
        &self.replay
    }
}

fn required_header<'a>(
    headers: &'a HeaderMap,
    name: &'static str,
) -> Result<&'a str, FederationError> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or(FederationError::BadHeader(name))
}

/// Authenticate an S2S request end to end: policy, timestamp, nonce, trust,
/// discovery (open mode only) and the Ed25519 signature over the exact bytes.
pub async fn verify_s2s_request(
    state: &AppState,
    headers: &HeaderMap,
    method: &str,
    path_and_query: &str,
    body: &[u8],
) -> Result<VerifiedSender, FederationError> {
    let policy = load_policy(state)?;
    let mode = policy.mode(state.config.federation_mode);
    if !mode.enabled() {
        return Err(policy.disabled_error());
    }

    let node_id = required_header(headers, HEADER_NODE_ID)?.to_string();
    let timestamp: i64 = required_header(headers, HEADER_TIMESTAMP)?
        .parse()
        .map_err(|_| FederationError::BadHeader(HEADER_TIMESTAMP))?;
    let nonce = required_header(headers, HEADER_NONCE)?.to_string();
    let signature = required_header(headers, HEADER_SIGNATURE)?.to_string();
    let sender_url = headers
        .get(HEADER_SENDER_URL)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if !(16..=128).contains(&nonce.len()) {
        return Err(FederationError::BadHeader(HEADER_NONCE));
    }
    if !signature
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        || signature.len() < 80
    {
        return Err(FederationError::BadHeader(HEADER_SIGNATURE));
    }

    let now = now_ms();
    if (now / 1000 - timestamp).abs() > S2S_TIMESTAMP_WINDOW_SECS {
        return Err(FederationError::StaleTimestamp(S2S_TIMESTAMP_WINDOW_SECS));
    }
    if state
        .federation
        .replay_guard()
        .is_seen(&node_id, &nonce, now)
    {
        return Err(FederationError::Replayed);
    }

    // Resolve the key this node is allowed to speak for. In `open` mode an
    // unknown sender is discovered by its advertised URL and pinned as `tofu`
    // before its signature is checked.
    let mut peer = state.db.federation_peer_by_node_id(&node_id)?;
    if policy.matches_rule(
        &node_id,
        peer.as_ref()
            .map(|p| p.base_url.as_str())
            .or(sender_url.as_deref()),
        "block",
    ) {
        return Err(FederationError::PolicyBlocked(node_id));
    }
    if policy.explicitly_configured
        && mode == FederationMode::Allowlist
        && !policy.matches_rule(
            &node_id,
            peer.as_ref()
                .map(|p| p.base_url.as_str())
                .or(sender_url.as_deref()),
            "allow",
        )
    {
        return Err(FederationError::PolicyBlocked(node_id));
    }
    if peer.is_none() && mode == FederationMode::Allowlist && policy.explicitly_configured {
        let url = sender_url
            .as_deref()
            .ok_or_else(|| FederationError::UnknownPeer(node_id.clone()))?;
        let discovered = discover(
            &state.federation.http,
            url,
            state.config.federation_allow_private_net,
        )
        .await?;
        if discovered.node_id != node_id {
            return Err(FederationError::NodeIdMismatch);
        }
        peer = Some(remember_discovered_peer(
            &state.db,
            &discovered,
            TRUST_TOFU,
            now,
        )?);
    }
    let public_key = match mode {
        FederationMode::Off => return Err(FederationError::Disabled),
        FederationMode::Allowlist => {
            let peer = peer.ok_or_else(|| FederationError::NotAllowed(node_id.clone()))?;
            match peer.trust_state.as_str() {
                TRUST_BLOCKED => return Err(FederationError::Blocked(node_id.clone())),
                TRUST_ALLOWED => {}
                _ if policy.explicitly_configured
                    && policy.matches_rule(&node_id, Some(&peer.base_url), "allow") => {}
                _ => return Err(FederationError::NotAllowed(node_id.clone())),
            }
            if !public_key_matches_node_id(&peer.public_key, &node_id) {
                return Err(FederationError::NodeIdMismatch);
            }
            peer.public_key
        }
        FederationMode::Open => match peer {
            Some(peer) => {
                if peer.trust_state == TRUST_BLOCKED {
                    return Err(FederationError::Blocked(node_id.clone()));
                }
                if !public_key_matches_node_id(&peer.public_key, &node_id) {
                    return Err(FederationError::NodeIdMismatch);
                }
                peer.public_key
            }
            None => {
                let sender_url = sender_url
                    .as_deref()
                    .ok_or_else(|| FederationError::UnknownPeer(node_id.clone()))?;
                let discovered = discover(
                    &state.federation.http,
                    sender_url,
                    state.config.federation_allow_private_net,
                )
                .await?;
                if discovered.node_id != node_id {
                    return Err(FederationError::NodeIdMismatch);
                }
                let stored = remember_discovered_peer(&state.db, &discovered, TRUST_TOFU, now)?;
                stored.public_key
            }
        },
    };

    let payload = canonical_s2s_payload(method, path_and_query, timestamp, &nonce, body);
    if !crate::node::verify_url_safe_signature(&public_key, &payload, &signature) {
        return Err(FederationError::BadSignature);
    }
    // Record only after the signature proves the caller owns the nonce. The
    // atomic insert also closes a race between two identical requests.
    if !state
        .federation
        .replay_guard()
        .accept(&node_id, &nonce, now, S2S_NONCE_TTL_MS)
    {
        return Err(FederationError::Replayed);
    }
    let _ = state.db.touch_federation_peer(&node_id, now, None);
    Ok(VerifiedSender {
        node_id,
        public_key,
    })
}

// ---------------------------------------------------------------------------
// Envelopes, inbox and outbox
// ---------------------------------------------------------------------------

/// A pin from the local peer table, never from a submitted packet. Missing
/// responses (including 0.8.x peers) cannot authorize a ratchet route.
pub struct RatchetPeer<'a> {
    pub node_id: &'a str,
    pub public_key: &'a str,
    pub capabilities: Option<&'a E2eeCapabilities>,
}

/// Fresh, authenticated responses gathered before the SQLite writer starts.
#[derive(Default)]
pub(crate) struct CryptoRoute {
    pub local: String,
    pub owner: String,
    pub peers: Vec<(FederationPeer, E2eeCapabilities)>,
    pub remote: std::collections::HashMap<String, Vec<messeger_shared::ratchet::DeviceCertificate>>,
    pub incoming: Option<(String, String)>,
    pub assigned: Option<i64>,
}

pub(crate) async fn ratchet_rpc(
    state: &AppState,
    peer: &FederationPeer,
    kind: &str,
    payload: Value,
) -> Result<Value, FederationError> {
    enforce_outbound_policy(state, peer)?;
    let envelope = FederationEventEnvelope {
        event_id: uuid::Uuid::new_v4().to_string(),
        event_type: kind.into(),
        created_at: now_ms(),
        payload,
    };
    let body =
        serde_json::to_vec(&envelope).map_err(|_| FederationError::BadHeader("ratchet request"))?;
    let url = Url::parse(&format!(
        "{}{EVENTS_PATH}",
        peer.base_url.trim_end_matches('/')
    ))
    .map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    ensure_public_address(&url, state.config.federation_allow_private_net).await?;
    let headers = sign_s2s_request(
        &state.node,
        "POST",
        EVENTS_PATH,
        &body,
        &state.advertised_url(),
    );
    let mut response = headers
        .apply(state.federation.http.post(url))
        .body(body)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| FederationError::RemoteUnreachable(peer.base_url.clone()))?;
    if !response.status().is_success() {
        return Err(FederationError::BadStatus {
            base_url: peer.base_url.clone(),
            status: response.status().as_u16(),
        });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| FederationError::BadHeader("ratchet response"))?
    {
        if bytes.len() + chunk.len() > 512 * 1024 {
            return Err(FederationError::BadHeader("oversized ratchet response"));
        }
        bytes.extend(chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| FederationError::BadHeader("ratchet response"))
}

impl RatchetPeer<'_> {
    fn verify(&self, now: u64) -> Result<(), FederationError> {
        let caps = self
            .capabilities
            .ok_or_else(|| FederationError::UnsupportedEvent("fed3".into()))?;
        if !public_key_matches_node_id(self.public_key, self.node_id) {
            return Err(FederationError::NodeIdMismatch);
        }
        if !messeger_crypto::ratchet::verify_capabilities(self.public_key, self.node_id, caps, now)
        {
            return Err(FederationError::BadSignature);
        }
        Ok(())
    }
}

/// Retrieve the original signed document. A timeout, 404 or invalid signature
/// is an error, never a request to retransmit a protected event as legacy.
pub async fn fetch_e2ee_capabilities(
    state: &AppState,
    peer: &FederationPeer,
) -> Result<E2eeCapabilities, FederationError> {
    enforce_outbound_policy(state, peer)?;
    let url = Url::parse(&format!(
        "{}/api/e2ee/capabilities",
        peer.base_url.trim_end_matches('/')
    ))
    .map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    ensure_public_address(&url, state.config.federation_allow_private_net).await?;
    let network = |e: reqwest::Error| FederationError::Network(e.to_string());
    let mut response = state
        .federation
        .http
        .get(url)
        .send()
        .await
        .map_err(network)?;
    if !response.status().is_success() {
        return Err(FederationError::BadStatus {
            base_url: peer.base_url.clone(),
            status: response.status().as_u16(),
        });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network)? {
        if bytes.len() + chunk.len() > 16384 {
            return Err(FederationError::BadHeader("capabilities"));
        }
        bytes.extend(chunk);
    }
    let caps =
        serde_json::from_slice(&bytes).map_err(|_| FederationError::BadHeader("capabilities"))?;
    RatchetPeer {
        node_id: &peer.node_id,
        public_key: &peer.public_key,
        capabilities: Some(&caps),
    }
    .verify(now_ms() as u64)?;
    Ok(caps)
}

/// Authenticated routing context from the committed roster, excluding the
/// sending device. Membership and ACL checks precede route construction.
pub struct RatchetRoute<'a> {
    pub local_node: &'a str,
    pub chat_id: &'a str,
    pub event_id: &'a str,
    pub sender_device: &'a str,
    pub generation: u64,
    pub epoch: u64,
    pub roster_hash: &'a str,
    pub recipients: &'a [DeviceAddress],
    pub peers: &'a [RatchetPeer<'a>],
}

/// Compute all destinations (including local delivery) before enqueueing any
/// packet. Does not advance a cursor, send push or create a legacy message.
pub fn ratchet_routes(
    packet: &RatchetEnvelope,
    route: &RatchetRoute<'_>,
    now: u64,
) -> Result<Vec<String>, FederationError> {
    use std::collections::{BTreeSet, HashSet};
    if !packet.valid()
        || packet.chat_id != route.chat_id
        || packet.event_id != route.event_id
        || packet.sender_device != route.sender_device
        || packet.generation != route.generation
        || packet.epoch != route.epoch
        || packet.roster_hash != route.roster_hash
        || route.recipients.is_empty()
        || route.recipients.iter().any(|a| !a.valid())
    {
        return Err(FederationError::BadHeader("ratchet context"));
    }
    let roster: HashSet<_> = route.recipients.iter().collect();
    if roster.len() != route.recipients.len() {
        return Err(FederationError::BadHeader("duplicate address"));
    }
    if let Payload::Olm(parts) = &packet.payload {
        if parts.len() != roster.len() || parts.iter().any(|p| !roster.contains(&p.to)) {
            return Err(FederationError::BadHeader("ratchet recipients"));
        }
    }
    let nodes: BTreeSet<_> = roster
        .into_iter()
        .map(|addr| addr.node_id.as_str())
        .collect();
    for &node in &nodes {
        if node == route.local_node {
            continue;
        }
        let peer = route
            .peers
            .iter()
            .find(|p| p.node_id == node)
            .ok_or_else(|| FederationError::UnknownPeer(node.into()))?;
        peer.verify(now)?;
        if !peer
            .capabilities
            .is_some_and(|caps| caps.supports_ratchet(true))
        {
            return Err(FederationError::UnsupportedEvent("fed3".into()));
        }
    }
    Ok(nodes.into_iter().map(String::from).collect())
}

/// A delivered federation event. The envelope is deliberately generic; stage 2B
/// adds chat/message payloads without changing the transport.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederationEventEnvelope {
    pub event_id: String,
    pub event_type: String,
    pub created_at: i64,
    #[serde(default)]
    pub payload: Value,
}

/// Accept one event: idempotent by `(sender_node_id, event_id)`.
///
/// Returns `true` when the event is new, `false` for a duplicate delivery.
pub fn accept_event(
    state: &AppState,
    sender_node_id: &str,
    envelope: &FederationEventEnvelope,
    now: i64,
) -> Result<bool, FederationError> {
    if envelope.event_id.trim().is_empty() {
        return Err(FederationError::BadHeader("event_id"));
    }
    let payload_json =
        serde_json::to_string(&envelope.payload).unwrap_or_else(|_| "null".to_string());
    Ok(state.db.insert_federation_event(
        sender_node_id,
        &envelope.event_id,
        &envelope.event_type,
        envelope.created_at,
        &payload_json,
        now,
    )?)
}

fn backoff_ms(base_ms: u64, attempts: i64) -> u64 {
    let exponent = attempts.clamp(1, 10) as u32 - 1;
    base_ms
        .max(50)
        .saturating_mul(1u64 << exponent)
        .min(3_600_000)
}

fn delivery_error(
    base_url: String,
    status: u16,
    headers: &reqwest::header::HeaderMap,
) -> FederationError {
    if !matches!(status, 408 | 425 | 429 | 500..=599) {
        return FederationError::BadStatus { base_url, status };
    }
    let retry_ms = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.parse::<u64>()
                .ok()
                .map(|s| s.saturating_mul(1000))
                .or_else(|| {
                    let at = httpdate::parse_http_date(v).ok()?;
                    Some(
                        at.duration_since(std::time::SystemTime::now())
                            .ok()?
                            .as_millis() as u64,
                    )
                })
        })
        .unwrap_or(0);
    FederationError::TemporaryStatus {
        base_url,
        status,
        retry_ms,
    }
}

fn retry_delay(error: &FederationError, backoff: u64) -> Option<u64> {
    match error {
        FederationError::TemporaryStatus { retry_ms, .. } => Some(backoff.max(*retry_ms)),
        FederationError::BadStatus {
            status: 400..=499, ..
        } => None,
        _ => Some(backoff),
    }
}

/// Refresh only a previously validated introduction. Bound CPU work per attempt
/// and never use an untrusted difficulty as a loop bound.
async fn refresh_intro_pow(
    payload: &mut Value,
    target: &str,
    required: u32,
    retry: bool,
) -> Result<(), FederationError> {
    let Some(raw) = payload.get("pow").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let mut stamp: PowStamp = serde_json::from_value(raw.clone())
        .map_err(|e| FederationError::PowInvalid(e.to_string()))?;
    let now = now_ms();
    if !retry && now.abs_diff(stamp.timestamp) < (POW_CLOCK_SKEW_MS - 30_000) as u64 {
        return Ok(());
    }
    let field = |key: &str| payload[key].as_str().ok_or(FederationError::PowRequired);
    let sender = format!("{}@{}", field("sender_username")?, field("sender_node_id")?);
    let recipient = format!("{}@{target}", field("recipient_username")?);
    stamp.timestamp = now;
    stamp.difficulty = required.clamp(1, 32);
    let fresh = tokio::task::spawn_blocking(move || {
        let prefix = uuid::Uuid::new_v4();
        for i in 0..4_194_304 {
            stamp.nonce = format!("{prefix}-{i}");
            let input = PowStamp::payload(&sender, &recipient, now, &stamp.nonce);
            let digest = blake3::hash(input.as_bytes());
            let mut first = [0; 4];
            first.copy_from_slice(&digest.as_bytes()[..4]);
            if u32::from_be_bytes(first).leading_zeros() >= stamp.difficulty {
                return Ok(stamp);
            }
        }
        Err(FederationError::PowInvalid("refresh budget".into()))
    })
    .await
    .map_err(|e| FederationError::Internal(e.to_string()))??;
    payload["pow"] = serde_json::json!(fresh);
    Ok(())
}

/// Deliver one queued event now. Shared by the worker and the admin “test
/// event” path so both use the same signing and error handling.
pub async fn deliver_outbox_event(
    state: &AppState,
    row: &FederationOutboxRow,
) -> Result<(), FederationError> {
    let peer = state
        .db
        .federation_peer_by_node_id(&row.target_node_id)?
        .ok_or_else(|| FederationError::PeerNotFound(row.target_node_id.clone()))?;
    enforce_outbound_policy(state, &peer)?;
    if row.event_type.starts_with("e2ee.")
        && (!state.config.e2ee_ratchet_enabled
            || !matches!(row.event_type.as_str(), "e2ee.fanout" | "e2ee.to_device")
            || !fetch_e2ee_capabilities(state, &peer)
                .await?
                .supports_ratchet(true))
    {
        return Err(FederationError::UnsupportedEvent(row.event_type.clone()));
    }
    if peer.trust_state == TRUST_BLOCKED {
        return Err(FederationError::Blocked(peer.node_id));
    }
    let mut payload: Value = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
    if row.event_type == EVENT_DM_MESSAGE {
        refresh_intro_pow(
            &mut payload,
            &row.target_node_id,
            state.config.pow_difficulty_bits,
            row.attempts > 0,
        )
        .await?;
    }
    let envelope = FederationEventEnvelope {
        event_id: row.event_id.clone(),
        event_type: row.event_type.clone(),
        created_at: row.created_at,
        payload,
    };
    let body = serde_json::to_vec(&envelope)
        .map_err(|e| FederationError::Internal(format!("envelope: {e}")))?;
    let headers = sign_s2s_request(
        &state.node,
        "POST",
        EVENTS_PATH,
        &body,
        &state.advertised_url(),
    );
    let url = format!("{}{}", peer.base_url.trim_end_matches('/'), EVENTS_PATH);
    let parsed = Url::parse(&url).map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    ensure_public_address(&parsed, state.config.federation_allow_private_net).await?;
    // PoW and address validation can yield while the admin changes policy.
    let current = state
        .db
        .federation_peer_by_node_id(&row.target_node_id)?
        .ok_or_else(|| FederationError::PeerNotFound(row.target_node_id.clone()))?;
    enforce_outbound_policy(state, &current)?;
    if current.base_url != peer.base_url || current.public_key != peer.public_key {
        return Err(FederationError::PolicyBlocked(row.target_node_id.clone()));
    }
    let response = headers
        .apply(state.federation.http.post(url))
        .body(body)
        .send()
        .await
        .map_err(|e| FederationError::Network(e.to_string()))?;
    if !response.status().is_success() {
        return Err(delivery_error(
            peer.base_url,
            response.status().as_u16(),
            response.headers(),
        ));
    }
    if matches!(
        row.event_type.as_str(),
        EVENT_DM_MESSAGE | EVENT_GROUP_SUBMIT | EVENT_GROUP_FANOUT
    ) {
        let ack: Value = response
            .json()
            .await
            .map_err(|e| FederationError::Network(e.to_string()))?;
        if ack["ok"] != true || !matches!(ack["status"].as_str(), Some("accepted" | "duplicate")) {
            return Err(FederationError::Network(
                "missing message acknowledgement".into(),
            ));
        }
    }
    Ok(())
}

pub fn enforce_outbound_policy(
    state: &AppState,
    peer: &FederationPeer,
) -> Result<(), FederationError> {
    let policy = load_policy(state)?;
    let mode = policy.mode(state.config.federation_mode);
    if !policy.allows_outbound(mode, peer) {
        if !mode.enabled() {
            return Err(policy.disabled_error());
        }
        return Err(FederationError::PolicyBlocked(peer.node_id.clone()));
    }
    Ok(())
}

fn is_policy_pause(error: &FederationError) -> bool {
    matches!(
        error,
        FederationError::Disabled
            | FederationError::PolicyBlocked(_)
            | FederationError::PeerNotFound(_)
            | FederationError::Blocked(_)
    )
}

fn outbox_attempt_after_error(error: &FederationError, attempts: i64) -> Option<i64> {
    (!is_policy_pause(error)).then(|| attempts + 1)
}

/// Deliver one **call** event directly, bypassing `federation_outbox`.
///
/// Signalling is only useful for a few seconds: if the peer does not answer
/// within the short deadline the call is already over in the user's eyes. A
/// failure therefore returns [`FederationError::RemoteUnreachable`] and leaves
/// nothing queued. The success body is returned because
/// `group_call.config`/`joined` answer with credentials and a participant list.
pub async fn post_call_event<T: serde::Serialize>(
    state: &AppState,
    target_node_id: &str,
    event_type: &str,
    payload: &T,
) -> Result<Value, FederationError> {
    let peer = state
        .db
        .federation_peer_by_node_id(target_node_id)?
        .ok_or_else(|| FederationError::PeerNotFound(target_node_id.to_string()))?;
    enforce_outbound_policy(state, &peer)?;
    let envelope = FederationEventEnvelope {
        event_id: uuid::Uuid::new_v4().to_string(),
        event_type: event_type.to_string(),
        created_at: now_ms(),
        payload: serde_json::to_value(payload)
            .map_err(|e| FederationError::Internal(format!("{event_type}: {e}")))?,
    };
    let body = serde_json::to_vec(&envelope)
        .map_err(|e| FederationError::Internal(format!("{event_type}: {e}")))?;
    let headers = sign_s2s_request(
        &state.node,
        "POST",
        CALLS_PATH,
        &body,
        &state.advertised_url(),
    );
    let url = format!("{}{CALLS_PATH}", peer.base_url.trim_end_matches('/'));
    let parsed = Url::parse(&url).map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    ensure_public_address(&parsed, state.config.federation_allow_private_net).await?;
    let response = headers
        .apply(state.federation.http.post(url))
        .timeout(Duration::from_secs(4))
        .body(body)
        .send()
        .await
        .map_err(|_| FederationError::RemoteUnreachable(peer.base_url.clone()))?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let body = response.text().await.unwrap_or_default();
        let code = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|value| {
                value
                    .get("code")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| format!("http_{status}"));
        return Err(FederationError::RemoteRejected { status, code });
    }
    let body = response.bytes().await.unwrap_or_default();
    if body.is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&body).unwrap_or(Value::Null))
}

/// Decode and validate a standard base64 Ed25519 public key.
pub fn valid_identity_pubkey(raw: &str) -> bool {
    base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok())
        .is_some()
}

/// Verify the client signature binding a portable identity public key to one
/// local account (`svyaz-identity-bind-v1|<username>|<node_id>|<timestamp>`).
pub fn verify_identity_bind_signature(
    identity_pubkey: &str,
    username: &str,
    node_id: &str,
    timestamp: i64,
    signature: &str,
) -> bool {
    if !valid_identity_pubkey(identity_pubkey) {
        return false;
    }
    let payload = identity_bind_payload(username, node_id, timestamp);
    verify_signature(identity_pubkey, &payload, signature)
}

/// Independently verify a portable migration certificate: version 1, non-empty
/// fields, old/new handles differ, and the Ed25519 signature matches the
/// identity root key embedded in the certificate. No server key is involved.
pub fn verify_migration_cert(cert: &MigrationCert) -> Result<(), FederationError> {
    if cert.version != 1 {
        return Err(FederationError::BadSignature);
    }
    if !valid_identity_pubkey(&cert.identity_pubkey) {
        return Err(FederationError::BadSignature);
    }
    if cert.old_username.trim().is_empty()
        || cert.new_username.trim().is_empty()
        || cert.old_node_id.trim().is_empty()
        || cert.new_node_id.trim().is_empty()
    {
        return Err(FederationError::BadSignature);
    }
    if cert.migration_seq == 0 || cert.old_node_id == cert.new_node_id {
        return Err(FederationError::BadSignature);
    }
    if cert.canonical_old_handle() == cert.canonical_new_handle() {
        return Err(FederationError::BadSignature);
    }
    if !verify_signature(
        &cert.identity_pubkey,
        &cert.signing_payload(),
        &cert.signature,
    ) {
        return Err(FederationError::BadSignature);
    }
    Ok(())
}

/// Deterministic id of a direct chat between two canonical cross-node
/// identities. Both nodes must derive the exact same value: the E2E wrapping
/// key is mixed with `chat_id`, so a mismatch would make every message
/// undecryptable for the other side.
pub fn federated_chat_id(a_handle: &str, b_handle: &str) -> String {
    let mut handles = [a_handle, b_handle];
    handles.sort_unstable();
    let digest = blake3::hash(handles.join("\n").as_bytes());
    format!("fed-{}", digest.to_hex())
}

// ---------------------------------------------------------------------------
// Stage 2C: proof of work and the gossip nickname directory
// ---------------------------------------------------------------------------

/// BLAKE3 of the canonical first-contact stamp, lowercase hex.
pub fn pow_digest(sender: &str, recipient: &str, stamp: &PowStamp) -> String {
    let payload = PowStamp::payload(sender, recipient, stamp.timestamp, &stamp.nonce);
    blake3::hash(payload.as_bytes()).to_hex().to_string()
}

/// Number of leading zero bits in a hex-encoded 32-byte digest.
pub fn leading_zero_bits(digest_hex: &str) -> u32 {
    let Ok(bytes) = hex::decode(digest_hex) else {
        return 0;
    };
    let mut bits = 0u32;
    for byte in bytes {
        if byte == 0 {
            bits += 8;
            continue;
        }
        bits += byte.leading_zeros();
        break;
    }
    bits
}

/// Validate a first-contact stamp and burn its nonce. A stamp is bound to the
/// exact `sender|recipient|timestamp|nonce` string, fresh within ten minutes and
/// at least as strong as this node's configured difficulty.
pub fn verify_pow(
    state: &AppState,
    sender: &str,
    recipient: &str,
    stamp: &PowStamp,
) -> Result<(), FederationError> {
    let now = now_ms();
    if (now - stamp.timestamp).abs() > POW_CLOCK_SKEW_MS {
        return Err(FederationError::PowInvalid("timestamp".into()));
    }
    let required = state.config.pow_difficulty_bits.clamp(1, 32);
    if stamp.difficulty < required {
        return Err(FederationError::PowInvalid("difficulty".into()));
    }
    let bits = leading_zero_bits(&pow_digest(sender, recipient, stamp));
    if bits < stamp.difficulty || bits < required {
        return Err(FederationError::PowInvalid("hash".into()));
    }
    if !state.db.consume_pow(sender, recipient, &stamp.nonce, now)? {
        return Err(FederationError::PowInvalid("replay".into()));
    }
    Ok(())
}

/// Build the signed record of one discoverable local account.
pub fn directory_entry_for(state: &AppState, user: &UserDto, now: i64) -> DirectoryEntry {
    let identity = state.db.user_identity(&user.id).ok().flatten();
    let migration_cert = identity
        .as_ref()
        .and_then(|row| row.migration_cert_json.as_deref())
        .and_then(|raw| serde_json::from_str::<MigrationCert>(raw).ok());
    let mut entry = DirectoryEntry {
        node_id: state.node.node_id(),
        node_name: state.config.node_name.clone(),
        node_public_key: state.node.public_key_b64(),
        username: user.username.clone(),
        display_name: user.display_name.clone(),
        avatar_hash: user.avatar_hash.clone(),
        endpoints: {
            let mut urls = vec![state.advertised_url()];
            if let Some(url) = state.network.snapshot().bridge_public_url {
                if !urls.contains(&url) {
                    urls.push(url);
                }
            }
            urls
        },
        updated_at: now,
        expires_at: now + state.config.directory_ttl_secs.max(300) * 1000,
        identity_pubkey: identity.and_then(|row| row.identity_pubkey),
        migration_cert,
        signature: String::new(),
    };
    entry.signature = state.node.sign(&entry.signing_payload());
    entry
}

fn valid_directory_username(raw: &str) -> bool {
    let name = raw.trim();
    (2..=32).contains(&name.chars().count())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Verify one gossiped record without trusting its source: recompute `node_id`
/// from the embedded public key and check the Ed25519 signature over every
/// field. Returns the recomputed fingerprint for the UI badge.
pub fn verify_directory_entry(entry: &DirectoryEntry, now: i64) -> Result<String, FederationError> {
    if !valid_directory_username(&entry.username) {
        return Err(FederationError::Internal("некорректный никнейм".into()));
    }
    if entry.expires_at <= now {
        return Err(FederationError::Internal("запись просрочена".into()));
    }
    if entry.updated_at > now + POW_CLOCK_SKEW_MS {
        return Err(FederationError::ClockSkew);
    }
    if entry.endpoints.len() > 8 {
        return Err(FederationError::Internal("слишком много адресов".into()));
    }
    let key = base64::engine::general_purpose::STANDARD
        .decode(entry.node_public_key.trim())
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok())
        .ok_or(FederationError::NodeIdMismatch)?;
    if node_id_for_public_key(&key) != entry.node_id {
        return Err(FederationError::NodeIdMismatch);
    }
    if !verify_signature(
        &entry.node_public_key,
        &entry.signing_payload(),
        &entry.signature,
    ) {
        return Err(FederationError::BadSignature);
    }
    if let Some(pubkey) = entry.identity_pubkey.as_deref() {
        if !valid_identity_pubkey(pubkey) {
            return Err(FederationError::BadSignature);
        }
    }
    if let Some(cert) = &entry.migration_cert {
        verify_migration_cert(cert)?;
        if let Some(pubkey) = entry.identity_pubkey.as_deref() {
            if cert.identity_pubkey != pubkey {
                return Err(FederationError::BadSignature);
            }
        }
    }
    Ok(fingerprint_for_public_key(&key))
}

/// `GET /api/federation/v1/directory` on a pinned peer.
pub async fn fetch_directory(
    state: &AppState,
    peer: &FederationPeer,
) -> Result<DirectoryResponse, FederationError> {
    fetch_directory_with_snapshot(state, peer)
        .await
        .map(|(body, _)| body)
}

async fn fetch_directory_with_snapshot(
    state: &AppState,
    peer: &FederationPeer,
) -> Result<(DirectoryResponse, Option<DirectorySnapshot>), FederationError> {
    enforce_outbound_policy(state, peer)?;
    let headers = sign_s2s_request(
        &state.node,
        "GET",
        DIRECTORY_PATH,
        b"",
        &state.advertised_url(),
    );
    let url = format!("{}{}", peer.base_url.trim_end_matches('/'), DIRECTORY_PATH);
    let parsed = Url::parse(&url).map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    ensure_public_address(&parsed, state.config.federation_allow_private_net).await?;
    let response = headers
        .apply(state.federation.http.get(url))
        .send()
        .await
        .map_err(|e| FederationError::Network(e.to_string()))?;
    let response_status = response.status();
    if response_status != reqwest::StatusCode::OK
        || response
            .headers()
            .contains_key(reqwest::header::CONTENT_RANGE)
    {
        return Err(FederationError::BadStatus {
            base_url: peer.base_url.clone(),
            status: response_status.as_u16(),
        });
    }
    let DirectoryWire {
        node_id,
        entries,
        snapshot,
    } = response
        .json()
        .await
        .map_err(|e| FederationError::Internal(format!("directory: {e}")))?;
    let body = DirectoryResponse { node_id, entries };
    if body.node_id != peer.node_id {
        return Err(FederationError::NodeIdMismatch);
    }
    if let Some(proof) = &snapshot {
        let payload = directory_snapshot_payload(&body.entries, proof.updated_at, &headers.nonce);
        if proof.updated_at.abs_diff(now_ms()) > NODE_INFO_CLOCK_SKEW_MS as u64
            || !verify_signature(&peer.public_key, &payload, &proof.signature)
        {
            return Err(FederationError::BadSignature);
        }
    }
    // Keep v1 compatible: old peers have no snapshot and are merged, never used
    // to revoke cached records.
    Ok((body, snapshot))
}

#[derive(Deserialize, Serialize)]
pub(crate) struct DirectoryWire {
    pub node_id: String,
    // Missing entries must never deserialize as an authoritative empty list.
    pub entries: Vec<DirectoryEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<DirectorySnapshot>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct DirectorySnapshot {
    pub updated_at: i64,
    pub signature: String,
}

// Every record is independently verified. Bind the complete ordered list of
// signatures (including zero records) to this signed request's unique nonce.
pub(crate) fn directory_snapshot_payload(
    entries: &[DirectoryEntry],
    updated_at: i64,
    nonce: &str,
) -> String {
    let mut payload = format!(
        "svyaz-directory-snapshot-v1\n{nonce}\n{updated_at}\n{}",
        entries.len()
    );
    for entry in entries {
        payload.push('\n');
        payload.push_str(&entry.signature);
    }
    payload
}

/// Outcome of one gossip pass (admin trigger and tests read it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct DirectorySyncReport {
    pub peers: usize,
    pub entries: usize,
    pub rejected: usize,
}

/// Pull the directory of every known peer, verify every record independently
/// and cache what is fresh. Blocked nodes are neither queried nor cached.
pub async fn sync_directory(state: &AppState) -> DirectorySyncReport {
    let mut report = DirectorySyncReport::default();
    let now = now_ms();
    let _ = state
        .db
        .purge_directory_cache(now, state.config.directory_cache_max);
    let peers = match state.db.federation_peers() {
        Ok(peers) => peers,
        Err(error) => {
            warn!("[federation] directory peers query failed: {error}");
            return report;
        }
    };
    let blocked: std::collections::HashSet<String> = peers
        .iter()
        .filter(|peer| peer.trust_state == TRUST_BLOCKED)
        .map(|peer| peer.node_id.clone())
        .collect();
    for peer in peers
        .iter()
        .filter(|peer| peer.trust_state != TRUST_BLOCKED)
    {
        let (response, snapshot) = match fetch_directory_with_snapshot(state, peer).await {
            Ok(response) => response,
            Err(error) => {
                warn!(
                    "[federation] directory of {} unavailable: {error}",
                    peer.node_id
                );
                continue;
            }
        };
        report.peers += 1;
        let mut verified_rows = Vec::new();
        let mut valid = true;
        for entry in response.entries {
            let fingerprint = match verify_directory_entry(&entry, now) {
                Ok(fingerprint) => fingerprint,
                Err(error) => {
                    report.rejected += 1;
                    valid = false;
                    warn!(
                        "[federation] directory record {}/{} rejected: {error}",
                        entry.node_id, entry.username
                    );
                    continue;
                }
            };
            if entry.node_id == state.node.node_id() || blocked.contains(&entry.node_id) {
                report.rejected += 1;
                continue;
            }
            let row = DirectoryRow {
                canonical_address: format!("{}@{}", entry.username, entry.node_id),
                node_id: entry.node_id,
                username: entry.username,
                display_name: entry.display_name,
                avatar_hash: entry.avatar_hash,
                node_name: entry.node_name,
                node_public_key: entry.node_public_key,
                node_fingerprint: fingerprint,
                endpoints: entry.endpoints,
                updated_at: entry.updated_at,
                expires_at: entry.expires_at,
                signature: entry.signature,
                identity_pubkey: entry.identity_pubkey,
                migration_cert: entry
                    .migration_cert
                    .as_ref()
                    .and_then(|cert| serde_json::to_string(cert).ok()),
            };
            verified_rows.push(row);
        }
        if !valid && snapshot.is_some() {
            continue;
        }
        if let Some(proof) = &snapshot {
            match state.db.replace_directory_snapshot(
                &peer.node_id,
                proof.updated_at,
                &verified_rows,
            ) {
                Ok(true) => {
                    report.entries += verified_rows
                        .iter()
                        .filter(|r| r.node_id == peer.node_id)
                        .count()
                }
                Ok(false) => {}
                Err(error) => warn!("[federation] directory snapshot cache write failed: {error}"),
            }
        }
        for row in &verified_rows {
            if snapshot.is_some() && row.node_id == peer.node_id {
                continue;
            }
            match state.db.upsert_directory_entry(row) {
                Ok(()) => report.entries += 1,
                Err(error) => warn!("[federation] directory cache write failed: {error}"),
            }
        }
    }
    let _ = state
        .db
        .purge_directory_cache(now_ms(), state.config.directory_cache_max);
    report
}

/// Background gossip worker. No-op with federation off; every pass is also
/// reachable manually from the admin API, which is what tests use.
pub fn spawn_directory_sync(state: Arc<AppState>) {
    let period = Duration::from_secs(
        state
            .config
            .directory_sync_interval_secs
            .clamp(30, 7 * 24 * 3_600),
    );
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(period);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if !enabled(&state) {
                continue;
            }
            let report = sync_directory(&state).await;
            if report.entries > 0 || report.rejected > 0 {
                info!(
                    "[federation] directory sync: {} peers, {} entries, {} rejected",
                    report.peers, report.entries, report.rejected
                );
            }
        }
    });
}

/// Percent-encode one UTF-8 path segment. The signature covers the exact
/// `path?query` bytes, so the same encoded string is signed and sent.
pub fn encode_path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let byte = *byte;
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn user_keys_path(username: &str) -> String {
    format!(
        "/api/federation/v1/users/{}/keys",
        encode_path_segment(username)
    )
}

/// Fetch the profile and E2E device keys of one user from its home node.
/// The answer is only trusted after its `node_id` matches the pinned peer.
pub async fn fetch_user_keys(
    state: &AppState,
    peer: &FederationPeer,
    username: &str,
) -> Result<FederatedUserKeys, FederationError> {
    request_user_keys(state, peer, username, false).await
}

/// Only interactive lookup may return a differently cased canonical username.
pub(crate) async fn lookup_user_keys(
    state: &AppState,
    peer: &FederationPeer,
    username: &str,
) -> Result<FederatedUserKeys, FederationError> {
    request_user_keys(state, peer, username, true).await
}

async fn request_user_keys(
    state: &AppState,
    peer: &FederationPeer,
    username: &str,
    lookup: bool,
) -> Result<FederatedUserKeys, FederationError> {
    enforce_outbound_policy(state, peer)?;
    let mut path = user_keys_path(username);
    if lookup {
        path.push_str("?lookup=1");
    }
    let headers = sign_s2s_request(&state.node, "GET", &path, b"", &state.advertised_url());
    let url = format!("{}{}", peer.base_url.trim_end_matches('/'), path);
    let parsed = Url::parse(&url).map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    ensure_public_address(&parsed, state.config.federation_allow_private_net).await?;
    let response = headers
        .apply(state.federation.http.get(url))
        .send()
        .await
        .map_err(|e| FederationError::Network(e.to_string()))?;
    if response.status().as_u16() == 404 {
        return Err(FederationError::UserNotFound(username.to_string()));
    }
    if !response.status().is_success() {
        return Err(FederationError::BadStatus {
            base_url: peer.base_url.clone(),
            status: response.status().as_u16(),
        });
    }
    let keys: FederatedUserKeys = response
        .json()
        .await
        .map_err(|e| FederationError::InvalidNodeInfo(format!("ключи пользователя: {e}")))?;
    if keys.node_id != peer.node_id {
        return Err(FederationError::NodeIdMismatch);
    }
    if keys.username != username
        && !(lookup && keys.username.to_lowercase() == username.to_lowercase())
    {
        return Err(FederationError::UserNotFound(username.to_string()));
    }
    Ok(keys)
}

async fn stream_blob(
    mut response: reqwest::Response,
    dir: &std::path::Path,
    limit: u64,
) -> Result<(tempfile::TempPath, String), FederationError> {
    use tokio::io::AsyncWriteExt;
    let io_error = |e: std::io::Error| FederationError::Internal(e.to_string());
    let (file, path) = tempfile::NamedTempFile::new_in(dir)
        .map_err(io_error)?
        .into_parts();
    let mut out = tokio::fs::File::from_std(file);
    let mut hasher = blake3::Hasher::new();
    let mut remaining = limit;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| FederationError::Network(e.to_string()))?
    {
        remaining = remaining.checked_sub(chunk.len() as u64).ok_or_else(|| {
            FederationError::Network("полученный файл больше допустимого размера".into())
        })?;
        hasher.update(&chunk);
        out.write_all(&chunk).await.map_err(io_error)?;
    }
    out.flush().await.map_err(io_error)?;
    Ok((path, hasher.finalize().to_hex().to_string()))
}

/// The caller checks both roots before moving the temporary file into BlobStore.
pub async fn fetch_blob(
    state: &AppState,
    peer: &FederationPeer,
    media_id: &str,
) -> Result<(tempfile::TempPath, String, Option<String>), FederationError> {
    enforce_outbound_policy(state, peer)?;
    let path = format!("{BLOBS_PATH}/{media_id}");
    let headers = sign_s2s_request(&state.node, "GET", &path, b"", &state.advertised_url());
    let url = format!("{}{}", peer.base_url.trim_end_matches('/'), path);
    let parsed = Url::parse(&url).map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    ensure_public_address(&parsed, state.config.federation_allow_private_net).await?;
    let response = headers
        .apply(state.federation.http.get(url))
        .send()
        .await
        .map_err(|e| FederationError::Network(e.to_string()))?;
    if !response.status().is_success() {
        return Err(FederationError::BadStatus {
            base_url: peer.base_url.clone(),
            status: response.status().as_u16(),
        });
    }
    let blake3 = response
        .headers()
        .get("x-media-blake3")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let (file, actual) = stream_blob(
        response,
        &state.relay.uploads_dir(),
        messeger_shared::MAX_MEDIA_BYTES,
    )
    .await?;
    Ok((file, actual, blake3))
}

/// Confirm storage to the owning node. Its retention policy governs the blob.
pub async fn ack_blob(
    state: &AppState,
    peer: &FederationPeer,
    media_id: &str,
) -> Result<(), FederationError> {
    enforce_outbound_policy(state, peer)?;
    let path = format!("{BLOBS_PATH}/{media_id}/ack");
    let headers = sign_s2s_request(&state.node, "POST", &path, b"", &state.advertised_url());
    let url = format!("{}{}", peer.base_url.trim_end_matches('/'), path);
    let parsed = Url::parse(&url).map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    ensure_public_address(&parsed, state.config.federation_allow_private_net).await?;
    let response = headers
        .apply(state.federation.http.post(url))
        .send()
        .await
        .map_err(|e| FederationError::Network(e.to_string()))?;
    if !response.status().is_success() {
        return Err(FederationError::BadStatus {
            base_url: peer.base_url.clone(),
            status: response.status().as_u16(),
        });
    }
    Ok(())
}

pub fn enabled(state: &AppState) -> bool {
    crate::policies::load(&state.db, &state.config).is_ok_and(|p| p.federation_policy != "disabled")
}

/// Keep the worker asleep while federation is off. A PATCH can enable it live.
pub fn spawn(state: Arc<AppState>) {
    let tick_ms = (state.config.federation_outbox_retry_base_ms / 2).clamp(100, 2_000);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(tick_ms));
        ticker.tick().await; // immediate first tick is wasted; skip it
        loop {
            ticker.tick().await;
            let now = now_ms();
            if !enabled(&state) {
                continue;
            }
            let due = match state.db.federation_outbox_due(now, 20) {
                Ok(due) => due,
                Err(error) => {
                    warn!("[federation] outbox query failed: {error}");
                    continue;
                }
            };
            for row in due {
                match deliver_outbox_event(&state, &row).await {
                    Ok(()) => {
                        let at = now_ms();
                        if let Err(error) = state.db.mark_federation_outbox_delivered(
                            &row.event_id,
                            &row.target_node_id,
                            at,
                        ) {
                            warn!(
                                "[federation] could not mark {} delivered: {error}",
                                row.event_id
                            );
                        }
                        let _ = state
                            .db
                            .touch_federation_peer(&row.target_node_id, at, None);
                    }
                    Err(error) => {
                        let Some(attempts) = outbox_attempt_after_error(&error, row.attempts)
                        else {
                            // Move paused rows past this batch so 20 denied events cannot
                            // starve other peers. Do not spend the network retry budget.
                            if let Err(error) = state.db.mark_federation_outbox_failed(
                                &row.event_id,
                                &row.target_node_id,
                                row.attempts,
                                now_ms() + 5000,
                                "policy_paused",
                            ) {
                                warn!("[federation] could not pause event: {error}");
                            }
                            continue;
                        };
                        let message = error.to_string();
                        let delay = retry_delay(
                            &error,
                            backoff_ms(state.config.federation_outbox_retry_base_ms, attempts),
                        );
                        if delay.is_none() {
                            if let Err(mark_error) = state.db.mark_federation_outbox_dead(
                                &row.event_id,
                                &row.target_node_id,
                                attempts,
                                &message,
                            ) {
                                warn!(
                                    "[federation] could not mark {} rejected: {mark_error}",
                                    row.event_id
                                );
                            }
                            warn!(
                                "[federation] event {} to {} rejected by peer: {message}",
                                row.event_id, row.target_node_id
                            );
                            let _ = state.db.touch_federation_peer(
                                &row.target_node_id,
                                now_ms(),
                                Some(&message),
                            );
                        } else if attempts >= state.config.federation_outbox_max_attempts.max(1) {
                            if let Err(mark_error) = state.db.mark_federation_outbox_dead(
                                &row.event_id,
                                &row.target_node_id,
                                attempts,
                                &message,
                            ) {
                                warn!(
                                    "[federation] could not mark {} dead: {mark_error}",
                                    row.event_id
                                );
                            }
                            warn!(
                                "[federation] event {} to {} gave up after {attempts} attempts: {message}",
                                row.event_id, row.target_node_id
                            );
                        } else {
                            let next_retry_at =
                                now_ms().saturating_add_unsigned(delay.unwrap_or_default());
                            if let Err(mark_error) = state.db.mark_federation_outbox_failed(
                                &row.event_id,
                                &row.target_node_id,
                                attempts,
                                next_retry_at,
                                &message,
                            ) {
                                warn!(
                                    "[federation] could not reschedule {}: {mark_error}",
                                    row.event_id
                                );
                            }
                            let _ = state.db.touch_federation_peer(
                                &row.target_node_id,
                                now_ms(),
                                Some(&message),
                            );
                        }
                    }
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Admin API DTOs and operations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct FederationAddPeerRequest {
    /// Address of the peer: a full `https://…` URL or a bare domain.
    pub url: String,
    /// Optional strict check before anything is stored.
    #[serde(default)]
    pub expected_node_id: Option<String>,
    #[serde(default)]
    pub expected_fingerprint: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FederationPeerDto {
    pub node_id: String,
    pub public_key: String,
    pub fingerprint: String,
    pub base_url: String,
    pub node_name: String,
    pub trust_state: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_seen_at: Option<i64>,
    pub last_error: Option<String>,
}

impl From<&FederationPeer> for FederationPeerDto {
    fn from(peer: &FederationPeer) -> Self {
        Self {
            node_id: peer.node_id.clone(),
            public_key: peer.public_key.clone(),
            fingerprint: peer.fingerprint.clone(),
            base_url: peer.base_url.clone(),
            node_name: peer.node_name.clone(),
            trust_state: peer.trust_state.clone(),
            created_at: peer.created_at,
            updated_at: peer.updated_at,
            last_seen_at: peer.last_seen_at,
            last_error: peer.last_error.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FederationOutboxStats {
    pub pending: i64,
    pub delivered: i64,
    pub dead: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FederationStatusResponse {
    pub federation_mode: String,
    pub node_id: String,
    pub fingerprint: String,
    pub node_name: String,
    pub public_url: String,
    pub allow_private_net: bool,
    pub outbox: FederationOutboxStats,
}

#[derive(Debug, Clone, Serialize)]
pub struct FederationPingResult {
    pub ok: bool,
    pub node_id: String,
    pub fingerprint: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FederationQueuedEvent {
    pub event_id: String,
    pub target_node_id: String,
    pub event_type: String,
    pub status: String,
}

/// Live signed ping to a stored peer. Returns the identity the peer answered
/// with and the round-trip time; a different `node_id` is a hard error.
pub async fn ping_peer(
    state: &AppState,
    peer: &FederationPeer,
) -> Result<FederationPingResult, FederationError> {
    enforce_outbound_policy(state, peer)?;
    let body = serde_json::to_vec(&serde_json::json!({
        "from": state.node.node_id(),
        "timestamp": now_ms(),
    }))
    .map_err(|e| FederationError::Internal(e.to_string()))?;
    let headers = sign_s2s_request(
        &state.node,
        "POST",
        PING_PATH,
        &body,
        &state.advertised_url(),
    );
    let url = format!("{}{}", peer.base_url.trim_end_matches('/'), PING_PATH);
    let parsed = Url::parse(&url).map_err(|e| FederationError::InvalidUrl(e.to_string()))?;
    ensure_public_address(&parsed, state.config.federation_allow_private_net).await?;
    let started = Instant::now();
    let response = headers
        .apply(state.federation.http.post(url))
        .body(body)
        .send()
        .await
        .map_err(|e| FederationError::Network(e.to_string()))?;
    let latency_ms = started.elapsed().as_millis() as u64;
    if !response.status().is_success() {
        return Err(FederationError::BadStatus {
            base_url: peer.base_url.clone(),
            status: response.status().as_u16(),
        });
    }
    let reply: Value = response
        .json()
        .await
        .map_err(|e| FederationError::Internal(format!("ping reply: {e}")))?;
    let node_id = reply
        .get("node_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if node_id != peer.node_id {
        return Err(FederationError::NodeIdMismatch);
    }
    let fingerprint = reply
        .get("fingerprint")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let _ = state
        .db
        .touch_federation_peer(&peer.node_id, now_ms(), None);
    info!(
        "[federation] ping {} ({}) ok in {latency_ms} ms",
        peer.node_id, peer.fingerprint
    );
    Ok(FederationPingResult {
        ok: true,
        node_id,
        fingerprint,
        latency_ms,
    })
}

/// Queue a diagnostic `federation.echo` event for a peer.
pub fn queue_test_event(
    state: &AppState,
    peer: &FederationPeer,
) -> Result<FederationQueuedEvent, FederationError> {
    enforce_outbound_policy(state, peer)?;
    if peer.trust_state == TRUST_BLOCKED {
        return Err(FederationError::Blocked(peer.node_id.clone()));
    }
    let event_id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    let payload = serde_json::json!({
        "message": "federation test",
        "from": state.node.node_id(),
        "sent_at": now,
    });
    state.db.enqueue_federation_event(
        &event_id,
        &peer.node_id,
        "federation.echo",
        &payload.to_string(),
        now,
        now,
    )?;
    Ok(FederationQueuedEvent {
        event_id,
        target_node_id: peer.node_id.clone(),
        event_type: "federation.echo".to_string(),
        status: "queued".to_string(),
    })
}

// ---------------------------------------------------------------------------
// Unit tests for the transport primitives
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::NodeIdentity;

    #[test]
    fn ratchet_routes_require_pinned_fresh_fed3_on_every_peer() {
        use messeger_shared::ratchet::*;
        let dir = tempfile::tempdir().unwrap();
        let peer = NodeIdentity::load_or_create(dir.path()).unwrap();
        let node = peer.node_id();
        let key = peer.public_key_b64();
        let mut caps = E2eeCapabilities {
            node_id: node.clone(),
            versions: vec![1, 2, 3],
            flags: vec!["events3".into(), "prekeys1".into(), "ratchet3".into()],
            issued_at: 1,
            expires_at: 50,
            signature: String::new(),
        };
        let address = DeviceAddress {
            node_id: node.clone(),
            identity_id: "identity".into(),
            device_id: "d".into(),
            generation: 2,
        };
        let hash = "A".repeat(43);
        let mut packet = RatchetEnvelope {
            e2e_version: 3,
            suite: "olm1".into(),
            event_id: uuid::Uuid::new_v4().to_string(),
            chat_id: "c".into(),
            sender_device: "s".into(),
            generation: 1,
            epoch: 1,
            roster_hash: hash.clone(),
            payload: Payload::Olm(vec![OlmPart {
                to: address.clone(),
                session_id: hash.clone(),
                message_type: 0,
                ciphertext: "AQI".into(),
            }]),
        };
        let roster = [address];
        let route = |p: &RatchetEnvelope, c: Option<&E2eeCapabilities>, time| {
            let peers = [RatchetPeer {
                node_id: &node,
                public_key: &key,
                capabilities: c,
            }];
            ratchet_routes(
                p,
                &RatchetRoute {
                    local_node: "local",
                    chat_id: "c",
                    event_id: &packet.event_id,
                    sender_device: "s",
                    generation: 1,
                    epoch: 1,
                    roster_hash: &hash,
                    recipients: &roster,
                    peers: &peers,
                },
                time,
            )
        };
        assert!(route(&packet, None, 2).is_err());
        caps.signature = peer.sign_bytes(&caps.signing_payload());
        assert!(route(&packet, Some(&caps), 2).is_err());
        caps.flags.push("fed3".into());
        assert!(route(&packet, Some(&caps), 2).is_err());
        caps.signature = peer.sign_bytes(&caps.signing_payload());
        assert_eq!(route(&packet, Some(&caps), 2).unwrap(), vec![node.clone()]);
        assert!(route(&packet, Some(&caps), 50).is_err());
        packet.epoch = 2;
        assert!(route(&packet, Some(&caps), 2).is_err());
        packet.epoch = 1;
        if let Payload::Olm(parts) = &mut packet.payload {
            parts[0].to.generation += 1;
        }
        assert!(route(&packet, Some(&caps), 2).is_err());
    }

    #[test]
    fn wave3b_retry_after() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("retry-after", "17".parse().unwrap());
        for code in [408, 429, 503] {
            let error = delivery_error("peer".into(), code, &headers);
            assert_eq!(retry_delay(&error, 200), Some(17_000));
        }
        assert_eq!(
            retry_delay(&delivery_error("peer".into(), 403, &headers), 200),
            None
        );
        headers.clear();
        assert_eq!(
            retry_delay(&delivery_error("peer".into(), 429, &headers), 200),
            Some(200)
        );
    }

    #[tokio::test]
    async fn wave3b_refresh_pow() {
        let mut payload = serde_json::json!({"message_id":"intro", "sender_username":"alice",
            "sender_node_id":"a", "recipient_username":"bob", "pow": {"timestamp":1,"difficulty":8,"nonce":"old"}});
        refresh_intro_pow(&mut payload, "b", 8, false)
            .await
            .unwrap();
        let stamp: PowStamp = serde_json::from_value(payload["pow"].clone()).unwrap();
        assert_eq!(payload["message_id"], "intro");
        assert!(now_ms().abs_diff(stamp.timestamp) < POW_CLOCK_SKEW_MS as u64);
        assert!(leading_zero_bits(&pow_digest("alice@a", "bob@b", &stamp)) >= 8);

        let db = crate::db::Db::open_in_memory().unwrap();
        let alice = db.get_or_create_user("alice").unwrap();
        let bob = db
            .ensure_remote_user("b", "bob", "Bob", None, "b", "", 1)
            .unwrap();
        let chat = db.get_or_create_direct_chat(&alice.id, &bob.id).unwrap();
        db.set_chat_request_pow(&chat, Some(&payload["pow"].to_string()))
            .unwrap();
        db.enqueue_federation_event(
            "event",
            "b",
            EVENT_DM_MESSAGE,
            r#"{"message_id":"intro"}"#,
            1,
            1,
        )
        .unwrap();
        db.mark_federation_outbox_dead("event", "b", 1, "403")
            .unwrap();
        db.retry_intro(&chat, "other", 2).unwrap();
        assert!(db.federation_outbox_due(2, 2).unwrap().is_empty());
        db.retry_intro(&chat, "intro", 2).unwrap();
        let rows = db.federation_outbox_due(2, 2).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].event_id, "event");
        let retried: Value = serde_json::from_str(&rows[0].payload_json).unwrap();
        assert_eq!(retried["pow"], payload["pow"]);
    }

    #[tokio::test]
    async fn wave3b_stream_blob() {
        let dir = tempfile::tempdir().unwrap();
        let response = || reqwest::Response::from(axum::http::Response::new(vec![7u8; 100_000]));
        assert!(stream_blob(response(), dir.path(), 99_999).await.is_err());
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        let (file, hash) = stream_blob(response(), dir.path(), 100_000).await.unwrap();
        assert_eq!(hash, blake3::hash(&[7; 100_000]).to_hex().to_string());
        assert_eq!(std::fs::metadata(&file).unwrap().len(), 100_000);
        drop(file);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn mode_parser_accepts_the_documented_values() {
        assert_eq!(FederationMode::parse("off").unwrap(), FederationMode::Off);
        assert_eq!(FederationMode::parse(" OFF ").unwrap(), FederationMode::Off);
        assert_eq!(
            FederationMode::parse("allowlist").unwrap(),
            FederationMode::Allowlist
        );
        assert_eq!(FederationMode::parse("open").unwrap(), FederationMode::Open);
        assert!(FederationMode::parse("sometimes").is_err());
        assert_eq!(FederationMode::default().as_str(), FEDERATION_MODE_OFF);
    }

    #[test]
    fn allowlist_keeps_explicit_approvals_without_implicitly_approving_peers() {
        let policy = FederationPolicy {
            policy: "allowlist".into(),
            explicitly_configured: false,
            rules: Vec::new(),
        };
        let approved = FederationPeer {
            node_id: "approved".into(),
            public_key: String::new(),
            fingerprint: String::new(),
            base_url: "https://approved.example".into(),
            node_name: String::new(),
            trust_state: TRUST_ALLOWED.into(),
            created_at: 0,
            updated_at: 0,
            last_seen_at: None,
            last_error: None,
        };
        let unknown = FederationPeer {
            trust_state: "tofu".into(),
            ..approved.clone()
        };
        let limited = FederationPeer {
            trust_state: "limited".into(),
            ..approved.clone()
        };
        let blocked = FederationPeer {
            trust_state: TRUST_BLOCKED.into(),
            ..approved.clone()
        };

        assert!(policy.allows_outbound(FederationMode::Allowlist, &approved));
        assert!(!policy.allows_outbound(FederationMode::Allowlist, &unknown));
        assert!(!policy.allows_outbound(FederationMode::Allowlist, &limited));
        assert!(!policy.allows_outbound(FederationMode::Allowlist, &blocked));
        let revoked = FederationPolicy {
            explicitly_configured: true,
            ..policy
        };
        assert!(!revoked.allows_outbound(FederationMode::Allowlist, &approved));
    }

    #[test]
    fn outbound_policy_block_overrides_approval_and_allow_rule_can_approve() {
        let peer = FederationPeer {
            node_id: "peer".into(),
            public_key: String::new(),
            fingerprint: String::new(),
            base_url: "https://peer.example".into(),
            node_name: String::new(),
            trust_state: TRUST_ALLOWED.into(),
            created_at: 0,
            updated_at: 0,
            last_seen_at: None,
            last_error: None,
        };
        let mut policy = FederationPolicy {
            policy: "allowlist".into(),
            explicitly_configured: true,
            rules: vec![(peer.node_id.clone(), "block".into())],
        };
        assert!(!policy.allows_outbound(FederationMode::Allowlist, &peer));
        policy.rules = vec![(peer.node_id.clone(), "allow".into())];
        assert!(policy.allows_outbound(FederationMode::Allowlist, &peer));
    }

    #[test]
    fn policy_pauses_outbox_without_changing_attempt_state() {
        assert!(is_policy_pause(&FederationError::Disabled));
        assert!(is_policy_pause(&FederationError::PolicyBlocked(
            "peer".into()
        )));
        assert!(!is_policy_pause(&FederationError::Network(
            "offline".into()
        )));
        assert_eq!(
            outbox_attempt_after_error(&FederationError::Disabled, 4),
            None
        );
        assert_eq!(
            outbox_attempt_after_error(&FederationError::PolicyBlocked("peer".into()), 4),
            None
        );
        assert_eq!(
            outbox_attempt_after_error(&FederationError::Network("offline".into()), 4),
            Some(5)
        );
    }

    #[test]
    fn canonical_payload_is_stable() {
        let body = b"{\"a\":1}";
        let payload = canonical_s2s_payload(
            "post",
            "/api/federation/v1/ping",
            1_700_000_000,
            "nonce",
            body,
        );
        assert!(
            payload.starts_with("svyaz-s2s-v1\nPOST\n/api/federation/v1/ping\n1700000000\nnonce\n")
        );
        assert!(payload.ends_with(&blake3::hash(body).to_hex().to_string()));
    }

    #[test]
    fn signed_headers_verify_and_tampering_fails() {
        let dir = tempfile::tempdir().unwrap();
        let identity = NodeIdentity::load_or_create(dir.path()).unwrap();
        let body = b"payload";
        let headers = sign_s2s_at(
            &identity,
            "POST",
            "/api/federation/v1/ping",
            body,
            "https://a.example",
            1_700_000_000,
        );
        let payload = canonical_s2s_payload(
            "POST",
            "/api/federation/v1/ping",
            1_700_000_000,
            &headers.nonce,
            body,
        );
        assert!(crate::node::verify_url_safe_signature(
            &identity.public_key_b64(),
            &payload,
            &headers.signature
        ));
        let tampered = canonical_s2s_payload(
            "POST",
            "/api/federation/v1/ping",
            1_700_000_000,
            &headers.nonce,
            b"other",
        );
        assert!(!crate::node::verify_url_safe_signature(
            &identity.public_key_b64(),
            &tampered,
            &headers.signature
        ));
    }

    #[test]
    fn replay_guard_accepts_once() {
        let guard = ReplayGuard::new();
        assert!(!guard.is_seen("node", "nonce", 1_000));
        assert!(guard.accept("node", "nonce", 1_000, 600_000));
        assert!(guard.is_seen("node", "nonce", 1_000));
        assert!(!guard.accept("node", "nonce", 1_000, 600_000));
        // Another node may use the same nonce; the tuple is the key.
        assert!(guard.accept("other", "nonce", 1_000, 600_000));
        // Expired entries are forgotten.
        assert!(!guard.is_seen("node", "nonce", 1_000_000));
    }

    #[test]
    fn base_url_normalisation() {
        assert_eq!(
            normalize_base_url("example.com").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            normalize_base_url("https://example.com/").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            normalize_base_url("http://127.0.0.1:8088").unwrap(),
            "http://127.0.0.1:8088"
        );
        assert!(normalize_base_url("").is_err());
        assert!(normalize_base_url("ftp://example.com").is_err());
        assert!(normalize_base_url("https://user:pass@example.com").is_err());
    }

    #[test]
    fn private_addresses_are_classified() {
        for raw in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.4.5",
            "192.168.1.1",
            "169.254.10.10",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(is_private_ip(raw.parse().unwrap()), "{raw} must be private");
        }
        assert!(!is_private_ip("1.1.1.1".parse().unwrap()));
        assert!(!is_private_ip("2606:4700:4700::1111".parse().unwrap()));
    }
}
