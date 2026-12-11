use std::sync::Arc;

use fin_core::config::{AppConfig, StreamProfile};
use fin_core::error::FinError;
use fin_core::profile::CapabilityProfile;
use fin_capture::{sources::CaptureSource, CaptureEngine};
use fin_audio::AudioPipeline;
use fin_capture::CaptureHandle;
use fin_encoder::{merge_packets, EncodeController, Muxer};
use fin_replay::ReplayEngine;
use fin_security::CredentialVault;
use tauri::{AppHandle, State};
use uuid::Uuid;

use crate::events;
use crate::state::{AppState, RecordingHandle, StreamingHandle};

#[tauri::command]
pub async fn get_hardware_profile(
    state: State<'_, Arc<AppState>>,
) -> Result<CapabilityProfile, String> {
    let mut cached = state.hardware_profile.lock().await;
    if let Some(profile) = cached.as_ref() {
        return Ok(profile.clone());
    }

    let profile = fin_hardware::detect_capabilities()
        .await
        .map_err(|e| e.to_string())?;
    *cached = Some(profile.clone());
    Ok(profile)
}

#[tauri::command]
pub async fn get_config(state: State<'_, Arc<AppState>>) -> Result<AppConfig, String> {
    Ok(state.config.lock().await.clone())
}

#[tauri::command]
pub async fn save_config(state: State<'_, Arc<AppState>>, config: AppConfig) -> Result<(), String> {
    state.config_store.save(&config).map_err(|e| e.to_string())?;
    *state.audio_live.write() = config.audio.clone();
    *state.config.lock().await = config;
    Ok(())
}

#[derive(serde::Serialize)]
pub struct CaptureSourceDto {
    pub kind: &'static str,
    pub id: isize,
    pub label: String,
}

impl From<CaptureSource> for CaptureSourceDto {
    fn from(s: CaptureSource) -> Self {
        match s {
            CaptureSource::Monitor { handle_id, friendly_name } => Self {
                kind: "monitor",
                id: handle_id,
                label: friendly_name,
            },
            CaptureSource::Window { hwnd_id, title } => Self {
                kind: "window",
                id: hwnd_id,
                label: title,
            },
        }
    }
}

#[tauri::command]
pub async fn list_capturable_windows() -> Result<Vec<CaptureSourceDto>, String> {
    let sources = fin_capture::sources::enumerate_capturable_windows().map_err(|e| e.to_string())?;
    Ok(sources.into_iter().map(CaptureSourceDto::from).collect())
}

/// Picks the monitor to capture when the caller didn't name one (global
/// hotkeys): the last one used, else the primary, else the first.
pub async fn resolve_monitor(state: &Arc<AppState>) -> Option<isize> {
    if let Some(id) = *state.last_monitor.lock().await {
        return Some(id);
    }
    let hw = state.hardware_profile.lock().await;
    hw.as_ref()
        .and_then(|h| h.monitors.iter().find(|m| m.is_primary).or(h.monitors.first()))
        .map(|m| m.handle_id)
}

/// Returns the running capture's handle, starting a monitor capture first
/// if none is running. Capture is shared by recording, streaming and the
/// replay buffer, so a second consumer must never replace it.
async fn ensure_capture(
    state: &Arc<AppState>,
    config: &AppConfig,
    monitor: Option<isize>,
) -> Result<CaptureHandle, String> {
    // Scenes enabled: encoders read the scene engine's composed output.
    if state.scene_file.lock().await.enabled {
        return crate::scenes::ensure_engine(state, config, monitor).await;
    }

    let mut guard = state.capture.lock().await;
    if let Some(engine) = guard.as_ref() {
        return Ok(engine.handle());
    }

    let monitor_id = match monitor {
        Some(id) => id,
        None => resolve_monitor(state)
            .await
            .ok_or("No monitor is available to capture yet.")?,
    };

    let mut engine = CaptureEngine::new().map_err(|e| e.to_string())?;
    let hmonitor = windows::Win32::Graphics::Gdi::HMONITOR(monitor_id as *mut _);
    engine
        .start_monitor_capture(hmonitor, config.recording.capture_cursor)
        .map_err(|e: FinError| e.to_string())?;
    let handle = engine.handle();
    *guard = Some(engine);
    Ok(handle)
}

