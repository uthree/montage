//! Error types for media probing, decoding, and encoding.

use std::path::PathBuf;

use thiserror::Error;

/// Errors returned by `montage-media`.
#[derive(Debug, Error)]
pub enum MediaError {
    /// `ffmpeg` or `ffprobe` could not be found on the system.
    #[error(
        "ffmpeg/ffprobe not found. Install ffmpeg ({install_cmd}) or configure its path in Settings."
    )]
    FfmpegNotFound {
        /// Platform-appropriate package manager install command.
        install_cmd: &'static str,
    },
    /// Failed to spawn or communicate with `ffmpeg` / `ffprobe`.
    #[error("process error ({program}): {source}")]
    Process {
        /// Executable name or path.
        program: String,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// `ffmpeg` or `ffprobe` exited with a non-zero status.
    #[error("{program} failed: {stderr}")]
    CommandFailed {
        /// Executable name.
        program: String,
        /// Captured stderr text.
        stderr: String,
    },
    /// Failed to parse `ffprobe` JSON output.
    #[error("failed to parse ffprobe output: {0}")]
    ProbeParse(String),
    /// Image decoding error for still image assets.
    #[error("image decode error ({path}): {message}")]
    ImageDecode {
        /// Source file path.
        path: PathBuf,
        /// Error detail.
        message: String,
    },
    /// Invalid frame buffer dimensions or arguments.
    #[error("invalid media argument: {0}")]
    InvalidArgument(String),
}
