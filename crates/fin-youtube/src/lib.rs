//! YouTube sign-in, live broadcast management and live chat.
//!
//! * Sign-in uses Google's "installed app" OAuth flow with PKCE: the
//!   system browser opens, and Google redirects back to a short-lived
//!   server on 127.0.0.1.
//! * Broadcasts use the YouTube Data API v3 (`liveBroadcasts`,
//!   `liveStreams`), chat uses `liveChatMessages`.
//!
//! You must supply your own OAuth client ID (Google Cloud Console, type
//! "Desktop app", YouTube Data API v3 enabled). All errors are returned as
//! plain, user-readable strings.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use uuid::Uuid;

pub type YtResult<T> = Result<T, String>;

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const API: &str = "https://www.googleapis.com/youtube/v3";
const SCOPE: &str = "https://www.googleapis.com/auth/youtube.force-ssl";

/// The user's own Google Cloud OAuth client.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClientConfig {
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
}

struct Tokens {
    access_token: String,
    expires_at: Instant,
    refresh_token: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Broadcast {
    pub id: String,
    pub title: String,
    pub description: String,
    pub scheduled_start: Option<String>,
    /// created, ready, testing, live, complete, ...
    pub status: String,
    pub privacy: String,
    pub stream_id: Option<String>,
    pub live_chat_id: Option<String>,
}

/// Where to point the encoder for a broadcast.
#[derive(Debug, Clone, Serialize)]
pub struct IngestInfo {
    pub stream_id: String,
    pub address: String,
    pub key: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatMessage {
    pub id: String,
    pub author: String,
    pub text: String,
    pub published_at: String,
    pub is_owner: bool,
    pub is_moderator: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatPage {
    pub messages: Vec<ChatMessage>,
    pub next_page_token: Option<String>,
    pub polling_interval_ms: u64,
}

pub struct YoutubeClient {
    http: reqwest::Client,
    config: Mutex<ClientConfig>,
    tokens: Mutex<Option<Tokens>>,
}

impl Default for YoutubeClient {
    fn default() -> Self {
        Self::new()
    }
}

impl YoutubeClient {
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::new(),
            config: Mutex::new(ClientConfig::default()),
            tokens: Mutex::new(None),
        }
    }

    pub async fn set_config(&self, config: ClientConfig) {
        *self.config.lock().await = config;
    }

    pub async fn config(&self) -> ClientConfig {
        self.config.lock().await.clone()
    }

    pub async fn is_signed_in(&self) -> bool {
        self.tokens.lock().await.is_some()
    }

    /// Restores a session from a saved refresh token (the access token is
    /// fetched on first use).
    pub async fn restore(&self, refresh_token: String) {
        *self.tokens.lock().await = Some(Tokens {
            access_token: String::new(),
            expires_at: Instant::now(),
            refresh_token,
        });
    }

    pub async fn logout(&self) {
        *self.tokens.lock().await = None;
    }

    /// Runs the browser sign-in. `open_browser` is given the URL to open.
    /// Returns the refresh token, which the caller should store securely.
    pub async fn login(&self, open_browser: impl FnOnce(&str)) -> YtResult<String> {
        let cfg = self.config().await;
        if cfg.client_id.trim().is_empty() || cfg.client_secret.trim().is_empty() {
            return Err("Enter your Google OAuth client ID and client secret first.".into());
        }

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("Could not open a local sign-in port: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let redirect = format!("http://127.0.0.1:{port}/");

        let verifier = random_token();
        let challenge = base64url(Sha256::digest(verifier.as_bytes()).as_slice());
        let state = random_token();

        let url = format!(
            "{AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={}&code_challenge_method=S256&access_type=offline&prompt=consent&state={}",
            percent_encode(&cfg.client_id),
            percent_encode(&redirect),
            percent_encode(SCOPE),
            challenge,
            state
        );
        open_browser(&url);

        let code = tokio::time::timeout(Duration::from_secs(300), wait_for_code(listener, &state))
            .await
            .map_err(|_| "Sign-in timed out after 5 minutes.".to_string())??;

        let response = self
            .http
            .post(TOKEN_URL)
            .form(&[
                ("code", code.as_str()),
                ("client_id", cfg.client_id.as_str()),
                ("client_secret", cfg.client_secret.as_str()),
                ("redirect_uri", redirect.as_str()),
                ("grant_type", "authorization_code"),
                ("code_verifier", verifier.as_str()),
            ])
            .send()
            .await
            .map_err(|e| format!("Could not reach Google: {e}"))?;
        let status = response.status();
        let body = response.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(api_error(status.as_u16(), &body));
        }
        let json: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;

        let access = str_at(&json, &["access_token"]).ok_or("Google returned no access token.")?;
        let refresh = str_at(&json, &["refresh_token"])
            .ok_or("Google returned no refresh token. Remove Fin Studio at myaccount.google.com/permissions and sign in again.")?;
        let expires_in = json.get("expires_in").and_then(Value::as_u64).unwrap_or(3600);

        *self.tokens.lock().await = Some(Tokens {
            access_token: access,
            expires_at: Instant::now() + Duration::from_secs(expires_in),
            refresh_token: refresh.clone(),
        });
        Ok(refresh)
    }

