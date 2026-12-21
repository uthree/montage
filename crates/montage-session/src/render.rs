//! Offscreen wgpu frame rendering, contact sheet generation, and ffmpeg video export.

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::{ImageBuffer, Rgba, RgbaImage};
use montage_audio::{AudioPreviewPlayer, mix_project_audio, write_wav};
use montage_core::{
    AssetId, ClipSource, MediaAsset, MediaKind, Project, TextOverlay, TrackKind, Transform2D,
    frames_to_secs,
};
use montage_gpu::{GpuCompositor, LayerFit, RenderLayer, TextRasterizer};
use montage_media::{
    DecodedFrame, FfmpegDecoder, FfmpegEncoder, FfmpegPaths, MediaDecoder, VideoEncoder,
    detect_encoders, discover_ffmpeg, probe_media,
};

use crate::error::SessionError;

/// Options controlling video export.
#[derive(Debug, Clone)]
pub struct ExportOptions {
    /// Destination file path (e.g., `out.mp4`).
    pub output_path: PathBuf,
    /// Optional output width override (defaults to project canvas width).
    pub width: Option<u32>,
    /// Optional output height override (defaults to project canvas height).
    pub height: Option<u32>,
    /// Optional encoder override (defaults to the best detected encoder).
    pub encoder: Option<VideoEncoder>,
}

/// Summary returned after a completed video export.
#[derive(Debug, Clone)]
pub struct ExportReport {
    /// Final output path.
    pub output_path: PathBuf,
    /// Total video frames written.
    pub frames_written: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Encoder used.
    pub encoder: VideoEncoder,
}

const MAX_VIDEO_FRAME_CACHE: usize = 96;

/// Shared headless renderer used by preview, AI visual tools (`preview_frame`, `contact_sheet`), and export.
pub struct RenderEngine {
    compositor: Option<GpuCompositor>,
    text_rasterizer: TextRasterizer,
    ffmpeg_paths: Option<FfmpegPaths>,
    still_cache: HashMap<AssetId, DecodedFrame>,
    video_cache: HashMap<(AssetId, u64, u32, u32), DecodedFrame>,
    video_cache_order: VecDeque<(AssetId, u64, u32, u32)>,
    audio_pcm_cache: HashMap<(AssetId, u32), Vec<f32>>,
}

impl Default for RenderEngine {
    fn default() -> Self {
        Self::new(None)
    }
}

impl RenderEngine {
    /// Creates a new render engine, discovering `ffmpeg` / `ffprobe` automatically unless overridden.
    pub fn new(ffmpeg_override: Option<&Path>) -> Self {
        let ffmpeg_paths = discover_ffmpeg(ffmpeg_override).ok();
        Self {
            compositor: None,
            text_rasterizer: TextRasterizer::new(),
            ffmpeg_paths,
            still_cache: HashMap::new(),
            video_cache: HashMap::new(),
            video_cache_order: VecDeque::new(),
            audio_pcm_cache: HashMap::new(),
        }
    }

    /// Clears decoded frame and audio PCM caches (e.g., when switching projects).
    pub fn clear_caches(&mut self) {
        self.still_cache.clear();
        self.video_cache.clear();
        self.video_cache_order.clear();
        self.audio_pcm_cache.clear();
    }

    /// Mixes all audible clips in `project` at `sample_rate`, caching per-asset decoded PCM.
    pub fn mix_preview_audio(&mut self, project: &Project, sample_rate: u32) -> Vec<f32> {
        let decoder = FfmpegDecoder::new(self.ffmpeg_paths.clone());
        let mut pcm_map = HashMap::new();
        for asset in &project.assets {
            if !asset.has_audio {
                continue;
            }
            let key = (asset.id.clone(), sample_rate);
            if !self.audio_pcm_cache.contains_key(&key)
                && let Ok(pcm) = decoder.decode_audio_pcm(&asset.path, sample_rate)
            {
                self.audio_pcm_cache.insert(key.clone(), pcm);
            }
            if let Some(pcm) = self.audio_pcm_cache.get(&key) {
                pcm_map.insert(asset.id.clone(), pcm.clone());
            }
        }
        if pcm_map.is_empty() {
            return Vec::new();
        }
        mix_project_audio(project, &pcm_map, sample_rate)
    }

    /// Returns the discovered `ffmpeg` / `ffprobe` paths, if available.
    pub fn ffmpeg_paths(&self) -> Option<&FfmpegPaths> {
        self.ffmpeg_paths.as_ref()
    }

