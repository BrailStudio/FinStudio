//! fin-scenes: OBS-style scenes, a CPU compositor and scene transitions.
//!
//! This crate is deliberately platform-independent (plain Rust, no Windows
//! or FFmpeg APIs). Anything that produces pixels, such as a monitor or
//! window capture, is supplied through the [`SourceProvider`] trait, so the
//! same engine can sit on top of a Linux capture backend later.

pub mod canvas;
pub mod engine;
pub mod model;
pub mod text;
pub mod transitions;

pub use canvas::{Bitmap, Canvas, Rect};
pub use engine::{PreviewFrame, PreviewKind, SceneEngine, SourceProvider};
pub use model::{
    Scene, SceneCollection, SceneItem, SourceKind, TransitionKind, TransitionSettings,
};
