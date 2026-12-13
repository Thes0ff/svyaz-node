//! Voice DSP: native capture callbacks in, canonical voice frames out.
//!
//! Everything downstream of the microphone (the 1-on-1 and group call stack in
//! stage 3B, the mic test, the Opus encoder) speaks exactly one format:
//!
//! * mono,
//! * 48 kHz,
//! * `f32` samples in `[-1.0, 1.0]`,
//! * frames of exactly [`FRAME_SAMPLES`] (10 ms).
//!
//! Device formats are whatever the OS offers — 44.1 kHz stereo on a Windows
//! headset, 48 kHz mono on Android, 16-bit or 32-bit float depending on the
//! driver. [`VoicePipeline`] absorbs all of that.
//!
//! Denoising runs RNNoise ([`nnnoiseless`], a pure-Rust port) and can be
//! switched while audio is flowing: the flag is an [`AtomicBool`] read once per
//! frame, so the settings toggle never touches the audio thread's lock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Canonical pipeline sample rate.
pub const SAMPLE_RATE: u32 = 48_000;
/// Canonical frame length: 10 ms at [`SAMPLE_RATE`].
pub const FRAME_SAMPLES: usize = 480;
/// High-pass corner. Removes the DC offset and the sub-voice rumble that make
/// RNNoise and the Opus encoder work on garbage.
pub const HIGH_PASS_HZ: f32 = 80.0;
/// Fade-out length used when the capture stream ends mid-frame: 2 ms is enough
/// to avoid a click without eating a noticeable part of the frame.
pub const FADE_OUT_SAMPLES: usize = 96;
/// Above this amplitude the soft clipper bends the signal towards ±1 instead of
/// letting a hard clip produce broadband harmonics.
pub const SOFT_CLIP_KNEE: f32 = 0.85;

/// A canonical 10 ms voice frame.
pub type VoiceFrame = [f32; FRAME_SAMPLES];

/// Aggregated levels of the frames produced by one [`VoicePipeline::process`]
/// call. All values are linear and NaN-free.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameStats {
    /// Loudest frame RMS in `[0, 1]`.
    pub rms: f32,
    /// Loudest frame peak in `[0, 1]`.
    pub peak: f32,
    /// Highest speech probability in `[0, 1]`.
    pub vad: f32,
}

impl FrameStats {
    /// Element-wise maximum: a single loud frame inside a quiet batch must
    /// still show up on the meter.
    pub fn combine(self, other: Self) -> Self {
        Self {
            rms: self.rms.max(other.rms),
            peak: self.peak.max(other.peak),
            vad: self.vad.max(other.vad),
        }
    }

    pub fn is_silent(&self) -> bool {
        self.peak <= f32::EPSILON
    }
}

/// Average interleaved channels down to mono.
///
/// Non-finite samples (a driver glitch, a disconnected USB interface reporting
/// `NaN`) are replaced with silence here so they can never reach the encoder.
pub fn downmix_to_mono(input: &[f32], channels: usize, out: &mut Vec<f32>) {
    out.clear();
    if channels == 0 {
        return;
    }
    if channels == 1 {
        out.reserve(input.len());
        for &sample in input {
            out.push(if sample.is_finite() { sample } else { 0.0 });
        }
        return;
    }
    out.reserve(input.len() / channels);
    let scale = 1.0 / channels as f32;
    for frame in input.chunks_exact(channels) {
        let mut sum = 0.0;
        for &sample in frame {
            if sample.is_finite() {
                sum += sample;
            }
        }
        out.push(sum * scale);
    }
}

/// Stream resampler with a linear kernel and a one-sample history.
///
/// Linear interpolation is deliberate: voice codecs band-limit at 20 kHz anyway
/// and the alternative (polyphase sinc) is a lot of DSP for a 8.8 % ratio. The
/// state is carried between callbacks, so a stream that arrives in uneven
/// chunks resamples seamlessly.
#[derive(Debug, Clone)]
pub struct LinearResampler {
    step: f64,
    position: f64,
    previous: f32,
}

