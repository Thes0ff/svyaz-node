//! Android backend: AAudio through the `ndk` crate.
//!
//! Oboe is deliberately not used: it is a C++ library that would drag CMake and
//! the NDK build system into the client. `ndk` binds `AAudio` directly and the
//! crate compiles for `aarch64-linux-android` with plain `cargo check`.
//!
//! The streams are opened with the voice-communication preset/usage, which is
//! what makes Android route audio to the earpiece/speaker correctly and lets
//! the platform's echo canceller and noise suppressor run in the capture path.
//! Device selection is left to the OS (Android does not expose a stable,
//! app-selectable input list), so the picker shows one system entry per
//! direction.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};

use ndk::audio::{
    AudioCallbackResult, AudioDirection, AudioFormat, AudioInputPreset, AudioPerformanceMode,
    AudioSharingMode, AudioStream as NdkStream, AudioStreamBuilder, AudioUsage,
};

use super::{
    park_until_stopped, spawn_audio_thread, AudioBackend, AudioStream, CaptureSink,
    CaptureSinkFactory, PlaybackSink, PlaybackSinkFactory, StreamFormat, StreamShared,
};
use crate::dsp::{FRAME_SAMPLES, SAMPLE_RATE};
use crate::{
    AudioDeviceInfo, AudioDevices, AudioError, BackendKind, DeviceKind, DEFAULT_DEVICE_ID,
};

#[derive(Debug, Default)]
pub struct AaudioBackend;

impl AaudioBackend {
    pub fn new() -> Self {
        Self
    }
}

impl AudioBackend for AaudioBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Aaudio
    }

    fn list_devices(&self) -> Result<AudioDevices, AudioError> {
        let input = AudioDeviceInfo {
            id: DEFAULT_DEVICE_ID.to_string(),
            name: "Микрофон устройства".to_string(),
            is_default: true,
            kind: DeviceKind::Input,
        };
        let output = AudioDeviceInfo {
            id: DEFAULT_DEVICE_ID.to_string(),
            name: "Динамик устройства".to_string(),
            is_default: true,
            kind: DeviceKind::Output,
        };
        Ok(AudioDevices {
            inputs: vec![input],
            outputs: vec![output],
            backend: BackendKind::Aaudio,
        })
    }

    fn open_input(
        &self,
        device_id: &str,
        sink: CaptureSinkFactory,
    ) -> Result<AudioStream, AudioError> {
        let requested = device_id.to_string();
        spawn_audio_thread(
            "svyaz-aaudio-capture",
            move |shared, ready| match open_input_stream(&requested, sink, shared) {
                Ok(stream) => {
                    ready.send(Ok(())).ok();
                    park_until_stopped(shared);
                    stream.request_stop().ok();
                    drop(stream);
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            },
        )
    }

    fn open_output(
        &self,
        device_id: &str,
        fill: PlaybackSinkFactory,
    ) -> Result<AudioStream, AudioError> {
        let requested = device_id.to_string();
        spawn_audio_thread(
            "svyaz-aaudio-playback",
            move |shared, ready| match open_output_stream(&requested, fill, shared) {
                Ok(stream) => {
                    ready.send(Ok(())).ok();
                    park_until_stopped(shared);
                    stream.request_stop().ok();
                    drop(stream);
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            },
        )
    }
}

fn bind_device(builder: AudioStreamBuilder, device_id: &str) -> AudioStreamBuilder {
    match device_id.trim().parse::<i32>() {
        // The synthetic `default` entry and empty ids mean "let the OS route".
        Ok(id) if id >= 0 => builder.device_id(id),
        _ => builder,
    }
}

/// Sample layout actually negotiated by AAudio.
///
/// We request `PCM_Float`, but AAudio is free to open the stream as `PCM_I16`
/// (some devices and HALs do), so the callback has to look at `format()` after
/// `open_stream()` instead of assuming the requested layout.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SampleFormat {
    Float,
    I16,
}

impl SampleFormat {
    fn from_audio(format: AudioFormat) -> Option<Self> {
        match format {
            AudioFormat::PCM_Float => Some(Self::Float),
            AudioFormat::PCM_I16 => Some(Self::I16),
            _ => None,
        }
    }
}