    /// Re-runs `ffmpeg` discovery with an optional manual path override.
    pub fn set_ffmpeg_override(&mut self, override_path: Option<&Path>) -> Option<&FfmpegPaths> {
        self.ffmpeg_paths = discover_ffmpeg(override_path).ok();
        self.ffmpeg_paths.as_ref()
    }

    /// Lists available video encoders on the installed `ffmpeg`, if found.
    pub fn available_encoders(&self) -> Vec<VideoEncoder> {
        self.ffmpeg_paths
            .as_ref()
            .map(detect_encoders)
            .unwrap_or_default()
    }

    /// Probes a media file on disk to construct a [`MediaAsset`].
    pub fn probe_asset(&self, path: &Path) -> Result<MediaAsset, SessionError> {
        probe_media(self.ffmpeg_paths.as_ref(), path).map_err(|e| SessionError::Media(e.to_string()))
    }

    fn compositor_mut(&mut self) -> Result<&mut GpuCompositor, SessionError> {
        if self.compositor.is_none() {
            let gpu = GpuCompositor::new().map_err(|e| SessionError::Render(e.to_string()))?;
            self.compositor = Some(gpu);
        }
        Ok(self.compositor.as_mut().expect("compositor initialized"))
    }

    /// Renders a single composited RGBA8 frame at timeline `frame` and resolution `width x height`.
    pub fn render_frame(
        &mut self,
        project: &Project,
        frame: u64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, SessionError> {
        let width = width.max(2);
        let height = height.max(2);
        let scale_ratio = width as f32 / project.canvas.width.max(1) as f32;
        let fps = project.canvas.fps;
        let decoder = FfmpegDecoder::new(self.ffmpeg_paths.clone());

        struct PreparedLayer {
            width: u32,
            height: u32,
            rgba: Vec<u8>,
            transform: Transform2D,
            effective_opacity: f32,
            color: montage_core::ColorGrade,
            fit: LayerFit,
        }

        let mut prepared = Vec::new();

        for track in &project.tracks {
            if track.kind != TrackKind::Video || track.hidden {
                continue;
            }
            for clip in &track.clips {
                if !clip.contains_frame(frame) {
                    continue;
                }
                let effective_opacity = clip.effective_opacity(frame);
                if effective_opacity <= 0.0 {
                    continue;
                }
                let scaled_transform = Transform2D {
                    x: clip.transform.x * scale_ratio,
                    y: clip.transform.y * scale_ratio,
                    ..clip.transform
                };

                match &clip.source {
                    ClipSource::Color { rgba } => {
                        let px = [
                            (rgba[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                            (rgba[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                            (rgba[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                            (rgba[3].clamp(0.0, 1.0) * 255.0).round() as u8,
                        ];
                        prepared.push(PreparedLayer {
                            width: 1,
                            height: 1,
                            rgba: px.to_vec(),
                            transform: scaled_transform,
                            effective_opacity,
                            color: clip.color,
                            fit: LayerFit::Fill,
                        });
                    }
                    ClipSource::Text(overlay) => {
                        let scaled_overlay = TextOverlay {
                            font_size: (overlay.font_size * scale_ratio).max(8.0),
                            box_width: overlay.box_width.map(|w| w * scale_ratio),
                            ..overlay.clone()
                        };
                        let raster = self.text_rasterizer.rasterize(&scaled_overlay, width);
                        prepared.push(PreparedLayer {
                            width: raster.width,
                            height: raster.height,
                            rgba: raster.rgba.clone(),
                            transform: scaled_transform,
                            effective_opacity,
                            color: clip.color,
                            fit: LayerFit::Native,
                        });
                    }
                    ClipSource::Media {
                        asset_id,
                        source_in_frame,
                    } => {
                        let Some(asset) = project.asset(asset_id) else {
                            continue;
                        };
                        match asset.kind {
                            MediaKind::Image => {
                                if !self.still_cache.contains_key(asset_id)
                                    && let Ok(decoded) =
                                        decoder.decode_video_frame(&asset.path, 0.0, width, height)
                                {
                                    self.still_cache.insert(asset_id.clone(), decoded);
                                }
                                if let Some(cached) = self.still_cache.get(asset_id) {
                                    prepared.push(PreparedLayer {
                                        width: cached.width,
                                        height: cached.height,
                                        rgba: cached.rgba.clone(),
                                        transform: scaled_transform,
                                        effective_opacity,
                                        color: clip.color,
                                        fit: LayerFit::Contain,
                                    });
                                }
                            }
                            MediaKind::Video => {
                                let source_frame = source_in_frame + (frame - clip.start_frame);
                                let cache_key = (asset_id.clone(), source_frame, width, height);
                                if !self.video_cache.contains_key(&cache_key) {
                                    let ts = frames_to_secs(source_frame, fps);
                                    if let Ok(decoded) =
                                        decoder.decode_video_frame(&asset.path, ts, width, height)
                                    {
                                        if self.video_cache_order.len() >= MAX_VIDEO_FRAME_CACHE
                                            && let Some(oldest) = self.video_cache_order.pop_front()
                                        {
                                            self.video_cache.remove(&oldest);
                                        }
                                        self.video_cache_order.push_back(cache_key.clone());
                                        self.video_cache.insert(cache_key.clone(), decoded);
                                    }
                                }
                                if let Some(decoded) = self.video_cache.get(&cache_key) {
                                    prepared.push(PreparedLayer {
                                        width: decoded.width,
                                        height: decoded.height,
                                        rgba: decoded.rgba.clone(),
                                        transform: scaled_transform,
                                        effective_opacity,
                                        color: clip.color,
                                        fit: LayerFit::Contain,
                                    });
                                }
                            }
                            MediaKind::Audio => {}
                        }
                    }
                }
            }
        }

        let layers: Vec<RenderLayer<'_>> = prepared
            .iter()
            .map(|p| RenderLayer {
                width: p.width,
                height: p.height,
                rgba: &p.rgba,
                transform: p.transform,
                effective_opacity: p.effective_opacity,
                color: p.color,
                fit: p.fit,
            })
            .collect();

        let compositor = self.compositor_mut()?;
        compositor
            .render_frame(width, height, project.canvas.background_color, &layers)
            .map_err(|e| SessionError::Render(e.to_string()))
    }

    /// Renders a single frame and encodes it as PNG bytes.
    pub fn render_frame_png(
        &mut self,
        project: &Project,
        frame: u64,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, SessionError> {
        let rgba = self.render_frame(project, frame, width, height)?;
        encode_rgba_to_png(&rgba, width, height)
    }

    /// Renders a contact sheet grid (`cols x rows`) sampling `[start_frame, end_frame]` as PNG bytes.
    pub fn render_contact_sheet_png(
        &mut self,
        project: &Project,
        start_frame: u64,
        end_frame: u64,
        cols: u32,
        rows: u32,
        cell_width: u32,
    ) -> Result<Vec<u8>, SessionError> {
        let cols = cols.clamp(1, 8);
        let rows = rows.clamp(1, 8);
        let cell_w = cell_width.clamp(64, 640);
        let aspect =
            project.canvas.height.max(1) as f32 / project.canvas.width.max(1) as f32;
        let cell_h = ((cell_w as f32 * aspect).round() as u32).max(36);
        let count = (cols * rows) as usize;
        let span = end_frame.saturating_sub(start_frame);

        let sheet_w = cols * cell_w;
        let sheet_h = rows * cell_h;
        let mut sheet: RgbaImage = ImageBuffer::from_pixel(sheet_w, sheet_h, Rgba([16, 16, 18, 255]));

        for i in 0..count {
            let f = if count <= 1 {
                start_frame
            } else {
                start_frame + (span * i as u64) / (count as u64 - 1)
            };
            let rgba = self.render_frame(project, f, cell_w, cell_h)?;
            let cell_img: RgbaImage = ImageBuffer::from_raw(cell_w, cell_h, rgba)
                .ok_or_else(|| SessionError::Render("invalid cell buffer".into()))?;
            let cx = (i as u32 % cols) * cell_w;
            let cy = (i as u32 / cols) * cell_h;
            image::imageops::overlay(&mut sheet, &cell_img, i64::from(cx), i64::from(cy));
        }

        encode_rgba_to_png(sheet.as_raw(), sheet_w, sheet_h)
    }

    /// Exports the entire project timeline to a video file via `wgpu` + external `ffmpeg`.
    ///
    /// `on_progress(current_frame, total_frames)` is called after each frame; returning `false` cancels the export.
    pub fn export_video(
        &mut self,
        project: &Project,
        options: &ExportOptions,
        mut on_progress: impl FnMut(u64, u64) -> bool,
    ) -> Result<ExportReport, SessionError> {
        let paths = self.ffmpeg_paths.clone().ok_or_else(|| {
            SessionError::Media(format!(
                "ffmpeg not found. Install via `{}`.",
                montage_media::install_command()
            ))
        })?;

        let total_frames = project.duration_frames();
        if total_frames == 0 {
            return Err(SessionError::Render(
                "timeline is empty; nothing to export".into(),
            ));
        }

        let width = options.width.unwrap_or(project.canvas.width).max(2);
        let height = options.height.unwrap_or(project.canvas.height).max(2);
        // Ensure even dimensions for YUV420P compatibility.
        let width = width - (width % 2);
        let height = height - (height % 2);

        let encoder_candidates: Vec<VideoEncoder> = match options.encoder {
            Some(explicit) => vec![explicit],
            None => detect_encoders(&paths),
        };

        // Decode & mix audio if any audible media assets exist.
        let sample_rate = project.canvas.sample_rate;
        let decoder = FfmpegDecoder::new(Some(paths.clone()));
        let mut pcm_map = HashMap::new();
        for asset in &project.assets {
            if asset.has_audio
                && let Ok(pcm) = decoder.decode_audio_pcm(&asset.path, sample_rate)
            {
                pcm_map.insert(asset.id.clone(), pcm);
            }
        }

        let temp_wav = if !pcm_map.is_empty() {
            let mixed = mix_project_audio(project, &pcm_map, sample_rate);
            if !mixed.is_empty() {
                let wav = tempfile::Builder::new()
                    .prefix("montage-mix-")
                    .suffix(".wav")
                    .tempfile()
                    .map_err(|e| SessionError::Audio(e.to_string()))?;
                write_wav(wav.path(), &mixed, sample_rate)
                    .map_err(|e| SessionError::Audio(e.to_string()))?;
                Some(wav)
            } else {
                None
            }
        } else {
            None
        };

        let mut last_err = None;
        for encoder_kind in encoder_candidates {
            let mut encoder = match FfmpegEncoder::spawn(
                &paths,
                &options.output_path,
                width,
                height,
                project.canvas.fps,
                encoder_kind,
                temp_wav.as_ref().map(|w| w.path()),
            ) {
                Ok(enc) => enc,
                Err(e) => {
                    last_err = Some(SessionError::Media(e.to_string()));
                    continue;
                }
            };

            let mut written = 0u64;
            let mut cancelled = false;
            let mut write_failed = None;
            for frame in 0..total_frames {
                let rgba = self.render_frame(project, frame, width, height)?;
                if let Err(e) = encoder.write_frame(&rgba) {
                    write_failed = Some(SessionError::Media(e.to_string()));
                    break;
                }
                written += 1;
                if !on_progress(written, total_frames) {
                    cancelled = true;
                    break;
                }
            }

            if let Some(err) = write_failed {
                let _ = encoder.finish();
                last_err = Some(err);
                continue;
            }

            match encoder.finish() {
                Ok(()) => {
                    if cancelled {
                        let _ = std::fs::remove_file(&options.output_path);
                        return Err(SessionError::Media("export cancelled".into()));
                    }
                    return Ok(ExportReport {
                        output_path: options.output_path.clone(),
                        frames_written: written,
                        width,
                        height,
                        encoder: encoder_kind,
                    });
                }
                Err(e) => {
                    last_err = Some(SessionError::Media(e.to_string()));
                    continue;
                }
            }
        }

        Err(last_err.unwrap_or_else(|| SessionError::Media("no working ffmpeg encoder found".into())))
    }
}

/// Session-level audio preview controller wrapping `montage-audio::AudioPreviewPlayer`.
pub struct AudioPlayback {
    player: AudioPreviewPlayer,
    sample_rate: u32,
    dirty: bool,
}

impl AudioPlayback {
    /// Opens the system default audio output device for timeline preview playback.
    pub fn new() -> Result<Self, SessionError> {
        let (player, sample_rate) =
            AudioPreviewPlayer::new().map_err(|e| SessionError::Audio(e.to_string()))?;
        Ok(Self {
            player,
            sample_rate,
            dirty: true,
        })
    }

    /// Marks the mixed preview audio buffer as stale so it will be rebuilt before the next play.
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// Starts synchronized audio playback from timeline `frame`.
    pub fn play_from_frame(
        &mut self,
        project: &Project,
        renderer: &mut RenderEngine,
        frame: u64,
    ) {
        if self.dirty {
            let pcm = renderer.mix_preview_audio(project, self.sample_rate);
            self.player.set_buffer(pcm);
            self.dirty = false;
        }
        let secs = frames_to_secs(frame, project.canvas.fps);
        let sample_frame = (secs * f64::from(self.sample_rate)).round() as usize;
        self.player.play_from(sample_frame);
    }

    /// Pauses audio playback.
    pub fn pause(&self) {
        self.player.pause();
    }
}

fn encode_rgba_to_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, SessionError> {
    let img: RgbaImage = ImageBuffer::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| SessionError::Render("invalid RGBA buffer dimensions".into()))?;
    let mut bytes = Cursor::new(Vec::new());
    img.write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|e| SessionError::Render(e.to_string()))?;
    Ok(bytes.into_inner())
}
