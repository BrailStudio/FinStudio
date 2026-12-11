use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// What produces the pixels for a scene item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceKind {
    /// A whole monitor (`handle_id` as reported by hardware detection).
    Display { monitor_id: isize },
    /// A single window.
    Window { hwnd: isize, title: String },
    /// A PNG/JPEG/BMP/GIF file (first frame only).
    Image { path: String },
    /// A solid colour, RGBA.
    Color { rgba: [u8; 4] },
    /// Text drawn with the bundled DejaVu Sans font. Multi-line allowed.
    Text { text: String, size_px: u32, rgba: [u8; 4] },
}

fn default_true() -> bool {
    true
}
fn default_opacity() -> f32 {
    1.0
}

/// One source placed in a scene. `width`/`height` of 0 mean "fill the
/// whole canvas".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneItem {
    pub id: Uuid,
    pub name: String,
    pub source: SourceKind,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    #[serde(default = "default_true")]
    pub visible: bool,
    /// Letterbox instead of stretching to the item's rectangle.
    #[serde(default = "default_true")]
    pub keep_aspect: bool,
}

impl SceneItem {
    pub fn new(name: impl Into<String>, source: SourceKind) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            source,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            opacity: 1.0,
            visible: true,
            keep_aspect: true,
        }
    }
}

/// A named stack of items, drawn bottom (first) to top (last).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Scene {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub items: Vec<SceneItem>,
}

impl Scene {
    pub fn new(name: impl Into<String>) -> Self {
        Self { id: Uuid::new_v4(), name: name.into(), items: Vec::new() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SceneCollection {
    #[serde(default)]
    pub scenes: Vec<Scene>,
    /// Scene shown when the engine starts.
    #[serde(default)]
    pub active: Option<Uuid>,
    /// Image used by the stinger transition.
    #[serde(default)]
    pub stinger_path: Option<String>,
}

impl SceneCollection {
    pub fn scene(&self, id: Uuid) -> Option<&Scene> {
        self.scenes.iter().find(|s| s.id == id)
    }

    pub fn scene_mut(&mut self, id: Uuid) -> Option<&mut Scene> {
        self.scenes.iter_mut().find(|s| s.id == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    Cut,
    Fade,
    SlideLeft,
    SlideRight,
    SlideUp,
    SlideDown,
    WipeLeft,
    WipeRight,
    WipeUp,
    WipeDown,
    /// An image (set in `SceneCollection::stinger_path`) fades over the
    /// switch, which happens at the midpoint.
    Stinger,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TransitionSettings {
    pub kind: TransitionKind,
    pub duration_ms: u32,
}

impl Default for TransitionSettings {
    fn default() -> Self {
        Self { kind: TransitionKind::Fade, duration_ms: 300 }
    }
}
