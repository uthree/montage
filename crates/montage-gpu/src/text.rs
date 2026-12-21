//! Pure-Rust text overlay rasterizer powered by `cosmic-text` (full Unicode & CJK shaping).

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
            "{}|{:?}|{:.2}|{:?}|{:?}|{:?}|{:.2}|{:?}|{}",
            overlay.text,
            overlay.font_family,
            overlay.font_size,
            overlay.color,
            overlay.background_color,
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
        let pad_x = (font_size * 0.45).round().max(12.0) as u32;
        let pad_y = (font_size * 0.30).round().max(8.0) as u32;

        // When centered or right-aligned, cosmic-text lays out against `max_width`.
        let layout_w = if matches!(overlay.align, TextAlign::Left) {
            content_w.ceil().max(1.0) as u32
        } else {
            max_width.ceil().max(1.0) as u32
        };
        let width = (layout_w + pad_x * 2).max(2);
        let height = (content_h.ceil() as u32 + pad_y * 2).max(2);

        let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];

        // Fill optional background plate.
        if let Some(bg) = overlay.background_color {
            let r = (bg[0].clamp(0.0, 1.0) * 255.0).round() as u8;
            let g = (bg[1].clamp(0.0, 1.0) * 255.0).round() as u8;
            let b = (bg[2].clamp(0.0, 1.0) * 255.0).round() as u8;
            let a = (bg[3].clamp(0.0, 1.0) * 255.0).round() as u8;
            let (pixels, _) = rgba.as_chunks_mut::<4>();
            for px in pixels {
                *px = [r, g, b, a];
            }
        }

        let text_color = Color::rgba(
            (overlay.color[0].clamp(0.0, 1.0) * 255.0).round() as u8,
            (overlay.color[1].clamp(0.0, 1.0) * 255.0).round() as u8,
            (overlay.color[2].clamp(0.0, 1.0) * 255.0).round() as u8,
            (overlay.color[3].clamp(0.0, 1.0) * 255.0).round() as u8,
        );

        let w_i32 = width as i32;
        let h_i32 = height as i32;
        let ox = pad_x as i32;
        let oy = pad_y as i32;

        buffer.draw(
            &mut self.font_system,
            &mut self.swash_cache,
            text_color,
            |x, y, _w, _h, color| {
                let px = x + ox;
                let py = y + oy;
                if px < 0 || py < 0 || px >= w_i32 || py >= h_i32 {
                    return;
                }
                let src_a = f32::from(color.a()) / 255.0;
                if src_a <= 0.0 {
                    return;
                }
                let idx = ((py as usize) * (width as usize) + (px as usize)) * 4;
                let dst_a = f32::from(rgba[idx + 3]) / 255.0;
                let out_a = src_a + dst_a * (1.0 - src_a);
                if out_a <= 0.0 {
                    return;
                }
                let blend = |src_c: u8, dst_c: u8| -> u8 {
                    let s = f32::from(src_c) / 255.0;
                    let d = f32::from(dst_c) / 255.0;
                    let out = (s * src_a + d * dst_a * (1.0 - src_a)) / out_a;
                    (out.clamp(0.0, 1.0) * 255.0).round() as u8
                };
                rgba[idx] = blend(color.r(), rgba[idx]);
                rgba[idx + 1] = blend(color.g(), rgba[idx + 1]);
                rgba[idx + 2] = blend(color.b(), rgba[idx + 2]);
                rgba[idx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
            },
        );

        RasterizedText {
            width,
            height,
            rgba,
        }
    }
}
