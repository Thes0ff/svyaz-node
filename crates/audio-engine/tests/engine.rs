//! Controller-level contract on the synthesising mock backend.
//!
//! These tests never touch a sound card: the mock opens its own thread, feeds
//! the real [`messeger_audio_engine::VoicePipeline`] and (for loopback) the real
//! playback bridge, so everything between the backend and the UI is exercised.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use messeger_audio_engine::{
    AudioEngine, AudioLevel, AudioSettings, BackendKind, MicTestState, MockBackend, OpusDecoder,
    PlaybackBuffer, CALL_FRAME_SAMPLES, CALL_MAX_PACKET, DEFAULT_DEVICE_ID,
};

fn collect_levels() -> (
    Arc<Mutex<Vec<AudioLevel>>>,
    messeger_audio_engine::LevelCallback,
) {
    let store = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&store);
    let callback: messeger_audio_engine::LevelCallback =
        Arc::new(move |level| sink.lock().unwrap().push(level));
    (store, callback)
}

fn wait_until(deadline: Duration, mut check: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    check()
}

fn engine_with_mock(settings: AudioSettings) -> (Arc<MockBackend>, AudioEngine) {
    let backend = Arc::new(MockBackend::new());
    let engine = AudioEngine::with_settings(backend.clone(), settings);
    (backend, engine)
}

#[test]
fn devices_always_expose_a_default_input_and_output() {
    let (_, engine) = engine_with_mock(AudioSettings::default());
    assert_eq!(engine.backend_kind(), BackendKind::Mock);
    let devices = engine.list_devices().expect("mock device list");
    assert_eq!(devices.backend, BackendKind::Mock);
    assert!(devices.inputs.len() >= 2, "default + extra input");
    assert!(devices.outputs.len() >= 2, "default + extra output");
    assert_eq!(devices.inputs[0].id, DEFAULT_DEVICE_ID);
    assert!(devices.inputs[0].is_default);
    assert_eq!(devices.outputs[0].id, DEFAULT_DEVICE_ID);
    assert!(devices.outputs[0].is_default);
}

#[test]
fn settings_round_trip_normalizes_empty_ids() {
    let (_, engine) = engine_with_mock(AudioSettings::default());
    assert!(engine.settings().noise_suppression);

    let saved = engine
        .set_settings(AudioSettings {
            noise_suppression: false,
            input_device_id: "  ".to_string(),
            output_device_id: String::new(),
        })
        .expect("apply settings");
    assert!(!saved.noise_suppression);
    assert_eq!(saved.input_device_id, DEFAULT_DEVICE_ID);
    assert_eq!(saved.output_device_id, DEFAULT_DEVICE_ID);
    assert_eq!(engine.settings(), saved);
}

#[test]
fn mic_test_reports_levels_and_stops_promptly() {
    let (_, engine) = engine_with_mock(AudioSettings::default());
    let (levels, callback) = collect_levels();
    engine
        .start_mic_test(
            false,
            callback,
            Arc::new(|message| panic!("unexpected audio error: {message}")),
        )
        .expect("start mic test");
    assert_eq!(engine.mic_test_state(), MicTestState::Running);

    let got = wait_until(Duration::from_secs(5), || levels.lock().unwrap().len() >= 4);
    assert!(got, "the meter must produce levels within a few frames");

    let seen = levels.lock().unwrap().clone();
    assert!(seen.iter().any(|level| level.rms > 0.01));
    assert!(seen.iter().all(|level| level.vad.is_finite()));
    assert!(seen.iter().all(|level| (0.0..=1.0).contains(&level.rms)));
    assert!(seen.iter().all(|level| (0.0..=1.0).contains(&level.peak)));
    assert!(seen.iter().all(|level| level.denoised));

    let stop_started = Instant::now();
    engine.stop_mic_test();
    assert_eq!(engine.mic_test_state(), MicTestState::Idle);
    assert!(
        stop_started.elapsed() < Duration::from_secs(2),
        "stop joins parked workers instead of waiting for a timeout"
    );

    let count = levels.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        levels.lock().unwrap().len(),
        count,
        "no callback fires after stop"
    );
}

