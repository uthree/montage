//! Pure-Rust text overlay rasterizer powered by `cosmic-text` (full Unicode & CJK shaping,
//! anti-aliased outline stroke / 袋文字, and soft drop shadow).

use std::collections::HashMap;

use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Wrap};
use montage_core::{TextAlign, TextOverlay};

/// Rasterized RGBA8 bitmap produced from a [`TextOverlay`].
#[derive(Debug, Clone)]
pub struct RasterizedText {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixel data.
    pub rgba: Vec<u8>,
}

/// System-font text rasterizer with an internal cache to avoid re-shaping static captions every frame.
pub struct TextRasterizer {
    font_system: FontSystem,
    swash_cache: SwashCache,
    cache: HashMap<String, RasterizedText>,
}

impl Default for TextRasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl TextRasterizer {
    /// Initializes the rasterizer and loads installed system fonts.
    pub fn new() -> Self {
        Self {
            font_system: FontSystem::new(),
            swash_cache: SwashCache::new(),
            cache: HashMap::new(),
        }
    }

    /// Rasterizes `overlay` for a target canvas of `canvas_width` pixels (cached by parameters).
    pub fn rasterize(&mut self, overlay: &TextOverlay, canvas_width: u32) -> &RasterizedText {
        let key = format!(
            "{}|{:?}|{:.2}|{:?}|{:?}|{:?}|{:.2}|{:?}|{:?}|{:?}|{:.2}|{:?}|{}",
            overlay.text,
            overlay.font_family,
            overlay.font_size,
            overlay.color,
            overlay.background_color,
            overlay.outline_color,
            overlay.outline_width,
            overlay.shadow_color,
            overlay.shadow_offset,
            overlay.align,
            overlay.line_height,
            overlay.box_width,
            canvas_width
        );

        if !self.cache.contains_key(&key) {
            let rendered = self.render_uncached(overlay, canvas_width);
            if self.cache.len() > 128 {
                self.cache.clear();
            }
            self.cache.insert(key.clone(), rendered);
        }

        self.cache.get(&key).expect("just inserted")
    }

    fn render_uncached(&mut self, overlay: &TextOverlay, canvas_width: u32) -> RasterizedText {
        let font_size = overlay.font_size.clamp(8.0, 400.0);
        let line_height = (font_size * overlay.line_height.clamp(0.8, 3.0)).max(font_size);
        let max_width = overlay
            .box_width
            .unwrap_or_else(|| (canvas_width as f32 * 0.85).max(120.0))
            .max(64.0);

        let metrics = Metrics::new(font_size, line_height);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        buffer.set_wrap(&mut self.font_system, Wrap::WordOrGlyph);
        buffer.set_size(&mut self.font_system, Some(max_width), None);

        let mut attrs = Attrs::new();
        if let Some(ref fam) = overlay.font_family {
            attrs = attrs.family(Family::Name(fam));
        } else {
            attrs = attrs.family(Family::SansSerif);
        }

        let align = match overlay.align {
            TextAlign::Left => cosmic_text::Align::Left,
            TextAlign::Center => cosmic_text::Align::Center,
            TextAlign::Right => cosmic_text::Align::Right,
        };

        buffer.set_text(
            &mut self.font_system,
            &overlay.text,
            &attrs,
            Shaping::Advanced,
        );
        for line in buffer.lines.iter_mut() {
            line.set_align(Some(align));
        }
        buffer.shape_until_scroll(&mut self.font_system, false);

        // Measure tight layout bounds.
        let mut content_w: f32 = 0.0;
        let mut line_count: usize = 0;
        for run in buffer.layout_runs() {
            content_w = content_w.max(run.line_w);
            line_count += 1;
        }
        let content_h = (line_count.max(1) as f32) * line_height;

        let outline_radius = if overlay.outline_color.is_some() {
            overlay.outline_width.clamp(0.0, 24.0)
        } else {
            0.0
        };
        let shadow_margin_x = if overlay.shadow_color.is_some() {
            overlay.shadow_offset[0].abs().ceil() as u32 + 2
        } else {
            0
        };
        let shadow_margin_y = if overlay.shadow_color.is_some() {
            overlay.shadow_offset[1].abs().ceil() as u32 + 2
        } else {
            0
        };
        let stroke_margin = outline_radius.ceil() as u32 + 2;

        let pad_x =
            ((font_size * 0.45).round().max(12.0) as u32).max(stroke_margin + shadow_margin_x);
        let pad_y =
            ((font_size * 0.30).round().max(8.0) as u32).max(stroke_margin + shadow_margin_y);

        // When centered or right-aligned, cosmic-text lays out against `max_width`.
        let layout_w = if matches!(overlay.align, TextAlign::Left) {
            content_w.ceil().max(1.0) as u32
        } else {
            max_width.ceil().max(1.0) as u32
        };
        let width = (layout_w + pad_x * 2).max(2);
        let height = (content_h.ceil() as u32 + pad_y * 2).max(2);
        let pixel_count = (width as usize) * (height as usize);

        // 1. Rasterize glyph coverage mask into an alpha-only plane.
        let mut glyph_mask = vec![0.0f32; pixel_count];
        let w_i32 = width as i32;
        let h_i32 = height as i32;
        let ox = pad_x as i32;
        let oy = pad_y as i32;

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            Color::rgba(255, 255, 255, 255),
            |x, y, _w, _h, color| {
                let px = x + ox;
                let py = y + oy;
                if px < 0 || py < 0 || px >= w_i32 || py >= h_i32 {
                    return;
                }
                let a = f32::from(color.a()) / 255.0;
                if a <= 0.0 {
                    return;
                }
                let idx = (py as usize) * (width as usize) + (px as usize);
                // Porter-Duff over for overlapping glyph coverage.
                glyph_mask[idx] = a + glyph_mask[idx] * (1.0 - a);
            },
        );