impl LinearResampler {
    /// `None` when no conversion is needed, so the pipeline can skip the copy.
    pub fn for_rates(from: u32, to: u32) -> Option<Self> {
        if from == 0 || to == 0 || from == to {
            return None;
        }
        Some(Self {
            step: f64::from(from) / f64::from(to),
            position: 1.0,
            previous: 0.0,
        })
    }

    pub fn ratio(&self) -> f64 {
        1.0 / self.step
    }

    /// Append the resampled stream to `out`. The tail of the input that has no
    /// right-hand neighbour yet is carried into the next call.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let len = input.len();
        if len == 0 {
            return;
        }
        out.reserve(((len as f64) / self.step).ceil() as usize + 1);
        loop {
            let index = self.position.floor();
            if index + 1.0 > len as f64 {
                break;
            }
            let index = index as usize;
            let fraction = (self.position - index as f64) as f32;
            let left = if index == 0 {
                self.previous
            } else {
                input[index - 1]
            };
            let right = input[index];
            out.push(left + (right - left) * fraction);
            self.position += self.step;
        }
        self.position -= len as f64;
        if self.position < 0.0 {
            self.position = 0.0;
        }
        self.previous = input[len - 1];
    }
}

/// Second-order Butterworth high-pass (RBJ biquad, direct form I in `f64`).
///
/// The pole pair sits ~1e-5 away from DC at a 48 kHz rate, which is where `f32`
/// accumulator noise starts to matter, so the state is kept in `f64`.
#[derive(Debug, Clone)]
pub struct HighPass {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl HighPass {
    pub fn new(sample_rate: f32, cutoff_hz: f32) -> Self {
        let sample_rate = if sample_rate > 0.0 {
            sample_rate
        } else {
            SAMPLE_RATE as f32
        };
        let cutoff = cutoff_hz.clamp(1.0, sample_rate / 4.0);
        let w0 = std::f64::consts::TAU * f64::from(cutoff) / f64::from(sample_rate);
        let cos = w0.cos();
        let alpha = w0.sin() / std::f64::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 + cos) / 2.0 / a0,
            b1: -(1.0 + cos) / a0,
            b2: (1.0 + cos) / 2.0 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    pub fn process(&mut self, buffer: &mut [f32]) {
        for sample in buffer.iter_mut() {
            let x0 = f64::from(*sample);
            let y0 = self.b0 * x0 + self.b1 * self.x1 + self.b2 * self.x2
                - self.a1 * self.y1
                - self.a2 * self.y2;
            self.x2 = self.x1;
            self.x1 = x0;
            self.y2 = self.y1;
            self.y1 = y0;
            *sample = y0 as f32;
        }
    }
}

/// Smooth saturating limiter. Identity below [`SOFT_CLIP_KNEE`], `tanh`-shaped
/// above it, so the output is always inside `(-1, 1)` and never produces the
/// harmonics a hard clip would.
#[inline]
pub fn soft_clip(sample: f32) -> f32 {
    if !sample.is_finite() {
        return 0.0;
    }
    let magnitude = sample.abs();
    if magnitude <= SOFT_CLIP_KNEE {
        return sample;
    }
    let span = 1.0 - SOFT_CLIP_KNEE;
    let bent = SOFT_CLIP_KNEE + span * ((magnitude - SOFT_CLIP_KNEE) / span).tanh();
    (bent.min(1.0)).copysign(sample)
}

/// Accumulates arbitrary chunk sizes and pops exact [`FRAME_SAMPLES`] frames.
#[derive(Debug, Default)]
pub struct Framer {
    pending: VecDeque<f32>,
}

impl Framer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn buffered(&self) -> usize {
        self.pending.len()
    }

    pub fn push(&mut self, samples: &[f32]) {
        self.pending.extend(samples.iter().copied());
    }

    /// Pop one full frame, or `None` when fewer than 480 samples are buffered.
    pub fn pop_frame(&mut self) -> Option<VoiceFrame> {
        if self.pending.len() < FRAME_SAMPLES {
            return None;
        }
        let mut frame = [0.0f32; FRAME_SAMPLES];
        for slot in frame.iter_mut() {
            *slot = self.pending.pop_front().unwrap_or(0.0);
        }
        Some(frame)
    }

