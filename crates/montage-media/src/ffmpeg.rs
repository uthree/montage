//! Finding an installed `ffmpeg` / `ffprobe` and piping rendered RGBA frames into `ffmpeg`.
//!
//! Montage never bundles `ffmpeg`. Instead, it searches `PATH` as well as common
//! platform package-manager locations (Homebrew, winget, Scoop, Chocolatey, apt).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread::{self, JoinHandle};

use montage_core::FrameRate;

use crate::error::MediaError;

/// Discovered paths to the system `ffmpeg` and `ffprobe` binaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegPaths {
    /// Path to `ffmpeg`.
    pub ffmpeg: PathBuf,
    /// Path to `ffprobe`.
    pub ffprobe: PathBuf,
}

/// Platform-appropriate package manager command to install `ffmpeg`.
pub fn install_command() -> &'static str {
    if cfg!(target_os = "macos") {
        "brew install ffmpeg"
    } else if cfg!(target_os = "windows") {
        "winget install --id Gyan.FFmpeg"
    } else {
        "sudo apt install ffmpeg"
    }
}

/// Official download page for manual installation.
pub fn install_page() -> &'static str {
    "https://ffmpeg.org/download.html"
}

/// Output container format for video export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExportFormat {
    /// MPEG-4 Part 14 (`.mp4`) — universal playback and web sharing.
    #[default]
    Mp4,
    /// Apple QuickTime (`.mov`) — editing workflows and Apple ecosystems.
    Mov,
    /// WebM (`.webm`) — open web video (VP9 + Opus/Vorbis).
    WebM,
    /// Matroska (`.mkv`) — flexible archival and desktop container.
    Mkv,
    /// Animated GIF (`.gif`) — silent looping clips for chat and social media.
    Gif,
}

impl ExportFormat {
    /// All supported export formats in UI display order.
    pub const ALL: [Self; 5] = [Self::Mp4, Self::Mov, Self::WebM, Self::Mkv, Self::Gif];

    /// Primary file extension without leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::WebM => "webm",
            Self::Mkv => "mkv",
            Self::Gif => "gif",
        }
    }

    /// Short uppercase label shown in UI format pickers.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4",
            Self::Mov => "MOV",
            Self::WebM => "WebM",
            Self::Mkv => "MKV",
            Self::Gif => "GIF",
        }
    }

    /// File-dialog filter label for this format.
    pub fn filter_name(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4 Video",
            Self::Mov => "QuickTime Movie (MOV)",
            Self::WebM => "WebM Video",
            Self::Mkv => "Matroska Video (MKV)",
            Self::Gif => "Animated GIF",
        }
    }

    /// Whether this format carries an audio stream.
    pub fn supports_audio(self) -> bool {
        !matches!(self, Self::Gif)
    }

    /// Whether this format supports `-movflags +faststart`.
    pub fn supports_faststart(self) -> bool {
        matches!(self, Self::Mp4 | Self::Mov)
    }

    /// Video codecs supported inside this container format.
    pub fn supported_codecs(self) -> &'static [VideoCodec] {
        match self {
            Self::Mp4 => &[VideoCodec::H264, VideoCodec::H265],
            Self::Mov => &[VideoCodec::H264, VideoCodec::H265, VideoCodec::ProRes],
            Self::WebM => &[VideoCodec::Vp9],
            Self::Mkv => &[VideoCodec::H264, VideoCodec::H265, VideoCodec::Vp9],
            Self::Gif => &[VideoCodec::Gif],
        }
    }

    /// Default video codec for this container format.
    pub fn default_codec(self) -> VideoCodec {
        self.supported_codecs()[0]
    }

    /// Parses a format from its extension or common name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "mp4" | "m4v" => Some(Self::Mp4),
            "mov" | "qt" | "quicktime" => Some(Self::Mov),
            "webm" => Some(Self::WebM),
            "mkv" | "matroska" => Some(Self::Mkv),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    /// Infers a format from an output file path's extension.
    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension()
            .and_then(|ext| ext.to_str())
            .and_then(Self::from_name)
    }
}

/// High-level video codec family selectable in the export dialog, CLI, and MCP tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VideoCodec {
    /// H.264 / AVC — highest compatibility across devices and browsers.
    #[default]
    H264,
    /// H.265 / HEVC — higher compression efficiency at the same visual quality.
    H265,
    /// Apple ProRes 422 — intra-frame editing intermediate (for MOV).
    ProRes,
    /// VP9 — royalty-free open codec (standard for WebM).
    Vp9,
    /// Animated GIF palette encoder.
    Gif,
}