#[test]
fn noise_suppression_toggles_without_restarting_the_stream() {
    let (_, engine) = engine_with_mock(AudioSettings::default());
    let (levels, callback) = collect_levels();
    engine
        .start_mic_test(false, callback, Arc::new(|_| {}))
        .expect("start mic test");
    assert!(wait_until(Duration::from_secs(3), || {
        levels.lock().unwrap().len() >= 2
    }));

    engine
        .set_settings(AudioSettings {
            noise_suppression: false,
            ..engine.settings()
        })
        .expect("toggle noise suppression");
    assert_eq!(engine.mic_test_state(), MicTestState::Running);

    assert!(
        wait_until(Duration::from_secs(3), || {
            levels.lock().unwrap().iter().any(|level| !level.denoised)
        }),
        "the running pipeline picks up the toggle on the next frame"
    );
    engine.stop_mic_test();
}

#[test]
fn changing_the_input_device_restarts_a_running_test() {
    let (_, engine) = engine_with_mock(AudioSettings::default());
    let (levels, callback) = collect_levels();
    engine
        .start_mic_test(false, callback, Arc::new(|_| {}))
        .expect("start mic test");
    assert!(wait_until(Duration::from_secs(3), || {
        levels.lock().unwrap().len() >= 2
    }));

    let saved = engine
        .set_settings(AudioSettings {
            input_device_id: "mock-input-1".to_string(),
            ..engine.settings()
        })
        .expect("switch input");
    assert_eq!(saved.input_device_id, "mock-input-1");
    assert_eq!(engine.mic_test_state(), MicTestState::Running);

    let before = levels.lock().unwrap().len();
    assert!(
        wait_until(Duration::from_secs(3), || {
            levels.lock().unwrap().len() > before + 1
        }),
        "the restarted stream keeps producing levels"
    );
    engine.stop_mic_test();
}

#[test]
fn loopback_drives_the_output_device_and_stops_with_the_test() {
    let (backend, engine) = engine_with_mock(AudioSettings::default());
    let (_levels, callback) = collect_levels();
    engine
        .start_mic_test(true, callback, Arc::new(|_| {}))
        .expect("start loopback test");

    assert!(
        wait_until(Duration::from_secs(5), || backend.output_frames() >= 3),
        "the loopback output callback must run"
    );
    engine.stop_mic_test();
    let drained = backend.output_frames();
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(
        backend.output_frames(),
        drained,
        "playback stops together with the test"
    );
}

#[test]
fn starting_again_replaces_the_previous_test_instead_of_stacking() {
    let (backend, engine) = engine_with_mock(AudioSettings::default());
    let (first, first_cb) = collect_levels();
    engine
        .start_mic_test(true, first_cb, Arc::new(|_| {}))
        .expect("first start");
    assert!(wait_until(Duration::from_secs(3), || {
        !first.lock().unwrap().is_empty()
    }));

    let (second, second_cb) = collect_levels();
    engine
        .start_mic_test(false, second_cb, Arc::new(|_| {}))
        .expect("second start");
    assert!(wait_until(Duration::from_secs(3), || {
        !second.lock().unwrap().is_empty()
    }));

    let first_count = first.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        first.lock().unwrap().len(),
        first_count,
        "the replaced test is fully stopped"
    );
    let output = backend.output_frames();
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(
        backend.output_frames(),
        output,
        "replacing a loopback test releases its playback stream"
    );
    engine.stop_mic_test();
}

#[test]
fn dropped_engine_stops_the_test() {
    let (_, engine) = engine_with_mock(AudioSettings::default());
    let (levels, callback) = collect_levels();
    engine
        .start_mic_test(false, callback, Arc::new(|_| {}))
        .expect("start mic test");
    assert!(wait_until(Duration::from_secs(3), || {
        !levels.lock().unwrap().is_empty()
    }));
    drop(engine);
    let count = levels.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(levels.lock().unwrap().len(), count);
}

#[test]
fn level_counter_is_not_shared_between_two_engines() {
    // Guards against a static/global meter sneaking in later.
    let (_, first) = engine_with_mock(AudioSettings::default());
    let (_, second) = engine_with_mock(AudioSettings::default());
    let (first_levels, first_cb) = collect_levels();
    let (second_levels, second_cb) = collect_levels();
    first
        .start_mic_test(false, first_cb, Arc::new(|_| {}))
        .expect("start first");
    assert!(wait_until(Duration::from_secs(3), || {
        !first_levels.lock().unwrap().is_empty()
    }));
    assert!(
        second_levels.lock().unwrap().is_empty(),
        "an idle engine must not emit levels"
    );
    second
        .start_mic_test(false, second_cb, Arc::new(|_| {}))
        .expect("start second");
    assert!(wait_until(Duration::from_secs(3), || {
        !second_levels.lock().unwrap().is_empty()
    }));
    first.stop_mic_test();
    second.stop_mic_test();
}

