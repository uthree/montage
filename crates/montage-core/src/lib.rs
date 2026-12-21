//! Core data model, rational time, and error types for Montage.

pub mod error;
pub mod model;
pub mod time;

pub use error::CoreError;
pub use model::{
    AssetId, AudioParams, CanvasSettings, Clip, ClipId, ClipSource, ColorGrade, FadeEnvelope,
    MediaAsset, MediaKind, Project, TextAlign, TextOverlay, Track, TrackId, TrackKind, Transform2D,
};
pub use time::{FrameRate, format_timecode, frames_to_secs, secs_to_frames};
