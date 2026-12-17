//! Thread-safe audio controller.
//!
//! [`AudioEngine`] is the only audio type the shell touches. It owns the
//! backend, the persisted preferences and at most one running microphone test.
//! The audio threads never see this struct: they own their pipeline, their
//! loopback queue and a small `Arc<AtomicBool>` mirror of the denoise setting,
//! so toggling noise suppression on the settings screen never contends with a
//! capture callback and never blocks Tauri IPC.
//!
//! The microphone test is the 3A integration point: it opens the real input
//! (and, when “слышать себя” is on, the real output), reports levels at
//! [`LEVEL_INTERVAL`] and stops on request, on logout, on a call starting or
//! when the window goes away — every one of those paths calls
//! [`AudioEngine::stop_mic_test`], which flips the stop flags and joins workers
//! that are already parked.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::backend::{
    default_backend, AudioBackend, AudioStream, CaptureSinkFactory, PlaybackSinkFactory,
    StreamFormat, StreamShared,
};
use crate::codec::CALL_FRAME_SAMPLES;
use crate::dsp::{LinearResampler, VoiceFrame, VoicePipeline, FRAME_SAMPLES, SAMPLE_RATE};
use crate::{AudioDevices, AudioError, AudioLevel, AudioSettings, BackendKind, DEFAULT_DEVICE_ID};

/// How often the mic-test meter is refreshed: ~18 Hz, smooth but far below the
/// 100 Hz frame rate of the pipeline.
pub const LEVEL_INTERVAL: Duration = Duration::from_millis(55);
/// One second of canonical mono audio is enough to ride out a scheduling hiccup
/// without letting a stalled output callback accumulate unbounded memory.
const LOOPBACK_CAP: usize = SAMPLE_RATE as usize;
/// When the loopback queue runs dry, ramp the last sample to silence over 2 ms
/// instead of returning an instant zero (that click is louder than the speech).
const LOOPBACK_FADE: usize = 96;
/// How often the monitor checks whether a device disappeared.
const MONITOR_INTERVAL: Duration = Duration::from_millis(150);
/// Generic text for a stream that died without an OS error message.
const DEVICE_LOST: &str = "аудиоустройство отключено";

/// Receives level snapshots while the mic test runs. Called from the capture
/// thread, so any UI work must be queued, not done inline.
pub type LevelCallback = Arc<dyn Fn(AudioLevel) + Send + Sync + 'static>;
/// Receives a fatal backend error (USB device pulled, driver crash). Called at
/// most once per test.
pub type ErrorCallback = Arc<dyn Fn(String) + Send + Sync + 'static>;
/// Receives one encoded 20 ms Opus packet for the active call.
pub type CallPacketCallback = Arc<dyn Fn(Vec<u8>) + Send + Sync + 'static>;

/// Whether a microphone test is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MicTestState {
    Idle,
    Running,
}

/// Backend-agnostic audio controller. Cheap to construct: no device is opened
/// until [`AudioEngine::start_mic_test`].
pub struct AudioEngine {
    backend: Arc<dyn AudioBackend>,
    settings: Mutex<AudioSettings>,
    /// Mirror of `settings.noise_suppression`, read by every capture pipeline.
    noise: Arc<AtomicBool>,
    mic_test: Mutex<Option<MicTest>>,
    call_audio: Mutex<Option<CallAudio>>,
    call_generation: AtomicU64,
}

