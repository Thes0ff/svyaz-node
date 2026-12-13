//! Windows backend: WASAPI through `cpal`.
//!
//! WASAPI in shared mode is event-driven: `cpal` registers the audio client
//! callback with the OS, so the worker thread does not poll and does not burn a
//! core. Device removal (a USB headset being pulled) surfaces as a
//! `cpal::StreamError`: the error is stored on [`StreamShared`], the worker
//! stops, and the engine reports the failure to the UI / reopens the default
//! device on the next attempt.

use std::str::FromStr;
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};

use super::{
    park_until_stopped, spawn_audio_thread, AudioBackend, AudioStream, CaptureSink,
    CaptureSinkFactory, PlaybackSink, PlaybackSinkFactory, StreamFormat, StreamShared,
};
use crate::dsp::SAMPLE_RATE;
use crate::{
    AudioDeviceInfo, AudioDevices, AudioError, BackendKind, DeviceKind, DEFAULT_DEVICE_ID,
};

/// Preferred native sample rate when the device supports it.
const PREFERRED_RATE: u32 = SAMPLE_RATE;

#[derive(Debug, Default)]
pub struct CpalBackend;

impl CpalBackend {
    pub fn new() -> Self {
        Self
    }
}

impl AudioBackend for CpalBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Wasapi
    }

    fn list_devices(&self) -> Result<AudioDevices, AudioError> {
        let host = cpal::default_host();
        let default_input = host
            .default_input_device()
            .and_then(|device| device.id().ok())
            .map(|id| id.to_string());
        let default_output = host
            .default_output_device()
            .and_then(|device| device.id().ok())
            .map(|id| id.to_string());

        let mut inputs = vec![default_entry("Системный микрофон", DeviceKind::Input)];
        if let Ok(devices) = host.input_devices() {
            for device in devices {
                if let Some(info) = describe(&device, DeviceKind::Input, default_input.as_deref()) {
                    inputs.push(info);
                }
            }
        }
        let mut outputs = vec![default_entry("Системные динамики", DeviceKind::Output)];
        if let Ok(devices) = host.output_devices() {
            for device in devices {
                if let Some(info) = describe(&device, DeviceKind::Output, default_output.as_deref())
                {
                    outputs.push(info);
                }
            }
        }
        Ok(AudioDevices {
            inputs,
            outputs,
            backend: BackendKind::Wasapi,
        })
    }

    fn open_input(
        &self,
        device_id: &str,
        sink: CaptureSinkFactory,
    ) -> Result<AudioStream, AudioError> {
        let requested = device_id.to_string();
        spawn_audio_thread("svyaz-wasapi-capture", move |shared, ready| {
            let result = open_input_stream(&requested, sink, shared);
            match result {
                Ok(stream) => {
                    ready.send(Ok(())).ok();
                    park_until_stopped(shared);
                    drop(stream);
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            }
        })
    }

    fn open_output(
        &self,
        device_id: &str,
        fill: PlaybackSinkFactory,
    ) -> Result<AudioStream, AudioError> {
        let requested = device_id.to_string();
        spawn_audio_thread("svyaz-wasapi-playback", move |shared, ready| {
            let result = open_output_stream(&requested, fill, shared);
            match result {
                Ok(stream) => {
                    ready.send(Ok(())).ok();
                    park_until_stopped(shared);
                    drop(stream);
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            }
        })
    }
}

fn default_entry(name: &str, kind: DeviceKind) -> AudioDeviceInfo {
    AudioDeviceInfo {
        id: DEFAULT_DEVICE_ID.to_string(),
        name: name.to_string(),
        is_default: true,
        kind,
    }
}

fn describe(
    device: &cpal::Device,
    kind: DeviceKind,
    default_id: Option<&str>,
) -> Option<AudioDeviceInfo> {
    let id = device.id().ok()?.to_string();
    let name = device
        .description()
        .map(|description| description.name().to_string())
        .unwrap_or_else(|_| "Аудиоустройство".to_string());
    // A named device can still be the OS default; the synthetic `default`
    // entry stays first, this one is listed for explicit selection.
    let is_default = default_id == Some(id.as_str());
    Some(AudioDeviceInfo {
        id,
        name,
        is_default,
        kind,
    })
}

fn resolve_device(
    host: &cpal::Host,
    device_id: &str,
    input: bool,
) -> Result<cpal::Device, AudioError> {
    let fallback = || {
        if input {
            host.default_input_device()
        } else {
            host.default_output_device()
        }
    };
    let trimmed = device_id.trim();
    if trimmed.is_empty() || trimmed == DEFAULT_DEVICE_ID {
        return fallback().ok_or(AudioError::DeviceNotFound);
    }
    if let Ok(parsed) = cpal::DeviceId::from_str(trimmed) {
        if let Some(device) = host.device_by_id(&parsed) {
            return Ok(device);
        }
    }
    // The saved device is gone (USB unplugged, driver reinstalled): falling
    // back to the system default is better than refusing to start audio.
    fallback().ok_or(AudioError::DeviceNotFound)
}

fn open_input_stream(
    device_id: &str,
    sink: CaptureSinkFactory,
    shared: &Arc<StreamShared>,
) -> Result<cpal::Stream, AudioError> {
    let host = cpal::default_host();
    let device = resolve_device(&host, device_id, true)?;
    let (format, config) = pick_input_config(&device)?;
    let native = StreamFormat {
        sample_rate: config.sample_rate,
        channels: config.channels,
    };
    let sink = sink(native);
    let stream = build_input(&device, format, &config, sink, shared)?;
    stream
        .play()
        .map_err(|error| AudioError::backend("не удалось запустить микрофон", error))?;
    Ok(stream)
}

fn open_output_stream(
    device_id: &str,
    factory: PlaybackSinkFactory,
    shared: &Arc<StreamShared>,
) -> Result<cpal::Stream, AudioError> {
    let host = cpal::default_host();
    let device = resolve_device(&host, device_id, false)?;
    let (format, config) = pick_output_config(&device)?;
    let native = StreamFormat {
        sample_rate: config.sample_rate,
        channels: config.channels,
    };
    let fill = factory(native);
    let stream = build_output(&device, format, &config, fill, shared)?;
    stream
        .play()
        .map_err(|error| AudioError::backend("не удалось запустить динамики", error))?;
    Ok(stream)
}

/// Score-based choice: 48 kHz and `f32` first, then 16-bit, then anything the
/// converter supports.
fn pick_input_config(device: &cpal::Device) -> Result<(SampleFormat, StreamConfig), AudioError> {
    let ranges = device
        .supported_input_configs()
        .map_err(|error| AudioError::InputUnavailable(error.to_string()))?;
    let mut best: Option<(i32, SampleFormat, StreamConfig)> = None;
    for range in ranges {
        let format = range.sample_format();
        if !is_supported(format) {
            continue;
        }
        let rate = if range.min_sample_rate() <= PREFERRED_RATE
            && range.max_sample_rate() >= PREFERRED_RATE
        {
            PREFERRED_RATE
        } else {
            range.max_sample_rate()
        };
        let config = range.with_sample_rate(rate).config();
        let score = score_config(format, &config);
        if best.as_ref().map_or(true, |(top, _, _)| score > *top) {
            best = Some((score, format, config));
        }
    }
    if let Some((_, format, config)) = best {
        return Ok((format, config));
    }
    let default = device
        .default_input_config()
        .map_err(|error| AudioError::InputUnavailable(error.to_string()))?;
    let format = default.sample_format();
    if !is_supported(format) {
        return Err(AudioError::InputUnavailable(format!(
            "формат устройства {format} не поддерживается"
        )));
    }
    Ok((format, default.config()))
}

fn pick_output_config(device: &cpal::Device) -> Result<(SampleFormat, StreamConfig), AudioError> {
    let ranges = device
        .supported_output_configs()
        .map_err(|error| AudioError::OutputUnavailable(error.to_string()))?;
    let mut best: Option<(i32, SampleFormat, StreamConfig)> = None;
    for range in ranges {
        let format = range.sample_format();
        if !is_supported(format) {
            continue;
        }
        let rate = if range.min_sample_rate() <= PREFERRED_RATE
            && range.max_sample_rate() >= PREFERRED_RATE
        {
            PREFERRED_RATE
        } else {
            range.max_sample_rate()
        };
        let config = range.with_sample_rate(rate).config();
        let score = score_config(format, &config);
        if best.as_ref().map_or(true, |(top, _, _)| score > *top) {
            best = Some((score, format, config));
        }
    }
    if let Some((_, format, config)) = best {
        return Ok((format, config));
    }
    let default = device
        .default_output_config()
        .map_err(|error| AudioError::OutputUnavailable(error.to_string()))?;
    let format = default.sample_format();
    if !is_supported(format) {
        return Err(AudioError::OutputUnavailable(format!(
            "формат устройства {format} не поддерживается"
        )));
    }
    Ok((format, default.config()))
}

fn is_supported(format: SampleFormat) -> bool {
    matches!(
        format,
        SampleFormat::F32
            | SampleFormat::I16
            | SampleFormat::U16
            | SampleFormat::I32
            | SampleFormat::F64
    )
}

fn score_config(format: SampleFormat, config: &StreamConfig) -> i32 {
    let mut score = 0;
    if config.sample_rate == PREFERRED_RATE {
        score += 4;
    }
    if format == SampleFormat::F32 {
        score += 2;
    }
    if config.channels <= 2 {
        score += 1;
    }
    score
}

fn build_input(
    device: &cpal::Device,
    format: SampleFormat,
    config: &StreamConfig,
    sink: CaptureSink,
    shared: &Arc<StreamShared>,
) -> Result<cpal::Stream, AudioError> {
    match format {
        SampleFormat::F32 => input::<f32>(device, config, sink, shared),
        SampleFormat::I16 => input::<i16>(device, config, sink, shared),
        SampleFormat::U16 => input::<u16>(device, config, sink, shared),
        SampleFormat::I32 => input::<i32>(device, config, sink, shared),
        SampleFormat::F64 => input::<f64>(device, config, sink, shared),
        other => Err(AudioError::InputUnavailable(format!(
            "формат {other} не поддерживается"
        ))),
    }
}

fn build_output(
    device: &cpal::Device,
    format: SampleFormat,
    config: &StreamConfig,
    fill: PlaybackSink,
    shared: &Arc<StreamShared>,
) -> Result<cpal::Stream, AudioError> {
    match format {
        SampleFormat::F32 => output::<f32>(device, config, fill, shared),
        SampleFormat::I16 => output::<i16>(device, config, fill, shared),
        SampleFormat::U16 => output::<u16>(device, config, fill, shared),
        SampleFormat::I32 => output::<i32>(device, config, fill, shared),
        SampleFormat::F64 => output::<f64>(device, config, fill, shared),
        other => Err(AudioError::OutputUnavailable(format!(
            "формат {other} не поддерживается"
        ))),
    }
}

fn input<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut sink: CaptureSink,
    shared: &Arc<StreamShared>,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
    f32: FromSample<T>,
{
    let mut converted: Vec<f32> = Vec::new();
    let error_shared = Arc::clone(shared);
    let on_error = move |error: cpal::StreamError| {
        error_shared.fail(format!("микрофон: {error}"));
    };
    let on_data = move |data: &[T], _: &cpal::InputCallbackInfo| {
        converted.clear();
        converted.extend(data.iter().map(|sample| f32::from_sample(*sample)));
        sink(&converted);
    };
    device
        .build_input_stream(config, on_data, on_error, None)
        .map_err(|error| AudioError::InputUnavailable(error.to_string()))
}

fn output<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut fill: PlaybackSink,
    shared: &Arc<StreamShared>,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
{
    let mut converted: Vec<f32> = Vec::new();
    let error_shared = Arc::clone(shared);
    let on_error = move |error: cpal::StreamError| {
        error_shared.fail(format!("динамики: {error}"));
    };
    let on_data = move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
        converted.resize(data.len(), 0.0);
        converted.fill(0.0);
        fill(&mut converted);
        for (slot, value) in data.iter_mut().zip(converted.iter()) {
            *slot = T::from_sample(*value);
        }
    };
    device
        .build_output_stream(config, on_data, on_error, None)
        .map_err(|error| AudioError::OutputUnavailable(error.to_string()))
}