/// State shared with the capture callback. Everything is sized before
/// `request_start()`, so the real-time callback never allocates.
struct CaptureSlots {
    sink: Option<CaptureSink>,
    format: SampleFormat,
    /// Preallocated i16 -> f32 conversion target.
    scratch: Vec<f32>,
}

/// State shared with the playback callback. `scratch` is the preallocated
/// f32 staging buffer used when the device opened as `PCM_I16`.
struct PlaybackSlots {
    fill: Option<PlaybackSink>,
    format: SampleFormat,
    scratch: Vec<f32>,
}

fn open_input_stream(
    device_id: &str,
    factory: CaptureSinkFactory,
    shared: &Arc<StreamShared>,
) -> Result<NdkStream, AudioError> {
    let frame_samples = FRAME_SAMPLES as i32;
    let mut builder = AudioStreamBuilder::new()
        .map_err(|error| AudioError::backend("AAudio builder", error))?
        .direction(AudioDirection::Input)
        .format(AudioFormat::PCM_Float)
        .sample_rate(SAMPLE_RATE as i32)
        .channel_count(1)
        .input_preset(AudioInputPreset::VoiceCommunication)
        .performance_mode(AudioPerformanceMode::LowLatency)
        .sharing_mode(AudioSharingMode::Shared)
        .frames_per_data_callback(frame_samples);
    builder = bind_device(builder, device_id);

    let slots = Arc::new(Mutex::new(CaptureSlots {
        sink: None,
        format: SampleFormat::Float,
        scratch: Vec::new(),
    }));
    let callback_slots = Arc::clone(&slots);
    builder = builder.data_callback(Box::new(move |stream, data, frames| {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            if data.is_null() {
                return AudioCallbackResult::Continue;
            }
            // The slot is only written by the worker thread before
            // `request_start()`. `try_lock` keeps the RT thread from ever
            // blocking on it.
            let Ok(mut guard) = callback_slots.try_lock() else {
                return AudioCallbackResult::Continue;
            };
            let CaptureSlots {
                sink,
                format,
                scratch,
            } = &mut *guard;
            let Some(sink) = sink.as_mut() else {
                return AudioCallbackResult::Continue;
            };
            let channels = stream.channel_count().max(1) as usize;
            let samples = frames.max(0) as usize * channels;
            if samples == 0 {
                return AudioCallbackResult::Continue;
            }
            match *format {
                SampleFormat::Float => {
                    let slice = unsafe { std::slice::from_raw_parts(data as *const f32, samples) };
                    sink(slice);
                }
                SampleFormat::I16 => {
                    // `scratch` is sized from the stream's maximum callback
                    // capacity, so this conversion never allocates on the RT
                    // thread. The clamp is only a belt-and-braces guard.
                    let count = samples.min(scratch.len());
                    let input = unsafe { std::slice::from_raw_parts(data as *const i16, samples) };
                    for (target, source) in scratch.iter_mut().take(count).zip(input.iter()) {
                        *target = f32::from(*source) / 32_768.0;
                    }
                    sink(&scratch[..count]);
                }
            }
            AudioCallbackResult::Continue
        }));
        match outcome {
            Ok(result) => result,
            Err(_) => AudioCallbackResult::Stop,
        }
    }));

    let error_shared = Arc::clone(shared);
    builder = builder.error_callback(Box::new(move |_stream, error| {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            error_shared.fail(format!("микрофон: {error}"));
        }));
    }));

    let stream = builder
        .open_stream()
        .map_err(|error| AudioError::InputUnavailable(error.to_string()))?;

    let audio_format = stream.format();
    let format = SampleFormat::from_audio(audio_format).ok_or_else(|| {
        AudioError::InputUnavailable(format!("неподдерживаемый формат AAudio: {audio_format:?}"))
    })?;
    let channels = stream.channel_count().max(1) as usize;
    let sample_rate = stream.sample_rate().max(1) as u32;
    let capacity_frames = stream
        .buffer_capacity_in_frames()
        .max(stream.frames_per_data_callback().unwrap_or(frame_samples))
        .max(frame_samples)
        .max(1) as usize;
    {
        let mut guard = slots
            .lock()
            .map_err(|_| AudioError::InputUnavailable("AAudio callback state poisoned".into()))?;
        guard.format = format;
        guard.scratch = vec![0.0; capacity_frames * channels];
        guard.sink = Some(factory(StreamFormat {
            sample_rate,
            channels: channels as u16,
        }));
    }

    stream
        .request_start()
        .map_err(|error| AudioError::InputUnavailable(error.to_string()))?;
    Ok(stream)
}

