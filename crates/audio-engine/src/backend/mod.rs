//! Capture and playback backends.
//!
//! [`AudioBackend`] is the only seam between the audio engine and the OS. Three
//! implementations exist:
//!
//! * [`cpal_backend`] — Windows WASAPI through `cpal` (event-driven, survives a
//!   USB headset being unplugged: the stream reports an error, the worker stops,
//!   the engine reopens on the default device);
//! * [`aaudio`] — Android AAudio through `ndk` directly, not through Oboe, so
//!   there is no C++ and no CMake in the build. The stream is opened with
//!   `USAGE_VOICE_COMMUNICATION` / `INPUT_PRESET_VOICE_COMMUNICATION`, which is
//!   what enables echo cancellation and noise suppression in the OS mixer;
//! * [`MockBackend`] — synthesised devices, used by tests and by Linux/CI where
//!   no shipped backend exists.
//!
//! # Threading
//!
//! `cpal::Stream` and `ndk::audio::AudioStream` are not safe to touch from an
//! arbitrary thread on every platform, and a device can disappear between
//! `open` and the first callback. So every stream owns a dedicated
//! `std::thread`: that thread opens the device, builds the stream, reports the
//! outcome through a `sync_channel`, and then parks until the stop flag is set.
//! The `Stream` value never leaves that thread, the audio callback never
//! touches the engine mutex, and `AudioStream::stop` degrades to setting an
//! atomic plus joining a thread that is already parked.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::{AudioDevices, AudioError};

#[cfg(target_os = "android")]
pub mod aaudio;
#[cfg(target_os = "windows")]
pub mod cpal_backend;
pub mod mock;

pub use mock::MockBackend;

/// How long `open_*` waits for the worker thread to hand back "stream started".
pub const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(4);

/// Native format of an opened stream. The capture side feeds
/// [`crate::VoicePipeline`] with these numbers; the playback side uses them to
/// convert the canonical 48 kHz mono voice frames back to the device format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Interleaved native-format samples offered by the capture backend.
pub type CaptureSink = Box<dyn FnMut(&[f32]) + Send>;
/// Builds a [`CaptureSink`] once the real device format is known.
///
/// It runs on the audio worker thread right before the stream is started, so
/// the sink can size its pipeline from `format` without any shared state.
pub type CaptureSinkFactory = Box<dyn FnOnce(StreamFormat) -> CaptureSink + Send>;
/// Fills an interleaved native-format output buffer. Called from the OS audio
/// callback; it must never block.
pub type PlaybackSink = Box<dyn FnMut(&mut [f32]) + Send>;
/// Builds a [`PlaybackSink`] once the real device format is known, so the sink
/// can size its resampler and channel spread without guessing.
pub type PlaybackSinkFactory = Box<dyn FnOnce(StreamFormat) -> PlaybackSink + Send>;

/// Shared state of one worker thread.
///
/// The error slot is written from the OS error callback (which lives on its own
/// thread) and read by the engine when the worker stops.
#[derive(Debug, Default)]
pub(crate) struct StreamShared {
    stop: AtomicBool,
    alive: AtomicBool,
    error: Mutex<Option<String>>,
}

impl StreamShared {
    fn new() -> Arc<Self> {
        let shared = Arc::new(Self::default());
        shared.alive.store(true, Ordering::Release);
        shared
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Record a fatal backend error and stop the worker.
    pub fn fail(&self, message: impl Into<String>) {
        if let Ok(mut slot) = self.error.lock() {
            if slot.is_none() {
                *slot = Some(message.into());
            }
        }
        self.request_stop();
    }

    pub fn take_error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|mut slot| slot.take())
    }
}

/// A running audio stream. Dropping it stops the worker thread.
pub struct AudioStream {
    pub(crate) shared: Arc<StreamShared>,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for AudioStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioStream")
            .field("alive", &self.shared.is_alive())
            .finish_non_exhaustive()
    }
}

