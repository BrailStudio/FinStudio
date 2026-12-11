#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use tauri::Emitter;

mod commands;
mod scenes;
mod youtube;
mod events;
mod state;

use std::sync::Arc;

use fin_core::config::{
    AppConfig, ContainerFormat, EncoderBackend, EncoderPreset, EncoderProfile, EncoderSettings,
    FrameRate, InstantReplaySettings, RateControlMode, RecordingSettings, Resolution, UiMode,
    VideoCodec,
};
use fin_core::profile::HotkeyBindings;
use fin_hotkeys::{HotkeyAction, HotkeyManager};
use fin_storage::config_store::ConfigStore;
use state::AppState;
use tauri::Manager;

fn main() {
    // Uninstaller hook: wipe stored stream keys, then exit without UI.
    if std::env::args().any(|a| a == "--cleanup-credentials") {
        match fin_security::CredentialVault::delete_all_stream_keys() {
            Ok(n) => println!("removed {n} stored stream key(s)"),
            Err(e) => eprintln!("credential cleanup failed: {e}"),
        }
        return;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env().add_directive("fin=info".parse().unwrap()),
        )
        .init();

    let config_store = ConfigStore::new().expect("failed to initialize config storage");
    let config = config_store
        .load()
        .expect("failed to load config")
        .unwrap_or_else(default_config);

    let app_state = AppState::new(config_store, config);

    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .manage(app_state)
        .setup(move |app| {
            let handle = app.handle().clone();
            let state = app.state::<Arc<AppState>>().inner().clone();

            // Audio level meters: while a recording or stream has audio, the
            // UI gets the current levels ten times a second.
            let meter_state = state.clone();
            let meter_handle = handle.clone();
            tauri::async_runtime::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_millis(100));
                loop {
                    tick.tick().await;
                    let levels = meter_state
                        .recording
                        .try_lock()
                        .ok()
                        .and_then(|g| g.as_ref().and_then(|h| h.audio.as_ref().map(|a| a.levels())))
                        .or_else(|| {
                            meter_state
                                .streaming
                                .try_lock()
                                .ok()
                                .and_then(|g| g.as_ref().and_then(|h| h.audio.as_ref().map(|a| a.levels())))
                        });
                    if let Some(levels) = levels {
                        let _ = meter_handle.emit("audio-levels", levels);
                    }
                }
            });

            // Check for a crashed previous session before anything else
            // touches the recordings directory — see fin-recovery's
            // design note on why this must run before any new recording
            // can start.
            let config_dir = fin_storage::config_store::app_data_dir().unwrap_or_default();
            let recovery = fin_recovery::RecoveryManager::new(&config_dir);
            if let Some(crashed) = recovery.check_for_crashed_recording() {
                tracing::warn!(
                    path = %crashed.output_path.display(),
                    "recovered an in-progress recording from an unclean shutdown"
                );
                events::emit(
                    &handle,
                    fin_core::events::AppEvent::RecordingRecovered {
                        recovered_path: crashed.output_path.display().to_string(),
                    },
                );
                recovery.clear_lock();
            }

            // Hardware detection runs in the background rather than
            // blocking window creation — the UI shows a "detecting
            // hardware..." state and the frontend's `get_hardware_profile`
            // call awaits this same detection if it hasn't completed yet
            // (see commands.rs's caching behavior there).
            let handle_for_hw = handle.clone();
            let state_for_hw = state.clone();
            tauri::async_runtime::spawn(async move {
                match fin_hardware::detect_capabilities().await {
                    Ok(profile) => {
                        *state_for_hw.hardware_profile.lock().await = Some(profile.clone());
                        events::emit(&handle_for_hw, fin_core::events::AppEvent::HardwareDetected(profile));
                    }
                    Err(e) => {
                        tracing::error!("hardware detection failed: {e}");
                    }
                }
            });

            // Global hotkeys run on their own dedicated Win32 message-loop
            // thread (see fin-hotkeys) for the app's whole lifetime.
            let hotkeys_config =
                tauri::async_runtime::block_on(async { state.config.lock().await.hotkeys.clone() });
            let (action_tx, mut action_rx) = tokio::sync::mpsc::unbounded_channel::<HotkeyAction>();
            let (error_tx, mut error_rx) = tokio::sync::mpsc::unbounded_channel();
            let hotkey_manager = HotkeyManager::spawn(hotkeys_config, action_tx, error_tx);
            app.manage(std::sync::Mutex::new(hotkey_manager));

            let handle_for_hotkeys = handle.clone();
            let state_for_hotkeys = state.clone();
            tauri::async_runtime::spawn(async move {
                while let Some(action) = action_rx.recv().await {
                    dispatch_hotkey_action(action, &handle_for_hotkeys, &state_for_hotkeys).await;
                }
            });

            let handle_for_hotkey_errors = handle.clone();
            tauri::async_runtime::spawn(async move {
                while let Some(err) = error_rx.recv().await {
                    events::emit(&handle_for_hotkey_errors, fin_core::events::AppEvent::Error(err));
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_hardware_profile,
            commands::get_config,
            commands::save_config,
            commands::list_capturable_windows,
            commands::start_recording,
            commands::stop_recording,
            commands::start_streaming,
            commands::stop_streaming,
            commands::add_stream_profile,
            commands::remove_stream_profile,
            commands::save_replay,
            commands::get_active_encoder_label,
            commands::take_screenshot,
            commands::test_stream_connection,
            commands::run_benchmark,
            commands::pause_recording,
            commands::resume_recording,
            scenes::scenes_get,
            scenes::scenes_set_enabled,
            scenes::scenes_save,
            scenes::scenes_switch,
            scenes::scenes_set_transition,
            scenes::scenes_set_studio_mode,
            scenes::scenes_commit_preview,
            scenes::scenes_preview_start,
            scenes::scenes_preview_stop,
            commands::add_marker,
            youtube::youtube_status,
            youtube::youtube_save_config,
            youtube::youtube_login,
            youtube::youtube_logout,
            youtube::youtube_list_broadcasts,
            youtube::youtube_create_broadcast,
            youtube::youtube_delete_broadcast,
            youtube::youtube_transition,
            youtube::youtube_use_for_stream,
            youtube::youtube_chat_poll,
            youtube::youtube_chat_send,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Fin Studio");
}

/// Routes a fired global hotkey to the same logic the frontend's buttons
/// use. Calls the `*_impl` functions in `commands.rs` directly (plain
/// `&AppHandle`/`&Arc<AppState>`) rather than the `#[tauri::command]`
/// wrappers, since `tauri::State` can only be constructed by Tauri's own
/// IPC dispatch — there is no supported way to build one by hand from a
/// reference held outside a command invocation.
async fn dispatch_hotkey_action(action: HotkeyAction, app: &tauri::AppHandle, state: &Arc<AppState>) {
    tracing::info!(?action, "global hotkey triggered");

    let result = match action {
        HotkeyAction::StartStopRecording => {
            if state.recording.lock().await.is_some() {
                commands::stop_recording_impl(app, state).await
            } else {
                // A hotkey must never pop a picker, so it uses the last
                // monitor recorded (or the primary one).
                match commands::resolve_monitor(state).await {
                    Some(monitor) => commands::start_recording_impl(app, state, monitor).await,
                    None => Err("No monitor is available yet; hardware detection is still running.".to_string()),
                }
            }
        }
        HotkeyAction::SaveReplay => {
            if state.replay.lock().await.is_some() {
                let config = state.config.lock().await.clone();
                let replay_guard = state.replay.lock().await;
                match replay_guard.as_ref() {
                    Some(replay) => {
                        let has_audio = config.audio.desktop.enabled || config.audio.microphone.enabled;
                        match replay.save_replay(&config.recording.output_dir, has_audio) {
                            Ok(path) => {
                                events::emit(app, fin_core::events::AppEvent::ReplaySaved {
                                    output_path: path.display().to_string(),
                                });
                                Ok(())
                            }
                            Err(e) => Err(e.to_string()),
                        }
                    }
                    None => Ok(()),
                }
            } else {
                Ok(())
            }
        }
        HotkeyAction::PauseResumeRecording => {
            let paused = {
                let recording = state.recording.lock().await;
                match recording.as_ref() {
                    Some(handle) => Some(handle.encoder.is_paused()),
                    None => None,
                }
            };
            match paused {
                Some(true) => commands::resume_recording_impl(app, state).await,
                Some(false) => commands::pause_recording_impl(app, state).await,
                None => Ok(()), // nothing recording; a stray hotkey press is not an error
            }
        }

        // The mute toggles mutate config directly rather than going
        // through a command, because muting must take effect instantly
        // mid-recording and involves no pipeline restart.
        HotkeyAction::ToggleMicrophoneMute => {
            let mut config = state.config.lock().await;
            config.audio.microphone.muted = !config.audio.microphone.muted;
            *state.audio_live.write() = config.audio.clone();
            let _ = state.config_store.save(&config);
            Ok(())
        }

        HotkeyAction::ToggleDesktopAudioMute => {
            let mut config = state.config.lock().await;
            config.audio.desktop.muted = !config.audio.desktop.muted;
            *state.audio_live.write() = config.audio.clone();
            let _ = state.config_store.save(&config);
            Ok(())
        }

        HotkeyAction::ToggleWebcam => {
            let mut config = state.config.lock().await;
            config.webcam.enabled = !config.webcam.enabled;
            let _ = state.config_store.save(&config);
            Ok(())
        }

        HotkeyAction::TakeScreenshot => {
            let monitor_id = {
                let hw = state.hardware_profile.lock().await;
                hw.as_ref()
                    .and_then(|h| h.monitors.iter().find(|m| m.is_primary).or(h.monitors.first()))
                    .map(|m| m.handle_id)
            };
            match monitor_id {
                Some(id) => commands::take_screenshot_impl(app, state, id).await.map(|_| ()),
                None => Ok(()),
            }
        }

        HotkeyAction::StartStopStreaming => {
            if state.streaming.lock().await.is_some() {
                commands::stop_streaming_impl(state).await
            } else {
                // Read the active profile out of the config before awaiting
                // the start call: holding the config lock across that await
                // would deadlock against `start_streaming_impl`'s own
                // `state.config.lock()`.
                let active = state.config.lock().await.active_stream_profile;
                match active {
                    Some(id) => commands::start_streaming_impl(app, state, id).await,
                    // No configured destination: a hotkey must never pop a
                    // dialog mid-game, so this is a no-op the UI explains.
                    None => Ok(()),
                }
            }
        }
    };

    if let Err(e) = result {
        tracing::warn!("hotkey-triggered action failed: {e}");
    }
}

/// Sensible first-run defaults before hardware detection has run. Once
/// `fin-hardware::detect_capabilities` completes, the UI's onboarding
/// flow offers to apply its `recommended_preset` on top of this — this
/// function exists so the app has *a* valid config to load immediately at
/// first launch, not so it guesses good settings for this specific
/// machine.
fn default_config() -> AppConfig {
    let output_dir =
        fin_storage::output_paths::default_output_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));

    let default_encoder = EncoderSettings {
        backend: EncoderBackend::Software,
        codec: VideoCodec::H264,
        rate_control: RateControlMode::Cbr,
        bitrate_kbps: Some(6000),
        cqp_level: None,
        keyframe_interval_secs: 2.0,
        preset: EncoderPreset::Balanced,
        profile: EncoderProfile::High,
        b_frames: 2,
    };

    let screenshot_dir = output_dir.join("Screenshots");

    AppConfig {
        ui_mode: UiMode::Beginner,
        general: fin_core::settings::GeneralSettings::default(),
        audio: fin_core::settings::AudioSettings::default(),
        webcam: fin_core::settings::WebcamOverlaySettings::default(),
        overlays: Vec::new(),
        screenshot: fin_core::settings::ScreenshotSettings {
            format: fin_core::settings::ScreenshotFormat::Png,
            jpeg_quality: 92,
            directory: screenshot_dir,
        },
        performance: fin_core::settings::PerformanceSettings::default(),
        stream_and_record: false,
        recording: RecordingSettings {
            resolution: Resolution::new(1920, 1080),
            frame_rate: FrameRate::Fps30,
            encoder: default_encoder.clone(),
            container: ContainerFormat::Mkv,
            remux_to: None,
            output_dir,
            capture_cursor: true,
            highlight_cursor: false,
        },
        instant_replay: InstantReplaySettings {
            enabled: false,
            buffer_seconds: 30,
            resolution: Resolution::new(1280, 720),
            frame_rate: FrameRate::Fps30,
            encoder: default_encoder,
        },
        stream_profiles: Vec::new(),
        active_stream_profile: None,
        hotkeys: HotkeyBindings::default(),
    }
}
