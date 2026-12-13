//! Native call media plane.
//!
//! Stage 3B is split into micro-steps. This crate starts with the two pieces
//! that do not depend on the transport at all:
//!
//! * [`jitter`] — per-track reordering buffer for incoming Opus packets, with
//!   loss reporting and a fade helper so a missing packet never clicks;
//! * [`mixer`] — the N-track mixer: one [`mixer::Mixer`] owns an Opus decoder
//!   and a jitter buffer per participant and produces the single 20 ms mono
//!   frame the audio engine's playback thread drains;
//! * [`turn`] — the compact UDP STUN/TURN client (Binding, Allocate,
//!   CreatePermission, Refresh, Send/Data indications) used to learn the
//!   reflexive address and to relay media when a direct path is unavailable;
//! * [`session`] — the `str0m` call session: ICE/DTLS/SRTP over a non-blocking
//!   UDP socket, the Opus send/recv media plane and the video scaffold.

pub mod jitter;
pub mod mixer;
pub mod session;
pub mod turn;

pub use jitter::{
    fade_to_silence, JitterBuffer, JitterPop, JitterPush, CALL_FRAME_SAMPLES, MAX_BUFFER_PACKETS,
    MAX_LOSS_RUN, PRIMING_STARVED_POPS, TARGET_BUFFER_PACKETS,
};
pub use mixer::{Mixer, MixerError, TrackKey};
pub use session::{
    CallMode, NativeCallConfig, NativeCallError, NativeCallEvent, NativeCallSession,
    NativeIceState, SdpKind, VideoCodec, VideoPacket, VideoSender,
};
pub use turn::{IceServerConfig, StunTurnClient, TurnAllocation, TurnError};