impl VideoCodec {
    /// Human-readable label shown in the Export dialog.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::H265 => "H.265 (HEVC)",
            Self::ProRes => "ProRes 422",
            Self::Vp9 => "VP9",
            Self::Gif => "GIF",
        }
    }

    /// Parses a codec family from a name or alias.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "h264" | "h.264" | "avc" | "x264" => Some(Self::H264),
            "h265" | "h.265" | "hevc" | "x265" => Some(Self::H265),
            "prores" | "prores422" | "prores_422" => Some(Self::ProRes),
            "vp9" | "vpx" => Some(Self::Vp9),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    /// Preferred concrete `ffmpeg` encoders for this codec family, ordered by speed & quality.
    pub fn encoder_preference(self) -> &'static [VideoEncoder] {
        match self {
            Self::H264 => &VideoEncoder::H264_PREFERENCE,
            Self::H265 => &VideoEncoder::H265_PREFERENCE,
            Self::ProRes => &VideoEncoder::PRORES_PREFERENCE,
            Self::Vp9 => &VideoEncoder::VP9_PREFERENCE,
            Self::Gif => &VideoEncoder::GIF_PREFERENCE,
        }
    }
}

/// Visual quality preset controlling CRF / CQ / bitrate / ProRes profile / GIF palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExportQuality {
    /// Compact file size for quick previews or strict upload limits.
    Low,
    /// Balanced quality and file size.
    Medium,
    /// Crisp quality suitable for final publishing (default).
    #[default]
    High,
    /// Near-lossless / archival quality.
    Maximum,
}

impl ExportQuality {
    /// All quality presets in ascending order.
    pub const ALL: [Self; 4] = [Self::Low, Self::Medium, Self::High, Self::Maximum];

    /// Parses a quality preset from a CLI/MCP string.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "low" | "small" | "draft" => Some(Self::Low),
            "medium" | "med" | "standard" | "balanced" => Some(Self::Medium),
            "high" | "good" | "recommended" => Some(Self::High),
            "maximum" | "max" | "best" | "ultra" | "lossless" => Some(Self::Maximum),
            _ => None,
        }
    }

    /// Canonical lowercase identifier for serialization/CLI/MCP.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Maximum => "maximum",
        }
    }

    /// Target bits-per-pixel-frame multiplier for bitrate-based encoders.
    fn bpp_factor(self) -> f64 {
        match self {
            Self::Low => 0.06,
            Self::Medium => 0.10,
            Self::High => 0.15,
            Self::Maximum => 0.24,
        }
    }

    /// Audio bitrate for lossy audio codecs (`aac`, `libopus`, `libvorbis`).
    fn audio_bitrate(self) -> &'static str {
        match self {
            Self::Low => "128k",
            Self::Medium => "160k",
            Self::High => "192k",
            Self::Maximum => "256k",
        }
    }

    /// ProRes 422 profile index (`0` Proxy, `1` LT, `2` Standard 422, `3` HQ).
    pub fn prores_profile(self) -> (&'static str, &'static str) {
        match self {
            Self::Low => ("0", "Proxy"),
            Self::Medium => ("1", "LT"),
            Self::High => ("2", "422"),
            Self::Maximum => ("3", "422 HQ"),
        }
    }
}

/// Supported video encoders that a system `ffmpeg` build may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoEncoder {
    /// NVIDIA NVENC hardware H.264 encoder.
    Nvenc,
    /// Apple VideoToolbox hardware H.264 encoder (macOS).
    VideoToolbox,
    /// Windows Media Foundation hardware H.264 encoder.
    MediaFoundation,
    /// Linux VA-API hardware H.264 encoder.
    Vaapi,
    /// x264 software H.264 encoder (high quality, widely available).
    X264,
    /// Cisco OpenH264 software encoder.
    OpenH264,
    /// Built-in MPEG-4 Part 2 fallback encoder.
    Mpeg4,
    /// NVIDIA NVENC hardware H.265/HEVC encoder.
    HevcNvenc,
    /// Apple VideoToolbox hardware H.265/HEVC encoder.
    HevcVideoToolbox,
    /// Windows Media Foundation hardware H.265/HEVC encoder.
    HevcMediaFoundation,
    /// Linux VA-API hardware H.265/HEVC encoder.
    HevcVaapi,
    /// x265 software H.265/HEVC encoder.
    X265,
    /// Kostya Apple ProRes encoder (`prores_ks`).
    ProResKs,
    /// Built-in Apple ProRes encoder (`prores`).
    ProRes,
    /// libvpx VP9 software encoder.
    Vp9,
    /// libvpx VP8 fallback encoder.
    Vp8,
    /// Animated GIF encoder with palette generation.
    Gif,
}

