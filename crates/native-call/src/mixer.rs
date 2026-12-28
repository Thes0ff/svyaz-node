//! Multi-track call mixer.
//!
//! Every remote participant is one track: its own Opus decoder plus its own
//! [`JitterBuffer`]. [`Mixer::push_packet`] queues one compressed packet,
//! [`Mixer::mix_frame_20ms`] decodes whatever each track has ready, sums the
//! tracks into one 960-sample mono frame and passes the result through
//! [`soft_clip`] so overlapping voices never leave the `(-1, 1)` range the OS
//! audio callback expects.
//!
//! The mixer is deliberately transport-free: the RTP/`str0m` session added in
//! the next step only has to call `push_packet` and read the mixed frame.

use std::collections::HashMap;

use messeger_audio_engine::dsp::soft_clip;
use messeger_audio_engine::OpusDecoder;

use crate::jitter::{fade_to_silence, JitterBuffer, JitterPop, CALL_FRAME_SAMPLES};

/// Identifier of one remote participant/track.
pub type TrackKey = u64;

#[derive(Debug, thiserror::Error)]
pub enum MixerError {
    #[error("пустой Opus-пакет")]
    EmptyPacket,
    #[error("не удалось создать Opus-декодер: {0}")]
    Codec(String),
}

/// One decoded track: decoder state, receive buffer and the last frame used to
/// fade out when a packet is lost.
struct TrackState {
    gain: f32,
    decoder: OpusDecoder,
    jitter: JitterBuffer,
    /// Reused decode target.
    pcm: Vec<f32>,
    /// Last successfully decoded 20 ms frame.
    last: Vec<f32>,
}

impl TrackState {
    fn new(decoder: OpusDecoder) -> Self {
        Self {
            gain: 1.0,
            decoder,
            jitter: JitterBuffer::new(),
            pcm: Vec::with_capacity(CALL_FRAME_SAMPLES),
            last: Vec::new(),
        }
    }
}

/// N-track Opus mixer.
#[derive(Default)]
pub struct Mixer {
    tracks: HashMap<TrackKey, TrackState>,
}

impl Mixer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue one incoming packet for `track_id`. The first packet for a track
    /// creates its Opus decoder, which is the only fallible operation here.
    pub fn push_packet(
        &mut self,
        track_id: TrackKey,
        seq: u16,
        opus_bytes: &[u8],
    ) -> Result<(), MixerError> {
        if opus_bytes.is_empty() {
            return Err(MixerError::EmptyPacket);
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = self.tracks.entry(track_id) {
            let decoder =
                OpusDecoder::new().map_err(|error| MixerError::Codec(error.to_string()))?;
            slot.insert(TrackState::new(decoder));
        }
        if let Some(state) = self.tracks.get_mut(&track_id) {
            let _ = state.jitter.push(seq, opus_bytes.to_vec());
        }
        Ok(())
    }

    pub fn set_volume(&mut self, track_id: TrackKey, percent: u8) {
        if let Some(state) = self.tracks.get_mut(&track_id) {
            state.gain = f32::from(percent.min(200)) / 100.0;
        }
    }

    /// Forget a participant (left, muted by the SFU, or the call ended).
    pub fn remove_track(&mut self, track_id: TrackKey) -> bool {
        self.tracks.remove(&track_id).is_some()
    }

    pub fn has_track(&self, track_id: TrackKey) -> bool {
        self.tracks.contains_key(&track_id)
    }

    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    /// Decode one 20 ms frame per track and sum them into `out`.
    ///
    /// Tracks without a buffered packet contribute silence; a lost packet
    /// contributes a short fade of the previous frame instead of a click. The
    /// summed frame is always finite and lands inside `[-1, 1]`.
    pub fn mix_frame_20ms(&mut self, out: &mut [f32; CALL_FRAME_SAMPLES]) {
        out.fill(0.0);
        for state in self.tracks.values_mut() {
            match state.jitter.pop() {
                JitterPop::Packet(packet) => {
                    state.pcm.clear();
                    match state.decoder.decode_into(&packet, &mut state.pcm) {
                        Ok(decoded) if decoded > 0 => {
                            for (slot, sample) in out.iter_mut().zip(state.pcm.iter()) {
                                *slot += *sample * state.gain;
                            }
                            state.last.clear();
                            state.last.extend_from_slice(&state.pcm);
                        }
                        // A corrupt packet is handled exactly like a loss so a
                        // broken sender cannot produce a full-volume click.
                        _ => fade_track(&mut state.last, out, state.gain),
                    }
                }
                JitterPop::Lost => fade_track(&mut state.last, out, state.gain),
                JitterPop::Starved => {}
            }
        }
        for sample in out.iter_mut() {
            *sample = soft_clip(*sample);
        }
    }
}