#[test]
fn error_callback_is_not_invoked_on_a_clean_stop() {
    let (_, engine) = engine_with_mock(AudioSettings::default());
    let errors = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&errors);
    engine
        .start_mic_test(
            false,
            Arc::new(|_| {}),
            Arc::new(move |_| {
                counter.fetch_add(1, Ordering::Relaxed);
            }),
        )
        .expect("start mic test");
    std::thread::sleep(Duration::from_millis(200));
    engine.stop_mic_test();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(errors.load(Ordering::Relaxed), 0);
}

#[test]
fn call_audio_encodes_outgoing_opus_and_plays_the_mixer_queue() {
    let (backend, engine) = engine_with_mock(AudioSettings::default());
    let playback = Arc::new(Mutex::new(PlaybackBuffer::default()));
    let packets: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&packets);
    let (levels, on_level) = collect_levels();

    engine
        .start_call_audio(
            Arc::clone(&playback),
            Arc::new(move |packet| sink.lock().unwrap().push(packet)),
            on_level,
            Arc::new(|_| {}),
        )
        .expect("start call audio");
    assert!(engine.is_call_audio_running());
    assert!(!engine.is_call_muted());

    assert!(
        wait_until(Duration::from_secs(5), || {
            packets.lock().unwrap().len() >= 2
        }),
        "the capturing side must encode 20 ms packets"
    );
    assert!(wait_until(Duration::from_secs(5), || {
        levels.lock().unwrap().len() >= 3
    }));

    // The first packet must be a real, decodable Opus frame carrying the tone.
    let first = packets.lock().unwrap()[0].clone();
    assert!(!first.is_empty());
    assert!(first.len() <= CALL_MAX_PACKET);
    let mut decoder = OpusDecoder::new().expect("opus decoder");
    let mut decoded = Vec::new();
    let samples = decoder.decode_into(&first, &mut decoded).expect("decode");
    assert_eq!(samples, CALL_FRAME_SAMPLES);
    assert!(
        decoded.iter().any(|sample| sample.abs() > 0.01),
        "the sine must survive encode + decode"
    );

    // Incoming audio from the mixer is drained by the playback thread.
    let mut tone = Vec::with_capacity(CALL_FRAME_SAMPLES);
    for index in 0..CALL_FRAME_SAMPLES {
        let phase = index as f32 * std::f32::consts::TAU * 440.0 / 48_000.0;
        tone.push(phase.sin() * 0.5);
    }
    playback.lock().unwrap().push_samples(&tone);
    let frames_before = backend.output_frames();
    assert!(
        wait_until(Duration::from_secs(3), || {
            playback.lock().unwrap().buffered_samples() == 0
        }),
        "the playback thread must consume the mixed frame"
    );
    assert!(backend.output_frames() > frames_before);

    // Muting suppresses outgoing packets entirely, and unmuting resumes them.
    engine.set_call_muted(true);
    assert!(engine.is_call_muted());
    std::thread::sleep(Duration::from_millis(120));
    let muted_count = packets.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        packets.lock().unwrap().len(),
        muted_count,
        "a muted call must not transmit anything"
    );
    engine.set_call_muted(false);
    assert!(
        wait_until(Duration::from_secs(3), || {
            packets.lock().unwrap().len() > muted_count
        }),
        "unmuting resumes the stream"
    );

    let stop_started = Instant::now();
    engine.stop_call_audio();
    assert!(!engine.is_call_audio_running());
    assert!(
        stop_started.elapsed() < Duration::from_secs(2),
        "stop joins parked workers instead of waiting for a timeout"
    );
    let after_stop = packets.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        packets.lock().unwrap().len(),
        after_stop,
        "no packet fires after stop"
    );
}

#[test]
fn restarting_call_audio_preserves_the_mute_state() {
    let (_, engine) = engine_with_mock(AudioSettings::default());
    let playback = Arc::new(Mutex::new(PlaybackBuffer::default()));
    engine
        .start_call_audio(
            playback,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Arc::new(|_| {}),
        )
        .expect("start call audio");

    engine.set_call_muted(true);
    assert!(engine.is_call_muted());

    // A device change rebuilds the whole capture/playback path.
    engine
        .set_settings(AudioSettings {
            input_device_id: "mock-input-1".to_string(),
            ..engine.settings()
        })
        .expect("switch input");

    assert!(engine.is_call_audio_running());
    assert!(
        engine.is_call_muted(),
        "a device restart must not silently unmute the microphone"
    );

    engine.stop_call_audio();
    assert!(!engine.is_call_audio_running());
}
