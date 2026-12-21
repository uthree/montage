//! Core data model, rational time, and error types for Montage.

pub mod error;
pub mod model;
pub mod time;

pub use error::CoreError;
pub use model::{
    AssetId, AudioParams, CanvasSettings, Character, CharacterId, ChromaKey, Clip, ClipAnimation,
    ClipEffects, ClipId, ClipSource, ColorGrade, DuckingConfig, Easing, FadeEnvelope, GroupId,
    Keyframe, LipSyncSpan, MarkerId, MediaAsset, MediaKind, PortraitClip, PortraitExpression,
    PortraitRigKind, Project, TextAlign, TextOverlay, TimelineMarker, Track, TrackId, TrackKind,
    Transform2D, Transition, TransitionKind, Vowel, default_voicevox_url,
};
pub use time::{FrameRate, format_timecode, frames_to_secs, secs_to_frames};