/// Add the decaying tail of `last` to `out`, then forget it.
fn fade_track(last: &mut Vec<f32>, out: &mut [f32; CALL_FRAME_SAMPLES], gain: f32) {
    let mut fade = [0.0f32; CALL_FRAME_SAMPLES];
    fade_to_silence(last, &mut fade);
    for (slot, sample) in out.iter_mut().zip(fade.iter()) {
        *slot += *sample * gain;
    }
    last.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use messeger_audio_engine::{OpusEncoder, CALL_MAX_PACKET};

    const FRAME: usize = CALL_FRAME_SAMPLES;

    fn tone(frequency: f32, amplitude: f32) -> [f32; FRAME] {
        let mut frame = [0.0f32; FRAME];
        for (index, slot) in frame.iter_mut().enumerate() {
            let phase = index as f32 * std::f32::consts::TAU * frequency / 48_000.0;
            *slot = phase.sin() * amplitude;
        }
        frame
    }

    fn encode(encoder: &mut OpusEncoder, frame: &[f32; FRAME]) -> Vec<u8> {
        let mut packet = vec![0u8; CALL_MAX_PACKET];
        encoder
            .encode_into(frame, &mut packet)
            .expect("encode a 20 ms frame");
        assert!(!packet.is_empty());
        packet
    }

    /// Encode `count` frames of one tone and queue them under `track_id`.
    fn push_track(mixer: &mut Mixer, track_id: TrackKey, frequency: f32, count: u16) {
        let mut encoder = OpusEncoder::new().expect("opus encoder");
        let frame = tone(frequency, 0.4);
        for seq in 0..count {
            let packet = encode(&mut encoder, &frame);
            mixer
                .push_packet(track_id, seq, &packet)
                .expect("queue a packet");
        }
    }

    #[test]
    fn participant_gain_is_applied_before_mixing() {
        let mut mixer = Mixer::new();
        push_track(&mut mixer, 1, 220.0, 5);
        mixer.set_volume(1, 0);
        let mut out = [0.0; FRAME];
        mixer.mix_frame_20ms(&mut out);
        assert!(out.iter().all(|v| *v == 0.0));
        push_track(&mut mixer, 2, 440.0, 5);
        mixer.set_volume(2, 200);
        mixer.mix_frame_20ms(&mut out);
        mixer.mix_frame_20ms(&mut out);
        assert!(out.iter().any(|v| v.abs() > 0.5));
    }

    #[test]
    fn three_tracks_mix_without_clipping_or_nan() {
        let mut mixer = Mixer::new();
        push_track(&mut mixer, 1, 220.0, 4);
        push_track(&mut mixer, 2, 330.0, 4);
        push_track(&mut mixer, 3, 440.0, 4);
        assert_eq!(mixer.track_count(), 3);

        let mut peak = 0.0f32;
        let mut energy = 0.0f64;
        for _ in 0..4 {
            let mut out = [0.0f32; FRAME];
            mixer.mix_frame_20ms(&mut out);
            for sample in out {
                assert!(sample.is_finite(), "mixer produced a non-finite sample");
                assert!(
                    sample.abs() <= 1.0,
                    "soft_clip let {sample} outside the unit range"
                );
                peak = peak.max(sample.abs());
                energy += f64::from(sample) * f64::from(sample);
            }
        }
        assert!(peak > 0.05, "three tones must be audible, peak {peak}");
        assert!(energy > 0.0);
    }

    #[test]
    fn a_lost_packet_fades_instead_of_panicking() {
        let mut mixer = Mixer::new();
        let mut encoder = OpusEncoder::new().expect("opus encoder");
        let frame = tone(300.0, 0.5);
        for seq in [0u16, 1, 3, 4] {
            let packet = encode(&mut encoder, &frame);
            mixer.push_packet(9, seq, &packet).expect("queue");
        }
        // seq 2 is missing: the third frame must be a finite fade.
        for index in 0..4 {
            let mut out = [0.0f32; FRAME];
            mixer.mix_frame_20ms(&mut out);
            assert!(
                out.iter().all(|sample| sample.is_finite()),
                "frame {index} must stay finite after a loss"
            );
            assert!(out.iter().all(|sample| sample.abs() <= 1.0));
        }
    }

    #[test]
    fn removing_a_track_releases_it_and_leaves_silence() {
        let mut mixer = Mixer::new();
        push_track(&mut mixer, 5, 250.0, 3);
        assert!(mixer.has_track(5));
        assert!(mixer.remove_track(5));
        assert!(!mixer.remove_track(5));
        assert_eq!(mixer.track_count(), 0);

        let mut out = [1.0f32; FRAME];
        mixer.mix_frame_20ms(&mut out);
        assert!(out.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn an_empty_packet_is_rejected_but_the_decoder_is_not_leaked() {
        let mut mixer = Mixer::new();
        assert!(matches!(
            mixer.push_packet(1, 0, &[]),
            Err(MixerError::EmptyPacket)
        ));
        assert_eq!(mixer.track_count(), 0);
    }
}
