//! Error types for the headless editing session.

use montage_core::CoreError;
use montage_io::IoError;
use thiserror::Error;

/// Errors returned by [`crate::Session`] operations.
#[derive(Debug, Error)]
pub enum SessionError {
    /// Core project model invariant violation.
    #[error(transparent)]
    Core(#[from] CoreError),
    /// Project persistence error.
    #[error(transparent)]
    Io(#[from] IoError),
    /// Attempted to save a project that has no file path yet.
    #[error("project has no path; use save_as first")]
    NoProjectPath,
    /// Media probing, decoding, or encoding error.
    #[error("media error: {0}")]
    Media(String),
    /// GPU compositing or rendering error.
    #[error("render error: {0}")]
    Render(String),
    /// Audio mixing or playback error.
    #[error("audio error: {0}")]
    Audio(String),
}