fn open_output_stream(
    device_id: &str,
    factory: PlaybackSinkFactory,
    shared: &Arc<StreamShared>,
) -> Result<NdkStream, AudioError> {
    let mut builder = AudioStreamBuilder::new()
        .map_err(|error| AudioError::backend("AAudio builder", error))?
        .direction(AudioDirection::Output)
        .format(AudioFormat::PCM_Float)
        .sample_rate(SAMPLE_RATE as i32)
        .channel_count(1)
        .usage(AudioUsage::VoiceCommunication)
        .performance_mode(AudioPerformanceMode::LowLatency)
        .sharing_mode(AudioSharingMode::Shared);
    builder = bind_device(builder, device_id);

    let slots = Arc::new(Mutex::new(PlaybackSlots {
        fill: None,
        format: SampleFormat::Float,
        scratch: Vec::new(),
    }));
    let callback_slots = Arc::clone(&slots);
    builder = builder.data_callback(Box::new(move |stream, data, frames| {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            if data.is_null() {
                return AudioCallbackResult::Continue;
            }
            let Ok(mut guard) = callback_slots.try_lock() else {
                return AudioCallbackResult::Continue;
            };
            let PlaybackSlots {
                fill,
                format,
                scratch,
            } = &mut *guard;
            let channels = stream.channel_count().max(1) as usize;
            let samples = frames.max(0) as usize * channels;
            if samples == 0 {
                return AudioCallbackResult::Continue;
            }
            match *format {
                SampleFormat::Float => {
                    let slice =
                        unsafe { std::slice::from_raw_parts_mut(data as *mut f32, samples) };
                    slice.fill(0.0);
                    if let Some(fill) = fill.as_mut() {
                        fill(slice);
                    }
                }
                SampleFormat::I16 => {
                    let count = samples.min(scratch.len());
                    let output =
                        unsafe { std::slice::from_raw_parts_mut(data as *mut i16, samples) };
                    // Whatever the staging buffer cannot cover stays silent.
                    output.fill(0);
                    if let Some(fill) = fill.as_mut() {
                        let staging = &mut scratch[..count];
                        staging.fill(0.0);
                        fill(staging);
                        for (target, source) in output.iter_mut().zip(staging.iter()) {
                            let scaled = (source.clamp(-1.0, 1.0) * 32_767.0).round();
                            *target = scaled as i16;
                        }
                    }
                }
            }
            AudioCallbackResult::Continue
        }));
        match outcome {
            Ok(result) => result,
            Err(_) => AudioCallbackResult::Stop,
        }
    }));

    let error_shared = Arc::clone(shared);
    builder = builder.error_callback(Box::new(move |_stream, error| {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            error_shared.fail(format!("динамики: {error}"));
        }));
    }));

    let stream = builder
        .open_stream()
        .map_err(|error| AudioError::OutputUnavailable(error.to_string()))?;

    let audio_format = stream.format();
    let format = SampleFormat::from_audio(audio_format).ok_or_else(|| {
        AudioError::OutputUnavailable(format!("неподдерживаемый формат AAudio: {audio_format:?}"))
    })?;
    let channels = stream.channel_count().max(1) as usize;
    let sample_rate = stream.sample_rate().max(1) as u32;
    let capacity_frames = stream
        .buffer_capacity_in_frames()
        .max(
            stream
                .frames_per_data_callback()
                .unwrap_or(FRAME_SAMPLES as i32),
        )
        .max(FRAME_SAMPLES as i32)
        .max(1) as usize;
    {
        let mut guard = slots
            .lock()
            .map_err(|_| AudioError::OutputUnavailable("AAudio callback state poisoned".into()))?;
        guard.format = format;
        guard.scratch = vec![0.0; capacity_frames * channels];
        guard.fill = Some(factory(StreamFormat {
            sample_rate,
            channels: channels as u16,
        }));
    }

    stream
        .request_start()
        .map_err(|error| AudioError::OutputUnavailable(error.to_string()))?;
    Ok(stream)
}
