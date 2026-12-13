//! Codec boundary: Opus and the PCM references.
//!
//! Opus is lossy, so the round-trip asserts fidelity (energy and correlation),
//! not byte equality. `Pcm16Passthrough` is the exact reference.

use messeger_audio_engine::{
    default_codec, AudioCodec, OpusCodec, Pcm16Passthrough, FRAME_SAMPLES,
};

fn tone(frames: usize, hz: f32, amplitude: f32) -> Vec<[f32; FRAME_SAMPLES]> {
    let mut phase = 0.0f32;
    let mut out = Vec::with_capacity(frames);
    for _ in 0..frames {
        let mut frame = [0.0f32; FRAME_SAMPLES];
        for slot in frame.iter_mut() {
            *slot = phase.sin() * amplitude;
            phase += std::f32::consts::TAU * hz / 48_000.0;
            if phase >= std::f32::consts::TAU {
                phase -= std::f32::consts::TAU;
            }
        }
        out.push(frame);
    }
    out
}

fn correlate(left: &[f32], right: &[f32]) -> f32 {
    let mut dot = 0.0;
    let mut left_energy = 0.0;
    let mut right_energy = 0.0;
    for index in 0..left.len().min(right.len()) {
        dot += left[index] * right[index];
        left_energy += left[index] * left[index];
        right_energy += right[index] * right[index];
    }
    if left_energy <= f32::EPSILON || right_energy <= f32::EPSILON {
        return 0.0;
    }
    dot / (left_energy.sqrt() * right_energy.sqrt())
}

/// Opus has a constant encoder lookahead (≈6.5 ms at 48 kHz), so the decoder
/// output is delayed relative to the input. Compare at the best lag instead of
/// pretending the codec is zero-latency.
fn best_lag_correlation(original: &[f32], decoded: &[f32], max_lag: usize) -> f32 {
    let mut best = 0.0f32;
    for lag in 0..=max_lag.min(original.len().saturating_sub(1)) {
        let score = correlate(&original[..original.len() - lag], &decoded[lag..]);
        if score > best {
            best = score;
        }
    }
    best
}

#[test]
fn default_codec_is_opus() {
    let codec = default_codec();
    assert_eq!(codec.name(), "opus");
    assert!(!OpusCodec::version().is_empty());
}

#[test]
fn pcm16_round_trip_is_sample_exact_within_quantization() {
    let mut codec = Pcm16Passthrough::new();
    let mut packet = Vec::new();
    let mut decoded = [0.0f32; FRAME_SAMPLES];
    for frame in tone(2, 440.0, 0.4) {
        codec.encode(&frame, &mut packet).expect("encode");
        assert_eq!(packet.len(), FRAME_SAMPLES * 2);
        let written = codec.decode(&packet, &mut decoded).expect("decode");
        assert_eq!(written, FRAME_SAMPLES);
        for index in 0..FRAME_SAMPLES {
            assert!(
                (decoded[index] - frame[index]).abs() <= 1.5 / 32_767.0,
                "sample {index}: {} vs {}",
                decoded[index],
                frame[index]
            );
        }
    }

    // A truncated packet decodes what it has and zero-fills the rest.
    let written = codec.decode(&packet[..100], &mut decoded).expect("decode");
    assert_eq!(written, 50);
    assert!(decoded[50..].iter().all(|sample| *sample == 0.0));
}

#[test]
fn opus_round_trip_keeps_a_10ms_frame() {
    let mut codec = OpusCodec::new().expect("Opus initialises");
    let frame = tone(1, 440.0, 0.3).remove(0);
    let mut packet = Vec::new();
    codec.encode(&frame, &mut packet).expect("encode");
    assert!(!packet.is_empty());
    assert!(packet.len() < FRAME_SAMPLES * 2, "Opus compresses");

    let mut decoded = [0.0f32; FRAME_SAMPLES];
    let written = codec.decode(&packet, &mut decoded).expect("decode");
    assert_eq!(written, FRAME_SAMPLES);
    assert!(
        decoded
            .iter()
            .all(|sample| sample.is_finite() && sample.abs() <= 1.0),
        "lossy output stays bounded"
    );
}

#[test]
fn opus_round_trip_of_a_960_sample_batch_keeps_the_waveform() {
    // 960 samples is 20 ms: two 10 ms packets. Compare at the codec's own
    // lookahead instead of pretending the decoder is latency-free.
    let mut codec = OpusCodec::new().expect("Opus initialises");
    let frames = tone(6, 330.0, 0.3);
    let mut original = Vec::new();
    let mut decoded_all = Vec::new();
    for frame in &frames {
        let mut packet = Vec::new();
        codec.encode(frame, &mut packet).expect("encode");
        assert!(!packet.is_empty());
        let mut decoded = [0.0f32; FRAME_SAMPLES];
        let written = codec.decode(&packet, &mut decoded).expect("decode");
        assert_eq!(written, FRAME_SAMPLES);
        original.extend_from_slice(frame);
        decoded_all.extend_from_slice(&decoded);
    }
    assert_eq!(original.len(), 960 * 3);

    let score = best_lag_correlation(&original, &decoded_all, 700);
    assert!(
        score > 0.9,
        "330 Hz survives the VOIP profile and the frame boundary: r={score}"
    );
    let original_rms = (original.iter().map(|v| v * v).sum::<f32>() / original.len() as f32).sqrt();
    let decoded_rms =
        (decoded_all.iter().map(|v| v * v).sum::<f32>() / decoded_all.len() as f32).sqrt();
    assert!(
        (decoded_rms / original_rms - 1.0).abs() < 0.3,
        "level kept: {decoded_rms} vs {original_rms}"
    );
}

#[test]
fn opus_reports_an_empty_packet_instead_of_panicking() {
    let mut codec = OpusCodec::new().expect("Opus initialises");
    let mut decoded = [0.0f32; FRAME_SAMPLES];
    assert!(codec.decode(&[], &mut decoded).is_err());
    // A garbage packet must be an error, not a crash or a panic.
    assert!(codec.decode(&[0xFF; 8], &mut decoded).is_err());
}