impl std::fmt::Debug for AudioEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioEngine")
            .field("backend", &self.backend.kind().as_str())
            .field("mic_test", &self.mic_test_state())
            .finish_non_exhaustive()
    }
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioEngine {
    /// Backend of the running platform (WASAPI, AAudio, or the mock).
    pub fn new() -> Self {
        Self::with_backend(default_backend())
    }

    /// Explicit backend: tests pass [`crate::MockBackend`]; the shell uses
    /// [`AudioEngine::new`].
    pub fn with_backend(backend: Arc<dyn AudioBackend>) -> Self {
        Self::with_settings(backend, AudioSettings::default())
    }

    pub fn with_settings(backend: Arc<dyn AudioBackend>, settings: AudioSettings) -> Self {
        let settings = settings.normalized();
        Self {
            backend,
            noise: Arc::new(AtomicBool::new(settings.noise_suppression)),
            settings: Mutex::new(settings),
            mic_test: Mutex::new(None),
            call_audio: Mutex::new(None),
            call_generation: AtomicU64::new(0),
        }
    }

    pub fn backend_kind(&self) -> BackendKind {
        self.backend.kind()
    }

    /// Devices of the running backend. `default` is always present, so a picker
    /// never ends up empty when the OS hides its device list.
    pub fn list_devices(&self) -> Result<AudioDevices, AudioError> {
        self.backend.list_devices()
    }

    pub fn settings(&self) -> AudioSettings {
        self.lock_settings().clone()
    }

    /// Apply new preferences. Noise suppression takes effect on the next frame;
    /// a device change restarts a running mic test on the new device and
    /// reports a failure instead of leaving a dead stream behind.
    pub fn set_settings(&self, settings: AudioSettings) -> Result<AudioSettings, AudioError> {
        let next = settings.normalized();
        let changed = {
            let mut guard = self.lock_settings();
            let changed = guard.input_device_id != next.input_device_id
                || guard.output_device_id != next.output_device_id;
            *guard = next.clone();
            changed
        };
        self.noise.store(next.noise_suppression, Ordering::Relaxed);
        if changed {
            self.restart_mic_test()?;
            self.restart_call_audio()?;
        }
        Ok(next)
    }

    pub fn mic_test_state(&self) -> MicTestState {
        let running = self
            .mic_test
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false);
        if running {
            MicTestState::Running
        } else {
            MicTestState::Idle
        }
    }

    pub fn is_mic_test_running(&self) -> bool {
        self.mic_test_state() == MicTestState::Running
    }

    /// Start the “проверить микрофон” test. Any previous test is stopped first:
    /// two capture streams on the same device fight over exclusive-mode drivers.
    pub fn start_mic_test(
        &self,
        loopback: bool,
        on_level: LevelCallback,
        on_error: ErrorCallback,
    ) -> Result<(), AudioError> {
        if self.is_call_audio_running() {
            return Err(AudioError::Busy);
        }
        self.stop_mic_test();
        let settings = self.settings();
        let mic = self.build_mic_test(loopback, on_level, on_error, &settings)?;
        let stale = {
            let mut guard = self.lock_mic_test();
            guard.replace(mic)
        };
        // A racing second start could only be replaced here; dropping the loser
        // outside the lock stops its threads without blocking other callers.
        drop(stale);
        Ok(())
    }

    /// Stop the test and join its threads. Safe to call from the window-close
    /// hook, logout and call start; calling it when idle is a no-op.
    pub fn stop_mic_test(&self) {
        let mic = {
            let mut guard = self.lock_mic_test();
            guard.take()
        };
        drop(mic);
    }

    fn restart_mic_test(&self) -> Result<(), AudioError> {
        let Some(existing) = ({
            let mut guard = self.lock_mic_test();
            guard.take()
        }) else {
            return Ok(());
        };
        let loopback = existing.loopback;
        let on_level = Arc::clone(&existing.on_level);
        let on_error = Arc::clone(&existing.on_error);
        // Stopping the old device first matters on Windows: a second stream on
        // the same headset may be refused until the first one is released.
        drop(existing);
        self.start_mic_test(loopback, on_level, on_error)
    }

    fn build_mic_test(
        &self,
        loopback: bool,
        on_level: LevelCallback,
        on_error: ErrorCallback,
        settings: &AudioSettings,
    ) -> Result<MicTest, AudioError> {
        let noise = Arc::clone(&self.noise);
        let queue = Arc::new(Mutex::new(PlaybackBuffer::default()));
        let capture_queue = loopback.then(|| Arc::clone(&queue));
        let level_callback = Arc::clone(&on_level);

        let sink: CaptureSinkFactory = Box::new(move |format: StreamFormat| {
            let mut pipeline = VoicePipeline::new(
                format.sample_rate,
                usize::from(format.channels.max(1)),
                Arc::clone(&noise),
            );
            let mut frames: Vec<VoiceFrame> = Vec::new();
            let mut last_emit = Instant::now()
                .checked_sub(LEVEL_INTERVAL)
                .unwrap_or_else(Instant::now);
            let capture_queue = capture_queue.clone();
            Box::new(move |data: &[f32]| {
                let stats = pipeline.process(data, &mut frames);
                if let Some(queue) = capture_queue.as_ref() {
                    if !frames.is_empty() {
                        if let Ok(mut buffer) = queue.lock() {
                            for frame in &frames {
                                buffer.push(frame);
                            }
                        }
                    }
                }
                if last_emit.elapsed() >= LEVEL_INTERVAL {
                    last_emit = Instant::now();
                    level_callback(AudioLevel {
                        rms: stats.rms,
                        peak: stats.peak,
                        vad: stats.vad,
                        denoised: pipeline.denoising(),
                    });
                }
            })
        });

        let input = self.backend.open_input(&settings.input_device_id, sink)?;
        let mut watched = vec![Arc::clone(input.shared())];
        let output = if loopback {
            let queue = Arc::clone(&queue);
            let fill: PlaybackSinkFactory = Box::new(move |format: StreamFormat| {
                if let Ok(mut buffer) = queue.lock() {
                    buffer.configure(format);
                }
                let queue = Arc::clone(&queue);
                Box::new(move |out: &mut [f32]| {
                    // Never block the OS callback: if the capture side is
                    // holding the queue for a microsecond, play silence.
                    let Ok(mut buffer) = queue.try_lock() else {
                        out.fill(0.0);
                        return;
                    };
                    buffer.fill(out);
                })
            });
            let stream = match self.backend.open_output(&settings.output_device_id, fill) {
                Ok(stream) => stream,
                Err(error) => {
                    // Do not leave capture running when the user asked for
                    // loopback and the speakers could not be opened.
                    drop(input);
                    return Err(error);
                }
            };
            watched.push(Arc::clone(stream.shared()));
            Some(stream)
        } else {
            None
        };

        let monitor = Monitor::spawn(watched, Arc::clone(&on_error));
        Ok(MicTest {
            input,
            output,
            monitor,
            loopback,
            on_level,
            on_error,
        })
    }

    /// Whether a call is currently holding the microphone and speakers.
    pub fn is_call_audio_running(&self) -> bool {
        self.call_audio
            .lock()
            .map(|guard| guard.is_some())
            .unwrap_or(false)
    }

    /// Start the capture/playback path of a voice call.
    ///
    /// `playback` is the queue the call session decodes incoming RTP into; the
    /// same queue is drained by the OS playback callback. The microphone test
    /// always yields: two capture streams on one device fight over exclusive
    /// mode drivers.
    pub fn start_call_audio(
        &self,
        playback: Arc<Mutex<PlaybackBuffer>>,
        on_packet: CallPacketCallback,
        on_level: LevelCallback,
        on_error: ErrorCallback,
    ) -> Result<(), AudioError> {
        self.stop_mic_test();
        // Starting a second call audio path would open the same device twice
        // and leave the first encoder/stream running; release it first.
        let (generation, old) = self.take_call_audio();
        drop(old);
        let settings = self.settings();
        let audio =
            self.build_call_audio(playback, on_packet, on_level, on_error, &settings, false)?;
        self.publish_call_audio(generation, audio);
        Ok(())
    }

    fn take_call_audio(&self) -> (u64, Option<CallAudio>) {
        let mut slot = self.lock_call_audio();
        let generation = self
            .call_generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        (generation, slot.take())
    }

    fn publish_call_audio(&self, generation: u64, audio: CallAudio) {
        // Both generation checks and updates are serialized by the slot lock.
        // Drop a cancelled stream only after releasing the lock.
        let mut slot = self.lock_call_audio();
        if self.call_generation.load(Ordering::Relaxed) == generation {
            *slot = Some(audio);
        }
    }

    /// Release the microphone and speakers. Safe from window close, logout and
    /// call teardown; a no-op when idle.
    pub fn stop_call_audio(&self) {
        drop(self.take_call_audio());
    }

    /// Mute the outgoing stream without stopping capture. While muted no Opus
    /// packet leaves the engine at all and any audio buffered for encoding is
    /// dropped, so unmuting never replays speech captured while muted.
    pub fn set_call_muted(&self, muted: bool) {
        if let Ok(guard) = self.call_audio.lock() {
            if let Some(audio) = guard.as_ref() {
                audio.muted.store(muted, Ordering::Relaxed);
            }
        }
    }

    pub fn is_call_muted(&self) -> bool {
        self.call_audio
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .as_ref()
                    .map(|audio| audio.muted.load(Ordering::Relaxed))
            })
            .unwrap_or(false)
    }

    fn restart_call_audio(&self) -> Result<(), AudioError> {
        let (generation, existing) = {
            let mut guard = self.lock_call_audio();
            (self.call_generation.load(Ordering::Relaxed), guard.take())
        };
        let Some(existing) = existing else {
            return Ok(());
        };
        let playback = Arc::clone(&existing.playback);
        let on_packet = Arc::clone(&existing.on_packet);
        let on_level = Arc::clone(&existing.on_level);
        let on_error = Arc::clone(&existing.on_error);
        let was_muted = existing.muted.load(Ordering::Relaxed);
        // Release the old device first: a second capture stream may be refused.
        drop(existing);
        let settings = self.settings();
        let audio = self.build_call_audio(
            playback, on_packet, on_level, on_error, &settings, was_muted,
        )?;
        self.publish_call_audio(generation, audio);
        Ok(())
    }

    fn build_call_audio(
        &self,
        playback: Arc<Mutex<PlaybackBuffer>>,
        on_packet: CallPacketCallback,
        on_level: LevelCallback,
        on_error: ErrorCallback,
        settings: &AudioSettings,
        was_muted: bool,
    ) -> Result<CallAudio, AudioError> {
        let noise = Arc::clone(&self.noise);
        let muted = Arc::new(AtomicBool::new(was_muted));
        let muted_for_capture = Arc::clone(&muted);
        let packet_callback = Arc::clone(&on_packet);
        let level_callback = Arc::clone(&on_level);

        let mut encoder = crate::codec::OpusEncoder::new()?;

        let sink: CaptureSinkFactory = Box::new(move |format: StreamFormat| {
            let mut pipeline = VoicePipeline::new(
                format.sample_rate,
                usize::from(format.channels.max(1)),
                Arc::clone(&noise),
            );
            let mut frames: Vec<VoiceFrame> = Vec::new();
            let mut pending: Vec<f32> = Vec::with_capacity(CALL_FRAME_SAMPLES);
            let mut packet: Vec<u8> = Vec::with_capacity(crate::codec::CALL_MAX_PACKET);
            let mut last_emit = Instant::now()
                .checked_sub(LEVEL_INTERVAL)
                .unwrap_or_else(Instant::now);
            let muted = muted_for_capture;
            let packet_callback = packet_callback;
            let level_callback = level_callback;
            Box::new(move |data: &[f32]| {
                let stats = pipeline.process(data, &mut frames);
                let muted_now = muted.load(Ordering::Relaxed);
                if muted_now {
                    // Nothing is transmitted while muted; dropping the carried
                    // samples keeps the first unmuted packet from being stale.
                    pending.clear();
                } else {
                    for frame in &frames {
                        pending.extend_from_slice(frame);
                    }
                    while pending.len() >= CALL_FRAME_SAMPLES {
                        // Encode straight from the queue and then drop the
                        // consumed prefix: no per-frame Vec allocation on the
                        // capture thread.
                        let encoded =
                            encoder.encode_into(&pending[..CALL_FRAME_SAMPLES], &mut packet);
                        if encoded.is_ok() && !packet.is_empty() {
                            packet_callback(packet.clone());
                        }
                        pending.drain(..CALL_FRAME_SAMPLES);
                    }
                }
                if last_emit.elapsed() >= LEVEL_INTERVAL {
                    last_emit = Instant::now();
                    level_callback(AudioLevel {
                        rms: if muted_now { 0.0 } else { stats.rms },
                        peak: if muted_now { 0.0 } else { stats.peak },
                        vad: if muted_now { 0.0 } else { stats.vad },
                        denoised: pipeline.denoising(),
                    });
                }
            })
        });

        let input = self.backend.open_input(&settings.input_device_id, sink)?;
        let mut watched = vec![Arc::clone(input.shared())];

        let fill_queue = Arc::clone(&playback);
        let fill: PlaybackSinkFactory = Box::new(move |format: StreamFormat| {
            if let Ok(mut buffer) = fill_queue.lock() {
                buffer.configure(format);
            }
            let queue = Arc::clone(&fill_queue);
            Box::new(move |out: &mut [f32]| {
                // Never block the OS callback: if the session is pushing a
                // packet for a microsecond, play silence.
                let Ok(mut buffer) = queue.try_lock() else {
                    out.fill(0.0);
                    return;
                };
                buffer.fill(out);
            })
        });
        let output = match self.backend.open_output(&settings.output_device_id, fill) {
            Ok(stream) => stream,
            Err(error) => {
                drop(input);
                return Err(error);
            }
        };
        watched.push(Arc::clone(output.shared()));

        let monitor = Monitor::spawn(watched, Arc::clone(&on_error));
        Ok(CallAudio {
            input,
            output,
            monitor,
            playback,
            muted,
            on_packet,
            on_level,
            on_error,
        })
    }

    fn lock_settings(&self) -> MutexGuard<'_, AudioSettings> {
        self.settings
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn lock_mic_test(&self) -> MutexGuard<'_, Option<MicTest>> {
        self.mic_test
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn lock_call_audio(&self) -> MutexGuard<'_, Option<CallAudio>> {
        self.call_audio
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

