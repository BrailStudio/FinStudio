//! Scene support for the app: persistence, the capture hub adapter that
//! feeds the scene engine, and the Tauri commands the UI calls.
//!
//! Scenes are opt-in. While disabled (the default) recording and streaming
//! capture the chosen monitor directly, exactly as before; when enabled,
//! they encode the scene engine's composed output instead.

use std::sync::Arc;

use fin_capture::{CaptureHandle, CaptureHub};
use fin_core::config::AppConfig;
use fin_core::frame::VideoFrame;
use fin_scenes::{
    Scene, SceneCollection, SceneEngine, SceneItem, SourceKind, SourceProvider, TransitionKind,
    TransitionSettings,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::state::AppState;

/// What gets saved to `scenes.json` beside the settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SceneFile {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub collection: SceneCollection,
    #[serde(default)]
    pub transition: TransitionSettings,
}

fn scenes_path() -> std::path::PathBuf {
    fin_storage::config_store::app_data_dir()
        .unwrap_or_default()
        .join("scenes.json")
}

impl SceneFile {
    pub fn load() -> Self {
        std::fs::read_to_string(scenes_path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = scenes_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| e.to_string())
    }
}

/// Lets the scene engine read frames from the capture hub.
pub struct HubProvider(pub Arc<CaptureHub>);

impl SourceProvider for HubProvider {
    fn frame(&self, source: &SourceKind) -> Option<Arc<VideoFrame>> {
        match source {
            SourceKind::Display { monitor_id } => self.0.monitor_frame(*monitor_id),
            SourceKind::Window { hwnd, .. } => self.0.window_frame(*hwnd),
            _ => None,
        }
    }
}

/// Starts the scene engine if needed and returns a handle encoders can
/// subscribe to, the same as for a raw capture.
pub async fn ensure_engine(
    state: &Arc<AppState>,
    config: &AppConfig,
    monitor: Option<isize>,
) -> Result<CaptureHandle, String> {
    let (collection, transition) = {
        let mut file = state.scene_file.lock().await;
        if file.collection.scenes.is_empty() {
            let monitor_id = match monitor {
                Some(m) => Some(m),
                None => crate::commands::resolve_monitor(state).await,
            };
            let monitor_id =
                monitor_id.ok_or("No monitor is available yet; hardware detection is still running.")?;
            let mut scene = Scene::new("Scene 1");
            scene
                .items
                .push(SceneItem::new("Display", SourceKind::Display { monitor_id }));
            file.collection.active = Some(scene.id);
            file.collection.scenes.push(scene);
            let _ = file.save();
        }
        (file.collection.clone(), file.transition)
    };

    let mut guard = state.scene_engine.lock().await;
    if let Some(engine) = guard.as_ref() {
        return Ok(CaptureHandle::from_sender(engine.sender()));
    }

    let engine = SceneEngine::start(
        collection,
        Arc::new(HubProvider(state.capture_hub.clone())),
        config.recording.resolution.width,
        config.recording.resolution.height,
        config.recording.frame_rate.as_u32(),
    );
    engine.set_transition(transition);
    let handle = CaptureHandle::from_sender(engine.sender());
    *guard = Some(engine);
    Ok(handle)
}

/// Stops the scene engine and every capture it was using.
pub async fn stop_engine(state: &Arc<AppState>) {
    let engine = state.scene_engine.lock().await.take();
    if let Some(mut engine) = engine {
        let _ = tokio::task::spawn_blocking(move || engine.stop()).await;
    }
    state.capture_hub.stop_all();
}

#[derive(Serialize)]
pub struct ScenesDto {
    canvas_width: u32,
    canvas_height: u32,
    enabled: bool,
    running: bool,
    collection: SceneCollection,
    transition: TransitionSettings,
    program: Option<Uuid>,
    preview: Option<Uuid>,
    studio_mode: bool,
}

async fn snapshot(state: &Arc<AppState>) -> ScenesDto {
    let file = state.scene_file.lock().await.clone();
    let engine = state.scene_engine.lock().await;
    let (running, program, preview, studio_mode, transition, collection) = match engine.as_ref() {
        Some(e) => (
            true,
            e.program_scene(),
            e.preview_scene(),
            e.is_studio_mode(),
            e.transition_settings(),
            e.collection(),
        ),
        None => (false, file.collection.active, None, false, file.transition, file.collection.clone()),
    };
    let (canvas_width, canvas_height) = {
        let config = state.config.lock().await;
        (config.recording.resolution.width, config.recording.resolution.height)
    };
    ScenesDto { canvas_width, canvas_height, enabled: file.enabled, running, collection, transition, program, preview, studio_mode }
}

#[tauri::command]
pub async fn scenes_get(state: State<'_, Arc<AppState>>) -> Result<ScenesDto, String> {
    Ok(snapshot(&state).await)
}

