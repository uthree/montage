//! File classification, folder traversal, and deduplication for external drag-and-drop import.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Maximum directory recursion depth when a folder is dropped onto the window.
const MAX_FOLDER_DEPTH: usize = 4;

/// Maximum number of candidate files collected from a single drop gesture.
const MAX_COLLECTED_FILES: usize = 256;

/// Where in the workspace an external file drop landed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropTarget {
    /// Dropped onto the general workspace or media library: import assets into the library
    /// (subtitles are placed directly onto the timeline).
    Library,
    /// Dropped onto the timeline: import assets into the library and place clips at the playhead.
    Timeline,
}

/// Supported asset category for a dropped file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropFileKind {
    /// Video, still image, or audio file importable into the media library.
    Media,
    /// Subtitle file (`.srt`, `.vtt`) importable as text clips on the timeline.
    Subtitle,
}

/// Classified result of collecting dropped file and folder paths.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectedDrop {
    /// Deduplicated media files (video, image, audio) in drop order.
    pub media_paths: Vec<PathBuf>,
    /// Deduplicated subtitle files (`.srt`, `.vtt`) in drop order.
    pub subtitle_paths: Vec<PathBuf>,
    /// Number of directly dropped files (or empty/unsupported folders) that could not be imported.
    pub unsupported_count: usize,
    /// Whether collection stopped early due to [`MAX_COLLECTED_FILES`].
    pub truncated: bool,
}

impl CollectedDrop {
    /// Total number of supported files found across all categories.
    pub fn supported_count(&self) -> usize {
        self.media_paths.len() + self.subtitle_paths.len()
    }

    /// Returns `true` when at least one supported file is present.
    pub fn has_supported(&self) -> bool {
        self.supported_count() > 0
    }
}

/// Classifies a file path by its extension into a supported Montage asset kind.
pub fn classify_file(path: &Path) -> Option<DropFileKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        // Still images (handled directly by `image` crate without requiring ffmpeg).
        "png" | "jpg" | "jpeg" | "webp" => Some(DropFileKind::Media),
        // Video containers & animated formats (probed/decoded via ffmpeg).
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "m4v" | "mts" | "m2ts" | "ts" | "flv" | "wmv"
        | "ogv" | "gif" => Some(DropFileKind::Media),
        // Audio files (probed/decoded via ffmpeg).
        "wav" | "mp3" | "aac" | "m4a" | "flac" | "ogg" | "opus" | "wma" | "aiff" | "aif" => {
            Some(DropFileKind::Media)
        }
        // Subtitle files.
        "srt" | "vtt" => Some(DropFileKind::Subtitle),
        _ => None,
    }
}

/// Fast hover check used during drag-over: returns `true` if at least one path is a directory
/// or has a supported asset extension, without walking folders on every mouse move.
pub fn has_any_droppable_candidate(paths: &[PathBuf]) -> bool {
    paths
        .iter()
        .any(|p| p.is_dir() || classify_file(p).is_some())
}

/// Normalizes a path for duplicate detection, falling back to the original path if canonicalization fails.
pub fn dedup_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Expands dropped paths (including folders) into deduplicated, classified importable files.
pub fn collect_droppable_paths(paths: &[PathBuf]) -> CollectedDrop {
    let mut out = CollectedDrop::default();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();

    for path in paths {
        if out.supported_count() >= MAX_COLLECTED_FILES {
            out.truncated = true;
            break;
        }
        if path.is_dir() {
            let before = out.supported_count();
            collect_dir(path, 0, &mut seen_dirs, &mut seen_files, &mut out);
            if out.supported_count() == before && !out.truncated {
                out.unsupported_count += 1;
            }
        } else {
            match classify_file(path) {
                Some(kind) => push_unique(path.clone(), kind, &mut seen_files, &mut out),
                None => out.unsupported_count += 1,
            }
        }
    }

    out
}

