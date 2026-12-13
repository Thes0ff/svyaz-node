//! The voice codec boundary.
//!
//! Stage 3A does not move audio over the network yet, but the call stack (3B)
//! needs a stable seam now so the DSP work is testable end to end. Two
//! implementations exist:
//!
//! * [`OpusCodec`] — real Opus, built from `unsafe-libopus` (libopus
//!   transpiled to Rust by c2rust). No CMake, no C toolchain, no NDK build
//!   scripts: it compiles for both `x86_64-pc-windows-msvc` and
//!   `aarch64-linux-android` with the same `cargo check`.
//! * [`Pcm16Passthrough`] — uncompressed 16-bit PCM. Used by the tests as the
//!   reference "no codec at all" path, and available as a fallback if a future
//!   platform cannot link Opus.
//!
//! Both work on the canonical 48 kHz mono 10 ms frame ([`crate::FRAME_SAMPLES`]).

use crate::dsp::{VoiceFrame, FRAME_SAMPLES};
use crate::AudioError;

/// Opus only accepts 48 kHz for the voice profile we use.
pub const OPUS_SAMPLE_RATE: i32 = 48_000;
/// 10 ms at 48 kHz.
pub const OPUS_FRAME_SAMPLES: usize = FRAME_SAMPLES;
/// Upper bound of one Opus packet (RFC 6716 §3.4).
pub const OPUS_MAX_PACKET: usize = 1_275;

/// Encode/decode one 10 ms frame. Implementations keep codec state, so an
/// instance must be used by a single stream (they are `Send`, not `Sync`).
pub trait AudioCodec: Send {
    /// Short stable name for diagnostics.
    fn name(&self) -> &'static str;
    /// Encode one frame into `out`, replacing its contents.
    fn encode(&mut self, pcm: &VoiceFrame, out: &mut Vec<u8>) -> Result<(), AudioError>;
    /// Decode one packet into `out`, returning how many samples were written.
    fn decode(&mut self, packet: &[u8], out: &mut VoiceFrame) -> Result<usize, AudioError>;
}

/// The codec a shipped client should use.
pub fn default_codec() -> Box<dyn AudioCodec> {
    Box::new(OpusCodec::new().expect("Opus is compiled in and cannot fail to initialise"))
}

/// Uncompressed little-endian `i16` frames (960 bytes per 10 ms).
#[derive(Debug, Default, Clone, Copy)]
pub struct Pcm16Passthrough;

impl Pcm16Passthrough {
    pub fn new() -> Self {
        Self
    }
}

impl AudioCodec for Pcm16Passthrough {
    fn name(&self) -> &'static str {
        "pcm16"
    }

    fn encode(&mut self, pcm: &VoiceFrame, out: &mut Vec<u8>) -> Result<(), AudioError> {
        out.clear();
        out.reserve(FRAME_SAMPLES * 2);
        for &sample in pcm.iter() {
            let scaled = (sample.clamp(-1.0, 1.0) * 32_767.0).round();
            out.extend_from_slice(&(scaled as i16).to_le_bytes());
        }
        Ok(())
    }

    fn decode(&mut self, packet: &[u8], out: &mut VoiceFrame) -> Result<usize, AudioError> {
        let frames = packet.len() / 2;
        let take = frames.min(FRAME_SAMPLES);
        for (index, slot) in out.iter_mut().take(take).enumerate() {
            let low = packet[index * 2];
            let high = packet[index * 2 + 1];
            *slot = f32::from(i16::from_le_bytes([low, high])) / 32_767.0;
        }
        for slot in out.iter_mut().skip(take) {
            *slot = 0.0;
        }
        Ok(take)
    }
}

/// One Opus voice packet carries 20 ms at 48 kHz.
pub const CALL_FRAME_SAMPLES: usize = 960;
/// Longest Opus frame libopus accepts for decoding: 120 ms at 48 kHz.
///
/// A remote sender may pack 40/60/120 ms into one RTP payload even though our
/// encoder emits 20 ms; the decoder must size its scratch for the spec maximum
/// instead of assuming one local frame.
pub const CALL_MAX_SAMPLES: usize = 5_760;
/// Longest packet libopus will produce for 20 ms of speech (RFC 6716 §3.4).
pub const CALL_MAX_PACKET: usize = 1_275;

/// Encode 48 kHz mono 20 ms frames for one outgoing call stream.
pub struct OpusEncoder {
    encoder: *mut unsafe_libopus::OpusEncoder,
}

// The encoder is owned outright and only ever used by the thread that owns it:
// libopus keeps unsynchronised state, which `Send` without `Sync` describes.
unsafe impl Send for OpusEncoder {}

impl std::fmt::Debug for OpusEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpusEncoder").finish_non_exhaustive()
    }
}

