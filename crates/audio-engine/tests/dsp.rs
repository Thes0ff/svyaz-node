//! DSP contract: denoising, bypass, resampling, downmix and framing.
//!
//! These tests use the real `nnnoiseless` neural filter, not a stub. RNNoise
//! adapts over the first frames, so every measurement skips the warm-up window
//! and looks at the steady-state tail.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use messeger_audio_engine::dsp::{
    downmix_to_mono, energy_vad, frame_peak, frame_rms, soft_clip, Framer, LinearResampler,
    SOFT_CLIP_KNEE,
};
use messeger_audio_engine::{VoicePipeline, FRAME_SAMPLES, SAMPLE_RATE};

/// Small deterministic LCG so the tests never depend on `rand`.
struct Noise {
    state: u32,
}

impl Noise {
    fn new(seed: u32) -> Self {
        Self { state: seed }
    }

    fn next(&mut self) -> f32 {
        self.state = self
            .state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        ((self.state >> 8) as f32 / 8_388_608.0) - 1.0
    }

    fn frame(&mut self) -> [f32; FRAME_SAMPLES] {
        let mut frame = [0.0f32; FRAME_SAMPLES];
        for slot in frame.iter_mut() {
            *slot = self.next() * 0.08;
        }
        frame
    }
}

fn sine_frame(amplitude: f32, hz: f32, phase: &mut f32) -> [f32; FRAME_SAMPLES] {
    let mut frame = [0.0f32; FRAME_SAMPLES];
    for slot in frame.iter_mut() {
        *slot = phase.sin() * amplitude;
        *phase += std::f32::consts::TAU * hz / SAMPLE_RATE as f32;
        if *phase >= std::f32::consts::TAU {
            *phase -= std::f32::consts::TAU;
        }
    }
    frame
}

fn mean_rms(frames: &[[f32; FRAME_SAMPLES]]) -> f32 {
    if frames.is_empty() {
        return 0.0;
    }
    frames.iter().map(|frame| frame_rms(frame)).sum::<f32>() / frames.len() as f32
}

#[test]
fn denoiser_suppresses_steady_noise_and_stays_finite() {
    let noise_flag = Arc::new(AtomicBool::new(true));
    let mut pipeline = VoicePipeline::new(SAMPLE_RATE, 1, Arc::clone(&noise_flag));
    let mut generator = Noise::new(0x5EED_1234);
    let mut frames = Vec::new();

    // RNNoise learns the noise floor from the first seconds; measure the
    // steady state so the assertion is not confused by the warm-up frames.
    let mut tail = Vec::new();
    for index in 0..800 {
        let frame = generator.frame();
        pipeline.process(&frame, &mut frames);
        assert!(frames.iter().flatten().all(|sample| sample.is_finite()));
        if index >= 600 {
            tail.extend(frames.iter().copied());
        }
    }

    let bypass_flag = Arc::new(AtomicBool::new(false));
    let mut bypass = VoicePipeline::new(SAMPLE_RATE, 1, Arc::clone(&bypass_flag));
    let mut generator = Noise::new(0x5EED_1234);
    let mut raw_tail = Vec::new();
    for index in 0..800 {
        let frame = generator.frame();
        bypass.process(&frame, &mut frames);
        if index >= 600 {
            raw_tail.extend(frames.iter().copied());
        }
    }

    let denoised = mean_rms(&tail);
    let raw = mean_rms(&raw_tail);
    assert!(denoised.is_finite() && raw.is_finite());
    assert!(
        denoised < raw * 0.6,
        "RNNoise should drop the noise floor: denoised={denoised:.4} raw={raw:.4}"
    );
    assert!(
        tail.iter().flatten().all(|sample| sample.abs() <= 1.0),
        "denoised output must stay inside [-1, 1]"
    );
}