/// One running microphone test. Dropping it stops every thread it started.
struct MicTest {
    input: AudioStream,
    output: Option<AudioStream>,
    monitor: Monitor,
    loopback: bool,
    on_level: LevelCallback,
    on_error: ErrorCallback,
}

impl Drop for MicTest {
    fn drop(&mut self) {
        // Stop the monitor first so a deliberate shutdown is not reported as a
        // device failure while the streams are being torn down.
        self.monitor.stop();
        if let Some(mut output) = self.output.take() {
            output.stop();
        }
        self.input.stop();
    }
}

/// One running call audio path: capture + Opus encoder on the input thread,
/// decoded playback on the output thread. Dropping it releases both devices.
struct CallAudio {
    input: AudioStream,
    output: AudioStream,
    monitor: Monitor,
    playback: Arc<Mutex<PlaybackBuffer>>,
    muted: Arc<AtomicBool>,
    on_packet: CallPacketCallback,
    on_level: LevelCallback,
    on_error: ErrorCallback,
}

#[test]
fn wave3d_stop_cancels_reopen() {
    let engine = AudioEngine::with_backend(Arc::new(crate::MockBackend::new()));
    engine
        .start_call_audio(
            Arc::new(Mutex::new(PlaybackBuffer::default())),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        )
        .unwrap();
    let (generation, stream) = engine.take_call_audio();
    engine.stop_call_audio();
    engine.publish_call_audio(generation, stream.unwrap());
    assert!(!engine.is_call_audio_running());
}