    /// Turn the buffered tail into a final frame: the last samples fade to
    /// silence and the rest is zero padding. Used when a capture stream stops
    /// mid-frame — sending the raw partial frame would click.
    pub fn flush_faded(&mut self) -> Option<VoiceFrame> {
        let len = self.pending.len();
        if len == 0 {
            return None;
        }
        let fade = len.min(FADE_OUT_SAMPLES);
        let mut frame = [0.0f32; FRAME_SAMPLES];
        for (index, slot) in frame.iter_mut().take(len).enumerate() {
            let value = self.pending.pop_front().unwrap_or(0.0);
            let tail = index + fade >= len;
            *slot = if tail {
                let remaining = (len - index) as f32 / fade as f32;
                value * remaining.clamp(0.0, 1.0)
            } else {
                value
            };
        }
        self.pending.clear();
        Some(frame)
    }
}

/// RNNoise wrapper. `nnnoiseless` works on 16-bit-scaled `f32` (the C library's
/// convention), while the pipeline speaks `[-1, 1]`; the conversion is the only
/// thing this type exists for, plus keeping the neural state across frames.
pub struct Denoiser {
    state: Box<nnnoiseless::DenoiseState<'static>>,
    scaled: Vec<f32>,
    clean: Vec<f32>,
}

impl std::fmt::Debug for Denoiser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Denoiser").finish_non_exhaustive()
    }
}

impl Default for Denoiser {
    fn default() -> Self {
        Self::new()
    }
}

impl Denoiser {
    pub fn new() -> Self {
        Self {
            state: nnnoiseless::DenoiseState::new(),
            scaled: vec![0.0; FRAME_SAMPLES],
            clean: vec![0.0; FRAME_SAMPLES],
        }
    }

    /// Denoise `frame` in place and return the speech probability reported by
    /// RNNoise's own VAD.
    fn run(&mut self, frame: &mut VoiceFrame) -> f32 {
        for (slot, sample) in self.scaled.iter_mut().zip(frame.iter()) {
            *slot = sample.clamp(-1.0, 1.0) * 32_767.0;
        }
        let vad = self.state.process_frame(&mut self.clean, &self.scaled);
        for (slot, sample) in frame.iter_mut().zip(self.clean.iter()) {
            *slot = (sample / 32_767.0).clamp(-1.0, 1.0);
        }
        if vad.is_finite() {
            vad.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Energy-based speech probability for the denoiser-off path.
///
/// RNNoise's VAD is unavailable when the filter is bypassed, but the mic test
/// still has to show whether the user is talking, so the level is mapped onto a
/// smoothstep between a quiet room (-55 dBFS) and clear speech (-35 dBFS).
pub fn energy_vad(rms: f32) -> f32 {
    if !rms.is_finite() || rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.max(1e-9).log10();
    let t = ((db + 55.0) / 20.0).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Root-mean-square amplitude of a slice, NaN-safe and clamped to `[0, 1]`.
pub fn frame_rms(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let mut sum = 0.0f64;
    for &sample in frame {
        let magnitude = if sample.is_finite() {
            sample.abs()
        } else {
            0.0
        };
        sum += f64::from(magnitude) * f64::from(magnitude);
    }
    ((sum / frame.len() as f64).sqrt() as f32).clamp(0.0, 1.0)
}

/// Largest absolute sample of a slice, NaN-safe.
pub fn frame_peak(frame: &[f32]) -> f32 {
    frame
        .iter()
        .fold(0.0f32, |peak, &sample| {
            let magnitude = if sample.is_finite() {
                sample.abs()
            } else {
                0.0
            };
            peak.max(magnitude)
        })
        .clamp(0.0, 1.0)
}

/// RMS + decaying peak hold, measured once per frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct LevelMeter {
    peak_hold: f32,
}

impl LevelMeter {
    /// Peak decay per frame: ~13 % at 100 frames/s, so a transient stays
    /// visible for roughly 5 frames without the bar pumping.
    const PEAK_DECAY: f32 = 0.87;

    pub fn measure(&mut self, frame: &[f32]) -> (f32, f32) {
        let peak = frame_peak(frame);
        self.peak_hold = peak.max(self.peak_hold * Self::PEAK_DECAY);
        (frame_rms(frame), self.peak_hold.clamp(0.0, 1.0))
    }

    pub fn reset(&mut self) {
        self.peak_hold = 0.0;
    }
}

/// The whole capture-side chain.
pub struct VoicePipeline {
    native_rate: u32,
    channels: usize,
    resampler: Option<LinearResampler>,
    downmixed: Vec<f32>,
    resampled: Vec<f32>,
    framer: Framer,
    high_pass: HighPass,
    denoiser: Denoiser,
    meter: LevelMeter,
    noise: Arc<AtomicBool>,
}

impl std::fmt::Debug for VoicePipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoicePipeline")
            .field("native_rate", &self.native_rate)
            .field("channels", &self.channels)
            .finish_non_exhaustive()
    }
}

impl VoicePipeline {
    /// `noise` is shared with the settings controller; the audio thread only
    /// reads it with `Relaxed`, so flipping it costs nothing.
    pub fn new(native_rate: u32, channels: usize, noise: Arc<AtomicBool>) -> Self {
        let native_rate = if native_rate == 0 {
            SAMPLE_RATE
        } else {
            native_rate
        };
        let channels = channels.max(1);
        Self {
            native_rate,
            channels,
            resampler: LinearResampler::for_rates(native_rate, SAMPLE_RATE),
            downmixed: Vec::new(),
            resampled: Vec::new(),
            framer: Framer::new(),
            high_pass: HighPass::new(SAMPLE_RATE as f32, HIGH_PASS_HZ),
            denoiser: Denoiser::new(),
            meter: LevelMeter::default(),
            noise,
        }
    }

