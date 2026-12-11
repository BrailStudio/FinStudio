//! Text rendering for text sources, using the bundled DejaVu Sans font
//! (Bitstream Vera / DejaVu licence: free to use and redistribute).

use std::sync::OnceLock;

static FONT_BYTES: &[u8] = include_bytes!("../assets/DejaVuSans.ttf");

fn font() -> Option<&'static fontdue::Font> {
    static FONT: OnceLock<Option<fontdue::Font>> = OnceLock::new();
    FONT.get_or_init(|| fontdue::Font::from_bytes(FONT_BYTES, fontdue::FontSettings::default()).ok())
        .as_ref()
}

/// A rendered line block as straight-alpha BGRA pixels.
pub struct TextBitmap {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub fn render_text(text: &str, size_px: u32, rgba: [u8; 4]) -> Option<TextBitmap> {
    let font = font()?;
    let size = size_px.clamp(8, 512) as f32;
    let line_metrics = font.horizontal_line_metrics(size)?;
    let ascent = line_metrics.ascent;
    let line_height = line_metrics.new_line_size.ceil().max(1.0) as usize;

    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return None;
    }

    let widest = lines
        .iter()
        .map(|line| line.chars().map(|c| font.metrics(c, size).advance_width).sum::<f32>())
        .fold(0.0f32, f32::max);
    let width = widest.ceil() as usize + 4;
    let height = line_height * lines.len() + 4;
    let mut data = vec![0u8; width * height * 4];

    for (row_index, line) in lines.iter().enumerate() {
        let baseline = (row_index * line_height) as f32 + ascent + 2.0;
        let mut pen_x = 2.0f32;
        for ch in line.chars() {
            let (metrics, coverage) = font.rasterize(ch, size);
            let left = pen_x.round() as i32 + metrics.xmin;
            let top = baseline.round() as i32 - metrics.height as i32 - metrics.ymin;
            for gy in 0..metrics.height {
                for gx in 0..metrics.width {
                    let px = left + gx as i32;
                    let py = top + gy as i32;
                    if px < 0 || py < 0 || px as usize >= width || py as usize >= height {
                        continue;
                    }
                    let alpha = (coverage[gy * metrics.width + gx] as u32 * rgba[3] as u32 / 255) as u8;
                    let at = (py as usize * width + px as usize) * 4;
                    // Overlapping glyph edges keep the stronger coverage.
                    if alpha > data[at + 3] {
                        data[at] = rgba[2];
                        data[at + 1] = rgba[1];
                        data[at + 2] = rgba[0];
                        data[at + 3] = alpha;
                    }
                }
            }
            pen_x += metrics.advance_width;
        }
    }

    Some(TextBitmap { width: width as u32, height: height as u32, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_visible_pixels() {
        let bmp = render_text("Hi", 32, [255, 255, 255, 255]).expect("font should load");
        assert!(bmp.width > 4 && bmp.height > 4);
        assert!(bmp.data.chunks_exact(4).any(|p| p[3] > 0));
    }

    #[test]
    fn empty_text_is_none() {
        assert!(render_text("", 32, [0, 0, 0, 255]).is_none());
    }
}