    async fn access_token(&self) -> YtResult<String> {
        let mut guard = self.tokens.lock().await;
        let tokens = guard.as_mut().ok_or("Not signed in to YouTube.")?;

        if !tokens.access_token.is_empty() && tokens.expires_at > Instant::now() + Duration::from_secs(60) {
            return Ok(tokens.access_token.clone());
        }

        let cfg = self.config.lock().await.clone();
        let response = self
            .http
            .post(TOKEN_URL)
            .form(&[
                ("client_id", cfg.client_id.as_str()),
                ("client_secret", cfg.client_secret.as_str()),
                ("refresh_token", tokens.refresh_token.as_str()),
                ("grant_type", "refresh_token"),
            ])
            .send()
            .await
            .map_err(|e| format!("Could not reach Google: {e}"))?;
        let status = response.status();
        let body = response.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("Sign-in expired, please sign in again. ({})", api_error(status.as_u16(), &body)));
        }
        let json: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let access = str_at(&json, &["access_token"]).ok_or("Google returned no access token.")?;
        let expires_in = json.get("expires_in").and_then(Value::as_u64).unwrap_or(3600);
        tokens.access_token = access.clone();
        tokens.expires_at = Instant::now() + Duration::from_secs(expires_in);
        Ok(access)
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> YtResult<Value> {
        let token = self.access_token().await?;
        let mut request = self
            .http
            .request(method, format!("{API}/{path}"))
            .bearer_auth(token)
            .query(query);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| format!("Could not reach YouTube: {e}"))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(api_error(status.as_u16(), &text));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    /// Title of the signed-in channel.
    pub async fn channel_title(&self) -> YtResult<String> {
        let json = self
            .call(reqwest::Method::GET, "channels", &[("part", "snippet"), ("mine", "true")], None)
            .await?;
        str_at(&json, &["items", "0", "snippet", "title"])
            .ok_or_else(|| "This Google account has no YouTube channel.".to_string())
    }