impl Drop for CallAudio {
    fn drop(&mut self) {
        self.monitor.stop();
        self.output.stop();
        self.input.stop();
        if let Ok(mut buffer) = self.playback.lock() {
            buffer.clear();
        }
    }
}

/// Watches worker liveness and surfaces an unexpected stop once.
struct Monitor {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Monitor {
    fn spawn(watched: Vec<Arc<StreamShared>>, on_error: ErrorCallback) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let handle = std::thread::Builder::new()
            .name("svyaz-audio-monitor".to_string())
            .spawn(move || {
                while !flag.load(Ordering::Acquire) {
                    for shared in &watched {
                        if shared.is_alive() {
                            continue;
                        }
                        // The stop flag wins: `stop_mic_test` flips it before
                        // the streams, so shutdown never looks like an error.
                        if flag.load(Ordering::Acquire) {
                            return;
                        }
                        let message = shared
                            .take_error()
                            .unwrap_or_else(|| DEVICE_LOST.to_string());
                        on_error(message);
                        return;
                    }
                    std::thread::park_timeout(MONITOR_INTERVAL);
                }
            })
            .ok();
        Self { stop, handle }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            // The monitor sleeps for up to 150 ms; wake it so a call teardown
            // is instant instead of waiting for the next liveness check.
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

/// Bridge between a capture/producer of 48 kHz mono audio (a microphone loop
/// or the RTP decoder) and the playback callback, which may run at any rate
/// and channel count.
#[derive(Debug, Default)]
pub struct PlaybackBuffer {
    /// Canonical 48 kHz mono input waiting to be resampled.
    source: VecDeque<f32>,
    /// Resampled mono output waiting for the device callback.
    ready: VecDeque<f32>,
    resampler: Option<LinearResampler>,
    channels: usize,
    /// Last emitted sample, so an underrun can fade instead of clicking.
    last: f32,
    scratch: Vec<f32>,
    resampled: Vec<f32>,
}

impl PlaybackBuffer {
    /// Learn the device format. Called from the playback worker once the real
    /// stream is open; until then 48 kHz mono is assumed.
    pub fn configure(&mut self, format: StreamFormat) {
        self.resampler = LinearResampler::for_rates(SAMPLE_RATE, format.sample_rate.max(1));
        self.channels = usize::from(format.channels.max(1));
    }