impl VideoEncoder {
    /// Preference order when auto-selecting an H.264 encoder.
    pub const PREFERENCE: [Self; 7] = Self::H264_PREFERENCE;

    /// H.264 encoder preference order.
    pub const H264_PREFERENCE: [Self; 7] = [
        Self::Nvenc,
        Self::VideoToolbox,
        Self::MediaFoundation,
        Self::Vaapi,
        Self::X264,
        Self::OpenH264,
        Self::Mpeg4,
    ];

    /// H.265 / HEVC encoder preference order.
    pub const H265_PREFERENCE: [Self; 5] = [
        Self::HevcNvenc,
        Self::HevcVideoToolbox,
        Self::HevcMediaFoundation,
        Self::HevcVaapi,
        Self::X265,
    ];

    /// Apple ProRes encoder preference order.
    pub const PRORES_PREFERENCE: [Self; 2] = [Self::ProResKs, Self::ProRes];

    /// VP9 / WebM encoder preference order.
    pub const VP9_PREFERENCE: [Self; 2] = [Self::Vp9, Self::Vp8];

    /// Animated GIF encoder preference order.
    pub const GIF_PREFERENCE: [Self; 1] = [Self::Gif];

    /// Codec family this concrete encoder belongs to.
    pub fn codec(self) -> VideoCodec {
        match self {
            Self::Nvenc
            | Self::VideoToolbox
            | Self::MediaFoundation
            | Self::Vaapi
            | Self::X264
            | Self::OpenH264
            | Self::Mpeg4 => VideoCodec::H264,
            Self::HevcNvenc
            | Self::HevcVideoToolbox
            | Self::HevcMediaFoundation
            | Self::HevcVaapi
            | Self::X265 => VideoCodec::H265,
            Self::ProResKs | Self::ProRes => VideoCodec::ProRes,
            Self::Vp9 | Self::Vp8 => VideoCodec::Vp9,
            Self::Gif => VideoCodec::Gif,
        }
    }

