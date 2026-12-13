//! Synthesised backend for tests and for platforms without a shipped one.
//!
//! The mock produces a speech-like signal (a 220 Hz tone under a 1.5 s on/off
//! envelope plus a little broadband noise) at the canonical 48 kHz mono rate,
//! so engine-level tests exercise the real thread, the real sink and the real
//! pipeline without touching a sound card.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::{
    spawn_audio_thread, AudioBackend, AudioStream, CaptureSinkFactory, PlaybackSinkFactory,
    StreamFormat,
};
use crate::dsp::{FRAME_SAMPLES, SAMPLE_RATE};
use crate::{
    AudioDeviceInfo, AudioDevices, AudioError, BackendKind, DeviceKind, DEFAULT_DEVICE_ID,
};

/// Sampling rate and channel count of every mock device.
pub const MOCK_FORMAT: StreamFormat = StreamFormat {
    sample_rate: SAMPLE_RATE,
    channels: 1,
};

/// Number of mock input devices besides the synthetic default.
const EXTRA_INPUTS: usize = 1;
/// Number of mock output devices besides the synthetic default.
const EXTRA_OUTPUTS: usize = 1;

#[derive(Debug, Default)]
pub struct MockBackend {
    /// How many output callbacks have run, so tests can assert that playback
    /// was actually driven.
    output_frames: Arc<AtomicUsize>,
}

impl MockBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn output_frames(&self) -> usize {
        self.output_frames.load(Ordering::Relaxed)
    }
}

impl AudioBackend for MockBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Mock
    }

    fn list_devices(&self) -> Result<AudioDevices, AudioError> {
        let mut inputs = vec![AudioDeviceInfo {
            id: DEFAULT_DEVICE_ID.to_string(),
            name: "Системный микрофон".to_string(),
            is_default: true,
            kind: DeviceKind::Input,
        }];
        for index in 1..=EXTRA_INPUTS {
            inputs.push(AudioDeviceInfo {
                id: format!("mock-input-{index}"),
                name: format!("Тестовый микрофон {index}"),
                is_default: false,
                kind: DeviceKind::Input,
            });
        }
        let mut outputs = vec![AudioDeviceInfo {
            id: DEFAULT_DEVICE_ID.to_string(),
            name: "Системные динамики".to_string(),
            is_default: true,
            kind: DeviceKind::Output,
        }];
        for index in 1..=EXTRA_OUTPUTS {
            outputs.push(AudioDeviceInfo {
                id: format!("mock-output-{index}"),
                name: format!("Тестовые динамики {index}"),
                is_default: false,
                kind: DeviceKind::Output,
            });
        }
        Ok(AudioDevices {
            inputs,
            outputs,
            backend: BackendKind::Mock,
        })
    }

    fn open_input(
        &self,
        _device_id: &str,
        sink: CaptureSinkFactory,
    ) -> Result<AudioStream, AudioError> {
        spawn_audio_thread("svyaz-mock-capture", move |shared, ready| {
            let mut sink = sink(MOCK_FORMAT);
            let mut generator = MockSignal::default();
            let mut chunk = [0.0f32; FRAME_SAMPLES];
            ready.send(Ok(())).ok();
            while !shared.stop_requested() {
                generator.fill(&mut chunk);
                sink(&chunk);
                std::thread::park_timeout(Duration::from_millis(10));
            }
        })
    }

    fn open_output(
        &self,
        _device_id: &str,
        fill: PlaybackSinkFactory,
    ) -> Result<AudioStream, AudioError> {
        let frames = Arc::clone(&self.output_frames);
        spawn_audio_thread("svyaz-mock-playback", move |shared, ready| {
            let mut fill = fill(MOCK_FORMAT);
            let mut buffer = [0.0f32; FRAME_SAMPLES];
            ready.send(Ok(())).ok();
            while !shared.stop_requested() {
                buffer.fill(0.0);
                fill(&mut buffer);
                frames.fetch_add(1, Ordering::Relaxed);
                std::thread::park_timeout(Duration::from_millis(10));
            }
        })
    }
}

/// Tone + noise generator shared by the mock input.
#[derive(Debug, Default)]
struct MockSignal {
    phase: f32,
    noise: u32,
    frame: u64,
}

impl MockSignal {
    fn fill(&mut self, out: &mut [f32]) {
        // A 1.5 s speech burst followed by 0.7 s of "silence" (noise only), so
        // VAD and the level meter both visibly move.
        let period = SAMPLE_RATE as u64 * 22 / 10;
        for slot in out.iter_mut() {
            let position = self.frame % period;
            let speaking = position < SAMPLE_RATE as u64 * 15 / 10;
            self.frame += 1;
            self.phase += std::f32::consts::TAU * 220.0 / SAMPLE_RATE as f32;
            if self.phase >= std::f32::consts::TAU {
                self.phase -= std::f32::consts::TAU;
            }
            self.noise = self
                .noise
                .wrapping_mul(1_664_525)
                .wrapping_add(1_013_904_223);
            let noise = ((self.noise >> 8) as f32 / 8_388_608.0) - 1.0;
            let tone = self.phase.sin() * 0.25;
            *slot = if speaking {
                tone + noise * 0.03
            } else {
                noise * 0.02
            };
        }
    }
}