    pub async fn list_broadcasts(&self) -> YtResult<Vec<Broadcast>> {
        let json = self
            .call(
                reqwest::Method::GET,
                "liveBroadcasts",
                &[("part", "snippet,status,contentDetails"), ("mine", "true"), ("maxResults", "25")],
                None,
            )
            .await?;
        Ok(json
            .get("items")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(parse_broadcast).collect())
            .unwrap_or_default())
    }

    /// Creates a broadcast (starting in about a minute unless a start time
    /// is given) and binds it to a reusable RTMP stream.
    pub async fn create_broadcast(
        &self,
        title: &str,
        description: &str,
        privacy: &str,
        scheduled_start: Option<String>,
    ) -> YtResult<Broadcast> {
        let privacy = match privacy {
            "public" | "unlisted" | "private" => privacy,
            _ => "private",
        };
        let start = scheduled_start.unwrap_or_else(|| {
            (chrono::Utc::now() + chrono::Duration::minutes(1))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        });
        let body = json!({
            "snippet": { "title": title, "description": description, "scheduledStartTime": start },
            "status": { "privacyStatus": privacy, "selfDeclaredMadeForKids": false },
            "contentDetails": { "enableAutoStart": false, "enableAutoStop": false, "enableDvr": true, "latencyPreference": "low" }
        });
        let json = self
            .call(
                reqwest::Method::POST,
                "liveBroadcasts",
                &[("part", "snippet,status,contentDetails")],
                Some(body),
            )
            .await?;
        let broadcast = parse_broadcast(&json);
        let ingest = self.ensure_stream().await?;
        self.bind(&broadcast.id, &ingest.stream_id).await?;
        Ok(Broadcast { stream_id: Some(ingest.stream_id), ..broadcast })
    }

    pub async fn delete_broadcast(&self, id: &str) -> YtResult<()> {
        self.call(reqwest::Method::DELETE, "liveBroadcasts", &[("id", id)], None)
            .await
            .map(|_| ())
    }

    /// `status` is "testing", "live" or "complete".
    pub async fn transition(&self, id: &str, status: &str) -> YtResult<()> {
        self.call(
            reqwest::Method::POST,
            "liveBroadcasts/transition",
            &[("broadcastStatus", status), ("id", id), ("part", "status")],
            None,
        )
        .await
        .map(|_| ())
    }

    /// Finds (or creates) the reusable RTMP stream and returns its ingest
    /// address and stream key.
    pub async fn ensure_stream(&self) -> YtResult<IngestInfo> {
        let list = self
            .call(
                reqwest::Method::GET,
                "liveStreams",
                &[("part", "snippet,cdn,status"), ("mine", "true"), ("maxResults", "25")],
                None,
            )
            .await?;
        let existing = list
            .get("items")
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .find(|s| str_at(s, &["cdn", "ingestionType"]).as_deref() == Some("rtmp"))
            })
            .cloned();

        let stream = match existing {
            Some(s) => s,
            None => {
                let body = json!({
                    "snippet": { "title": "Fin Studio stream" },
                    "cdn": { "frameRate": "variable", "ingestionType": "rtmp", "resolution": "variable" },
                    "contentDetails": { "isReusable": true }
                });
                self.call(
                    reqwest::Method::POST,
                    "liveStreams",
                    &[("part", "snippet,cdn,contentDetails,status")],
                    Some(body),
                )
                .await?
            }
        };

        Ok(IngestInfo {
            stream_id: str_at(&stream, &["id"]).ok_or("YouTube returned a stream with no id.")?,
            address: str_at(&stream, &["cdn", "ingestionInfo", "ingestionAddress"])
                .ok_or("YouTube returned no ingest address.")?,
            key: str_at(&stream, &["cdn", "ingestionInfo", "streamName"])
                .ok_or("YouTube returned no stream key.")?,
        })
    }

    async fn bind(&self, broadcast_id: &str, stream_id: &str) -> YtResult<()> {
        self.call(
            reqwest::Method::POST,
            "liveBroadcasts/bind",
            &[("id", broadcast_id), ("streamId", stream_id), ("part", "id,contentDetails")],
            None,
        )
        .await
        .map(|_| ())
    }

    /// Binds `broadcast_id` to the reusable stream and returns where to
    /// send video for it.
    pub async fn prepare_broadcast(&self, broadcast_id: &str) -> YtResult<IngestInfo> {
        let ingest = self.ensure_stream().await?;
        self.bind(broadcast_id, &ingest.stream_id).await?;
        Ok(ingest)
    }

    pub async fn chat_messages(&self, live_chat_id: &str, page_token: Option<&str>) -> YtResult<ChatPage> {
        let mut query = vec![
            ("liveChatId", live_chat_id),
            ("part", "snippet,authorDetails"),
            ("maxResults", "200"),
        ];
        if let Some(token) = page_token.filter(|t| !t.is_empty()) {
            query.push(("pageToken", token));
        }
        let json = self
            .call(reqwest::Method::GET, "liveChat/messages", &query, None)
            .await?;

        let messages = json
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|m| {
                        let text = str_at(m, &["snippet", "displayMessage"])?;
                        if text.is_empty() {
                            return None;
                        }
                        Some(ChatMessage {
                            id: str_at(m, &["id"]).unwrap_or_default(),
                            author: str_at(m, &["authorDetails", "displayName"]).unwrap_or_default(),
                            text,
                            published_at: str_at(m, &["snippet", "publishedAt"]).unwrap_or_default(),
                            is_owner: bool_at(m, &["authorDetails", "isChatOwner"]),
                            is_moderator: bool_at(m, &["authorDetails", "isChatModerator"]),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(ChatPage {
            messages,
            next_page_token: str_at(&json, &["nextPageToken"]),
            polling_interval_ms: json
                .get("pollingIntervalMillis")
                .and_then(Value::as_u64)
                .unwrap_or(5000)
                .max(3000),
        })
    }

    pub async fn send_chat(&self, live_chat_id: &str, text: &str) -> YtResult<()> {
        let body = json!({
            "snippet": {
                "liveChatId": live_chat_id,
                "type": "textMessageEvent",
                "textMessageDetails": { "messageText": text }
            }
        });
        self.call(reqwest::Method::POST, "liveChat/messages", &[("part", "snippet")], Some(body))
            .await
            .map(|_| ())
    }
}

/* ----------------------------- helpers ----------------------------- */

fn parse_broadcast(v: &Value) -> Broadcast {
    Broadcast {
        id: str_at(v, &["id"]).unwrap_or_default(),
        title: str_at(v, &["snippet", "title"]).unwrap_or_default(),
        description: str_at(v, &["snippet", "description"]).unwrap_or_default(),
        scheduled_start: str_at(v, &["snippet", "scheduledStartTime"]),
        status: str_at(v, &["status", "lifeCycleStatus"]).unwrap_or_default(),
        privacy: str_at(v, &["status", "privacyStatus"]).unwrap_or_default(),
        stream_id: str_at(v, &["contentDetails", "boundStreamId"]),
        live_chat_id: str_at(v, &["snippet", "liveChatId"]),
    }
}

/// Walks a JSON path; numeric segments index arrays.
fn path_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for seg in path {
        cur = match seg.parse::<usize>() {
            Ok(i) => cur.get(i)?,
            Err(_) => cur.get(*seg)?,
        };
    }
    Some(cur)
}

fn str_at(v: &Value, path: &[&str]) -> Option<String> {
    path_at(v, path).and_then(Value::as_str).map(str::to_string)
}

fn bool_at(v: &Value, path: &[&str]) -> bool {
    path_at(v, path).and_then(Value::as_bool).unwrap_or(false)
}

/// Turns a YouTube/Google error body into a readable sentence.
fn api_error(status: u16, body: &str) -> String {
    let json: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let message = str_at(&json, &["error", "message"])
        .or_else(|| str_at(&json, &["error_description"]))
        .or_else(|| str_at(&json, &["error"]))
        .unwrap_or_else(|| body.chars().take(200).collect());
    let reason = str_at(&json, &["error", "errors", "0", "reason"]).unwrap_or_default();

    let hint = match reason.as_str() {
        "liveStreamingNotEnabled" => " Live streaming isn't enabled on this channel; enable it at youtube.com/features (it can take up to 24 hours).",
        "quotaExceeded" | "rateLimitExceeded" => " The daily YouTube API quota is used up; it resets at midnight Pacific time.",
        "insufficientPermissions" => " Sign out and sign in again to grant access.",
        _ => "",
    };
    format!("YouTube error {status}: {message}.{hint}")
}

fn random_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[n as usize & 63] as char);
        }
    }
    out
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Reads query parameters out of an HTTP request line like
/// `GET /?code=abc&state=xyz HTTP/1.1`.
fn query_params(request: &str) -> Vec<(String, String)> {
    let path = request.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("");
    let query = path.split_once('?').map(|(_, q)| q).unwrap_or("");
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

async fn wait_for_code(listener: TcpListener, expected_state: &str) -> YtResult<String> {
    loop {
        let (mut stream, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 8192];
        let n = stream.read(&mut buf).await.unwrap_or(0);
        let request = String::from_utf8_lossy(&buf[..n]).into_owned();
        let params = query_params(&request);
        let get = |name: &str| params.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());

        let (status_line, page, outcome) = if let Some(error) = get("error") {
            (
                "200 OK",
                "Sign-in was cancelled. You can close this tab and go back to Fin Studio.",
                Some(Err(format!("Sign-in failed: {error}"))),
            )
        } else if let (Some(code), Some(state)) = (get("code"), get("state")) {
            if state == expected_state {
                (
                    "200 OK",
                    "Signed in. You can close this tab and go back to Fin Studio.",
                    Some(Ok(code)),
                )
            } else {
                ("400 Bad Request", "Sign-in state did not match. Please try again.", None)
            }
        } else {
            // Browsers also ask for /favicon.ico and similar; ignore them.
            ("404 Not Found", "Not found.", None)
        };

        let html = format!("<!doctype html><meta charset=\"utf-8\"><title>Fin Studio</title><body style=\"font-family:sans-serif;padding:2em\"><p>{page}</p></body>");
        let response = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
            html.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;

        if let Some(result) = outcome {
            return result;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_matches_known_vector() {
        // RFC 4648 test vector: "foobar" -> "Zm9vYmFy"
        assert_eq!(base64url(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64url(b"fo"), "Zm8");
    }

    #[test]
    fn percent_round_trip() {
        let original = "a b/c?d=é&e";
        assert_eq!(percent_decode(&percent_encode(original)), original);
    }

    #[test]
    fn parses_redirect_request() {
        let params = query_params("GET /?code=4%2Fabc&state=xyz HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(params.contains(&("code".to_string(), "4/abc".to_string())));
        assert!(params.contains(&("state".to_string(), "xyz".to_string())));
    }

    #[test]
    fn json_path_walks_arrays() {
        let v: Value = serde_json::from_str(r#"{"items":[{"snippet":{"title":"hi"}}]}"#).unwrap();
        assert_eq!(str_at(&v, &["items", "0", "snippet", "title"]).as_deref(), Some("hi"));
    }
}
