//! Project file persistence (`.montage`) and media thumbnail caching.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use montage_core::{AssetId, Project};
use thiserror::Error;

/// Errors returned while reading or writing Montage project files.
#[derive(Debug, Error)]
pub enum IoError {
    /// Filesystem I/O failure.
    #[error("I/O error at {path}: {source}")]
    Io {
        /// Affected path.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// JSON serialization or deserialization failure.
    #[error("project JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Saves a [`Project`] atomically as pretty-printed JSON (`.montage`).
pub fn save_project(project: &Project, path: &Path) -> Result<(), IoError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| IoError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let json = serde_json::to_string_pretty(project)?;
    let tmp_path = path.with_extension("montage.tmp");
    fs::write(&tmp_path, json.as_bytes()).map_err(|source| IoError::Io {
        path: tmp_path.clone(),
        source,
    })?;
    fs::rename(&tmp_path, path).map_err(|source| IoError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

/// Loads a [`Project`] from a `.montage` JSON file.
pub fn load_project(path: &Path) -> Result<Project, IoError> {
    let text = fs::read_to_string(path).map_err(|source| IoError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let project: Project = serde_json::from_str(&text)?;
    Ok(project)
}

/// Simple in-memory RGBA thumbnail cache keyed by [`AssetId`].
#[derive(Debug, Default)]
pub struct ThumbnailCache {
    entries: HashMap<AssetId, Thumbnail>,
}

/// A cached RGBA thumbnail image.
#[derive(Debug, Clone)]
pub struct Thumbnail {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixel data.
    pub rgba: Vec<u8>,
}

impl ThumbnailCache {
    /// Creates an empty thumbnail cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a thumbnail for `asset_id`.
    pub fn insert(&mut self, asset_id: AssetId, thumb: Thumbnail) {
        self.entries.insert(asset_id, thumb);
    }

    /// Retrieves a cached thumbnail for `asset_id`.
    pub fn get(&self, asset_id: &AssetId) -> Option<&Thumbnail> {
        self.entries.get(asset_id)
    }

    /// Removes a cached thumbnail.
    pub fn remove(&mut self, asset_id: &AssetId) {
        self.entries.remove(asset_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_save_and_load() {
        let dir = std::env::temp_dir().join(format!("montage-io-test-{}", std::process::id()));
        let path = dir.join("demo.montage");
        let project = Project::new("Roundtrip");

        save_project(&project, &path).unwrap();
        let loaded = load_project(&path).unwrap();
        assert_eq!(project, loaded);

        let _ = fs::remove_dir_all(&dir);
    }
}