        // 2. Compute dilated circular outline mask if enabled.
        let outline_mask = if outline_radius > 0.05 {
            Some(dilate_circle_mask(
                &glyph_mask,
                width,
                height,
                outline_radius,
            ))
        } else {
            None
        };

        // 3. Allocate RGBA output and fill optional background plate.
        let mut rgba = vec![0u8; pixel_count * 4];
        if let Some(bg) = overlay.background_color {
            let r = to_u8(bg[0]);
            let g = to_u8(bg[1]);
            let b = to_u8(bg[2]);
            let a = to_u8(bg[3]);
            let (pixels, _) = rgba.as_chunks_mut::<4>();
            for px in pixels {
                *px = [r, g, b, a];
            }
        }

        // 4. Composite soft drop shadow (uses dilated silhouette when outline is active).
        if let Some(sh_col) = overlay.shadow_color {
            let base_mask = outline_mask.as_deref().unwrap_or(&glyph_mask);
            let dx = overlay.shadow_offset[0].round() as i32;
            let dy = overlay.shadow_offset[1].round() as i32;
            composite_soft_shadow(&mut rgba, base_mask, width, height, dx, dy, sh_col);
        }

        // 5. Composite anti-aliased outline (袋文字).
        if let (Some(out_col), Some(ref mask)) = (overlay.outline_color, outline_mask) {
            composite_mask(&mut rgba, mask, out_col);
        }

        // 6. Composite foreground glyph fill on top.
        composite_mask(&mut rgba, &glyph_mask, overlay.color);

        RasterizedText {
            width,
            height,
            rgba,
        }
    }
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Circular anti-aliased morphological dilation of a grayscale mask (`0.0..=1.0`).
fn dilate_circle_mask(mask: &[f32], width: u32, height: u32, radius: f32) -> Vec<f32> {
    let w = width as usize;
    let h = height as usize;
    let r_ceil = radius.ceil() as i32;
    let mut offsets: Vec<(i32, i32, f32)> = Vec::new();
    for dy in -r_ceil..=r_ceil {
        for dx in -r_ceil..=r_ceil {
            let dist = ((dx * dx + dy * dy) as f32).sqrt();
            if dist <= radius + 0.5 {
                let weight = (radius + 0.5 - dist).clamp(0.0, 1.0);
                offsets.push((dx, dy, weight));
            }
        }
    }

    let mut out = vec![0.0f32; w * h];
    let w_i = width as i32;
    let h_i = height as i32;

    for y in 0..h {
        for x in 0..w {
            let src = mask[y * w + x];
            if src <= 0.001 {
                continue;
            }
            let xi = x as i32;
            let yi = y as i32;
            for &(dx, dy, weight) in &offsets {
                let nx = xi + dx;
                let ny = yi + dy;
                if nx < 0 || ny < 0 || nx >= w_i || ny >= h_i {
                    continue;
                }
                let nidx = (ny as usize) * w + (nx as usize);
                let v = src * weight;
                if v > out[nidx] {
                    out[nidx] = v;
                }
            }
        }
    }

    out
}

