//! Headless editing session for Montage: document, undo/redo, preview, and export.

pub mod command;
pub mod dialogue;
pub mod error;
pub mod portrait;
pub mod render;
pub mod session;
pub mod subtitles;

pub use command::{CommandOutcome, EditCommand};
pub use dialogue::{
    DialogueLineRequest, DialoguePlacement, list_voicevox_speakers, synthesize_and_place_dialogue,
};
pub use error::SessionError;
pub use portrait::{PortraitComposer, PortraitFrame, PortraitRigInfo};
pub use render::{
    AudioAnalysis, AudioPlayback, AudioSegment, ExportOptions, ExportReport, RenderEngine,
};
pub use session::Session;
pub use subtitles::{
    SubtitleCue, discover_whisper_cli, load_subtitle_file, parse_srt_or_vtt, place_subtitle_cues,
    transcribe_media_with_whisper,
};