fn collect_dir(
    dir: &Path,
    depth: usize,
    seen_dirs: &mut HashSet<PathBuf>,
    seen_files: &mut HashSet<PathBuf>,
    out: &mut CollectedDrop,
) {
    if depth > MAX_FOLDER_DEPTH || out.supported_count() >= MAX_COLLECTED_FILES {
        if out.supported_count() >= MAX_COLLECTED_FILES {
            out.truncated = true;
        }
        return;
    }

    let dir_key = dedup_key(dir);
    if !seen_dirs.insert(dir_key) {
        return;
    }

    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };

    let mut entries: Vec<PathBuf> = read_dir
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    entries.sort();

    for entry_path in entries {
        if out.supported_count() >= MAX_COLLECTED_FILES {
            out.truncated = true;
            return;
        }
        // Skip hidden dotfiles / dot-directories inside dropped folders.
        if entry_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        if entry_path.is_dir() {
            collect_dir(&entry_path, depth + 1, seen_dirs, seen_files, out);
        } else if let Some(kind) = classify_file(&entry_path) {
            push_unique(entry_path, kind, seen_files, out);
        }
    }
}

fn push_unique(
    path: PathBuf,
    kind: DropFileKind,
    seen_files: &mut HashSet<PathBuf>,
    out: &mut CollectedDrop,
) {
    if out.supported_count() >= MAX_COLLECTED_FILES {
        out.truncated = true;
        return;
    }
    let key = dedup_key(&path);
    if !seen_files.insert(key) {
        return;
    }
    match kind {
        DropFileKind::Media => out.media_paths.push(path),
        DropFileKind::Subtitle => out.subtitle_paths.push(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn classifies_media_and_subtitle_extensions_case_insensitively() {
        assert_eq!(
            classify_file(Path::new("clip.MP4")),
            Some(DropFileKind::Media)
        );
        assert_eq!(
            classify_file(Path::new("photo.Png")),
            Some(DropFileKind::Media)
        );
        assert_eq!(
            classify_file(Path::new("bgm.wav")),
            Some(DropFileKind::Media)
        );
        assert_eq!(
            classify_file(Path::new("voice.FLAC")),
            Some(DropFileKind::Media)
        );
        assert_eq!(
            classify_file(Path::new("captions.SRT")),
            Some(DropFileKind::Subtitle)
        );
        assert_eq!(
            classify_file(Path::new("captions.vtt")),
            Some(DropFileKind::Subtitle)
        );
        assert_eq!(classify_file(Path::new("project.montage")), None);
        assert_eq!(classify_file(Path::new("notes.txt")), None);
        assert_eq!(classify_file(Path::new("README")), None);
    }

    #[test]
    fn collects_files_and_deduplicates_and_counts_unsupported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let img = dir.path().join("frame.png");
        let vid = dir.path().join("scene.mp4");
        let srt = dir.path().join("sub.srt");
        let txt = dir.path().join("readme.txt");
        File::create(&img).unwrap();
        File::create(&vid).unwrap();
        File::create(&srt).unwrap();
        File::create(&txt).unwrap();

        let collected = collect_droppable_paths(&[
            img.clone(),
            vid.clone(),
            img.clone(), // duplicate
            srt.clone(),
            txt.clone(),
        ]);

        assert_eq!(collected.media_paths, vec![img, vid]);
        assert_eq!(collected.subtitle_paths, vec![srt]);
        assert_eq!(collected.unsupported_count, 1);
        assert!(!collected.truncated);
    }

    #[test]
    fn expands_dropped_folders_recursively_and_skips_hidden_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let nested = dir.path().join("nested");
        let hidden = dir.path().join(".hidden");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&hidden).unwrap();

        let a = dir.path().join("a.png");
        let b = nested.join("b.wav");
        let c = nested.join("c.vtt");
        let ignored_txt = nested.join("ignore.txt");
        let hidden_img = hidden.join("secret.png");
        for p in [&a, &b, &c, &ignored_txt, &hidden_img] {
            File::create(p).unwrap();
        }

        let collected = collect_droppable_paths(&[dir.path().to_path_buf()]);
        assert_eq!(collected.media_paths, vec![a, b]);
        assert_eq!(collected.subtitle_paths, vec![c]);
        assert_eq!(collected.unsupported_count, 0);
    }

    #[test]
    fn counts_empty_or_unsupported_folder_as_unsupported() {
        let dir = tempfile::tempdir().expect("tempdir");
        File::create(dir.path().join("notes.md")).unwrap();

        let collected = collect_droppable_paths(&[dir.path().to_path_buf()]);
        assert!(!collected.has_supported());
        assert_eq!(collected.unsupported_count, 1);
    }
}
