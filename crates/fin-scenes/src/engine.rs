use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fin_core::frame::{PixelFormat, VideoFrame, VideoFramePayload};
use parking_lot::Mutex;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::canvas::{Bitmap, Canvas, Rect};
use crate::text::render_text;
use crate::model::{
    Scene, SceneCollection, SceneItem, SourceKind, TransitionKind, TransitionSettings,
};
use crate::transitions::render_transition;

/// Supplies live frames for capture-type sources. Implemented by the
/// platform layer (Windows: the capture hub). Must be cheap and
/// non-blocking: it is called once per source per output frame and
/// should just return the newest frame it already has.
pub trait SourceProvider: Send + Sync {
    fn frame(&self, source: &SourceKind) -> Option<Arc<VideoFrame>>;
}

const OUTPUT_CHANNEL_CAPACITY: usize = 8;
const PREVIEW_CHANNEL_CAPACITY: usize = 4;
const PREVIEW_MAX_WIDTH: u32 = 640;
const PREVIEW_INTERVAL: Duration = Duration::from_millis(90);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    /// What is going out (recording / stream).
    Program,
    /// Studio mode's next scene.
    Preview,
}

/// A small JPEG of a scene for the in-app preview.
#[derive(Debug, Clone)]
pub struct PreviewFrame {
    pub kind: PreviewKind,
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

struct ActiveTransition {
    to: Uuid,
    started: Instant,
    duration: Duration,
    kind: TransitionKind,
}

struct State {
    collection: SceneCollection,
    program: Option<Uuid>,
    preview: Option<Uuid>,
    studio_mode: bool,
    transition: TransitionSettings,
    active: Option<ActiveTransition>,
}

impl State {
    fn finish_active(&mut self) {
        if let Some(active) = self.active.take() {
            self.program = Some(active.to);
        }
    }