#[test]
fn bypass_keeps_the_signal_and_reports_energy_vad() {
    let noise = Arc::new(AtomicBool::new(false));
    let mut pipeline = VoicePipeline::new(SAMPLE_RATE, 1, noise);
    let mut phase = 0.0f32;
    let mut frames = Vec::new();
    let mut stats = Default::default();
    for _ in 0..20 {
        let frame = sine_frame(0.5, 1_000.0, &mut phase);
        stats = pipeline.process(&frame, &mut frames);
        assert_eq!(frames.len(), 1);
    }

    let expected = 0.5 / std::f32::consts::SQRT_2;
    assert!(
        (stats.rms - expected).abs() < 0.02,
        "bypass keeps a 1 kHz tone: rms={} expected≈{expected}",
        stats.rms
    );
    assert!(stats.peak <= 0.52);
    assert!(
        stats.vad > 0.9,
        "clear speech-level energy must read as speech: {}",
        stats.vad
    );
}

#[test]
fn no_nan_no_infinity_and_no_hard_clipping_ever_leave_the_pipeline() {
    for denoise in [true, false] {
        let noise = Arc::new(AtomicBool::new(denoise));
        let mut pipeline = VoicePipeline::new(44_100, 2, noise);
        let mut frames = Vec::new();
        let mut phase = 0.0f32;

        let mut loud = Vec::new();
        for _ in 0..4 {
            let frame = sine_frame(4.0, 440.0, &mut phase);
            loud.extend_from_slice(&frame);
            loud.extend_from_slice(&frame);
        }
        pipeline.process(&loud, &mut frames);

        let mut broken = Vec::new();
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.5, -1.5] {
            broken.extend_from_slice(&[value, value]);
        }
        for _ in 0..200 {
            broken.extend_from_slice(&[0.2, 0.2]);
        }
        pipeline.process(&broken, &mut frames);

        let mut all = Vec::new();
        all.extend(frames.iter().flatten().copied());
        pipeline.flush(&mut frames);
        all.extend(frames.iter().flatten().copied());

        assert!(!all.is_empty());
        assert!(
            all.iter()
                .all(|sample| sample.is_finite() && *sample >= -1.0 && *sample <= 1.0),
            "pipeline output must be finite and bounded (denoise={denoise})"
        );
    }
}

#[test]
fn soft_clip_is_identity_below_the_knee_and_saturates_above() {
    assert!((soft_clip(0.4) - 0.4).abs() < f32::EPSILON);
    assert!((soft_clip(-SOFT_CLIP_KNEE) + SOFT_CLIP_KNEE).abs() < f32::EPSILON);
    for sample in [0.9, 1.0, 3.0, -2.5, f32::INFINITY, f32::NAN] {
        let output = soft_clip(sample);
        assert!(output.is_finite());
        assert!(output.abs() <= 1.0);
    }
    assert!(soft_clip(1.0) > 0.9 && soft_clip(1.0) < 1.0);
}

#[test]
fn energy_vad_maps_quiet_rooms_to_silence_and_speech_to_one() {
    assert_eq!(energy_vad(0.0), 0.0);
    assert_eq!(energy_vad(1e-6), 0.0);
    assert!(energy_vad(0.5) > 0.99);
    assert!(energy_vad(0.01).is_finite());
    assert!(!energy_vad(f32::NAN).is_nan());
}

#[test]
fn resampler_converts_44k1_to_48k_without_dropping_the_rate() {
    let mut resampler = LinearResampler::for_rates(44_100, SAMPLE_RATE).expect("44.1 → 48");
    assert!((resampler.ratio() - 48_000.0 / 44_100.0).abs() < 1e-9);

    let mut phase = 0.0f32;
    let mut input = Vec::new();
    while input.len() < 44_100 {
        input.push(phase.sin() * 0.5);
        phase += std::f32::consts::TAU * 440.0 / 44_100.0;
        if phase >= std::f32::consts::TAU {
            phase -= std::f32::consts::TAU;
        }
    }
    input.truncate(44_100);
    let mut output = Vec::new();
    for chunk in input.chunks(441) {
        resampler.process(chunk, &mut output);
    }

    assert!(
        (output.len() as i64 - 48_000).abs() <= 2,
        "one second at 44.1 kHz becomes one second at 48 kHz: {}",
        output.len()
    );
    let zero_crossings = output
        .windows(2)
        .filter(|pair| (pair[0] <= 0.0) != (pair[1] <= 0.0))
        .count();
    assert!(
        (860..=900).contains(&zero_crossings),
        "440 Hz must stay 440 Hz: {zero_crossings} crossings"
    );
}

