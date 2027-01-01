//! Offscreen wgpu frame rendering, contact sheet generation, and ffmpeg video export.

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::path::{Path, PathBuf};

use image::{ImageBuffer, Rgba, RgbaImage};
use montage_audio::{AudioPreviewPlayer, mix_project_audio, write_wav};
use montage_core::{
    AssetId, Clip, ClipId, ClipSource, FrameRate, MediaAsset, MediaKind, Project, TextOverlay,
    TrackKind, Transform2D, frames_to_secs,
};
use montage_gpu::{GpuCompositor, LayerFit, RenderLayer, TextRasterizer};
use montage_media::{
    DecodedFrame, ExportFormat, ExportQuality, FfmpegDecoder, FfmpegEncoder, FfmpegPaths,
    FfmpegStreamDecoder, MediaDecoder, VideoCodec, VideoEncoder, detect_all_encoders,
    detect_encoders, detect_encoders_for_codec, discover_ffmpeg, probe_media,
};

use crate::error::SessionError;
use crate::portrait::{PortraitComposer, PortraitRigInfo};

/// Options controlling video export.
#[derive(Debug, Clone)]
pub struct ExportOptions {
    /// Destination file path (e.g., `out.mp4`, `out.mov`, `out.webm`, `out.mkv`, `out.gif`).
    pub output_path: PathBuf,
    /// Output container format (defaults to format inferred from `output_path`, or MP4).
    pub format: Option<ExportFormat>,
    /// Optional video codec family (defaults to the container's default codec).
    pub codec: Option<VideoCodec>,
    /// Visual quality preset (defaults to [`ExportQuality::High`]).
    pub quality: ExportQuality,
    /// Optional output width override (defaults to project canvas width).
    pub width: Option<u32>,
    /// Optional output height override (defaults to project canvas height).
    pub height: Option<u32>,
    /// Optional output frame rate override (defaults to project canvas FPS).
    pub fps: Option<FrameRate>,
    /// Optional explicit ffmpeg encoder override (takes precedence over `codec`).
    pub encoder: Option<VideoEncoder>,
}

impl ExportOptions {
    /// Creates export options for `output_path` with defaults inferred from its extension.
    pub fn new(output_path: impl Into<PathBuf>) -> Self {
        let output_path = output_path.into();
        let format = ExportFormat::from_path(&output_path);
        Self {
            output_path,
            format,
            codec: None,
            quality: ExportQuality::High,
            width: None,
            height: None,
            fps: None,
            encoder: None,
        }
    }

    /// Resolves the effective output container format.
    pub fn resolved_format(&self) -> ExportFormat {
        self.format
            .or_else(|| ExportFormat::from_path(&self.output_path))
            .unwrap_or(ExportFormat::Mp4)
    }

    /// Resolves the effective video codec for the chosen container format.
    pub fn resolved_codec(&self) -> VideoCodec {
        if let Some(enc) = self.encoder {
            return enc.codec();
        }
        let format = self.resolved_format();
        match self.codec {
            Some(c) if format.supported_codecs().contains(&c) => c,
            _ => format.default_codec(),
        }
    }
}

/// A detected speech or silence interval in seconds.
#[derive(Debug, Clone)]
pub struct AudioSegment {
    /// Segment start time in seconds.
    pub start_secs: f64,
    /// Segment end time in seconds.
    pub end_secs: f64,
    /// Average RMS level in dBFS.
    pub rms_db: f32,
}

/// Summary of silence and speech intervals for an audio-bearing asset.
#[derive(Debug, Clone)]
pub struct AudioAnalysis {
    /// Total duration analyzed in seconds.
    pub duration_secs: f64,
    /// Detected silence intervals longer than the requested minimum.
    pub silence_segments: Vec<AudioSegment>,
    /// Detected active/speech intervals.
    pub active_segments: Vec<AudioSegment>,
}

