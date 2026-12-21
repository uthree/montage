//! Core data model, rational time, and error types for Montage.

pub mod error;
pub mod model;
pub mod time;

pub use error::CoreError;
pub use model::{
    AssetId, AudioParams, CanvasSettings, Character, CharacterId, Clip, ClipId, ClipSource,
    ColorGrade, DuckingConfig, FadeEnvelope, LipSyncSpan, MediaAsset, MediaKind, PortraitClip,
    PortraitExpression, PortraitRigKind, Project, TextAlign, TextOverlay, Track, TrackId,
    TrackKind, Transform2D, Vowel, default_voicevox_url,
};
pub use time::{FrameRate, format_timecode, frames_to_secs, secs_to_frames};