/// Stops capture (and the replay buffer that depends on it) once neither
/// a recording nor a stream is using it.
async fn release_capture_if_idle(state: &Arc<AppState>) {
    let recording = state.recording.lock().await.is_some();
    let streaming = state.streaming.lock().await.is_some();
    if recording || streaming {
        return;
    }
    if let Some(replay) = state.replay.lock().await.take() {
        replay.shutdown();
    }
    if !state.scene_preview.load(std::sync::atomic::Ordering::Relaxed) {
        crate::scenes::stop_engine(state).await;
    }
    if let Some(mut engine) = state.capture.lock().await.take() {
        engine.stop();
    }
}

async fn maybe_start_replay(state: &Arc<AppState>, config: &AppConfig, handle: &CaptureHandle) {
    if !config.instant_replay.enabled {
        return;
    }
    let mut replay = state.replay.lock().await;
    if replay.is_some() {
        return;
    }
    match ReplayEngine::spawn(
        handle.subscribe(),
        config.instant_replay.clone(),
        config.instant_replay.frame_rate.as_u32(),
    ) {
        Ok(engine) => *replay = Some(engine),
        Err(e) => tracing::warn!("instant replay could not start: {e}"),
    }
}

/// Starts audio capture for a session, or reports why it couldn't and
/// carries on with video only.
fn start_audio(
    app: &AppHandle,
    state: &Arc<AppState>,
    config: &AppConfig,
    session_start: std::time::Instant,
) -> (Option<AudioPipeline>, Option<tokio::sync::mpsc::Receiver<fin_core::frame::EncodedPacket>>) {
    if !(config.audio.desktop.enabled || config.audio.microphone.enabled) {
        return (None, None);
    }
    *state.audio_live.write() = config.audio.clone();
    match AudioPipeline::spawn(state.audio_live.clone(), session_start) {
        Ok((pipeline, rx)) => (Some(pipeline), Some(rx)),
        Err(e) => {
            tracing::warn!("audio disabled for this session: {e}");
            events::emit(app, fin_core::events::AppEvent::Error(e));
            (None, None)
        }
    }
}

async fn shutdown_audio(audio: Option<AudioPipeline>) {
    if let Some(mut audio) = audio {
        let _ = tokio::task::spawn_blocking(move || audio.shutdown()).await;
    }
}

#[tauri::command]
pub async fn start_recording(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    monitor_handle_id: isize,
) -> Result<(), String> {
    start_recording_impl(&app, &state, monitor_handle_id).await
}