#[tauri::command]
pub async fn scenes_set_enabled(
    state: State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<ScenesDto, String> {
    if state.recording.lock().await.is_some() || state.streaming.lock().await.is_some() {
        return Err("Stop recording and streaming before turning scenes on or off.".into());
    }
    {
        let mut file = state.scene_file.lock().await;
        file.enabled = enabled;
        file.save()?;
    }
    Ok(snapshot(&state).await)
}

/// Saves the whole scene list (the UI edits it as one document).
#[tauri::command]
pub async fn scenes_save(
    state: State<'_, Arc<AppState>>,
    collection: SceneCollection,
) -> Result<ScenesDto, String> {
    {
        let mut file = state.scene_file.lock().await;
        file.collection = collection.clone();
        file.save()?;
    }
    if let Some(engine) = state.scene_engine.lock().await.as_ref() {
        engine.set_collection(collection);
    }
    Ok(snapshot(&state).await)
}

#[tauri::command]
pub async fn scenes_switch(
    state: State<'_, Arc<AppState>>,
    scene_id: Uuid,
) -> Result<ScenesDto, String> {
    let running = {
        let engine = state.scene_engine.lock().await;
        match engine.as_ref() {
            Some(e) => {
                e.switch_to(scene_id);
                true
            }
            None => false,
        }
    };
    if !running {
        let mut file = state.scene_file.lock().await;
        if file.collection.scene(scene_id).is_some() {
            file.collection.active = Some(scene_id);
            file.save()?;
        }
    }
    Ok(snapshot(&state).await)
}

#[tauri::command]
pub async fn scenes_set_transition(
    state: State<'_, Arc<AppState>>,
    kind: TransitionKind,
    duration_ms: u32,
) -> Result<ScenesDto, String> {
    let settings = TransitionSettings { kind, duration_ms: duration_ms.min(5000) };
    {
        let mut file = state.scene_file.lock().await;
        file.transition = settings;
        file.save()?;
    }
    if let Some(engine) = state.scene_engine.lock().await.as_ref() {
        engine.set_transition(settings);
    }
    Ok(snapshot(&state).await)
}

#[tauri::command]
pub async fn scenes_set_studio_mode(
    state: State<'_, Arc<AppState>>,
    enabled: bool,
) -> Result<ScenesDto, String> {
    if let Some(engine) = state.scene_engine.lock().await.as_ref() {
        engine.set_studio_mode(enabled);
    }
    Ok(snapshot(&state).await)
}

#[tauri::command]
pub async fn scenes_commit_preview(state: State<'_, Arc<AppState>>) -> Result<ScenesDto, String> {
    if let Some(engine) = state.scene_engine.lock().await.as_ref() {
        engine.commit_preview();
    }
    Ok(snapshot(&state).await)
}

/// Standard base64 (with padding), for sending JPEG bytes to the webview.
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n as usize & 63] as char } else { '=' });
    }
    out
}

#[derive(Clone, Serialize)]
struct PreviewPayload {
    kind: &'static str,
    width: u32,
    height: u32,
    jpeg_base64: String,
}

/// Opens the in-app preview: starts the scene engine if needed (so the
/// preview and live scene switching work without recording) and forwards
/// its JPEG frames to the UI as `scene-preview` events.
#[tauri::command]
pub async fn scenes_preview_start(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<ScenesDto, String> {
    if !state.scene_file.lock().await.enabled {
        return Err("Turn on \"Use scenes\" first.".into());
    }
    let config = state.config.lock().await.clone();
    ensure_engine(&state, &config, None).await?;
    state.scene_preview.store(true, std::sync::atomic::Ordering::Relaxed);

    let mut rx = {
        let guard = state.scene_engine.lock().await;
        match guard.as_ref() {
            Some(engine) => engine.subscribe_preview(),
            None => return Err("Scene engine is not running.".into()),
        }
    };

    if let Some(old) = state.preview_task.lock().await.take() {
        old.abort();
    }
    let task = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(frame) => {
                    let payload = PreviewPayload {
                        kind: match frame.kind {
                            fin_scenes::PreviewKind::Program => "program",
                            fin_scenes::PreviewKind::Preview => "preview",
                        },
                        width: frame.width,
                        height: frame.height,
                        jpeg_base64: base64(&frame.jpeg),
                    };
                    let _ = app.emit("scene-preview", payload);
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
    *state.preview_task.lock().await = Some(task);

    Ok(snapshot(&state).await)
}

/// Closes the preview; the scene engine stops too unless a recording or
/// stream is still using it.
#[tauri::command]
pub async fn scenes_preview_stop(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.scene_preview.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Some(task) = state.preview_task.lock().await.take() {
        task.abort();
    }
    let busy = state.recording.lock().await.is_some() || state.streaming.lock().await.is_some();
    if !busy {
        stop_engine(&state).await;
    }
    Ok(())
}
