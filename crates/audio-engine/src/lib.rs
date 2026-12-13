//! Native voice audio for «Связь».
//!
//! The crate owns three things the client cannot get from the web platform:
//!
//! * [`backend`] — real capture/playback on Windows (WASAPI) and Android
//!   (AAudio), plus a synthesising mock used by tests and CI;
//! * [`dsp`] — the voice pipeline that normalises any native device into the
//!   canonical 48 kHz mono 10 ms frame the call stack (stage 3B) consumes:
//!   downmix, resample, high-pass, RNNoise denoising (hot-switchable),
//!   soft-clip, level metering and a framer that fades out on underrun;
//! * [`codec`] — the voice codec boundary. `unsafe-libopus` is a pure-Rust
//!   transpilation of libopus, so Opus needs no CMake and no NDK toolchain;
//!   `Pcm16Passthrough` stays as the reference implementation the round-trip
//!   tests compare against.
//!
//! Nothing here talks to the network and nothing here is used by
//! `messeger-server`: the relay never sees audio.

pub mod backend;
pub mod codec;
pub mod dsp;
pub mod engine;

use serde::{Deserialize, Serialize};

pub use backend::{
    AudioBackend, AudioStream, MockBackend, PlaybackSink, PlaybackSinkFactory, StreamFormat,
};
pub use codec::{
    default_codec, AudioCodec, OpusCodec, OpusDecoder, OpusEncoder, Pcm16Passthrough,
    CALL_FRAME_SAMPLES, CALL_MAX_PACKET, OPUS_FRAME_SAMPLES,
};
pub use dsp::{FrameStats, VoiceFrame, VoicePipeline, FRAME_SAMPLES, SAMPLE_RATE};
pub use engine::{
    AudioEngine, CallPacketCallback, ErrorCallback, LevelCallback, MicTestState, PlaybackBuffer,
};

/// Device id that always means "whatever the OS currently considers default".
pub const DEFAULT_DEVICE_ID: &str = "default";

/// Backend that will be compiled into the running build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    /// Windows Audio Session API through `cpal`.
    Wasapi,
    /// Android AAudio through `cpal`'s NDK host (no Oboe, no C++).
    Aaudio,
    /// The browser's `getUserMedia`/`AudioContext` path (never produced here;
    /// the PWA reports it from TypeScript).
    Web,
    /// Synthesised devices: tests, CI, and platforms without a shipped backend.
    Mock,
}

impl BackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wasapi => "wasapi",
            Self::Aaudio => "aaudio",
            Self::Web => "web",
            Self::Mock => "mock",
        }
    }
}

/// One selectable input or output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    /// Opaque id handed back by the UI. `default` is reserved.
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub kind: DeviceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Input,
    Output,
}

/// Everything the settings screen needs in one round-trip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDevices {
    pub inputs: Vec<AudioDeviceInfo>,
    pub outputs: Vec<AudioDeviceInfo>,
    pub backend: BackendKind,
}

/// Persisted voice preferences. Stored in the profile's local SQLite, never on
/// the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSettings {
    pub noise_suppression: bool,
    pub input_device_id: String,
    pub output_device_id: String,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            noise_suppression: true,
            input_device_id: DEFAULT_DEVICE_ID.to_string(),
            output_device_id: DEFAULT_DEVICE_ID.to_string(),
        }
    }
}

impl AudioSettings {
    /// An empty id can only come from a half-applied patch or a stale render;
    /// snap it back to the system default instead of failing to open a stream.
    pub fn normalized(mut self) -> Self {
        if self.input_device_id.trim().is_empty() {
            self.input_device_id = DEFAULT_DEVICE_ID.to_string();
        }
        if self.output_device_id.trim().is_empty() {
            self.output_device_id = DEFAULT_DEVICE_ID.to_string();
        }
        self
    }
}

/// One level snapshot for the "проверить микрофон" meter, emitted 15–20 times
/// a second. `rms`/`peak` are linear amplitudes in `[0, 1]`; `vad` is the
/// speech probability in `[0, 1]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AudioLevel {
    pub rms: f32,
    pub peak: f32,
    pub vad: f32,
    pub denoised: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("аудиоустройство не найдено")]
    DeviceNotFound,
    #[error("не удалось открыть микрофон: {0}")]
    InputUnavailable(String),
    #[error("не удалось открыть устройство вывода: {0}")]
    OutputUnavailable(String),
    #[error("аудиодвижок не поддерживается на этой платформе")]
    Unsupported,
    #[error("аудиоустройство не ответило вовремя")]
    Timeout,
    #[error("аудио уже используется другим приложением")]
    Busy,
    #[error("ошибка аудиопотока: {0}")]
    Backend(String),
    #[error("ошибка кодека: {0}")]
    Codec(String),
}

impl AudioError {
    pub(crate) fn backend(context: &str, error: impl std::fmt::Display) -> Self {
        Self::Backend(format!("{context}: {error}"))
    }
}