/// Composites a 3x3 box-blurred offset drop shadow from `mask`.
fn composite_soft_shadow(
    rgba: &mut [u8],
    mask: &[f32],
    width: u32,
    height: u32,
    dx: i32,
    dy: i32,
    color: [f32; 4],
) {
    let w = width as i32;
    let h = height as i32;
    let base_a = color[3].clamp(0.0, 1.0);
    if base_a <= 0.0 {
        return;
    }

    for y in 0..h {
        let sy = y - dy;
        for x in 0..w {
            let sx = x - dx;
            let mut acc = 0.0f32;
            let mut count = 0.0f32;
            for ky in -1..=1 {
                let py = sy + ky;
                if py < 0 || py >= h {
                    continue;
                }
                let row = (py as usize) * (width as usize);
                for kx in -1..=1 {
                    let px = sx + kx;
                    if px < 0 || px >= w {
                        continue;
                    }
                    acc += mask[row + (px as usize)];
                    count += 1.0;
                }
            }
            if count <= 0.0 {
                continue;
            }
            let src_a = (acc / count) * base_a;
            if src_a <= 0.001 {
                continue;
            }
            let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
            blend_over_pixel(&mut rgba[idx..idx + 4], color, src_a);
        }
    }
}

fn composite_mask(rgba: &mut [u8], mask: &[f32], color: [f32; 4]) {
    let base_a = color[3].clamp(0.0, 1.0);
    if base_a <= 0.0 {
        return;
    }
    let (pixels, _) = rgba.as_chunks_mut::<4>();
    for (px, &m) in pixels.iter_mut().zip(mask.iter()) {
        let src_a = (m * base_a).clamp(0.0, 1.0);
        if src_a <= 0.001 {
            continue;
        }
        blend_over_pixel(px, color, src_a);
    }
}

fn blend_over_pixel(dst: &mut [u8], src_color: [f32; 4], src_a: f32) {
    let dst_a = f32::from(dst[3]) / 255.0;
    let out_a = src_a + dst_a * (1.0 - src_a);
    if out_a <= 0.0001 {
        return;
    }
    for c in 0..3 {
        let s = src_color[c].clamp(0.0, 1.0);
        let d = f32::from(dst[c]) / 255.0;
        let out = (s * src_a + d * dst_a * (1.0 - src_a)) / out_a;
        dst[c] = to_u8(out);
    }
    dst[3] = to_u8(out_a);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_outline_and_drop_shadow_around_glyphs() {
        let mut rasterizer = TextRasterizer::new();
        let plain = TextOverlay {
            text: "字幕テスト".to_string(),
            font_size: 48.0,
            color: [1.0, 1.0, 1.0, 1.0],
            background_color: None,
            outline_color: None,
            outline_width: 0.0,
            shadow_color: None,
            shadow_offset: [0.0, 0.0],
            align: TextAlign::Left,
            line_height: 1.3,
            box_width: None,
            font_family: None,
        };
        let styled = TextOverlay {
            outline_color: Some([0.1, 0.6, 0.2, 1.0]),
            outline_width: 5.0,
            shadow_color: Some([0.0, 0.0, 0.0, 0.7]),
            shadow_offset: [3.0, 4.0],
            ..plain.clone()
        };

        let plain_img = rasterizer.rasterize(&plain, 1280).clone();
        let styled_img = rasterizer.rasterize(&styled, 1280).clone();

        let count_opaque = |img: &RasterizedText| -> usize {
            img.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 20)
                .count()
        };
        assert!(
            count_opaque(&styled_img) > count_opaque(&plain_img),
            "styled text with outline + shadow must cover more pixels than plain text"
        );
    }
}