impl AudioStream {
    /// Ask the worker to stop and wait for it. The wait is bounded by the
    /// worker's park interval (~50 ms), never by a device operation.
    pub fn stop(&mut self) {
        self.shared.request_stop();
        if let Some(handle) = self.handle.take() {
            // The worker parks for up to 50 ms at a time; wake it immediately
            // so stopping a call does not wait for the next timeout.
            handle.thread().unpark();
            let _ = handle.join();
        }
    }

    pub fn is_running(&self) -> bool {
        self.shared.is_alive()
    }

    pub(crate) fn shared(&self) -> &Arc<StreamShared> {
        &self.shared
    }
}

impl Drop for AudioStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawn a worker that owns an OS stream.
///
/// `body` must open the device, build the stream, start it, send `Ok(())` on
/// `ready`, and then return when [`StreamShared::stop_requested`] flips. Any
/// `Err` returned before `ready` is reported to [`AudioBackend::open_input`]'s
/// caller; a panic is turned into an error instead of taking down the process.
pub(crate) fn spawn_audio_thread<F>(name: &str, body: F) -> Result<AudioStream, AudioError>
where
    F: FnOnce(&Arc<StreamShared>, &SyncSender<Result<(), AudioError>>) + Send + 'static,
{
    let shared = StreamShared::new();
    let thread_shared = Arc::clone(&shared);
    let (ready_tx, ready_rx) = sync_channel::<Result<(), AudioError>>(1);
    let handle = std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                body(&thread_shared, &ready_tx)
            }));
            if outcome.is_err() {
                thread_shared.fail("аудиопоток аварийно завершился");
                // A panic before `ready` leaves the sender in the closure; the
                // channel then disconnects and `open_*` reports the failure.
            }
            thread_shared.alive.store(false, Ordering::Release);
        })
        .map_err(|error| AudioError::backend("не удалось создать аудиопоток", error))?;

    match ready_rx.recv_timeout(STREAM_OPEN_TIMEOUT) {
        Ok(Ok(())) => Ok(AudioStream {
            shared,
            handle: Some(handle),
        }),
        Ok(Err(error)) => {
            shared.request_stop();
            let _ = handle.join();
            Err(error)
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            shared.request_stop();
            if !shared.is_alive() {
                let _ = handle.join();
            }
            Err(AudioError::Timeout)
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            shared.request_stop();
            let _ = handle.join();
            let reason = shared
                .take_error()
                .unwrap_or_else(|| "аудиопоток завершился до запуска".to_string());
            Err(AudioError::Backend(reason))
        }
    }
}

/// Park the worker thread until someone asks it to stop.
pub(crate) fn park_until_stopped(shared: &Arc<StreamShared>) {
    while !shared.stop_requested() {
        std::thread::park_timeout(Duration::from_millis(50));
    }
}

/// OS audio backend.
pub trait AudioBackend: Send + Sync {
    fn kind(&self) -> crate::BackendKind;

    /// Enumerate selectable devices. The list always starts with a synthetic
    /// `default` entry so the settings picker has something to show even when
    /// the OS exposes no named devices.
    fn list_devices(&self) -> Result<AudioDevices, AudioError>;

    /// Open capture. The sink factory is invoked on the worker thread with the
    /// real device format.
    fn open_input(
        &self,
        device_id: &str,
        sink: CaptureSinkFactory,
    ) -> Result<AudioStream, AudioError>;

    /// Open playback. `fill` is built on the worker thread once the real device
    /// format is known and is then invoked from the OS callback with an
    /// interleaved native-format buffer that must be fully written.
    fn open_output(
        &self,
        device_id: &str,
        fill: PlaybackSinkFactory,
    ) -> Result<AudioStream, AudioError>;
}

/// Backend compiled into this build.
pub fn default_backend() -> Arc<dyn AudioBackend> {
    #[cfg(target_os = "windows")]
    {
        Arc::new(cpal_backend::CpalBackend::new())
    }
    #[cfg(target_os = "android")]
    {
        Arc::new(aaudio::AaudioBackend::new())
    }
    #[cfg(not(any(target_os = "windows", target_os = "android")))]
    {
        Arc::new(MockBackend::new())
    }
}
