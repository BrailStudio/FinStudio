//! Tauri commands for YouTube sign-in, the broadcast manager and live chat.

use std::sync::Arc;

use fin_core::config::{ReconnectPolicy, StreamProfile, StreamingProtocol, StreamingService};
use fin_security::CredentialVault;
use fin_youtube::{Broadcast, ChatPage, ClientConfig};
use serde::Serialize;
use tauri::State;
use uuid::Uuid;

use crate::state::AppState;

/// The refresh token is kept in the OS credential vault under a fixed id
/// (so the uninstaller's credential cleanup removes it too).
const TOKEN_ID: Uuid = Uuid::from_u128(0x6669_6e53_7475_6469_6f59_5400_0000_0001);
const PROFILE_NAME: &str = "YouTube (Fin Studio)";

fn config_path() -> std::path::PathBuf {
    fin_storage::config_store::app_data_dir()
        .unwrap_or_default()
        .join("youtube.json")
}

fn load_config() -> ClientConfig {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_config(config: &ClientConfig) -> Result<(), String> {
    let path = config_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}

fn open_in_browser(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// Loads the saved client settings and refresh token the first time any
/// YouTube command runs.
async fn ensure_ready(state: &Arc<AppState>) {
    let mut ready = state.youtube_ready.lock().await;
    if *ready {
        return;
    }
    *ready = true;
    state.youtube.set_config(load_config()).await;
    if let Ok(Some(token)) = CredentialVault::load_stream_key(TOKEN_ID) {
        state.youtube.restore(token).await;
    }
}

#[derive(Serialize)]
pub struct YoutubeStatus {
    client_id: String,
    has_secret: bool,
    signed_in: bool,
    channel: Option<String>,
}

async fn status(state: &Arc<AppState>) -> YoutubeStatus {
    let config = state.youtube.config().await;
    let signed_in = state.youtube.is_signed_in().await;
    let channel = if signed_in { state.youtube.channel_title().await.ok() } else { None };
    YoutubeStatus {
        client_id: config.client_id,
        has_secret: !config.client_secret.is_empty(),
        signed_in,
        channel,
    }
}

#[tauri::command]
pub async fn youtube_status(state: State<'_, Arc<AppState>>) -> Result<YoutubeStatus, String> {
    ensure_ready(&state).await;
    Ok(status(&state).await)
}

/// An empty `client_secret` keeps the one already saved.
#[tauri::command]
pub async fn youtube_save_config(
    state: State<'_, Arc<AppState>>,
    client_id: String,
    client_secret: String,
) -> Result<YoutubeStatus, String> {
    ensure_ready(&state).await;
    let mut config = state.youtube.config().await;
    config.client_id = client_id.trim().to_string();
    if !client_secret.trim().is_empty() {
        config.client_secret = client_secret.trim().to_string();
    }
    save_config(&config)?;
    state.youtube.set_config(config).await;
    Ok(status(&state).await)
}

#[tauri::command]
pub async fn youtube_login(state: State<'_, Arc<AppState>>) -> Result<YoutubeStatus, String> {
    ensure_ready(&state).await;
    let refresh_token = state.youtube.login(open_in_browser).await?;
    CredentialVault::store_stream_key(TOKEN_ID, &refresh_token).map_err(|e| e.to_string())?;
    Ok(status(&state).await)
}

#[tauri::command]
pub async fn youtube_logout(state: State<'_, Arc<AppState>>) -> Result<YoutubeStatus, String> {
    ensure_ready(&state).await;
    state.youtube.logout().await;
    let _ = CredentialVault::delete_stream_key(TOKEN_ID);
    Ok(status(&state).await)
}

#[tauri::command]
pub async fn youtube_list_broadcasts(state: State<'_, Arc<AppState>>) -> Result<Vec<Broadcast>, String> {
    ensure_ready(&state).await;
    state.youtube.list_broadcasts().await
}

#[tauri::command]
pub async fn youtube_create_broadcast(
    state: State<'_, Arc<AppState>>,
    title: String,
    description: String,
    privacy: String,
) -> Result<Broadcast, String> {
    ensure_ready(&state).await;
    if title.trim().is_empty() {
        return Err("Give the broadcast a title.".into());
    }
    state.youtube.create_broadcast(title.trim(), &description, &privacy, None).await
}

#[tauri::command]
pub async fn youtube_delete_broadcast(state: State<'_, Arc<AppState>>, id: String) -> Result<(), String> {
    ensure_ready(&state).await;
    state.youtube.delete_broadcast(&id).await
}

/// `status` is "testing", "live" or "complete".
#[tauri::command]
pub async fn youtube_transition(
    state: State<'_, Arc<AppState>>,
    id: String,
    status: String,
) -> Result<(), String> {
    ensure_ready(&state).await;
    state.youtube.transition(&id, &status).await
}

/// Points the app's "YouTube (Fin Studio)" stream profile at this
/// broadcast's ingest address and key, and makes it the active profile.
#[tauri::command]
pub async fn youtube_use_for_stream(state: State<'_, Arc<AppState>>, id: String) -> Result<Uuid, String> {
    ensure_ready(&state).await;
    let ingest = state.youtube.prepare_broadcast(&id).await?;
    let protocol = if ingest.address.starts_with("rtmps") {
        StreamingProtocol::Rtmps
    } else {
        StreamingProtocol::Rtmp
    };

    let mut config = state.config.lock().await;
    let profile_id = match config.stream_profiles.iter().position(|p| p.name == PROFILE_NAME) {
        Some(index) => {
            let profile = &mut config.stream_profiles[index];
            profile.server_url = ingest.address.clone();
            profile.protocol = protocol;
            profile.service = StreamingService::YouTube;
            profile.id
        }
        None => {
            let profile = StreamProfile {
                id: Uuid::new_v4(),
                name: PROFILE_NAME.to_string(),
                service: StreamingService::YouTube,
                protocol,
                server_url: ingest.address.clone(),
                stream_key: None,
                resolution: config.recording.resolution.clone(),
                frame_rate: config.recording.frame_rate.clone(),
                encoder: config.recording.encoder.clone(),
                reconnect: ReconnectPolicy::default(),
            };
            let id = profile.id;
            config.stream_profiles.push(profile);
            id
        }
    };

    CredentialVault::store_stream_key(profile_id, &ingest.key).map_err(|e| e.to_string())?;
    config.active_stream_profile = Some(profile_id);
    state.config_store.save(&config).map_err(|e| e.to_string())?;
    Ok(profile_id)
}

#[tauri::command]
pub async fn youtube_chat_poll(
    state: State<'_, Arc<AppState>>,
    live_chat_id: String,
    page_token: Option<String>,
) -> Result<ChatPage, String> {
    ensure_ready(&state).await;
    state.youtube.chat_messages(&live_chat_id, page_token.as_deref()).await
}

#[tauri::command]
pub async fn youtube_chat_send(
    state: State<'_, Arc<AppState>>,
    live_chat_id: String,
    text: String,
) -> Result<(), String> {
    ensure_ready(&state).await;
    let text = text.trim();
    if text.is_empty() {
        return Ok(());
    }
    state.youtube.send_chat(&live_chat_id, text).await
}