/// Plain-async core of `start_recording`, callable from the IPC wrapper
/// and from the hotkey dispatcher (which has no `tauri::State`).
pub async fn start_recording_impl(
    app: &AppHandle,
    state: &Arc<AppState>,
    monitor_handle_id: isize,
) -> Result<(), String> {
    if state.recording.lock().await.is_some() {
        return Err("A recording is already in progress.".into());
    }
    let config = state.config.lock().await.clone();

    std::fs::create_dir_all(&config.recording.output_dir)
        .map_err(|e| format!("Could not create the recordings folder: {e}"))?;

    let bitrate = config.recording.encoder.bitrate_kbps.unwrap_or(6000);
    let has_headroom = fin_storage::disk_space::has_minimum_headroom(&config.recording.output_dir, bitrate)
        .map_err(|e| e.to_string())?;
    if !has_headroom {
        return Err("Not enough free disk space to start recording.".into());
    }

    *state.last_monitor.lock().await = Some(monitor_handle_id);
    let handle = ensure_capture(state, &config, Some(monitor_handle_id)).await?;
    maybe_start_replay(state, &config, &handle).await;

    let output_path = fin_storage::output_paths::generate_output_path(
        &config.recording.output_dir,
        "Recording",
        container_extension(config.recording.container),
    );

    let session_start = std::time::Instant::now();
    let fps = config.recording.frame_rate.as_u32();

    let (encoder, video_rx) = match EncodeController::spawn(
        handle.subscribe(),
        config.recording.encoder.clone(),
        config.recording.resolution.width,
        config.recording.resolution.height,
        fps,
        session_start,
    ) {
        Ok(v) => v,
        Err(e) => {
            release_capture_if_idle(state).await;
            return Err(e.to_string());
        }
    };

    let (audio, audio_rx) = start_audio(app, state, &config, session_start);
    let audio_params = audio.as_ref().map(|a| a.audio_parameters());

    let muxer = match Muxer::create(
        &output_path,
        config.recording.container,
        encoder.video_parameters(),
        fps,
        audio_params,
    ) {
        Ok(m) => m,
        Err(e) => {
            encoder.shutdown();
            shutdown_audio(audio).await;
            release_capture_if_idle(state).await;
            return Err(e.to_string());
        }
    };

    let recovery = fin_recovery::RecoveryManager::new(&config_dir());
    recovery.mark_recording_started(&output_path).map_err(|e| e.to_string())?;

    // The writer owns the muxer; blocking file I/O runs on a blocking
    // thread so it never stalls the async runtime or the encode thread.
    let mut packet_rx = merge_packets(video_rx, audio_rx);
    let app_for_writer = app.clone();
    let writer_task = tokio::task::spawn_blocking(move || {
        let mut muxer = muxer;
        while let Some(packet) = packet_rx.blocking_recv() {
            if let Err(e) = muxer.write_packet(&packet) {
                events::emit(&app_for_writer, fin_core::events::AppEvent::Error(e));
                break;
            }
        }
        if let Err(e) = muxer.finalize() {
            events::emit(&app_for_writer, fin_core::events::AppEvent::Error(e));
        }
    });

    *state.recording.lock().await = Some(RecordingHandle {
        output_path: output_path.clone(),
        encoder,
        writer_task,
        audio,
        started_at: std::time::Instant::now(),
    });

    events::emit(app, fin_core::events::AppEvent::RecordingStarted {
        output_path: output_path.display().to_string(),
    });

    Ok(())
}

#[tauri::command]
pub async fn stop_recording(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    stop_recording_impl(&app, &state).await
}

pub async fn stop_recording_impl(app: &AppHandle, state: &Arc<AppState>) -> Result<(), String> {
    let handle = state.recording.lock().await.take();
    let Some(handle) = handle else {
        return Err("No recording is currently active.".into());
    };

    // Stop producers first; the encode thread then flushes and closes its
    // channel, which lets the writer drain and finalize the file.
    handle.encoder.shutdown();
    shutdown_audio(handle.audio).await;
    let _ = handle.writer_task.await;

    let recovery = fin_recovery::RecoveryManager::new(&config_dir());
    recovery.mark_recording_finished().map_err(|e| e.to_string())?;

    release_capture_if_idle(state).await;

    // Optional lossless remux (e.g. MKV -> MP4) after a clean stop.
    let mut final_path = handle.output_path.clone();
    let remux_target = state.config.lock().await.recording.remux_to;
    if let Some(target) = remux_target {
        let target_ext = container_extension(target);
        if final_path.extension().and_then(|e| e.to_str()) != Some(target_ext) {
            let from = final_path.clone();
            let to = from.with_extension(target_ext);
            let to_for_task = to.clone();
            let from_for_task = from.clone();
            let result = tokio::task::spawn_blocking(move || fin_encoder::muxer::remux(&from_for_task, &to_for_task))
                .await
                .map_err(|e| e.to_string())?;
            match result {
                Ok(()) => {
                    let _ = std::fs::remove_file(&from);
                    final_path = to;
                }
                Err(e) => {
                    tracing::warn!("remux failed, keeping the original file: {e}");
                    let _ = std::fs::remove_file(&to);
                }
            }
        }
    }

    let size = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    events::emit(app, fin_core::events::AppEvent::RecordingStopped {
        output_path: final_path.display().to_string(),
        final_size_bytes: size,
    });

    Ok(())
}

#[tauri::command]
pub async fn start_streaming(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    profile_id: Uuid,
) -> Result<(), String> {
    start_streaming_impl(&app, &state, profile_id).await
}