/// Summary returned after a completed video export.
#[derive(Debug, Clone)]
pub struct ExportReport {
    /// Final output path.
    pub output_path: PathBuf,
    /// Output container format used.
    pub format: ExportFormat,
    /// Quality preset used.
    pub quality: ExportQuality,
    /// Total video frames written.
    pub frames_written: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Output frame rate.
    pub fps: FrameRate,
    /// Encoder used.
    pub encoder: VideoEncoder,
}

const MAX_VIDEO_FRAME_CACHE: usize = 96;

/// Shared headless renderer used by preview, AI visual tools (`preview_frame`, `contact_sheet`), and export.
pub struct RenderEngine {
    compositor: Option<GpuCompositor>,
    text_rasterizer: TextRasterizer,
    portrait_composer: PortraitComposer,
    ffmpeg_paths: Option<FfmpegPaths>,
    still_cache: HashMap<AssetId, DecodedFrame>,
    video_cache: HashMap<(AssetId, u64, u32, u32), DecodedFrame>,
    video_cache_order: VecDeque<(AssetId, u64, u32, u32)>,
    stream_decoders: HashMap<(AssetId, u32, u32), FfmpegStreamDecoder>,
    audio_pcm_cache: HashMap<(AssetId, u32), Vec<f32>>,
    waveform_cache: HashMap<AssetId, Vec<f32>>,
    last_clip_base_sizes: HashMap<ClipId, [f32; 2]>,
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
            portrait_composer: PortraitComposer::new(),
            ffmpeg_paths,
            still_cache: HashMap::new(),
            video_cache: HashMap::new(),
            video_cache_order: VecDeque::new(),
            stream_decoders: HashMap::new(),
            audio_pcm_cache: HashMap::new(),
            waveform_cache: HashMap::new(),
            last_clip_base_sizes: HashMap::new(),
        }
    }

    /// Clears decoded frame and audio PCM caches (e.g., when switching projects).
    pub fn clear_caches(&mut self) {
        self.still_cache.clear();
        self.video_cache.clear();
        self.video_cache_order.clear();
        self.stream_decoders.clear();
        self.audio_pcm_cache.clear();
        self.waveform_cache.clear();
        self.last_clip_base_sizes.clear();
        self.portrait_composer.clear();
    }

    /// Returns the unscaled (`scale = 1.0`) visual dimensions of `clip` in canvas pixels,
    /// matching the `wgpu` compositor's [`LayerFit`] sizing rules.
    pub fn clip_canvas_base_size(&self, project: &Project, clip: &Clip) -> [f32; 2] {
        if let Some(&size) = self.last_clip_base_sizes.get(&clip.id) {
            return size;
        }
        let canvas_w = project.canvas.width.max(1) as f32;
        let canvas_h = project.canvas.height.max(1) as f32;
        match &clip.source {
            ClipSource::Color { .. } => [canvas_w, canvas_h],
            ClipSource::Media { asset_id, .. } => {
                if let Some(asset) = project.asset(asset_id)
                    && let (Some(src_w), Some(src_h)) = (asset.width, asset.height)
                    && src_w > 0
                    && src_h > 0
                {
                    return fit_contain_size(canvas_w, canvas_h, src_w as f32, src_h as f32);
                }
                [canvas_w, canvas_h]
            }
            ClipSource::Text(overlay) => [
                overlay.box_width.unwrap_or(canvas_w * 0.85).max(32.0),
                (overlay.font_size * overlay.line_height).max(32.0),
            ],
            ClipSource::Portrait(_) => [canvas_w * 0.5, canvas_h],
        }
    }

    /// Ensures cached waveform peaks exist for every audio-bearing asset in `project`.
    pub fn ensure_waveforms(&mut self, project: &Project) {
        for asset in &project.assets {
            if asset.has_audio && !self.waveform_cache.contains_key(&asset.id) {
                let _ = self.waveform_peaks(asset, 64);
            }
        }
    }

    /// Returns cached waveform peaks without doing any I/O (for lock-free UI rendering).
    pub fn cached_waveform_peaks(&self, asset_id: &AssetId, bins: usize) -> Option<Vec<f32>> {
        self.waveform_cache
            .get(asset_id)
            .map(|peaks| resample_peaks(peaks, bins))
    }

    /// Returns cached normalized waveform peak buckets (`0.0..=1.0`) for an audio-bearing asset.
    pub fn waveform_peaks(&mut self, asset: &MediaAsset, bins: usize) -> Vec<f32> {
        if !asset.has_audio || bins == 0 {
            return Vec::new();
        }
        if let Some(cached) = self.waveform_cache.get(&asset.id) {
            return resample_peaks(cached, bins);
        }
        let sample_rate = 16_000;
        let pcm = if let Some(cached_pcm) = self.audio_pcm_cache.get(&(asset.id.clone(), 48_000)) {
            cached_pcm.clone()
        } else if let Some(paths) = self.ffmpeg_paths.clone() {
            FfmpegDecoder::new(Some(paths))
                .decode_audio_pcm(&asset.path, sample_rate)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let peaks = montage_audio::compute_waveform_peaks(&pcm, 256);
        self.waveform_cache.insert(asset.id.clone(), peaks.clone());
        resample_peaks(&peaks, bins)
    }

    /// Inspects a standing-character rig (YMM4 folder, `.psd` file, or static image) for its parts/layers.
    pub fn inspect_portrait_rig(
        &mut self,
        rig: &montage_core::PortraitRigKind,
    ) -> Result<PortraitRigInfo, SessionError> {
        self.portrait_composer.inspect_rig(rig)
    }

    /// Analyzes an asset's audio track for silence and active speech segments (for AI rough cuts).
    pub fn analyze_asset_audio(
        &mut self,
        project: &Project,
        asset_id: &AssetId,
        silence_threshold_db: f32,
        min_silence_secs: f64,
    ) -> Result<AudioAnalysis, SessionError> {
        let asset = project
            .asset(asset_id)
            .ok_or_else(|| SessionError::Media(format!("asset not found: {asset_id}")))?
            .clone();
        if !asset.has_audio {
            return Err(SessionError::Audio("asset has no audio stream".into()));
        }
        let sample_rate = 16_000u32;
        let key = (asset_id.clone(), sample_rate);
        if !self.audio_pcm_cache.contains_key(&key) {
            let decoder = FfmpegDecoder::new(self.ffmpeg_paths.clone());
            let pcm = decoder
                .decode_audio_pcm(&asset.path, sample_rate)
                .map_err(|e| SessionError::Media(e.to_string()))?;
            self.audio_pcm_cache.insert(key.clone(), pcm);
        }
        let pcm = self
            .audio_pcm_cache
            .get(&key)
            .ok_or_else(|| SessionError::Audio("failed to decode audio".into()))?;

        let stereo_frames = pcm.len() / 2;
        let duration_secs = stereo_frames as f64 / f64::from(sample_rate);
        let win_frames = (sample_rate as usize / 20).max(1); // 50ms windows
        let win_secs = win_frames as f64 / f64::from(sample_rate);

        let mut silence_segments = Vec::new();
        let mut active_segments = Vec::new();
        let mut cur_silent: Option<(f64, f64, f64, usize)> = None;
        let mut cur_active: Option<(f64, f64, f64, usize)> = None;

        let flush =
            |seg: Option<(f64, f64, f64, usize)>, min_len: f64, out: &mut Vec<AudioSegment>| {
                if let Some((s, e, sum_db, cnt)) = seg
                    && (e - s) >= min_len
                {
                    out.push(AudioSegment {
                        start_secs: s,
                        end_secs: e,
                        rms_db: (sum_db / cnt.max(1) as f64) as f32,
                    });
                }
            };

        let mut offset = 0usize;
        while offset < stereo_frames {
            let end = (offset + win_frames).min(stereo_frames);
            let mut sum_sq = 0.0_f64;
            let count = (end - offset) * 2;
            for &s in &pcm[(offset * 2)..(end * 2)] {
                sum_sq += f64::from(s) * f64::from(s);
            }
            let rms = (sum_sq / count.max(1) as f64).sqrt();
            let db = if rms > 1e-6 {
                (20.0 * rms.log10()) as f32
            } else {
                -120.0
            };
            let t0 = offset as f64 / f64::from(sample_rate);
            let t1 = (t0 + win_secs).min(duration_secs);

            if db <= silence_threshold_db {
                flush(cur_active.take(), 0.05, &mut active_segments);
                match &mut cur_silent {
                    Some((_, e, sum_db, cnt)) => {
                        *e = t1;
                        *sum_db += f64::from(db);
                        *cnt += 1;
                    }
                    None => cur_silent = Some((t0, t1, f64::from(db), 1)),
                }
            } else {
                flush(cur_silent.take(), min_silence_secs, &mut silence_segments);
                match &mut cur_active {
                    Some((_, e, sum_db, cnt)) => {
                        *e = t1;
                        *sum_db += f64::from(db);
                        *cnt += 1;
                    }
                    None => cur_active = Some((t0, t1, f64::from(db), 1)),
                }
            }
            offset = end;
        }
        flush(cur_silent.take(), min_silence_secs, &mut silence_segments);
        flush(cur_active.take(), 0.05, &mut active_segments);

        Ok(AudioAnalysis {
            duration_secs,
            silence_segments,
            active_segments,
        })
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

    /// Lists available H.264 video encoders on the installed `ffmpeg`, if found.
    pub fn available_encoders(&self) -> Vec<VideoEncoder> {
        self.ffmpeg_paths
            .as_ref()
            .map(detect_encoders)
            .unwrap_or_default()
    }

    /// Lists all available video encoders across all supported codecs on the installed `ffmpeg`.
    pub fn available_all_encoders(&self) -> Vec<VideoEncoder> {
        self.ffmpeg_paths
            .as_ref()
            .map(detect_all_encoders)
            .unwrap_or_default()
    }

    /// Probes a media file on disk to construct a [`MediaAsset`].
    pub fn probe_asset(&self, path: &Path) -> Result<MediaAsset, SessionError> {
        probe_media(self.ffmpeg_paths.as_ref(), path)
            .map_err(|e| SessionError::Media(e.to_string()))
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
        self.render_frame_with_transform_override(project, frame, width, height, None)
    }

    /// Renders a single composited RGBA8 frame, optionally overriding one clip's base [`Transform2D`]
    /// without mutating `project` (used for live interactive preview drags).
    pub fn render_frame_with_transform_override(
        &mut self,
        project: &Project,
        frame: u64,
        width: u32,
        height: u32,
        transform_override: Option<(&ClipId, Transform2D)>,
    ) -> Result<Vec<u8>, SessionError> {
        let width = width.max(2);
        let height = height.max(2);
        let canvas_w = project.canvas.width.max(1) as f32;
        let canvas_h = project.canvas.height.max(1) as f32;
        let scale_x_ratio = width as f32 / canvas_w;
        let scale_y_ratio = height as f32 / canvas_h;
        let scale_ratio = scale_x_ratio.min(scale_y_ratio);
        let fps = project.canvas.fps;
        let decoder = FfmpegDecoder::new(self.ffmpeg_paths.clone());

        struct PreparedLayer {
            clip_id: ClipId,
            width: u32,
            height: u32,
            rgba: Vec<u8>,
            transform: Transform2D,
            effective_opacity: f32,
            color: montage_core::ColorGrade,
            effects: montage_core::ClipEffects,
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
                let (eval_transform, effective_opacity) = match transform_override {
                    Some((override_id, override_t)) if override_id == &clip.id => {
                        clip.evaluate_visual_with_transform(frame, canvas_w, canvas_h, override_t)
                    }
                    _ => clip.evaluate_visual(frame, canvas_w, canvas_h),
                };
                if effective_opacity <= 0.0 {
                    continue;
                }
                let scaled_transform = Transform2D {
                    x: eval_transform.x * scale_x_ratio,
                    y: eval_transform.y * scale_y_ratio,
                    ..eval_transform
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
                            clip_id: clip.id.clone(),
                            width: 1,
                            height: 1,
                            rgba: px.to_vec(),
                            transform: scaled_transform,
                            effective_opacity,
                            color: clip.color,
                            effects: clip.effects,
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
                            clip_id: clip.id.clone(),
                            width: raster.width,
                            height: raster.height,
                            rgba: raster.rgba.clone(),
                            transform: scaled_transform,
                            effective_opacity,
                            color: clip.color,
                            effects: clip.effects,
                            fit: LayerFit::Native,
                        });
                    }
                    ClipSource::Portrait(portrait) => {
                        let local_secs = frames_to_secs(frame - clip.start_frame, fps);
                        if let Ok(pf) = self.portrait_composer.render_portrait(
                            clip.id.as_str(),
                            portrait,
                            local_secs,
                        ) {
                            prepared.push(PreparedLayer {
                                clip_id: clip.id.clone(),
                                width: pf.width,
                                height: pf.height,
                                rgba: pf.rgba,
                                transform: scaled_transform,
                                effective_opacity,
                                color: clip.color,
                                effects: clip.effects,
                                fit: LayerFit::Contain,
                            });
                        }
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
                                        clip_id: clip.id.clone(),
                                        width: cached.width,
                                        height: cached.height,
                                        rgba: cached.rgba.clone(),
                                        transform: scaled_transform,
                                        effective_opacity,
                                        color: clip.color,
                                        effects: clip.effects,
                                        fit: LayerFit::Contain,
                                    });
                                }
                            }
                            MediaKind::Video => {
                                let local = frame.saturating_sub(clip.start_frame);
                                let scaled_offset = ((local as f64)
                                    * f64::from(clip.speed.max(0.0)))
                                .round() as u64;
                                let source_frame = source_in_frame.saturating_add(scaled_offset);
                                let cache_key = (asset_id.clone(), source_frame, width, height);
                                if !self.video_cache.contains_key(&cache_key) {
                                    let decoded = if let Some(paths) = &self.ffmpeg_paths {
                                        let stream_key = (asset_id.clone(), width, height);
                                        let needs_spawn = self
                                            .stream_decoders
                                            .get(&stream_key)
                                            .map(|s| s.next_frame() != source_frame)
                                            .unwrap_or(true);
                                        if needs_spawn {
                                            self.stream_decoders.remove(&stream_key);
                                            if let Ok(s) = FfmpegStreamDecoder::spawn(
                                                paths,
                                                &asset.path,
                                                source_frame,
                                                fps,
                                                width,
                                                height,
                                            ) {
                                                self.stream_decoders.insert(stream_key.clone(), s);
                                            }
                                        }
                                        self.stream_decoders
                                            .get_mut(&stream_key)
                                            .and_then(|s| s.read_next_frame().ok())
                                            .or_else(|| {
                                                self.stream_decoders.remove(&stream_key);
                                                let ts = frames_to_secs(source_frame, fps);
                                                decoder
                                                    .decode_video_frame(
                                                        &asset.path,
                                                        ts,
                                                        width,
                                                        height,
                                                    )
                                                    .ok()
                                            })
                                    } else {
                                        None
                                    };

                                    if let Some(decoded) = decoded {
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
                                        clip_id: clip.id.clone(),
                                        width: decoded.width,
                                        height: decoded.height,
                                        rgba: decoded.rgba.clone(),
                                        transform: scaled_transform,
                                        effective_opacity,
                                        color: clip.color,
                                        effects: clip.effects,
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

        for p in &prepared {
            let base_size = match p.fit {
                LayerFit::Contain => {
                    fit_contain_size(canvas_w, canvas_h, p.width as f32, p.height as f32)
                }
                LayerFit::Fill => [canvas_w, canvas_h],
                LayerFit::Native => [
                    p.width as f32 / scale_x_ratio.max(1e-4),
                    p.height as f32 / scale_y_ratio.max(1e-4),
                ],
            };
            self.last_clip_base_sizes
                .insert(p.clip_id.clone(), base_size);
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
                effects: p.effects,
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
        let aspect = project.canvas.height.max(1) as f32 / project.canvas.width.max(1) as f32;
        let cell_h = ((cell_w as f32 * aspect).round() as u32).max(36);
        let count = (cols * rows) as usize;
        let span = end_frame.saturating_sub(start_frame);

        let sheet_w = cols * cell_w;
        let sheet_h = rows * cell_h;
        let mut sheet: RgbaImage =
            ImageBuffer::from_pixel(sheet_w, sheet_h, Rgba([16, 16, 18, 255]));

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

        let project_frames = project.duration_frames();
        if project_frames == 0 {
            return Err(SessionError::Render(
                "timeline is empty; nothing to export".into(),
            ));
        }

        let format = options.resolved_format();
        let codec = options.resolved_codec();
        let quality = options.quality;
        let out_fps = options.fps.unwrap_or(project.canvas.fps);

        let width = options.width.unwrap_or(project.canvas.width).max(2);
        let height = options.height.unwrap_or(project.canvas.height).max(2);
        // Ensure even dimensions for YUV420P / YUV422P compatibility.
        let width = width - (width % 2);
        let height = height - (height % 2);

        let duration_secs = frames_to_secs(project_frames, project.canvas.fps);
        let total_frames = if out_fps == project.canvas.fps {
            project_frames
        } else {
            (duration_secs * out_fps.to_f64()).round().max(1.0) as u64
        };

        let encoder_candidates: Vec<VideoEncoder> = match options.encoder {
            Some(explicit) => vec![explicit],
            None => detect_encoders_for_codec(&paths, codec),
        };
        if encoder_candidates.is_empty() {
            return Err(SessionError::Media(format!(
                "installed ffmpeg does not support {} encoding",
                codec.display_name()
            )));
        }

        // Decode & mix audio if the format carries audio and audible media assets exist.
        let sample_rate = project.canvas.sample_rate;
        let temp_wav = if format.supports_audio() {
            let decoder = FfmpegDecoder::new(Some(paths.clone()));
            let mut pcm_map = HashMap::new();
            for asset in &project.assets {
                if asset.has_audio
                    && let Ok(pcm) = decoder.decode_audio_pcm(&asset.path, sample_rate)
                {
                    pcm_map.insert(asset.id.clone(), pcm);
                }
            }

            if !pcm_map.is_empty() {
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
            }
        } else {
            None
        };

        let mut last_err = None;
        for encoder_kind in encoder_candidates {
            let mut encoder = match FfmpegEncoder::spawn_with_options(
                &paths,
                &options.output_path,
                width,
                height,
                out_fps,
                format,
                encoder_kind,
                quality,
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
            for out_frame in 0..total_frames {
                let src_frame = if out_fps == project.canvas.fps {
                    out_frame
                } else {
                    let t = frames_to_secs(out_frame, out_fps);
                    ((t * project.canvas.fps.to_f64()).round() as u64)
                        .min(project_frames.saturating_sub(1))
                };
                let rgba = self.render_frame(project, src_frame, width, height)?;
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
                        format,
                        quality,
                        frames_written: written,
                        width,
                        height,
                        fps: out_fps,
                        encoder: encoder_kind,
                    });
                }
                Err(e) => {
                    last_err = Some(SessionError::Media(e.to_string()));
                    continue;
                }
            }
        }

        Err(last_err
            .unwrap_or_else(|| SessionError::Media("no working ffmpeg encoder found".into())))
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
    pub fn play_from_frame(&mut self, project: &Project, renderer: &mut RenderEngine, frame: u64) {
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

fn resample_peaks(peaks: &[f32], bins: usize) -> Vec<f32> {
    if peaks.is_empty() || bins == 0 {
        return Vec::new();
    }
    if peaks.len() == bins {
        return peaks.to_vec();
    }
    let mut out = vec![0.0_f32; bins];
    for (i, dst) in out.iter_mut().enumerate() {
        let start = (i * peaks.len()) / bins;
        let end = (((i + 1) * peaks.len()) / bins)
            .max(start + 1)
            .min(peaks.len());
        let mut max_v = 0.0_f32;
        for &v in &peaks[start..end] {
            if v > max_v {
                max_v = v;
            }
        }
        *dst = max_v;
    }
    out
}

fn fit_contain_size(canvas_w: f32, canvas_h: f32, src_w: f32, src_h: f32) -> [f32; 2] {
    let sw = src_w.max(1.0);
    let sh = src_h.max(1.0);
    let fit = (canvas_w / sw).min(canvas_h / sh);
    [sw * fit, sh * fit]
}

fn encode_rgba_to_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, SessionError> {
    let img: RgbaImage = ImageBuffer::from_raw(width, height, rgba.to_vec())
        .ok_or_else(|| SessionError::Render("invalid RGBA buffer dimensions".into()))?;
    let mut bytes = Cursor::new(Vec::new());
    img.write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|e| SessionError::Render(e.to_string()))?;
    Ok(bytes.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use montage_core::{
        AudioParams, Clip, ClipAnimation, ClipEffects, ColorGrade, FadeEnvelope, Project,
    };

    fn make_clip(source: ClipSource) -> Clip {
        Clip {
            id: ClipId::new(),
            name: "test".into(),
            source,
            start_frame: 0,
            duration_frames: 60,
            transform: Transform2D::default(),
            color: ColorGrade::default(),
            video_fade: FadeEnvelope::default(),
            effects: ClipEffects::default(),
            animation: ClipAnimation::default(),
            transition_in: None,
            speed: 1.0,
            group_id: None,
            audio: AudioParams::default(),
        }
    }

    fn centroid_of_bright_pixels(rgba: &[u8], width: u32, height: u32) -> (f32, f32) {
        let mut sum_x = 0.0_f64;
        let mut sum_y = 0.0_f64;
        let mut count = 0.0_f64;
        for y in 0..height {
            for x in 0..width {
                let idx = ((y * width + x) * 4) as usize;
                let luma =
                    f64::from(rgba[idx]) + f64::from(rgba[idx + 1]) + f64::from(rgba[idx + 2]);
                if luma > 180.0 {
                    sum_x += f64::from(x);
                    sum_y += f64::from(y);
                    count += 1.0;
                }
            }
        }
        assert!(count > 0.0, "expected bright pixels in rendered frame");
        ((sum_x / count) as f32, (sum_y / count) as f32)
    }

    #[test]
    fn transform_override_moves_text_and_color_clips_without_mutating_project() {
        let mut engine = RenderEngine::new(None);
        if engine.compositor_mut().is_err() {
            return;
        }

        // 1. Text clip
        let mut text_project = Project::new("TextOverrideTest");
        let text_clip = make_clip(ClipSource::Text(TextOverlay {
            text: "LIVE".into(),
            font_size: 120.0,
            ..TextOverlay::default()
        }));
        let text_id = text_clip.id.clone();
        text_project.tracks[0].clips.push(text_clip);

        let base_rgba = engine
            .render_frame(&text_project, 10, 320, 180)
            .expect("base text render");
        let moved_t = Transform2D {
            x: 360.0,
            y: 180.0,
            ..Transform2D::default()
        };
        let moved_rgba = engine
            .render_frame_with_transform_override(
                &text_project,
                10,
                320,
                180,
                Some((&text_id, moved_t)),
            )
            .expect("override text render");

        let (bx, by) = centroid_of_bright_pixels(&base_rgba, 320, 180);
        let (mx, my) = centroid_of_bright_pixels(&moved_rgba, 320, 180);
        assert!(mx - bx > 40.0, "expected text to shift right: {bx} -> {mx}");
        assert!(my - by > 20.0, "expected text to shift down: {by} -> {my}");
        assert_eq!(
            text_project.tracks[0].clips[0].transform,
            Transform2D::default()
        );

        // 2. Non-text clip (Color solid scaled down to a rectangle)
        let mut color_project = Project::new("ColorOverrideTest");
        let mut color_clip = make_clip(ClipSource::Color {
            rgba: [1.0, 0.2, 0.2, 1.0],
        });
        color_clip.transform = Transform2D {
            scale_x: 0.25,
            scale_y: 0.25,
            ..Transform2D::default()
        };
        let color_id = color_clip.id.clone();
        color_project.tracks[0].clips.push(color_clip);

        let base_color = engine
            .render_frame(&color_project, 10, 320, 180)
            .expect("base color render");
        let moved_color_t = Transform2D {
            x: -360.0,
            y: -180.0,
            scale_x: 0.25,
            scale_y: 0.25,
            ..Transform2D::default()
        };
        let moved_color = engine
            .render_frame_with_transform_override(
                &color_project,
                10,
                320,
                180,
                Some((&color_id, moved_color_t)),
            )
            .expect("override color render");

        let (cbx, cby) = centroid_of_bright_pixels(&base_color, 320, 180);
        let (cmx, cmy) = centroid_of_bright_pixels(&moved_color, 320, 180);
        assert!(
            cbx - cmx > 40.0,
            "expected color object to shift left: {cbx} -> {cmx}"
        );
        assert!(
            cby - cmy > 20.0,
            "expected color object to shift up: {cby} -> {cmy}"
        );
        assert_eq!(color_project.tracks[0].clips[0].transform.x, 0.0);
    }

    #[test]
    fn clip_canvas_base_size_matches_contain_aspect_for_images() {
        let engine = RenderEngine::new(None);
        let mut project = Project::new("ImageBaseSizeTest");
        // Default canvas is 1920x1080.
        let square_asset = MediaAsset {
            id: AssetId::new(),
            name: "square".into(),
            path: PathBuf::from("square.png"),
            kind: MediaKind::Image,
            width: Some(500),
            height: Some(500),
            fps: None,
            duration_secs: 5.0,
            has_audio: false,
            sample_rate: None,
            channels: None,
        };
        let wide_asset = MediaAsset {
            id: AssetId::new(),
            name: "wide".into(),
            path: PathBuf::from("wide.png"),
            kind: MediaKind::Image,
            width: Some(2000),
            height: Some(500),
            fps: None,
            duration_secs: 5.0,
            has_audio: false,
            sample_rate: None,
            channels: None,
        };
        let square_clip = make_clip(ClipSource::Media {
            asset_id: square_asset.id.clone(),
            source_in_frame: 0,
        });
        let wide_clip = make_clip(ClipSource::Media {
            asset_id: wide_asset.id.clone(),
            source_in_frame: 0,
        });
        project.assets.push(square_asset);
        project.assets.push(wide_asset);

        let sq = engine.clip_canvas_base_size(&project, &square_clip);
        assert!(
            (sq[0] - 1080.0).abs() < 1e-2,
            "square image width: {}",
            sq[0]
        );
        assert!(
            (sq[1] - 1080.0).abs() < 1e-2,
            "square image height: {}",
            sq[1]
        );

        let wd = engine.clip_canvas_base_size(&project, &wide_clip);
        assert!((wd[0] - 1920.0).abs() < 1e-2, "wide image width: {}", wd[0]);
        assert!((wd[1] - 480.0).abs() < 1e-2, "wide image height: {}", wd[1]);
    }
}
