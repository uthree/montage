//! Headless editing session for Montage: document, undo/redo, preview, and export.

pub mod command;
pub mod dialogue;
pub mod error;
pub mod portrait;
pub mod render;
pub mod session;
pub mod settings;
pub mod subtitles;
pub mod voicevox_engine;

pub use command::{CommandOutcome, EditCommand};
pub use dialogue::{
    DialogueLineRequest, DialoguePlacement, list_voicevox_speakers, synthesize_and_place_dialogue,
};
pub use error::SessionError;
pub use montage_tts::TtsSpeaker;
pub use portrait::{PortraitComposer, PortraitFrame, PortraitRigInfo};
pub use render::{
    AudioAnalysis, AudioPlayback, AudioSegment, ExportOptions, ExportReport, RenderEngine,
};
pub use session::Session;
pub use settings::{
    AgentPreferences, AppSettings, KeymapOverrides, ThemeAppearance, VoiceBackendKind,
    VoiceBackendPreferences,
};
pub use subtitles::{
    SubtitleCue, discover_whisper_cli, load_subtitle_file, parse_srt_or_vtt, place_subtitle_cues,
    transcribe_media_with_whisper,
};
pub use voicevox_engine::{
    START_TIMEOUT as VOICEVOX_START_TIMEOUT, VoicevoxEngineError, VoicevoxEngineState,
    VoicevoxEngineStatus, VoicevoxSupervisor, find_voicevox_engines,
};