impl OpusEncoder {
    pub fn new() -> Result<Self, AudioError> {
        let mut error = 0i32;
        let encoder = unsafe {
            unsafe_libopus::opus_encoder_create(
                OPUS_SAMPLE_RATE,
                1,
                unsafe_libopus::OPUS_APPLICATION_VOIP,
                &mut error,
            )
        };
        if encoder.is_null() || error != unsafe_libopus::OPUS_OK {
            return Err(AudioError::Codec(format!(
                "opus_encoder_create вернул {error}"
            )));
        }
        Ok(Self { encoder })
    }

    /// Encode one 20 ms mono frame (960 samples) into `out`, replacing it.
    pub fn encode_into(&mut self, pcm: &[f32], out: &mut Vec<u8>) -> Result<(), AudioError> {
        if pcm.len() != CALL_FRAME_SAMPLES {
            return Err(AudioError::Codec(format!(
                "ожидалось {} сэмплов, получено {}",
                CALL_FRAME_SAMPLES,
                pcm.len()
            )));
        }
        out.clear();
        out.resize(CALL_MAX_PACKET, 0);
        let written = unsafe {
            unsafe_libopus::opus_encode_float(
                self.encoder,
                pcm.as_ptr(),
                CALL_FRAME_SAMPLES as i32,
                out.as_mut_ptr(),
                CALL_MAX_PACKET as i32,
            )
        };
        if written < 0 {
            out.clear();
            return Err(AudioError::Codec(format!("opus_encode_float: {written}")));
        }
        out.truncate(written as usize);
        Ok(())
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        unsafe {
            if !self.encoder.is_null() {
                unsafe_libopus::opus_encoder_destroy(self.encoder);
                self.encoder = std::ptr::null_mut();
            }
        }
    }
}

/// Decode one incoming call stream, downmixing stereo senders to mono.
///
/// WebRTC negotiates Opus as stereo in SDP even for a mono microphone, so the
/// decoder is created with two channels and folded to a single channel here.
pub struct OpusDecoder {
    decoder: *mut unsafe_libopus::OpusDecoder,
    channels: usize,
    scratch: Vec<f32>,
}

unsafe impl Send for OpusDecoder {}

impl std::fmt::Debug for OpusDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpusDecoder").finish_non_exhaustive()
    }
}

impl OpusDecoder {
    pub fn new() -> Result<Self, AudioError> {
        Self::with_channels(2)
    }

    pub fn with_channels(channels: usize) -> Result<Self, AudioError> {
        let channels = channels.max(1);
        let mut error = 0i32;
        let decoder = unsafe {
            unsafe_libopus::opus_decoder_create(OPUS_SAMPLE_RATE, channels as i32, &mut error)
        };
        if decoder.is_null() || error != unsafe_libopus::OPUS_OK {
            return Err(AudioError::Codec(format!(
                "opus_decoder_create вернул {error}"
            )));
        }
        Ok(Self {
            decoder,
            channels,
            scratch: vec![0.0; CALL_MAX_SAMPLES * channels],
        })
    }

    /// Decode one packet into `out` (mono), replacing its contents.
    pub fn decode_into(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<usize, AudioError> {
        if packet.is_empty() {
            return Err(AudioError::Codec("пустой Opus-пакет".to_string()));
        }
        let need = CALL_MAX_SAMPLES * self.channels;
        if self.scratch.len() < need {
            self.scratch.resize(need, 0.0);
        }
        let decoded = unsafe {
            unsafe_libopus::opus_decode_float(
                self.decoder,
                packet.as_ptr(),
                packet.len() as i32,
                self.scratch.as_mut_ptr(),
                CALL_MAX_SAMPLES as i32,
                0,
            )
        };
        if decoded < 0 {
            return Err(AudioError::Codec(format!("opus_decode_float: {decoded}")));
        }
        let frames = (decoded as usize).min(CALL_MAX_SAMPLES);
        out.clear();
        out.reserve(frames);
        if self.channels == 1 {
            out.extend_from_slice(&self.scratch[..frames]);
        } else {
            for frame in 0..frames {
                let base = frame * self.channels;
                let mut sum = 0.0f32;
                for channel in 0..self.channels {
                    sum += self.scratch[base + channel];
                }
                out.push(sum / self.channels as f32);
            }
        }
        Ok(frames)
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        unsafe {
            if !self.decoder.is_null() {
                unsafe_libopus::opus_decoder_destroy(self.decoder);
                self.decoder = std::ptr::null_mut();
            }
        }
    }
}

/// Opus encoder + decoder for one stream.
pub struct OpusCodec {
    encoder: *mut unsafe_libopus::OpusEncoder,
    decoder: *mut unsafe_libopus::OpusDecoder,
}

// The encoder/decoder are owned outright and only touched from the thread that
// owns the codec (libopus state is not internally synchronised, which is
// exactly what `Send` without `Sync` models).
unsafe impl Send for OpusCodec {}

impl std::fmt::Debug for OpusCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpusCodec").finish_non_exhaustive()
    }
}

