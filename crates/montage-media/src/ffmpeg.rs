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

/// Supported H.264 / MPEG-4 encoders that a system `ffmpeg` build may carry, ordered by speed & quality.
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
}

impl VideoEncoder {
    /// Preference order when auto-selecting an encoder.
    pub const PREFERENCE: [Self; 7] = [
        Self::Nvenc,
        Self::VideoToolbox,
        Self::MediaFoundation,
        Self::Vaapi,
        Self::X264,
        Self::OpenH264,
        Self::Mpeg4,
    ];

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
            _ => None,
        }
    }

    /// Builds encoder-specific CLI arguments for `width x height` at `fps`.
    pub fn encoder_args(self, width: u32, height: u32, fps: FrameRate) -> Vec<String> {
        let bitrate_k = ((f64::from(width) * f64::from(height) * fps.to_f64() * 0.14) / 1000.0)
            .round()
            .max(1500.0) as u64;
        let bitrate = format!("{bitrate_k}k");

        match self {
            Self::Nvenc => vec![
                "-c:v".into(),
                "h264_nvenc".into(),
                "-preset".into(),
                "p4".into(),
                "-cq".into(),
                "20".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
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
            Self::X264 => vec![
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "medium".into(),
                "-crf".into(),
                "18".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
            Self::OpenH264 => vec![
                "-c:v".into(),
                "libopenh264".into(),
                "-b:v".into(),
                bitrate,
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
            Self::Mpeg4 => vec![
                "-c:v".into(),
                "mpeg4".into(),
                "-q:v".into(),
                "4".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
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

/// Queries `ffmpeg -hide_banner -encoders` and returns the supported [`VideoEncoder`]s in preference order.
pub fn detect_encoders(paths: &FfmpegPaths) -> Vec<VideoEncoder> {
    let output = Command::new(&paths.ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();

    let Ok(output) = output else {
        return vec![VideoEncoder::X264, VideoEncoder::Mpeg4];
    };
    let text = String::from_utf8_lossy(&output.stdout);

    let mut found = Vec::new();
    for encoder in VideoEncoder::PREFERENCE {
        if text.contains(encoder.ffmpeg_name()) {
            found.push(encoder);
        }
    }
    if found.is_empty() {
        found.push(VideoEncoder::Mpeg4);
    }
    found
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
    /// If `audio_wav` is provided, it is muxed as AAC stereo audio into the output container.
    pub fn spawn(
        paths: &FfmpegPaths,
        output_path: &Path,
        width: u32,
        height: u32,
        fps: FrameRate,
        encoder: VideoEncoder,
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

        if let Some(wav) = audio_wav {
            cmd.arg("-i").arg(wav);
        }

        cmd.args(encoder.encoder_args(width, height, fps));

        if audio_wav.is_some() {
            cmd.args(["-c:a", "aac", "-b:a", "192k", "-shortest"]);
        } else {
            cmd.arg("-an");
        }

        cmd.args(["-movflags", "+faststart"]).arg(output_path);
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
        stdin
            .write_all(rgba)
            .map_err(|source| MediaError::Process {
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