    /// The `ffmpeg` `-c:v` encoder name.
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Nvenc => "h264_nvenc",
            Self::VideoToolbox => "h264_videotoolbox",
            Self::MediaFoundation => "h264_mf",
            Self::Vaapi => "h264_vaapi",
            Self::X264 => "libx264",
            Self::OpenH264 => "libopenh264",
            Self::Mpeg4 => "mpeg4",
            Self::HevcNvenc => "hevc_nvenc",
            Self::HevcVideoToolbox => "hevc_videotoolbox",
            Self::HevcMediaFoundation => "hevc_mf",
            Self::HevcVaapi => "hevc_vaapi",
            Self::X265 => "libx265",
            Self::ProResKs => "prores_ks",
            Self::ProRes => "prores",
            Self::Vp9 => "libvpx-vp9",
            Self::Vp8 => "libvpx",
            Self::Gif => "gif",
        }
    }

    /// Human-readable label shown in the Export dialog.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Nvenc => "H.264 (NVENC GPU)",
            Self::VideoToolbox => "H.264 (VideoToolbox GPU)",
            Self::MediaFoundation => "H.264 (Media Foundation GPU)",
            Self::Vaapi => "H.264 (VA-API GPU)",
            Self::X264 => "H.264 (x264 CPU)",
            Self::OpenH264 => "H.264 (OpenH264 CPU)",
            Self::Mpeg4 => "MPEG-4 (Fallback)",
            Self::HevcNvenc => "H.265 (NVENC GPU)",
            Self::HevcVideoToolbox => "H.265 (VideoToolbox GPU)",
            Self::HevcMediaFoundation => "H.265 (Media Foundation GPU)",
            Self::HevcVaapi => "H.265 (VA-API GPU)",
            Self::X265 => "H.265 (x265 CPU)",
            Self::ProResKs => "Apple ProRes 422 (prores_ks)",
            Self::ProRes => "Apple ProRes 422",
            Self::Vp9 => "VP9 (libvpx-vp9)",
            Self::Vp8 => "VP8 (libvpx)",
            Self::Gif => "GIF (Palette)",
        }
    }

    /// Parses an encoder from its `ffmpeg` name or short alias.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "h264_nvenc" | "nvenc" => Some(Self::Nvenc),
            "h264_videotoolbox" | "videotoolbox" => Some(Self::VideoToolbox),
            "h264_mf" | "mf" | "mediafoundation" => Some(Self::MediaFoundation),
            "h264_vaapi" | "vaapi" => Some(Self::Vaapi),
            "libx264" | "x264" => Some(Self::X264),
            "libopenh264" | "openh264" => Some(Self::OpenH264),
            "mpeg4" => Some(Self::Mpeg4),
            "hevc_nvenc" => Some(Self::HevcNvenc),
            "hevc_videotoolbox" => Some(Self::HevcVideoToolbox),
            "hevc_mf" => Some(Self::HevcMediaFoundation),
            "hevc_vaapi" => Some(Self::HevcVaapi),
            "libx265" | "x265" | "hevc" => Some(Self::X265),
            "prores_ks" => Some(Self::ProResKs),
            "prores" | "prores_aw" => Some(Self::ProRes),
            "libvpx-vp9" | "vp9" => Some(Self::Vp9),
            "libvpx" | "vp8" => Some(Self::Vp8),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    /// Builds encoder-specific CLI arguments for `width x height` at `fps` using [`ExportQuality::High`].
    pub fn encoder_args(self, width: u32, height: u32, fps: FrameRate) -> Vec<String> {
        self.encoder_args_with_quality(width, height, fps, ExportQuality::High)
    }

    /// Builds encoder-specific CLI arguments for `width x height` at `fps` and `quality`.
    pub fn encoder_args_with_quality(
        self,
        width: u32,
        height: u32,
        fps: FrameRate,
        quality: ExportQuality,
    ) -> Vec<String> {
        let bitrate_k =
            ((f64::from(width) * f64::from(height) * fps.to_f64() * quality.bpp_factor()) / 1000.0)
                .round()
                .max(1000.0) as u64;
        let bitrate = format!("{bitrate_k}k");

        match self {
            Self::Nvenc => {
                let cq = match quality {
                    ExportQuality::Low => "30",
                    ExportQuality::Medium => "24",
                    ExportQuality::High => "20",
                    ExportQuality::Maximum => "15",
                };
                vec![
                    "-c:v".into(),
                    "h264_nvenc".into(),
                    "-preset".into(),
                    "p4".into(),
                    "-cq".into(),
                    cq.into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]
            }
            Self::VideoToolbox => vec![
                "-c:v".into(),
                "h264_videotoolbox".into(),
                "-b:v".into(),
                bitrate,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
            Self::MediaFoundation => vec![
                "-c:v".into(),
                "h264_mf".into(),
                "-b:v".into(),
                bitrate,
                "-pix_fmt".into(),
                "nv12".into(),
            ],
            Self::Vaapi => vec![
                "-c:v".into(),
                "h264_vaapi".into(),
                "-b:v".into(),
                bitrate,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
            Self::X264 => {
                let crf = match quality {
                    ExportQuality::Low => "28",
                    ExportQuality::Medium => "22",
                    ExportQuality::High => "18",
                    ExportQuality::Maximum => "14",
                };
                vec![
                    "-c:v".into(),
                    "libx264".into(),
                    "-preset".into(),
                    "medium".into(),
                    "-crf".into(),
                    crf.into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]
            }
            Self::OpenH264 => vec![
                "-c:v".into(),
                "libopenh264".into(),
                "-b:v".into(),
                bitrate,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
            Self::Mpeg4 => {
                let q = match quality {
                    ExportQuality::Low => "8",
                    ExportQuality::Medium => "5",
                    ExportQuality::High => "3",
                    ExportQuality::Maximum => "2",
                };
                vec![
                    "-c:v".into(),
                    "mpeg4".into(),
                    "-q:v".into(),
                    q.into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]
            }
            Self::HevcNvenc => {
                let cq = match quality {
                    ExportQuality::Low => "32",
                    ExportQuality::Medium => "26",
                    ExportQuality::High => "22",
                    ExportQuality::Maximum => "17",
                };
                vec![
                    "-c:v".into(),
                    "hevc_nvenc".into(),
                    "-preset".into(),
                    "p4".into(),
                    "-cq".into(),
                    cq.into(),
                    "-tag:v".into(),
                    "hvc1".into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]
            }
            Self::HevcVideoToolbox => vec![
                "-c:v".into(),
                "hevc_videotoolbox".into(),
                "-b:v".into(),
                bitrate,
                "-tag:v".into(),
                "hvc1".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
            Self::HevcMediaFoundation => vec![
                "-c:v".into(),
                "hevc_mf".into(),
                "-b:v".into(),
                bitrate,
                "-tag:v".into(),
                "hvc1".into(),
                "-pix_fmt".into(),
                "nv12".into(),
            ],
            Self::HevcVaapi => vec![
                "-c:v".into(),
                "hevc_vaapi".into(),
                "-b:v".into(),
                bitrate,
                "-tag:v".into(),
                "hvc1".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
            Self::X265 => {
                let crf = match quality {
                    ExportQuality::Low => "32",
                    ExportQuality::Medium => "26",
                    ExportQuality::High => "22",
                    ExportQuality::Maximum => "17",
                };
                vec![
                    "-c:v".into(),
                    "libx265".into(),
                    "-preset".into(),
                    "medium".into(),
                    "-crf".into(),
                    crf.into(),
                    "-tag:v".into(),
                    "hvc1".into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]
            }
            Self::ProResKs => {
                let (profile, _) = quality.prores_profile();
                vec![
                    "-c:v".into(),
                    "prores_ks".into(),
                    "-profile:v".into(),
                    profile.into(),
                    "-vendor".into(),
                    "apl0".into(),
                    "-pix_fmt".into(),
                    "yuv422p10le".into(),
                ]
            }
            Self::ProRes => {
                let (profile, _) = quality.prores_profile();
                vec![
                    "-c:v".into(),
                    "prores".into(),
                    "-profile:v".into(),
                    profile.into(),
                    "-pix_fmt".into(),
                    "yuv422p10le".into(),
                ]
            }
            Self::Vp9 => {
                let crf = match quality {
                    ExportQuality::Low => "38",
                    ExportQuality::Medium => "32",
                    ExportQuality::High => "26",
                    ExportQuality::Maximum => "18",
                };
                vec![
                    "-c:v".into(),
                    "libvpx-vp9".into(),
                    "-crf".into(),
                    crf.into(),
                    "-b:v".into(),
                    "0".into(),
                    "-deadline".into(),
                    "good".into(),
                    "-cpu-used".into(),
                    "2".into(),
                    "-row-mt".into(),
                    "1".into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                ]
            }
            Self::Vp8 => vec![
                "-c:v".into(),
                "libvpx".into(),
                "-b:v".into(),
                bitrate,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
            Self::Gif => {
                let (max_colors, dither) = match quality {
                    ExportQuality::Low => (64, "bayer:bayer_scale=3"),
                    ExportQuality::Medium => (128, "bayer:bayer_scale=2"),
                    ExportQuality::High => (256, "sierra2_4a"),
                    ExportQuality::Maximum => (256, "floyd_steinberg"),
                };
                vec![
                    "-vf".into(),
                    format!(
                        "split[s0][s1];[s0]palettegen=max_colors={max_colors}:stats_mode=diff[p];[s1][p]paletteuse=dither={dither}"
                    ),
                    "-loop".into(),
                    "0".into(),
                ]
            }
        }
    }
}

/// Discovers `ffmpeg` and `ffprobe`, checking an optional user override, `PATH`, and common install directories.
pub fn discover_ffmpeg(override_ffmpeg: Option<&Path>) -> Result<FfmpegPaths, MediaError> {
    let exe_suffix = if cfg!(windows) { ".exe" } else { "" };
    let ffmpeg_name = format!("ffmpeg{exe_suffix}");
    let ffprobe_name = format!("ffprobe{exe_suffix}");

    if let Some(custom) = override_ffmpeg
        && custom.is_file()
    {
        let sibling_probe = custom
            .parent()
            .map(|p| p.join(&ffprobe_name))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from(&ffprobe_name));
        return Ok(FfmpegPaths {
            ffmpeg: custom.to_path_buf(),
            ffprobe: sibling_probe,
        });
    }

    if let Some(found) = find_in_path(&ffmpeg_name) {
        let probe = found
            .parent()
            .map(|p| p.join(&ffprobe_name))
            .filter(|p| p.is_file())
            .or_else(|| find_in_path(&ffprobe_name))
            .unwrap_or_else(|| PathBuf::from(&ffprobe_name));
        return Ok(FfmpegPaths {
            ffmpeg: found,
            ffprobe: probe,
        });
    }

    for dir in platform_candidate_dirs() {
        let candidate = dir.join(&ffmpeg_name);
        if candidate.is_file() {
            let probe = dir.join(&ffprobe_name);
            let probe = if probe.is_file() {
                probe
            } else {
                PathBuf::from(&ffprobe_name)
            };
            return Ok(FfmpegPaths {
                ffmpeg: candidate,
                ffprobe: probe,
            });
        }
    }

    Err(MediaError::FfmpegNotFound {
        install_cmd: install_command(),
    })
}

fn find_in_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn platform_candidate_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/opt/local/bin"));
    } else if cfg!(target_os = "windows") {
        dirs.push(PathBuf::from(r"C:\ffmpeg\bin"));
        dirs.push(PathBuf::from(r"C:\Program Files\ffmpeg\bin"));
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            let p = PathBuf::from(profile);
            dirs.push(p.join(r"scoop\shims"));
            dirs.push(p.join(r"scoop\apps\ffmpeg\current\bin"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let winget_links = PathBuf::from(&local).join(r"Microsoft\WinGet\Links");
            dirs.push(winget_links);
            let winget_pkgs = PathBuf::from(local).join(r"Microsoft\WinGet\Packages");
            if let Ok(entries) = std::fs::read_dir(winget_pkgs) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if name.contains("ffmpeg")
                        && let Ok(sub) = std::fs::read_dir(entry.path())
                    {
                        for child in sub.flatten() {
                            let bin = child.path().join("bin");
                            if bin.is_dir() {
                                dirs.push(bin);
                            }
                        }
                    }
                }
            }
        }
    } else {
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/snap/bin"));
    }
    dirs
}

fn query_encoders_output(paths: &FfmpegPaths) -> Option<String> {
    let output = Command::new(&paths.ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn encoder_listed(encoders_output: &str, name: &str) -> bool {
    encoders_output.lines().any(|line| {
        line.split_whitespace()
            .nth(1)
            .is_some_and(|token| token == name)
    })
}

/// Queries `ffmpeg -hide_banner -encoders` and returns the supported H.264 [`VideoEncoder`]s in preference order.
pub fn detect_encoders(paths: &FfmpegPaths) -> Vec<VideoEncoder> {
    detect_encoders_for_codec(paths, VideoCodec::H264)
}

/// Queries `ffmpeg -hide_banner -encoders` and returns supported [`VideoEncoder`]s for `codec` in preference order.
pub fn detect_encoders_for_codec(paths: &FfmpegPaths, codec: VideoCodec) -> Vec<VideoEncoder> {
    let Some(text) = query_encoders_output(paths) else {
        return codec.encoder_preference().to_vec();
    };
    let mut found = Vec::new();
    for &encoder in codec.encoder_preference() {
        if encoder_listed(&text, encoder.ffmpeg_name()) {
            found.push(encoder);
        }
    }
    if found.is_empty() && codec == VideoCodec::H264 {
        found.push(VideoEncoder::Mpeg4);
    }
    found
}

/// Queries `ffmpeg -hide_banner -encoders` once and returns all supported encoders across every codec family.
pub fn detect_all_encoders(paths: &FfmpegPaths) -> Vec<VideoEncoder> {
    let Some(text) = query_encoders_output(paths) else {
        return vec![
            VideoEncoder::X264,
            VideoEncoder::X265,
            VideoEncoder::ProRes,
            VideoEncoder::Vp9,
            VideoEncoder::Gif,
        ];
    };
    let all_candidates = [
        VideoEncoder::H264_PREFERENCE.as_slice(),
        VideoEncoder::H265_PREFERENCE.as_slice(),
        VideoEncoder::PRORES_PREFERENCE.as_slice(),
        VideoEncoder::VP9_PREFERENCE.as_slice(),
        VideoEncoder::GIF_PREFERENCE.as_slice(),
    ];
    let mut found = Vec::new();
    for group in all_candidates {
        for &enc in group {
            if encoder_listed(&text, enc.ffmpeg_name()) {
                found.push(enc);
            }
        }
    }
    found
}

fn audio_args_for_format(
    paths: &FfmpegPaths,
    format: ExportFormat,
    encoder: VideoEncoder,
    quality: ExportQuality,
) -> Vec<String> {
    if !format.supports_audio() {
        return vec!["-an".into()];
    }
    match (format, encoder.codec()) {
        (ExportFormat::Mov, VideoCodec::ProRes) => {
            vec!["-c:a".into(), "pcm_s16le".into(), "-shortest".into()]
        }
        (ExportFormat::WebM, _) => {
            let opus_ok = query_encoders_output(paths)
                .map(|txt| encoder_listed(&txt, "libopus"))
                .unwrap_or(true);
            if opus_ok {
                vec![
                    "-c:a".into(),
                    "libopus".into(),
                    "-b:a".into(),
                    quality.audio_bitrate().into(),
                    "-shortest".into(),
                ]
            } else {
                vec![
                    "-c:a".into(),
                    "libvorbis".into(),
                    "-b:a".into(),
                    quality.audio_bitrate().into(),
                    "-shortest".into(),
                ]
            }
        }
        _ => vec![
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            quality.audio_bitrate().into(),
            "-shortest".into(),
        ],
    }
}

/// Streaming pipe encoder that feeds tightly packed RGBA frames into an external `ffmpeg` process.
pub struct FfmpegEncoder {
    child: Child,
    stdin: Option<ChildStdin>,
    stderr_thread: Option<JoinHandle<String>>,
    expected_frame_bytes: usize,
}

impl FfmpegEncoder {
    /// Spawns `ffmpeg` configured to encode `width x height` RGBA frames at `fps` into `output_path`.
    ///
    /// Uses [`ExportFormat::from_path`] (defaulting to [`ExportFormat::Mp4`]) and [`ExportQuality::High`].
    pub fn spawn(
        paths: &FfmpegPaths,
        output_path: &Path,
        width: u32,
        height: u32,
        fps: FrameRate,
        encoder: VideoEncoder,
        audio_wav: Option<&Path>,
    ) -> Result<Self, MediaError> {
        let format = ExportFormat::from_path(output_path).unwrap_or(ExportFormat::Mp4);
        Self::spawn_with_options(
            paths,
            output_path,
            width,
            height,
            fps,
            format,
            encoder,
            ExportQuality::High,
            audio_wav,
        )
    }

    /// Spawns `ffmpeg` with explicit container `format`, `encoder`, and `quality`.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_options(
        paths: &FfmpegPaths,
        output_path: &Path,
        width: u32,
        height: u32,
        fps: FrameRate,
        format: ExportFormat,
        encoder: VideoEncoder,
        quality: ExportQuality,
        audio_wav: Option<&Path>,
    ) -> Result<Self, MediaError> {
        if width == 0 || height == 0 {
            return Err(MediaError::InvalidArgument(
                "output dimensions must be > 0".into(),
            ));
        }
        let expected_frame_bytes = (width as usize) * (height as usize) * 4;

        let mut cmd = Command::new(&paths.ffmpeg);
        cmd.args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s:v",
            &format!("{width}x{height}"),
            "-r",
            &fps.as_ffmpeg_str(),
            "-i",
            "pipe:0",
        ]);

        let include_audio = format.supports_audio() && audio_wav.is_some();
        if include_audio && let Some(wav) = audio_wav {
            cmd.arg("-i").arg(wav);
        }

        cmd.args(encoder.encoder_args_with_quality(width, height, fps, quality));

        if include_audio {
            cmd.args(audio_args_for_format(paths, format, encoder, quality));
        } else {
            cmd.arg("-an");
        }

        if format.supports_faststart() {
            cmd.args(["-movflags", "+faststart"]);
        }

        cmd.arg(output_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|source| MediaError::Process {
            program: paths.ffmpeg.display().to_string(),
            source,
        })?;

        let stdin = child.stdin.take();
        let stderr_thread = child.stderr.take().map(|mut err| {
            thread::spawn(move || {
                let mut buf = String::new();
                let _ = err.read_to_string(&mut buf);
                buf
            })
        });

        Ok(Self {
            child,
            stdin,
            stderr_thread,
            expected_frame_bytes,
        })
    }

    /// Writes one tightly packed RGBA8 frame to `ffmpeg`'s stdin.
    pub fn write_frame(&mut self, rgba: &[u8]) -> Result<(), MediaError> {
        if rgba.len() != self.expected_frame_bytes {
            return Err(MediaError::InvalidArgument(format!(
                "expected {} RGBA bytes per frame, got {}",
                self.expected_frame_bytes,
                rgba.len()
            )));
        }
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(MediaError::InvalidArgument("encoder already closed".into()));
        };
        stdin.write_all(rgba).map_err(|source| MediaError::Process {
            program: "ffmpeg".into(),
            source,
        })
    }

    /// Closes stdin and waits for `ffmpeg` to finalize the output file.
    pub fn finish(mut self) -> Result<(), MediaError> {
        drop(self.stdin.take());
        let status = self.child.wait().map_err(|source| MediaError::Process {
            program: "ffmpeg".into(),
            source,
        })?;
        let stderr = self
            .stderr_thread
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        if !status.success() {
            return Err(MediaError::CommandFailed {
                program: "ffmpeg".into(),
                stderr: if stderr.trim().is_empty() {
                    format!("exit status {status}")
                } else {
                    stderr.trim().to_string()
                },
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_parsing_and_codecs() {
        assert_eq!(ExportFormat::from_name("mp4"), Some(ExportFormat::Mp4));
        assert_eq!(ExportFormat::from_name(".MOV"), Some(ExportFormat::Mov));
        assert_eq!(ExportFormat::from_name("webm"), Some(ExportFormat::WebM));
        assert_eq!(ExportFormat::from_name("mkv"), Some(ExportFormat::Mkv));
        assert_eq!(ExportFormat::from_name("gif"), Some(ExportFormat::Gif));
        assert_eq!(
            ExportFormat::from_path(Path::new("clip.mov")),
            Some(ExportFormat::Mov)
        );

        assert!(ExportFormat::Mp4.supports_audio());
        assert!(ExportFormat::Mov.supports_faststart());
        assert!(!ExportFormat::WebM.supports_faststart());
        assert!(!ExportFormat::Gif.supports_audio());
        assert!(
            ExportFormat::Mov
                .supported_codecs()
                .contains(&VideoCodec::ProRes)
        );
        assert_eq!(ExportFormat::WebM.default_codec(), VideoCodec::Vp9);
    }

    #[test]
    fn quality_affects_encoder_args() {
        let low = VideoEncoder::X264.encoder_args_with_quality(
            1920,
            1080,
            FrameRate::FPS_30,
            ExportQuality::Low,
        );
        let max = VideoEncoder::X264.encoder_args_with_quality(
            1920,
            1080,
            FrameRate::FPS_30,
            ExportQuality::Maximum,
        );
        assert!(low.contains(&"28".to_string()));
        assert!(max.contains(&"14".to_string()));

        let prores = VideoEncoder::ProResKs.encoder_args_with_quality(
            1920,
            1080,
            FrameRate::FPS_30,
            ExportQuality::Maximum,
        );
        assert!(prores.contains(&"3".to_string()));
        assert!(prores.contains(&"yuv422p10le".to_string()));

        let gif = VideoEncoder::Gif.encoder_args_with_quality(
            640,
            360,
            FrameRate::FPS_15,
            ExportQuality::High,
        );
        assert!(gif.iter().any(|a| a.contains("palettegen=max_colors=256")));
    }

    #[test]
    fn encoder_listing_matches_exact_token() {
        let sample =
            " V....D libx264  H.264\n V....D libx264rgb H.264 RGB\n VF...D prores_ks ProRes\n";
        assert!(encoder_listed(sample, "libx264"));
        assert!(encoder_listed(sample, "prores_ks"));
        assert!(!encoder_listed(sample, "prores"));
        assert!(!encoder_listed(sample, "h264_nvenc"));
    }

    #[test]
    fn encode_all_formats_with_system_ffmpeg() {
        let Ok(paths) = discover_ffmpeg(None) else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let w = 64u32;
        let h = 64u32;
        let frame = vec![128u8; (w * h * 4) as usize];

        let cases = [
            (ExportFormat::Mp4, VideoCodec::H264, "out.mp4"),
            (ExportFormat::Mov, VideoCodec::H264, "out_h264.mov"),
            (ExportFormat::Mov, VideoCodec::ProRes, "out_prores.mov"),
            (ExportFormat::WebM, VideoCodec::Vp9, "out.webm"),
            (ExportFormat::Mkv, VideoCodec::H264, "out.mkv"),
            (ExportFormat::Gif, VideoCodec::Gif, "out.gif"),
        ];

        for (format, codec, filename) in cases {
            let encoders = detect_encoders_for_codec(&paths, codec);
            if encoders.is_empty() {
                continue;
            }
            let out = dir.path().join(filename);
            let mut ok = false;
            for enc in encoders {
                let Ok(mut writer) = FfmpegEncoder::spawn_with_options(
                    &paths,
                    &out,
                    w,
                    h,
                    FrameRate::FPS_15,
                    format,
                    enc,
                    ExportQuality::Medium,
                    None,
                ) else {
                    continue;
                };
                let mut wrote_all = true;
                for _ in 0..4 {
                    if writer.write_frame(&frame).is_err() {
                        wrote_all = false;
                        break;
                    }
                }
                if wrote_all && writer.finish().is_ok() {
                    ok = true;
                    break;
                }
            }
            assert!(ok, "failed to encode {filename} ({format:?}/{codec:?})");
            let meta = std::fs::metadata(&out).unwrap();
            assert!(meta.len() > 0, "empty output file for {filename}");
        }
    }
}
