//! Media metadata probing via `ffprobe` (with direct image fallback).

use std::path::Path;
use std::process::{Command, Stdio};

use montage_core::{AssetId, FrameRate, MediaAsset, MediaKind};
use serde::Deserialize;

use crate::error::MediaError;
use crate::ffmpeg::FfmpegPaths;

const DEFAULT_STILL_DURATION_SECS: f64 = 5.0;

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    #[serde(default)]
    streams: Vec<FfprobeStream>,
    format: Option<FfprobeFormat>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    avg_frame_rate: Option<String>,
    r_frame_rate: Option<String>,
    duration: Option<String>,
    sample_rate: Option<String>,
    channels: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
}

/// Probes a media file on disk and returns a populated [`MediaAsset`].
///
/// Still images (PNG, JPEG, WebP) can be probed directly without `ffprobe` if `paths` is `None`.
pub fn probe_media(paths: Option<&FfmpegPaths>, path: &Path) -> Result<MediaAsset, MediaError> {
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".to_string());

    if is_still_image_extension(path) {
        let (w, h) = image::image_dimensions(path).map_err(|e| MediaError::ImageDecode {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        return Ok(MediaAsset {
            id: AssetId::new(),
            name,
            path: path.to_path_buf(),
            kind: MediaKind::Image,
            width: Some(w),
            height: Some(h),
            fps: None,
            duration_secs: DEFAULT_STILL_DURATION_SECS,
            has_audio: false,
            sample_rate: None,
            channels: None,
        });
    }

    let Some(paths) = paths else {
        return Err(MediaError::FfmpegNotFound {
            install_cmd: crate::ffmpeg::install_command(),
        });
    };

    let output = Command::new(&paths.ffprobe)
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|source| MediaError::Process {
            program: paths.ffprobe.display().to_string(),
            source,
        })?;

    if !output.status.success() {
        return Err(MediaError::CommandFailed {
            program: "ffprobe".into(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    let parsed: FfprobeOutput = serde_json::from_slice(&output.stdout)
        .map_err(|e| MediaError::ProbeParse(e.to_string()))?;

    let video_stream = parsed
        .streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("video"));
    let audio_stream = parsed
        .streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("audio"));

    let kind = if video_stream.is_some() {
        MediaKind::Video
    } else if audio_stream.is_some() {
        MediaKind::Audio
    } else {
        return Err(MediaError::ProbeParse(
            "no video or audio streams found".into(),
        ));
    };

    let duration_secs = parsed
        .format
        .as_ref()
        .and_then(|f| f.duration.as_deref())
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            video_stream
                .and_then(|s| s.duration.as_deref())
                .and_then(|s| s.parse::<f64>().ok())
        })
        .or_else(|| {
            audio_stream
                .and_then(|s| s.duration.as_deref())
                .and_then(|s| s.parse::<f64>().ok())
        })
        .filter(|d| d.is_finite() && *d > 0.0)
        .unwrap_or(DEFAULT_STILL_DURATION_SECS);

    let fps = video_stream.and_then(|s| {
        s.avg_frame_rate
            .as_deref()
            .and_then(parse_rational_fps)
            .or_else(|| s.r_frame_rate.as_deref().and_then(parse_rational_fps))
    });

    Ok(MediaAsset {
        id: AssetId::new(),
        name,
        path: path.to_path_buf(),
        kind,
        width: video_stream.and_then(|s| s.width),
        height: video_stream.and_then(|s| s.height),
        fps,
        duration_secs,
        has_audio: audio_stream.is_some(),
        sample_rate: audio_stream
            .and_then(|s| s.sample_rate.as_deref())
            .and_then(|sr| sr.parse::<u32>().ok()),
        channels: audio_stream.and_then(|s| s.channels),
    })
}

/// Returns `true` if `path` has a common still image file extension.
pub fn is_still_image_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp"
    )
}

fn parse_rational_fps(raw: &str) -> Option<FrameRate> {
    let (num_s, den_s) = raw.split_once('/')?;
    let num: u32 = num_s.parse().ok()?;
    let den: u32 = den_s.parse().ok()?;
    if num == 0 || den == 0 {
        return None;
    }
    Some(FrameRate::new(num, den))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rational_frame_rates() {
        assert_eq!(parse_rational_fps("30/1"), Some(FrameRate::FPS_30));
        assert_eq!(
            parse_rational_fps("30000/1001"),
            Some(FrameRate::new(30000, 1001))
        );
        assert_eq!(parse_rational_fps("0/0"), None);
    }
}