#[test]
fn resampler_converts_48k_to_44k1_and_skips_equal_rates() {
    let mut resampler = LinearResampler::for_rates(SAMPLE_RATE, 44_100).expect("48 → 44.1");
    let input = vec![0.1f32; 48_000];
    let mut output = Vec::new();
    for chunk in input.chunks(480) {
        resampler.process(chunk, &mut output);
    }
    assert!(
        (output.len() as i64 - 44_100).abs() <= 2,
        "48 kHz → 44.1 kHz count: {}",
        output.len()
    );
    assert!(LinearResampler::for_rates(48_000, 48_000).is_none());
    assert!(LinearResampler::for_rates(0, 48_000).is_none());
}

#[test]
fn downmix_averages_channels_and_discards_non_finite_samples() {
    let mut mono = Vec::new();
    downmix_to_mono(&[0.5, -0.5, 0.2, 0.2], 2, &mut mono);
    assert_eq!(mono, vec![0.0, 0.2]);

    downmix_to_mono(&[f32::NAN, 0.4, 0.6, f32::INFINITY], 2, &mut mono);
    assert_eq!(mono, vec![0.2, 0.3]);

    downmix_to_mono(&[0.1, f32::NAN, -0.1], 1, &mut mono);
    assert_eq!(mono, vec![0.1, 0.0, -0.1]);

    downmix_to_mono(&[1.0, 2.0], 0, &mut mono);
    assert!(mono.is_empty());
}

#[test]
fn framer_accumulates_128_512_and_1024_sample_chunks_into_480_frames() {
    for chunk in [128usize, 512, 1024] {
        let mut framer = Framer::new();
        let total = chunk * 10;
        let input: Vec<f32> = (0..total)
            .map(|index| index as f32 / total as f32)
            .collect();
        for block in input.chunks(chunk) {
            framer.push(block);
        }
        let mut frames = 0;
        while framer.pop_frame().is_some() {
            frames += 1;
        }
        assert_eq!(frames, total / FRAME_SAMPLES, "chunk {chunk}");
        assert_eq!(framer.buffered(), total % FRAME_SAMPLES, "chunk {chunk}");
    }
}

#[test]
fn framer_flush_fades_a_partial_tail_instead_of_clicking() {
    let mut framer = Framer::new();
    framer.push(&[0.5f32; 200]);
    assert!(framer.pop_frame().is_none());
    let frame = framer.flush_faded().expect("a partial frame is flushed");
    assert!(frame[..100].iter().all(|sample| *sample == 0.5));
    assert!(frame[200..].iter().all(|sample| *sample == 0.0));
    assert!(frame[199].abs() < 0.01, "the tail fades to silence");
    assert!(framer.flush_faded().is_none(), "flush drains the buffer");

    framer.push(&[0.0f32; FRAME_SAMPLES]);
    assert_eq!(framer.pop_frame(), Some([0.0; FRAME_SAMPLES]));
    assert!(framer.flush_faded().is_none());
}

#[test]
fn peak_and_rms_helpers_are_nan_safe() {
    assert_eq!(frame_peak(&[0.1, -0.8, 0.2]), 0.8);
    assert_eq!(frame_peak(&[f32::NAN, f32::INFINITY, -2.0]), 1.0);
    assert_eq!(frame_rms(&[]), 0.0);
    let rms = frame_rms(&[0.5, -0.5, 0.5, -0.5]);
    assert!((rms - 0.5).abs() < 1e-6);
}