pub async fn start_streaming_impl(
    app: &AppHandle,
    state: &Arc<AppState>,
    profile_id: Uuid,
) -> Result<(), String> {
    if state.streaming.lock().await.is_some() {
        return Err("A stream is already running.".into());
    }
    let config = state.config.lock().await.clone();
    let mut profile = config
        .stream_profiles
        .iter()
        .find(|p| p.id == profile_id)
        .cloned()
        .ok_or("Stream profile not found")?;

    let stream_key = CredentialVault::load_stream_key(profile_id)
        .map_err(|e| e.to_string())?
        .ok_or("No stream key saved for this profile. Add one in Settings.")?;
    profile.stream_key = Some(stream_key);
    // FLV carries no B-frame reordering support in this pipeline.
    profile.encoder.b_frames = 0;

    // Streaming works on its own: capture starts here if nothing else
    // (a recording) has started it already.
    let handle = ensure_capture(state, &config, None).await?;
    maybe_start_replay(state, &config, &handle).await;

    let session_start = std::time::Instant::now();
    let (encoder, video_rx) = match EncodeController::spawn(
        handle.subscribe(),
        profile.encoder.clone(),
        profile.resolution.width,
        profile.resolution.height,
        profile.frame_rate.as_u32(),
        session_start,
    ) {
        Ok(v) => v,
        Err(e) => {
            release_capture_if_idle(state).await;
            return Err(e.to_string());
        }
    };

    let (audio, audio_rx) = start_audio(app, state, &config, session_start);
    let video_extradata = fin_encoder::parameters_extradata(&encoder.video_parameters());
    let audio_extradata = audio
        .as_ref()
        .map(|a| fin_encoder::parameters_extradata(&a.audio_parameters()));

    let packet_rx = merge_packets(video_rx, audio_rx);

    let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
    let app_for_events = app.clone();
    tokio::spawn(async move {
        while let Some(event) = event_rx.recv().await {
            events::emit(&app_for_events, event);
        }
    });

    let session = fin_streaming::StreamSession::new(profile, event_tx)
        .with_codec_headers(video_extradata, audio_extradata);
    let session_task = tokio::spawn(session.run(packet_rx));

    *state.streaming.lock().await = Some(StreamingHandle { session_task, encoder, audio });
    Ok(())
}

#[tauri::command]
pub async fn stop_streaming(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    stop_streaming_impl(&state).await
}

pub async fn stop_streaming_impl(state: &Arc<AppState>) -> Result<(), String> {
    let handle = state.streaming.lock().await.take();
    if let Some(handle) = handle {
        handle.encoder.shutdown();
        shutdown_audio(handle.audio).await;
        let _ = handle.session_task.await;
    }
    release_capture_if_idle(state).await;
    Ok(())
}

#[tauri::command]
pub async fn add_stream_profile(
    state: State<'_, Arc<AppState>>,
    profile: StreamProfile,
    stream_key: String,
) -> Result<(), String> {
    CredentialVault::store_stream_key(profile.id, &stream_key).map_err(|e| e.to_string())?;

    let mut config = state.config.lock().await;
    config.stream_profiles.push(profile);
    state.config_store.save(&config).map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub async fn remove_stream_profile(state: State<'_, Arc<AppState>>, profile_id: Uuid) -> Result<(), String> {
    CredentialVault::delete_stream_key(profile_id).map_err(|e| e.to_string())?;

    let mut config = state.config.lock().await;
    config.stream_profiles.retain(|p| p.id != profile_id);
    state.config_store.save(&config).map_err(|e| e.to_string())?;
    Ok(())
}

/// Appends a timestamped marker to `<recording>.markers.txt`. Times are
/// measured from the start of the recording and do not subtract pauses.
#[tauri::command]
pub async fn add_marker(
    state: State<'_, Arc<AppState>>,
    label: Option<String>,
) -> Result<String, String> {
    use std::io::Write;

    let guard = state.recording.lock().await;
    let Some(handle) = guard.as_ref() else {
        return Err("Markers can only be added while recording.".into());
    };
    let total_ms = handle.started_at.elapsed().as_millis();
    let stamp = format!(
        "{:02}:{:02}:{:02}.{:03}",
        total_ms / 3_600_000,
        (total_ms / 60_000) % 60,
        (total_ms / 1000) % 60,
        total_ms % 1000
    );
    let marker_path = handle.output_path.with_extension("markers.txt");
    let label = label.filter(|l| !l.trim().is_empty()).unwrap_or_else(|| "Marker".to_string());

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&marker_path)
        .map_err(|e| format!("Could not write the marker file: {e}"))?;
    writeln!(file, "{stamp}\t{label}").map_err(|e| e.to_string())?;
    Ok(stamp)
}