    /// Canonical 48 kHz mono frame from the voice pipeline.
    pub fn push(&mut self, frame: &VoiceFrame) {
        self.push_samples(frame);
    }

    /// Any 48 kHz mono slice: a decoded Opus packet or a captured frame.
    pub fn push_samples(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        if self.source.len() + samples.len() > LOOPBACK_CAP {
            // A stalled output device must not grow memory without bound.
            self.source.clear();
        }
        self.source.extend(samples.iter().copied());
    }

    /// Number of canonical samples still waiting to be played out.
    pub fn buffered_samples(&self) -> usize {
        self.source.len() + self.ready.len()
    }

    /// Drop everything queued (call teardown, device change).
    pub fn clear(&mut self) {
        self.source.clear();
        self.ready.clear();
        self.last = 0.0;
        self.resampler = None;
    }

    /// Drain decoded audio into the device buffer. Unused by callers.
    pub fn fill(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        let channels = self.channels.max(1);
        let frames = out.len() / channels;
        if frames == 0 {
            return;
        }
        let mut guard = 0;
        while self.ready.len() < frames && !self.source.is_empty() && guard < 8 {
            guard += 1;
            self.scratch.clear();
            let take = self.source.len().min(FRAME_SAMPLES * 4);
            self.scratch.extend(self.source.drain(..take));
            self.resampled.clear();
            match self.resampler.as_mut() {
                Some(resampler) => resampler.process(&self.scratch, &mut self.resampled),
                None => self.resampled.extend_from_slice(&self.scratch),
            }
            self.ready.extend(self.resampled.iter().copied());
        }

        let available = self.ready.len().min(frames);
        for index in 0..available {
            let sample = self.ready.pop_front().unwrap_or(0.0);
            self.last = sample;
            for channel in 0..channels {
                if let Some(slot) = out.get_mut(index * channels + channel) {
                    *slot = sample;
                }
            }
        }
        if available < frames {
            let fade = LOOPBACK_FADE.min(frames - available);
            for offset in 0..fade {
                let gain = 1.0 - offset as f32 / LOOPBACK_FADE as f32;
                let sample = self.last * gain;
                let index = available + offset;
                for channel in 0..channels {
                    if let Some(slot) = out.get_mut(index * channels + channel) {
                        *slot = sample;
                    }
                }
            }
            self.last = 0.0;
        }
    }
}

/// Re-exported for callers that only need the default device constant.
pub const fn default_device_id() -> &'static str {
    DEFAULT_DEVICE_ID
}
