/// A pixel rectangle on the canvas (can extend past its edges).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// A borrowed BGRA8 image. `stride` is the byte distance between rows.
#[derive(Debug, Clone, Copy)]
pub struct Bitmap<'a> {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub data: &'a [u8],
}

impl<'a> Bitmap<'a> {
    fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.stride >= self.width as usize * 4
            && self.data.len() >= self.stride * (self.height as usize - 1) + self.width as usize * 4
    }
}

/// A tightly packed BGRA8 drawing surface (the scene's output frame).
#[derive(Debug, Clone)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Canvas {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height, data: vec![0; width as usize * height as usize * 4] }
    }

    /// Fills the whole canvas with an opaque colour given as BGRA bytes.
    pub fn clear(&mut self, bgra: [u8; 4]) {
        for px in self.data.chunks_exact_mut(4) {
            px.copy_from_slice(&bgra);
        }
    }

    /// Fills a rectangle with a BGRA colour, alpha-blended over what's there.
    pub fn fill_rect(&mut self, rect: Rect, bgra: [u8; 4], opacity: f32) {
        let Some((x0, y0, x1, y1)) = self.clip(rect) else { return };
        let alpha = (bgra[3] as f32 / 255.0 * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        let stride = self.width as usize * 4;
        for y in y0..y1 {
            let row = &mut self.data[y * stride..(y + 1) * stride];
            for x in x0..x1 {
                let px = &mut row[x * 4..x * 4 + 4];
                for c in 0..3 {
                    px[c] = (bgra[c] as f32 * alpha + px[c] as f32 * (1.0 - alpha)).round() as u8;
                }
                px[3] = 255;
            }
        }
    }

    /// Clips `rect` to the canvas; returns (x0, y0, x1, y1) in canvas pixels.
    fn clip(&self, rect: Rect) -> Option<(usize, usize, usize, usize)> {
        let x0 = rect.x.max(0) as i64;
        let y0 = rect.y.max(0) as i64;
        let x1 = (rect.x as i64 + rect.w as i64).min(self.width as i64);
        let y1 = (rect.y as i64 + rect.h as i64).min(self.height as i64);
        if x0 >= x1 || y0 >= y1 {
            None
        } else {
            Some((x0 as usize, y0 as usize, x1 as usize, y1 as usize))
        }
    }

    /// Draws `src` scaled into `dest`.
    ///
    /// * `opaque` ignores the source's alpha channel (screen captures are
    ///   fully opaque even if their alpha byte isn't 255).
    /// * `keep_aspect` letterboxes the image inside `dest`.
    ///
    /// A 1:1, fully opaque draw is a plain row copy, which is the case a
    /// full-screen display source normally hits.
    pub fn draw(&mut self, src: &Bitmap, dest: Rect, opacity: f32, opaque: bool, keep_aspect: bool) {
        if !src.is_valid() || dest.w == 0 || dest.h == 0 {
            return;
        }
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return;
        }

        let dest = if keep_aspect { fit_inside(dest, src.width, src.height) } else { dest };
        let Some((x0, y0, x1, y1)) = self.clip(dest) else { return };
        let canvas_stride = self.width as usize * 4;

        // Fast path: same size, fully opaque.
        if dest.w == src.width && dest.h == src.height && opacity >= 0.999 && opaque {
            let sx0 = (x0 as i64 - dest.x as i64) as usize;
            let sy0 = (y0 as i64 - dest.y as i64) as usize;
            let bytes = (x1 - x0) * 4;
            for (row, y) in (y0..y1).enumerate() {
                let s = (sy0 + row) * src.stride + sx0 * 4;
                let d = y * canvas_stride + x0 * 4;
                self.data[d..d + bytes].copy_from_slice(&src.data[s..s + bytes]);
                // Force alpha to 255 so the output frame is opaque.
                for px in self.data[d..d + bytes].chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
            return;
        }

        // General path: bilinear sampling. Column maps are computed once.
        let scale_x = src.width as f32 / dest.w as f32;
        let scale_y = src.height as f32 / dest.h as f32;
        let max_x = src.width as usize - 1;
        let max_y = src.height as usize - 1;

        let cols: Vec<(usize, usize, f32)> = (x0..x1)
            .map(|dx| {
                let u = ((dx as f32 - dest.x as f32) + 0.5) * scale_x - 0.5;
                let base = u.floor();
                let frac = (u - base).clamp(0.0, 1.0);
                let a = (base.max(0.0) as usize).min(max_x);
                let b = ((base + 1.0).max(0.0) as usize).min(max_x);
                (a, b, frac)
            })
            .collect();

        for dy in y0..y1 {
            let v = ((dy as f32 - dest.y as f32) + 0.5) * scale_y - 0.5;
            let base = v.floor();
            let fy = (v - base).clamp(0.0, 1.0);
            let ya = (base.max(0.0) as usize).min(max_y);
            let yb = ((base + 1.0).max(0.0) as usize).min(max_y);
            let row_a = &src.data[ya * src.stride..ya * src.stride + src.width as usize * 4];
            let row_b = &src.data[yb * src.stride..yb * src.stride + src.width as usize * 4];
            let out_row = &mut self.data[dy * canvas_stride..(dy + 1) * canvas_stride];

            for (i, &(xa, xb, fx)) in cols.iter().enumerate() {
                let out = &mut out_row[(x0 + i) * 4..(x0 + i) * 4 + 4];
                let mut sample = [0f32; 4];
                for c in 0..4 {
                    let top = row_a[xa * 4 + c] as f32 * (1.0 - fx) + row_a[xb * 4 + c] as f32 * fx;
                    let bottom = row_b[xa * 4 + c] as f32 * (1.0 - fx) + row_b[xb * 4 + c] as f32 * fx;
                    sample[c] = top * (1.0 - fy) + bottom * fy;
                }
                let alpha = if opaque { opacity } else { (sample[3] / 255.0 * opacity).clamp(0.0, 1.0) };
                for c in 0..3 {
                    out[c] = (sample[c] * alpha + out[c] as f32 * (1.0 - alpha)).round() as u8;
                }
                out[3] = 255;
            }
        }
    }
}