    pub fn native_rate(&self) -> u32 {
        self.native_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn noise_shared(&self) -> &Arc<AtomicBool> {
        &self.noise
    }

    pub fn denoising(&self) -> bool {
        self.noise.load(Ordering::Relaxed)
    }

    /// Run a block of interleaved native samples through the chain.
    ///
    /// `frames` is cleared and then filled with whole 10 ms frames; the stats
    /// describe those frames. A block that does not complete a frame yields no
    /// frames and silent stats.
    pub fn process(&mut self, interleaved: &[f32], frames: &mut Vec<VoiceFrame>) -> FrameStats {
        frames.clear();
        downmix_to_mono(interleaved, self.channels, &mut self.downmixed);

        let mono: &[f32] = match self.resampler.as_mut() {
            Some(resampler) => {
                self.resampled.clear();
                resampler.process(&self.downmixed, &mut self.resampled);
                &self.resampled
            }
            None => &self.downmixed,
        };

        self.framer.push(mono);
        let denoise = self.denoising();
        let mut stats = FrameStats::default();
        while let Some(mut frame) = self.framer.pop_frame() {
            stats = stats.combine(self.finish_frame(&mut frame, denoise));
            frames.push(frame);
        }
        stats
    }

    /// Flush a partially filled frame so a stopping stream ends cleanly.
    pub fn flush(&mut self, frames: &mut Vec<VoiceFrame>) -> FrameStats {
        frames.clear();
        let denoise = self.denoising();
        let mut stats = FrameStats::default();
        if let Some(mut frame) = self.framer.flush_faded() {
            stats = stats.combine(self.finish_frame(&mut frame, denoise));
            frames.push(frame);
        }
        stats
    }

    fn finish_frame(&mut self, frame: &mut VoiceFrame, denoise: bool) -> FrameStats {
        self.high_pass.process(frame);
        // VAD runs on the high-passed signal: RNNoise has its own detector, and
        // the bypass path maps the raw level onto the same 0..1 scale.
        let vad = if denoise {
            self.denoiser.run(frame)
        } else {
            energy_vad(frame_rms(frame))
        };
        for sample in frame.iter_mut() {
            *sample = soft_clip(*sample);
        }
        let (rms, peak) = self.meter.measure(frame);
        FrameStats { rms, peak, vad }
    }
}
