use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use fin_core::frame::VideoFrame;
use parking_lot::Mutex;
use tokio::sync::broadcast::error::RecvError;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HMONITOR;

use crate::engine::CaptureEngine;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum FeedKey {
    Monitor(isize),
    Window(isize),
}

struct Feed {
    engine: CaptureEngine,
    latest: Arc<Mutex<Option<Arc<VideoFrame>>>>,
}

/// Runs one capture per distinct monitor/window used by any scene and
/// keeps only the newest frame of each, so the scene compositor can read
/// "the latest frame" without ever blocking on a capture.
///
/// Captures start lazily the first time a source is asked for and stop
/// with `stop_all`.
pub struct CaptureHub {
    feeds: Mutex<HashMap<FeedKey, Feed>>,
    failed: Mutex<HashSet<FeedKey>>,
    capture_cursor: bool,
}

impl CaptureHub {
    pub fn new(capture_cursor: bool) -> Self {
        Self {
            feeds: Mutex::new(HashMap::new()),
            failed: Mutex::new(HashSet::new()),
            capture_cursor,
        }
    }

    pub fn monitor_frame(&self, monitor_id: isize) -> Option<Arc<VideoFrame>> {
        self.frame(FeedKey::Monitor(monitor_id))
    }

    pub fn window_frame(&self, hwnd: isize) -> Option<Arc<VideoFrame>> {
        self.frame(FeedKey::Window(hwnd))
    }

    fn frame(&self, key: FeedKey) -> Option<Arc<VideoFrame>> {
        let mut feeds = self.feeds.lock();
        if !feeds.contains_key(&key) {
            if self.failed.lock().contains(&key) {
                return None;
            }
            match self.start_feed(key) {
                Some(feed) => {
                    feeds.insert(key, feed);
                }
                None => {
                    self.failed.lock().insert(key);
                    return None;
                }
            }
        }
        let latest = feeds.get(&key)?.latest.lock().clone();
        latest
    }

    fn start_feed(&self, key: FeedKey) -> Option<Feed> {
        let mut engine = match CaptureEngine::new() {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!("capture engine could not start: {e}");
                return None;
            }
        };

        let started = match key {
            FeedKey::Monitor(id) => engine.start_monitor_capture(HMONITOR(id as *mut _), self.capture_cursor),
            FeedKey::Window(id) => engine.start_window_capture(HWND(id as *mut _), self.capture_cursor),
        };
        if let Err(e) = started {
            tracing::warn!("scene source {key:?} could not be captured: {e}");
            return None;
        }

        let latest: Arc<Mutex<Option<Arc<VideoFrame>>>> = Arc::new(Mutex::new(None));
        let mut rx = engine.handle().subscribe();
        let latest_for_thread = latest.clone();
        let spawned = std::thread::Builder::new().name("fin-hub-feed".into()).spawn(move || loop {
            match rx.blocking_recv() {
                Ok(frame) => *latest_for_thread.lock() = Some(frame),
                Err(RecvError::Lagged(_)) => continue,
                // The engine was dropped/stopped: the sender is gone.
                Err(RecvError::Closed) => break,
            }
        });
        if spawned.is_err() {
            return None;
        }

        Some(Feed { engine, latest })
    }

    /// Stops every capture and forgets previous failures (so a source that
    /// was unavailable can be retried next session).
    pub fn stop_all(&self) {
        let feeds: Vec<Feed> = self.feeds.lock().drain().map(|(_, f)| f).collect();
        for mut feed in feeds {
            feed.engine.stop();
        }
        self.failed.lock().clear();
    }
}