/// Largest rectangle with the source's aspect ratio that fits inside
/// `dest`, centred.
pub fn fit_inside(dest: Rect, src_w: u32, src_h: u32) -> Rect {
    if src_w == 0 || src_h == 0 {
        return dest;
    }
    let scale = (dest.w as f32 / src_w as f32).min(dest.h as f32 / src_h as f32);
    let w = ((src_w as f32 * scale).round() as u32).max(1);
    let h = ((src_h as f32 * scale).round() as u32).max(1);
    Rect {
        x: dest.x + ((dest.w as i64 - w as i64) / 2) as i32,
        y: dest.y + ((dest.h as i64 - h as i64) / 2) as i32,
        w,
        h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, bgra: [u8; 4]) -> Vec<u8> {
        bgra.iter().copied().cycle().take(w as usize * h as usize * 4).collect()
    }

    #[test]
    fn same_size_draw_copies_pixels() {
        let mut canvas = Canvas::new(4, 4);
        let data = solid(4, 4, [10, 20, 30, 0]);
        let bmp = Bitmap { width: 4, height: 4, stride: 16, data: &data };
        canvas.draw(&bmp, Rect { x: 0, y: 0, w: 4, h: 4 }, 1.0, true, false);
        assert_eq!(&canvas.data[0..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn half_opacity_blends() {
        let mut canvas = Canvas::new(2, 2);
        canvas.clear([0, 0, 0, 255]);
        let data = solid(2, 2, [200, 200, 200, 255]);
        let bmp = Bitmap { width: 2, height: 2, stride: 8, data: &data };
        canvas.draw(&bmp, Rect { x: 0, y: 0, w: 2, h: 2 }, 0.5, true, false);
        assert_eq!(canvas.data[0], 100);
    }

    #[test]
    fn letterbox_centres() {
        let r = fit_inside(Rect { x: 0, y: 0, w: 200, h: 100 }, 100, 100);
        assert_eq!(r, Rect { x: 50, y: 0, w: 100, h: 100 });
    }

    #[test]
    fn offscreen_draw_is_ignored() {
        let mut canvas = Canvas::new(2, 2);
        let data = solid(2, 2, [255, 255, 255, 255]);
        let bmp = Bitmap { width: 2, height: 2, stride: 8, data: &data };
        canvas.draw(&bmp, Rect { x: 10, y: 10, w: 2, h: 2 }, 1.0, true, false);
        assert!(canvas.data.iter().all(|&b| b == 0));
    }
}