impl OpusCodec {
    pub fn new() -> Result<Self, AudioError> {
        let mut error = 0i32;
        // `OPUS_APPLICATION_VOIP` tunes SILK for speech and enables DTX-friendly
        // behaviour; music would use `OPUS_APPLICATION_AUDIO`.
        let encoder = unsafe {
            unsafe_libopus::opus_encoder_create(
                OPUS_SAMPLE_RATE,
                1,
                unsafe_libopus::OPUS_APPLICATION_VOIP,
                &mut error,
            )
        };
        if encoder.is_null() || error != unsafe_libopus::OPUS_OK {
            return Err(AudioError::Codec(format!(
                "opus_encoder_create вернул {error}"
            )));
        }
        let mut error = 0i32;
        let decoder =
            unsafe { unsafe_libopus::opus_decoder_create(OPUS_SAMPLE_RATE, 1, &mut error) };
        if decoder.is_null() || error != unsafe_libopus::OPUS_OK {
            unsafe { unsafe_libopus::opus_encoder_destroy(encoder) };
            return Err(AudioError::Codec(format!(
                "opus_decoder_create вернул {error}"
            )));
        }
        Ok(Self { encoder, decoder })
    }

    /// Version string of the vendored libopus (diagnostics only).
    pub fn version() -> String {
        // The transpiled crate exposes this as a plain `&'static str`, not a
        // C string, so there is nothing to validate or free here.
        unsafe_libopus::opus_get_version_string().to_string()
    }
}

impl Drop for OpusCodec {
    fn drop(&mut self) {
        unsafe {
            if !self.encoder.is_null() {
                unsafe_libopus::opus_encoder_destroy(self.encoder);
                self.encoder = std::ptr::null_mut();
            }
            if !self.decoder.is_null() {
                unsafe_libopus::opus_decoder_destroy(self.decoder);
                self.decoder = std::ptr::null_mut();
            }
        }
    }
}

impl AudioCodec for OpusCodec {
    fn name(&self) -> &'static str {
        "opus"
    }

    fn encode(&mut self, pcm: &VoiceFrame, out: &mut Vec<u8>) -> Result<(), AudioError> {
        out.clear();
        out.resize(OPUS_MAX_PACKET, 0);
        let written = unsafe {
            unsafe_libopus::opus_encode_float(
                self.encoder,
                pcm.as_ptr(),
                OPUS_FRAME_SAMPLES as i32,
                out.as_mut_ptr(),
                OPUS_MAX_PACKET as i32,
            )
        };
        if written < 0 {
            out.clear();
            return Err(AudioError::Codec(format!("opus_encode_float: {written}")));
        }
        out.truncate(written as usize);
        Ok(())
    }

    fn decode(&mut self, packet: &[u8], out: &mut VoiceFrame) -> Result<usize, AudioError> {
        if packet.is_empty() {
            return Err(AudioError::Codec("пустой Opus-пакет".to_string()));
        }
        let decoded = unsafe {
            unsafe_libopus::opus_decode_float(
                self.decoder,
                packet.as_ptr(),
                packet.len() as i32,
                out.as_mut_ptr(),
                OPUS_FRAME_SAMPLES as i32,
                0,
            )
        };
        if decoded < 0 {
            return Err(AudioError::Codec(format!("opus_decode_float: {decoded}")));
        }
        Ok((decoded as usize).min(FRAME_SAMPLES))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_accepts_a_40ms_opus_packet() {
        // Our encoder emits 20 ms frames, but a remote sender may put 40 ms
        // (1920 samples) into one RTP payload. Build such a packet directly.
        let mut error = 0i32;
        let encoder = unsafe {
            unsafe_libopus::opus_encoder_create(
                OPUS_SAMPLE_RATE,
                1,
                unsafe_libopus::OPUS_APPLICATION_VOIP,
                &mut error,
            )
        };
        assert!(!encoder.is_null());
        assert_eq!(error, unsafe_libopus::OPUS_OK);

        let mut pcm = vec![0.0f32; CALL_FRAME_SAMPLES * 2];
        for (index, sample) in pcm.iter_mut().enumerate() {
            let phase = index as f32 * std::f32::consts::TAU * 330.0 / 48_000.0;
            *sample = phase.sin() * 0.25;
        }
        let mut packet = vec![0u8; CALL_MAX_PACKET];
        let written = unsafe {
            unsafe_libopus::opus_encode_float(
                encoder,
                pcm.as_ptr(),
                pcm.len() as i32,
                packet.as_mut_ptr(),
                CALL_MAX_PACKET as i32,
            )
        };
        unsafe { unsafe_libopus::opus_encoder_destroy(encoder) };
        assert!(written > 0, "opus_encode_float: {written}");
        let packet = &packet[..written as usize];

        let mut decoder = OpusDecoder::new().expect("decoder");
        let mut decoded = Vec::new();
        let samples = decoder
            .decode_into(packet, &mut decoded)
            .expect("a 40 ms packet must decode");
        assert_eq!(samples, CALL_FRAME_SAMPLES * 2);
        assert_eq!(decoded.len(), CALL_FRAME_SAMPLES * 2);
        assert!(decoded.iter().any(|sample| sample.abs() > 0.01));
    }
}