    fn start_transition(&mut self, to: Uuid) {
        if self.collection.scene(to).is_none() {
            return;
        }
        self.finish_active();
        if self.program == Some(to) {
            return;
        }
        if self.program.is_none()
            || self.transition.kind == TransitionKind::Cut
            || self.transition.duration_ms == 0
        {
            self.program = Some(to);
            return;
        }
        self.active = Some(ActiveTransition {
            to,
            started: Instant::now(),
            duration: Duration::from_millis(self.transition.duration_ms as u64),
            kind: self.transition.kind,
        });
    }
}

struct Shared {
    state: Mutex<State>,
}

/// Composes the active scene (and, during a transition, the incoming one)
/// into BGRA frames at a fixed rate and broadcasts them. Encoders
/// subscribe to the output exactly as they would to a raw capture.
pub struct SceneEngine {
    shared: Arc<Shared>,
    output: broadcast::Sender<Arc<VideoFrame>>,
    preview: broadcast::Sender<Arc<PreviewFrame>>,
    shutdown: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SceneEngine {
    pub fn start(
        collection: SceneCollection,
        provider: Arc<dyn SourceProvider>,
        width: u32,
        height: u32,
        fps: u32,
    ) -> Self {
        let program = collection
            .active
            .filter(|id| collection.scene(*id).is_some())
            .or_else(|| collection.scenes.first().map(|s| s.id));

        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                collection,
                program,
                preview: None,
                studio_mode: false,
                transition: TransitionSettings::default(),
                active: None,
            }),
        });
        let (output, _) = broadcast::channel(OUTPUT_CHANNEL_CAPACITY);
        let (preview, _) = broadcast::channel(PREVIEW_CHANNEL_CAPACITY);
        let shutdown = Arc::new(AtomicBool::new(false));

        let thread = {
            let shared = shared.clone();
            let output = output.clone();
            let preview = preview.clone();
            let shutdown = shutdown.clone();
            std::thread::Builder::new()
                .name("fin-scenes".into())
                .spawn(move || run(shared, provider, output, preview, shutdown, width.max(2), height.max(2), fps.max(1)))
                .expect("failed to spawn fin-scenes thread")
        };

        Self { shared, output, preview, shutdown, thread: Some(thread) }
    }

    /// The output frame stream (what the encoders should subscribe to).
    pub fn sender(&self) -> broadcast::Sender<Arc<VideoFrame>> {
        self.output.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<VideoFrame>> {
        self.output.subscribe()
    }

    /// Small JPEG previews for the app UI. Frames are only produced while
    /// at least one receiver exists.
    pub fn subscribe_preview(&self) -> broadcast::Receiver<Arc<PreviewFrame>> {
        self.preview.subscribe()
    }

    pub fn collection(&self) -> SceneCollection {
        self.shared.state.lock().collection.clone()
    }

    /// Replaces the scene list (edits from the UI). The program scene
    /// stays if it still exists, otherwise the first scene is used.
    pub fn set_collection(&self, collection: SceneCollection) {
        let mut st = self.shared.state.lock();
        st.collection = collection;
        fn exists(id: Option<Uuid>, st: &State) -> bool {
            id.map_or(false, |i| st.collection.scene(i).is_some())
        }
        if !exists(st.program, &st) {
            st.program = st.collection.scenes.first().map(|s| s.id);
            st.active = None;
        }
        if !exists(st.preview, &st) {
            st.preview = None;
        }
    }

    pub fn program_scene(&self) -> Option<Uuid> {
        self.shared.state.lock().program
    }

    pub fn preview_scene(&self) -> Option<Uuid> {
        self.shared.state.lock().preview
    }

    pub fn is_studio_mode(&self) -> bool {
        self.shared.state.lock().studio_mode
    }

    pub fn transition_settings(&self) -> TransitionSettings {
        self.shared.state.lock().transition
    }

    pub fn set_transition(&self, settings: TransitionSettings) {
        self.shared.state.lock().transition = settings;
    }

    /// Normal mode: go live on `scene` using the current transition.
    /// Studio mode: only load it into the preview.
    pub fn switch_to(&self, scene: Uuid) {
        let mut st = self.shared.state.lock();
        if st.studio_mode {
            if st.collection.scene(scene).is_some() {
                st.preview = Some(scene);
            }
        } else {
            st.start_transition(scene);
        }
    }

    pub fn set_studio_mode(&self, enabled: bool) {
        let mut st = self.shared.state.lock();
        st.studio_mode = enabled;
        if !enabled {
            st.preview = None;
        }
    }

    /// Studio mode: send the preview scene to the program with the current
    /// transition; the old program scene becomes the new preview.
    pub fn commit_preview(&self) {
        let mut st = self.shared.state.lock();
        if !st.studio_mode {
            return;
        }
        let Some(target) = st.preview else { return };
        st.finish_active();
        let old = st.program;
        st.start_transition(target);
        st.preview = old;
    }

    pub fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for SceneEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Decoded image sources, loaded once on first use.
struct OwnedBitmap {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

#[derive(Default)]
struct TextCache {
    entries: HashMap<(String, u32, [u8; 4]), Option<Arc<OwnedBitmap>>>,
}

impl TextCache {
    fn get(&mut self, text: &str, size_px: u32, rgba: [u8; 4]) -> Option<Arc<OwnedBitmap>> {
        let key = (text.to_string(), size_px, rgba);
        if let Some(entry) = self.entries.get(&key) {
            return entry.clone();
        }
        if self.entries.len() > 64 {
            self.entries.clear();
        }
        let rendered = render_text(text, size_px, rgba)
            .map(|t| Arc::new(OwnedBitmap { width: t.width, height: t.height, data: t.data }));
        self.entries.insert(key, rendered.clone());
        rendered
    }
}

#[derive(Default)]
struct ImageCache {
    images: HashMap<String, Option<Arc<OwnedBitmap>>>,
}

impl ImageCache {
    fn get(&mut self, path: &str) -> Option<Arc<OwnedBitmap>> {
        if let Some(entry) = self.images.get(path) {
            return entry.clone();
        }
        let loaded = match image::open(path) {
            Ok(img) => {
                let rgba = img.to_rgba8();
                let (width, height) = (rgba.width(), rgba.height());
                let mut data = rgba.into_raw();
                for px in data.chunks_exact_mut(4) {
                    px.swap(0, 2); // RGBA -> BGRA
                }
                Some(Arc::new(OwnedBitmap { width, height, data }))
            }
            Err(e) => {
                tracing::warn!("scene image '{path}' could not be loaded: {e}");
                None
            }
        };
        self.images.insert(path.to_string(), loaded.clone());
        loaded
    }
}

fn item_rect(item: &SceneItem, canvas: &Canvas) -> Rect {
    Rect {
        x: item.x,
        y: item.y,
        w: if item.width == 0 { canvas.width } else { item.width },
        h: if item.height == 0 { canvas.height } else { item.height },
    }
}

fn render_scene(
    canvas: &mut Canvas,
    scene: Option<&Scene>,
    provider: &dyn SourceProvider,
    images: &mut ImageCache,
    texts: &mut TextCache,
) {
    canvas.clear([0, 0, 0, 255]);
    let Some(scene) = scene else { return };

    for item in scene.items.iter().filter(|i| i.visible) {
        let rect = item_rect(item, canvas);
        match &item.source {
            SourceKind::Color { rgba } => {
                canvas.fill_rect(rect, [rgba[2], rgba[1], rgba[0], rgba[3]], item.opacity);
            }
            SourceKind::Text { text, size_px, rgba } => {
                if let Some(bmp_owned) = texts.get(text, *size_px, *rgba) {
                    let bmp = Bitmap {
                        width: bmp_owned.width,
                        height: bmp_owned.height,
                        stride: bmp_owned.width as usize * 4,
                        data: &bmp_owned.data,
                    };
                    // Unsized text items take the text's natural size.
                    let rect = if item.width == 0 && item.height == 0 {
                        Rect { x: item.x, y: item.y, w: bmp_owned.width, h: bmp_owned.height }
                    } else {
                        rect
                    };
                    canvas.draw(&bmp, rect, item.opacity, false, false);
                }
            }
            SourceKind::Image { path } => {
                if let Some(img) = images.get(path) {
                    let bmp = Bitmap {
                        width: img.width,
                        height: img.height,
                        stride: img.width as usize * 4,
                        data: &img.data,
                    };
                    canvas.draw(&bmp, rect, item.opacity, false, item.keep_aspect);
                }
            }
            SourceKind::Display { .. } | SourceKind::Window { .. } => {
                let Some(frame) = provider.frame(&item.source) else { continue };
                if let VideoFramePayload::CpuBuffer { data, format: PixelFormat::Bgra8, stride } =
                    &frame.payload
                {
                    let bmp = Bitmap {
                        width: frame.width,
                        height: frame.height,
                        stride: *stride as usize,
                        data,
                    };
                    canvas.draw(&bmp, rect, item.opacity, true, item.keep_aspect);
                }
            }
        }
    }
}

fn run(
    shared: Arc<Shared>,
    provider: Arc<dyn SourceProvider>,
    output: broadcast::Sender<Arc<VideoFrame>>,
    preview_tx: broadcast::Sender<Arc<PreviewFrame>>,
    shutdown: Arc<AtomicBool>,
    width: u32,
    height: u32,
    fps: u32,
) {
    let frame_period = Duration::from_nanos(1_000_000_000 / fps as u64);
    let start = Instant::now();
    let frame_counter = AtomicU64::new(0);
    let mut images = ImageCache::default();
    let mut texts = TextCache::default();
    let mut studio_canvas = Canvas::new(width, height);
    let mut last_preview = Instant::now() - PREVIEW_INTERVAL;

    let mut program_canvas = Canvas::new(width, height);
    let mut target_canvas = Canvas::new(width, height);
    let mut out_canvas = Canvas::new(width, height);
    let mut next_tick = Instant::now();

    while !shutdown.load(Ordering::Relaxed) {
        // Snapshot just what this frame needs, then release the lock so UI
        // commands never wait on rendering.
        let (program_scene, target_scene, studio_scene, kind, progress, stinger_path) = {
            let mut st = shared.state.lock();

            let mut done = false;
            let mut kind = TransitionKind::Cut;
            let mut progress = 0.0f32;
            let mut target_id = None;
            if let Some(active) = &st.active {
                let elapsed = active.started.elapsed().as_secs_f32();
                progress = (elapsed / active.duration.as_secs_f32().max(0.001)).clamp(0.0, 1.0);
                kind = active.kind;
                target_id = Some(active.to);
                done = progress >= 1.0;
            }
            if done {
                st.finish_active();
                target_id = None;
            }

            let program_scene = st.program.and_then(|id| st.collection.scene(id).cloned());
            let target_scene = target_id.and_then(|id| st.collection.scene(id).cloned());
            let studio_scene = if st.studio_mode {
                st.preview.and_then(|id| st.collection.scene(id).cloned())
            } else {
                None
            };
            let stinger_path = st.collection.stinger_path.clone();
            (program_scene, target_scene, studio_scene, kind, progress, stinger_path)
        };

        render_scene(&mut program_canvas, program_scene.as_ref(), provider.as_ref(), &mut images, &mut texts);

        let finished_canvas: &Canvas = if let Some(target) = target_scene.as_ref() {
            render_scene(&mut target_canvas, Some(target), provider.as_ref(), &mut images, &mut texts);
            render_transition(kind, &program_canvas, &target_canvas, progress, &mut out_canvas);
            if kind == TransitionKind::Stinger {
                if let Some(img) = stinger_path.as_deref().and_then(|p| images.get(p)) {
                    let bmp = Bitmap {
                        width: img.width,
                        height: img.height,
                        stride: img.width as usize * 4,
                        data: &img.data,
                    };
                    // Fully visible at the midpoint, invisible at both ends.
                    let envelope = 1.0 - (2.0 * progress - 1.0).abs();
                    out_canvas.draw(&bmp, Rect { x: 0, y: 0, w: width, h: height }, envelope, false, true);
                }
            }
            &out_canvas
        } else {
            &program_canvas
        };

        let timestamp_100ns = (start.elapsed().as_nanos() / 100) as i64;
        let frame = VideoFrame {
            payload: VideoFramePayload::CpuBuffer {
                data: bytes::Bytes::copy_from_slice(&finished_canvas.data),
                format: PixelFormat::Bgra8,
                stride: width * 4,
            },
            width,
            height,
            timestamp_100ns,
            frame_index: frame_counter.fetch_add(1, Ordering::Relaxed),
        };
        // No subscribers yet is normal (nothing is recording); not an error.
        let _ = output.send(Arc::new(frame));

        // In-app preview: only built while the UI is listening.
        if preview_tx.receiver_count() > 0 && last_preview.elapsed() >= PREVIEW_INTERVAL {
            last_preview = Instant::now();
            if let Some((w, h, jpeg)) = to_jpeg(finished_canvas) {
                let _ = preview_tx.send(Arc::new(PreviewFrame { kind: PreviewKind::Program, width: w, height: h, jpeg }));
            }
            if let Some(scene) = studio_scene.as_ref() {
                render_scene(&mut studio_canvas, Some(scene), provider.as_ref(), &mut images, &mut texts);
                if let Some((w, h, jpeg)) = to_jpeg(&studio_canvas) {
                    let _ = preview_tx.send(Arc::new(PreviewFrame { kind: PreviewKind::Preview, width: w, height: h, jpeg }));
                }
            }
        }

        next_tick += frame_period;
        let now = Instant::now();
        if next_tick > now {
            std::thread::sleep(next_tick - now);
        } else if now - next_tick > frame_period * 4 {
            // Fell badly behind (e.g. the PC stalled): resync instead of
            // rushing to catch up with a burst of frames.
            next_tick = now;
        }
    }
}


/// Downscales a canvas and encodes it as a JPEG for the preview pane.
fn to_jpeg(canvas: &Canvas) -> Option<(u32, u32, Vec<u8>)> {
    let scale = (PREVIEW_MAX_WIDTH as f32 / canvas.width as f32).min(1.0);
    let w = ((canvas.width as f32 * scale).round() as u32).max(2);
    let h = ((canvas.height as f32 * scale).round() as u32).max(2);

    let mut small = Canvas::new(w, h);
    let bmp = Bitmap {
        width: canvas.width,
        height: canvas.height,
        stride: canvas.width as usize * 4,
        data: &canvas.data,
    };
    small.draw(&bmp, Rect { x: 0, y: 0, w, h }, 1.0, true, false);

    let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
    for px in small.data.chunks_exact(4) {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }

    let mut jpeg = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 70);
    encoder.encode(&rgb, w, h, image::ExtendedColorType::Rgb8).ok()?;
    Some((w, h, jpeg))
}
