//! Media frame and audio decoding behind a pluggable [`MediaDecoder`] trait.

use std::io::Read;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};

use montage_core::FrameRate;

use crate::error::MediaError;
use crate::ffmpeg::FfmpegPaths;
use crate::probe::is_still_image_extension;

/// A tightly packed RGBA8 decoded video or image frame.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

/// Trait boundary for decoding visual frames and audio PCM from media files.
///
/// Keeping this behind a trait lets Montage start with external `ffmpeg` process decoding
/// and later swap in hardware-accelerated or in-process decoders without touching callers.
pub trait MediaDecoder: Send + Sync {
    /// Decodes a single visual frame at `timestamp_secs`, optionally scaled to `(target_width, target_height)`.
    fn decode_video_frame(
        &self,
        path: &Path,
        timestamp_secs: f64,
        target_width: u32,
        target_height: u32,
    ) -> Result<DecodedFrame, MediaError>;

    /// Decodes the full audio track of `path` as stereo interleaved `f32` PCM at `sample_rate`.
    fn decode_audio_pcm(&self, path: &Path, sample_rate: u32) -> Result<Vec<f32>, MediaError>;
}

/// Default [`MediaDecoder`] backed by the `image` crate (for stills) and system `ffmpeg` (for video/audio).
#[derive(Debug, Clone)]
pub struct FfmpegDecoder {
    paths: Option<FfmpegPaths>,
}

impl FfmpegDecoder {
    /// Creates a decoder using discovered `ffmpeg` paths, if available.
    pub fn new(paths: Option<FfmpegPaths>) -> Self {
        Self { paths }
    }
}

impl MediaDecoder for FfmpegDecoder {
    fn decode_video_frame(
        &self,
        path: &Path,
        timestamp_secs: f64,
        target_width: u32,
        target_height: u32,
    ) -> Result<DecodedFrame, MediaError> {
        if is_still_image_extension(path) {
            let img = image::open(path).map_err(|e| MediaError::ImageDecode {
                path: path.to_path_buf(),
                message: e.to_string(),
            })?;
            let rgba = img.to_rgba8();
            let (width, height) = rgba.dimensions();
            return Ok(DecodedFrame {
                width,
                height,
                rgba: rgba.into_raw(),
            });
        }

        let Some(paths) = &self.paths else {
            return Err(MediaError::FfmpegNotFound {
                install_cmd: crate::ffmpeg::install_command(),
            });
        };

        let w = target_width.max(1);
        let h = target_height.max(1);
        let ts = format!("{:.6}", timestamp_secs.max(0.0));
        let scale = format!(
            "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black@0"
        );

        let output = Command::new(&paths.ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-ss",
                &ts,
                "-i",
            ])
            .arg(path)
            .args([
                "-frames:v",
                "1",
                "-vf",
                &scale,
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgba",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|source| MediaError::Process {
                program: paths.ffmpeg.display().to_string(),
                source,
            })?;

        if !output.status.success() {
            return Err(MediaError::CommandFailed {
                program: "ffmpeg".into(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }

        let expected = (w as usize) * (h as usize) * 4;
        if output.stdout.len() < expected {
            return Err(MediaError::CommandFailed {
                program: "ffmpeg".into(),
                stderr: format!(
                    "decoded frame too short: expected {expected} bytes, got {}",
                    output.stdout.len()
                ),
            });
        }

        let mut rgba = output.stdout;
        rgba.truncate(expected);
        Ok(DecodedFrame {
            width: w,
            height: h,
            rgba,
        })
    }

    fn decode_audio_pcm(&self, path: &Path, sample_rate: u32) -> Result<Vec<f32>, MediaError> {
        let Some(paths) = &self.paths else {
            return Err(MediaError::FfmpegNotFound {
                install_cmd: crate::ffmpeg::install_command(),
            });
        };

        let output = Command::new(&paths.ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-i"])
            .arg(path)
            .args([
                "-vn",
                "-ac",
                "2",
                "-ar",
                &sample_rate.to_string(),
                "-f",
                "f32le",
                "pipe:1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|source| MediaError::Process {
                program: paths.ffmpeg.display().to_string(),
                source,
            })?;

        if !output.status.success() {
            return Err(MediaError::CommandFailed {
                program: "ffmpeg".into(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }

        let (chunks, _) = output.stdout.as_chunks::<4>();
        let mut samples = Vec::with_capacity(chunks.len());
        for &chunk in chunks {
            samples.push(f32::from_le_bytes(chunk));
        }
        Ok(samples)
    }
}

/// Sequential video frame stream backed by a single long-lived `ffmpeg` stdout pipe.
///
/// Used during continuous playback and offline export to avoid spawning a new `ffmpeg`
/// process for every frame.
pub struct FfmpegStreamDecoder {
    child: Child,
    stdout: ChildStdout,
    width: u32,
    height: u32,
    next_frame: u64,
}

impl FfmpegStreamDecoder {
    /// Opens a continuous RGBA8 frame stream starting at `start_frame` at `fps`.
    pub fn spawn(
        paths: &FfmpegPaths,
        path: &Path,
        start_frame: u64,
        fps: FrameRate,
        target_width: u32,
        target_height: u32,
    ) -> Result<Self, MediaError> {
        let w = target_width.max(2);
        let h = target_height.max(2);
        let start_secs = montage_core::frames_to_secs(start_frame, fps);
        let ts = format!("{:.6}", start_secs.max(0.0));
        let vf = format!(
            "fps={},scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black@0",
            fps.as_ffmpeg_str()
        );

        let mut child = Command::new(&paths.ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-ss", &ts, "-i"])
            .arg(path)
            .args(["-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|source| MediaError::Process {
                program: paths.ffmpeg.display().to_string(),
                source,
            })?;

        let stdout = child.stdout.take().ok_or_else(|| {
            MediaError::InvalidArgument("failed to capture ffmpeg decoder stdout".into())
        })?;

        Ok(Self {
            child,
            stdout,
            width: w,
            height: h,
            next_frame: start_frame,
        })
    }

    /// Returns the source frame index that the next [`Self::read_next_frame`] call will yield.
    pub fn next_frame(&self) -> u64 {
        self.next_frame
    }

    /// Reads the next sequential RGBA8 frame from the stream.
    pub fn read_next_frame(&mut self) -> Result<DecodedFrame, MediaError> {
        let bytes = (self.width as usize) * (self.height as usize) * 4;
        let mut rgba = vec![0u8; bytes];
        self.stdout
            .read_exact(&mut rgba)
            .map_err(|source| MediaError::Process {
                program: "ffmpeg-stream".into(),
                source,
            })?;
        self.next_frame += 1;
        Ok(DecodedFrame {
            width: self.width,
            height: self.height,
            rgba,
        })
    }
}

impl Drop for FfmpegStreamDecoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