#[tauri::command]
pub async fn save_replay(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    let config = state.config.lock().await;
    let replay_guard = state.replay.lock().await;
    let Some(replay) = replay_guard.as_ref() else {
        return Err("Instant replay is not enabled.".into());
    };

    let has_audio = config.audio.desktop.enabled || config.audio.microphone.enabled;
    let path = replay
        .save_replay(&config.recording.output_dir, has_audio)
        .map_err(|e: FinError| e.to_string())?;

    Ok(path.display().to_string())
}

fn container_extension(container: fin_core::config::ContainerFormat) -> &'static str {
    match container {
        fin_core::config::ContainerFormat::Mkv => "mkv",
        fin_core::config::ContainerFormat::Mp4 => "mp4",
        fin_core::config::ContainerFormat::WebM => "webm",
    }
}

fn config_dir() -> std::path::PathBuf {
    fin_storage::config_store::app_data_dir().unwrap_or_default()
}

/* ------------------------------------------------------------------
   Commands added for screenshots, connection testing, the adaptive
   engine, and benchmark mode. Each one is wired to a real
   implementation — per §67, no UI control in this app resolves to a
   fake success.
   ------------------------------------------------------------------ */

/// Human-readable label for the encoder that would actually be used with
/// the current settings, e.g. "NVIDIA NVENC H.264" (§6: show the active
/// encoder clearly). Reports the software fallback honestly rather than
/// implying hardware encoding when none was verified.
#[tauri::command]
pub async fn get_active_encoder_label(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    let config = state.config.lock().await;
    let hardware = state.hardware_profile.lock().await;

    let Some(caps) = hardware.as_ref() else {
        return Ok("Detecting hardware…".into());
    };

    let codec = config.recording.encoder.codec;
    let resolution = config.recording.resolution;

    match fin_core::presets::best_encoder_for(caps, codec, resolution) {
        Some(cap) => Ok(cap.backend.display_name(cap.codec)),
        None => Ok(fin_core::config::EncoderBackend::Software.display_name(codec)),
    }
}

/// Captures a single frame of the given monitor and writes it to the
/// configured screenshot folder (§22).
#[tauri::command]
pub async fn take_screenshot(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    monitor_handle_id: isize,
) -> Result<String, String> {
    take_screenshot_impl(&app, &state, monitor_handle_id).await
}

pub async fn take_screenshot_impl(
    app: &AppHandle,
    state: &Arc<AppState>,
    monitor_handle_id: isize,
) -> Result<String, String> {
    let config = state.config.lock().await.clone();
    std::fs::create_dir_all(&config.screenshot.directory)
        .map_err(|e| format!("Could not create the screenshot folder: {e}"))?;

    let extension = match config.screenshot.format {
        fin_core::settings::ScreenshotFormat::Png => "png",
        fin_core::settings::ScreenshotFormat::Jpeg => "jpg",
    };
    let path = fin_storage::output_paths::generate_output_path(
        &config.screenshot.directory,
        "Screenshot",
        extension,
    );

    // Screenshot capture is blocking GPU work (a staging-texture readback
    // plus image encoding), so it runs off the async runtime rather than
    // stalling a worker thread that the recording pipeline also uses.
    let screenshot_settings = config.screenshot.clone();
    let target = path.clone();
    let written = tokio::task::spawn_blocking(move || {
        fin_capture::screenshot::capture_monitor_to_file(
            monitor_handle_id,
            &screenshot_settings,
            &target,
        )
    })
    .await
    .map_err(|e| format!("Screenshot task failed: {e}"))?
    .map_err(|e: FinError| e.to_string())?;

    events::emit(
        app,
        fin_core::events::AppEvent::ScreenshotSaved {
            output_path: written.display().to_string(),
        },
    );

    Ok(written.display().to_string())
}

