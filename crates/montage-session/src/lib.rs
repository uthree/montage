//! Headless editing session for Montage: document, undo/redo, preview, and export.

pub mod command;
pub mod error;
pub mod render;
pub mod session;

pub use command::{CommandOutcome, EditCommand};
pub use error::SessionError;
pub use render::{
    AudioAnalysis, AudioPlayback, AudioSegment, ExportOptions, ExportReport, RenderEngine,
};
pub use session::Session;
