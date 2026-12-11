//! Scene transitions: blend two fully rendered canvases of equal size.

use crate::canvas::Canvas;
use crate::model::TransitionKind;

/// Smoothstep easing so motion starts and ends gently.
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Renders the frame at `progress` (0.0 = all `from`, 1.0 = all `to`)
/// into `out`. All three canvases must have the same dimensions;
/// otherwise `out` is left untouched.
pub fn render_transition(
    kind: TransitionKind,
    from: &Canvas,
    to: &Canvas,
    progress: f32,
    out: &mut Canvas,
) {
    if from.width != to.width
        || from.height != to.height
        || out.width != from.width
        || out.height != from.height
    {
        return;
    }

    let t = ease(progress);
    let w = from.width as usize;
    let h = from.height as usize;
    let stride = w * 4;

    match kind {
        TransitionKind::Cut => {
            out.data.copy_from_slice(&to.data);
        }
        // The scene swaps at the midpoint; the engine draws the stinger
        // image over it.
        TransitionKind::Stinger => {
            let source = if progress < 0.5 { from } else { to };
            out.data.copy_from_slice(&source.data);
        }
        TransitionKind::Fade => {
            let weight = (t * 256.0).round().clamp(0.0, 256.0) as u32;
            for ((o, &a), &b) in out.data.iter_mut().zip(&from.data).zip(&to.data) {
                *o = ((a as u32 * (256 - weight) + b as u32 * weight) >> 8) as u8;
            }
        }
        // "Slide" pushes: the old scene moves out while the new one moves in.
        TransitionKind::SlideLeft => {
            let off = ((t * w as f32).round() as usize).min(w);
            for y in 0..h {
                let row = y * stride;
                let keep = (w - off) * 4;
                out.data[row..row + keep].copy_from_slice(&from.data[row + off * 4..row + stride]);
                out.data[row + keep..row + stride].copy_from_slice(&to.data[row..row + off * 4]);
            }
        }
        TransitionKind::SlideRight => {
            let off = ((t * w as f32).round() as usize).min(w);
            for y in 0..h {
                let row = y * stride;
                out.data[row..row + off * 4]
                    .copy_from_slice(&to.data[row + (w - off) * 4..row + stride]);
                out.data[row + off * 4..row + stride]
                    .copy_from_slice(&from.data[row..row + (w - off) * 4]);
            }
        }
        TransitionKind::SlideUp => {
            let off = ((t * h as f32).round() as usize).min(h);
            let split = (h - off) * stride;
            out.data[..split].copy_from_slice(&from.data[off * stride..]);
            out.data[split..].copy_from_slice(&to.data[..off * stride]);
        }
        TransitionKind::SlideDown => {
            let off = ((t * h as f32).round() as usize).min(h);
            out.data[..off * stride].copy_from_slice(&to.data[(h - off) * stride..]);
            out.data[off * stride..].copy_from_slice(&from.data[..(h - off) * stride]);
        }
        // "Wipe" reveals the new scene behind a moving edge.
        TransitionKind::WipeRight => {
            let off = ((t * w as f32).round() as usize).min(w);
            for y in 0..h {
                let row = y * stride;
                out.data[row..row + off * 4].copy_from_slice(&to.data[row..row + off * 4]);
                out.data[row + off * 4..row + stride]
                    .copy_from_slice(&from.data[row + off * 4..row + stride]);
            }
        }
        TransitionKind::WipeLeft => {
            let off = ((t * w as f32).round() as usize).min(w);
            let edge = (w - off) * 4;
            for y in 0..h {
                let row = y * stride;
                out.data[row..row + edge].copy_from_slice(&from.data[row..row + edge]);
                out.data[row + edge..row + stride].copy_from_slice(&to.data[row + edge..row + stride]);
            }
        }
        TransitionKind::WipeDown => {
            let off = ((t * h as f32).round() as usize).min(h);
            out.data[..off * stride].copy_from_slice(&to.data[..off * stride]);
            out.data[off * stride..].copy_from_slice(&from.data[off * stride..]);
        }
        TransitionKind::WipeUp => {
            let off = ((t * h as f32).round() as usize).min(h);
            let edge = (h - off) * stride;
            out.data[..edge].copy_from_slice(&from.data[..edge]);
            out.data[edge..].copy_from_slice(&to.data[edge..]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(value: u8) -> Canvas {
        let mut c = Canvas::new(4, 2);
        c.data.iter_mut().for_each(|b| *b = value);
        c
    }

    #[test]
    fn fade_endpoints_and_midpoint() {
        let (a, b) = (canvas(0), canvas(200));
        let mut out = canvas(0);
        render_transition(TransitionKind::Fade, &a, &b, 0.0, &mut out);
        assert_eq!(out.data[0], 0);
        render_transition(TransitionKind::Fade, &a, &b, 1.0, &mut out);
        assert_eq!(out.data[0], 200);
        render_transition(TransitionKind::Fade, &a, &b, 0.5, &mut out);
        assert!((out.data[0] as i32 - 100).abs() <= 1);
    }

    #[test]
    fn every_kind_ends_on_the_new_scene_and_starts_on_the_old() {
        let (a, b) = (canvas(10), canvas(90));
        for kind in [
            TransitionKind::Fade,
            TransitionKind::SlideLeft,
            TransitionKind::SlideRight,
            TransitionKind::SlideUp,
            TransitionKind::SlideDown,
            TransitionKind::WipeLeft,
            TransitionKind::WipeRight,
            TransitionKind::WipeUp,
            TransitionKind::WipeDown,
        ] {
            let mut out = canvas(0);
            render_transition(kind, &a, &b, 0.0, &mut out);
            assert!(out.data.iter().all(|&v| v == 10), "{kind:?} start");
            render_transition(kind, &a, &b, 1.0, &mut out);
            assert!(out.data.iter().all(|&v| v == 90), "{kind:?} end");
        }
    }
}
