//! Error types for the core data model.

use thiserror::Error;

/// Errors returned when validating or querying the core project model.
#[derive(Debug, Error)]
pub enum CoreError {
    /// A referenced track ID does not exist in the project.
    #[error("track not found: {0}")]
    TrackNotFound(String),
    /// A referenced clip ID does not exist in the project.
    #[error("clip not found: {0}")]
    ClipNotFound(String),
    /// A referenced media asset ID does not exist in the project.
    #[error("asset not found: {0}")]
    AssetNotFound(String),
    /// An operation violated a model invariant.
    #[error("invalid operation: {0}")]
    InvalidOperation(String),
}