/// Runs a genuine connect → handshake → publish → disconnect cycle against
/// the configured ingest endpoint (§60). Nothing is published, so this
/// never creates a stray empty broadcast on the user's channel.
#[tauri::command]
pub async fn test_stream_connection(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    profile_id: Uuid,
) -> Result<fin_streaming::TestResult, String> {
    let mut profile = {
        let config = state.config.lock().await;
        config
            .stream_profiles
            .iter()
            .find(|p| p.id == profile_id)
            .cloned()
            .ok_or("Stream profile not found")?
    };

    // The key is pulled from the vault only for the duration of this call
    // and is never logged or echoed back to the frontend.
    profile.stream_key = CredentialVault::load_stream_key(profile_id).map_err(|e| e.to_string())?;

    let result = fin_streaming::test_connection(&profile).await;

    events::emit(
        &app,
        fin_core::events::AppEvent::StreamTestResult {
            success: result.success,
            message: result.message.clone(),
            round_trip_ms: result.round_trip_ms,
        },
    );

    Ok(result)
}

/// Runs benchmark mode: samples real resource usage during a short
/// recording and returns the diagnostic report (§64).
#[tauri::command]
pub async fn run_benchmark(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<fin_performance::BenchmarkReport, String> {
    let logical_cores = {
        let hw = state.hardware_profile.lock().await;
        hw.as_ref().map(|h| h.cpu_logical_cores).unwrap_or(1)
    };

    let mut monitor = fin_performance::ResourceMonitor::new(logical_cores);
    // Baseline before any capture work starts — this is what the spec's
    // idle-RAM target is measured against.
    let idle = monitor.sample().process_ram_mb;

    let target_fps = state.config.lock().await.recording.frame_rate.as_u32();
    let mut run = fin_performance::BenchmarkRun::start(
        idle,
        target_fps,
        std::time::Duration::from_secs(30),
    );

    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
    while !run.is_complete() {
        ticker.tick().await;

        let resources = monitor.sample();
        let (capture_fps, dropped) = {
            let recording = state.recording.lock().await;
            match recording.as_ref() {
                Some(handle) => {
                    let stats = handle.encoder.stats();
                    (
                        stats.encode_fps,
                        stats.frames_dropped_encoder_backpressure,
                    )
                }
                None => (0.0, 0),
            }
        };

        run.record(resources, capture_fps, 0.0, dropped, None);
    }

    let report = run.finish();
    events::emit(
        &app,
        fin_core::events::AppEvent::BenchmarkComplete {
            summary: report.summary.clone(),
        },
    );

    Ok(report)
}

/// Pauses an in-progress recording without finalizing the file.
#[tauri::command]
pub async fn pause_recording(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    pause_recording_impl(&app, &state).await
}

pub async fn pause_recording_impl(app: &AppHandle, state: &Arc<AppState>) -> Result<(), String> {
    let recording = state.recording.lock().await;
    if recording.is_none() {
        return Err("No recording is currently active.".into());
    }
    // Pausing stops frames being submitted to the encoder while leaving
    // the muxer and output file open, so resuming continues the same file
    // rather than starting a second one.
    let handle = recording.as_ref().unwrap();
    handle.encoder.set_paused(true);
    if let Some(audio) = &handle.audio {
        audio.set_paused(true);
    }
    events::emit(app, fin_core::events::AppEvent::RecordingPaused);
    Ok(())
}

#[tauri::command]
pub async fn resume_recording(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    resume_recording_impl(&app, &state).await
}

pub async fn resume_recording_impl(app: &AppHandle, state: &Arc<AppState>) -> Result<(), String> {
    let recording = state.recording.lock().await;
    if recording.is_none() {
        return Err("No recording is currently active.".into());
    }
    let handle = recording.as_ref().unwrap();
    handle.encoder.set_paused(false);
    if let Some(audio) = &handle.audio {
        audio.set_paused(false);
    }
    events::emit(app, fin_core::events::AppEvent::RecordingResumed);
    Ok(())
}
