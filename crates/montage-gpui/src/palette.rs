//! Command palette: find any command by typing, and run it from the keyboard.
//!
//! Every row is matched in the interface language *and* in English, so the palette answers to
//! the name a command has in documentation and other video editors whatever language the window
//! is currently drawn in.
//!
//! Matching, scoring, row wrapping, and visible-window slicing are pure functions so they can
//! be unit-tested without opening a GPUI window.

use std::ops::Range;

use atelier::Appearance;
use gpui::SharedString;
use montage_i18n::{Key, Language, t};

/// How many command rows the palette displays at once.
pub const VISIBLE_ROWS: usize = 9;

/// Executable actions surfaced by the command palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandAction {
    // File
    NewProject,
    OpenProject,
    SaveProject,
    ImportMedia,
    ImportSrt,
    ExportVideo,
    // Edit
    Undo,
    Redo,
    CopyClip,
    PasteClip,
    SplitClip,
    DeleteClip,
    // Playback
    TogglePlay,
    ReturnToStart,
    StepBack,
    StepForward,
    // Timeline
    AddVideoTrack,
    AddAudioTrack,
    AddTextClip,
    AddColorClip,
    AddMarker,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    // View
    ShowInspector,
    ShowDialogue,
    ShowAgent,
    OpenEmbeddedShell,
    CheckVoicevox,
}

/// What running one row of the palette does.
///
/// Most rows trigger an application action; the remaining rows apply a concrete value directly
/// (such as appearance or UI language) without needing a separate settings screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteCommand {
    /// Invoke a Montage action.
    Action(CommandAction),
    /// Switch the window's light/dark appearance.
    Appearance(Appearance),
    /// Switch the UI language.
    Language(Language),
}

/// One row of the palette, with everything needed to match and render it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteEntry {
    /// What choosing this row does.
    pub command: PaletteCommand,
    /// Section the command belongs to, shown before its name.
    pub group: &'static str,
    /// Command label in the interface language (or the language's own endonym for language rows).
    pub label: SharedString,
    /// Shortcut hint formatted for the current platform, if bound.
    pub keystroke: Option<String>,
    /// English `"{group} {label}"` alias for bilingual matching, or `None` when already English.
    pub english: Option<String>,
}

impl PaletteEntry {
    /// The text a query is matched against: group and label together.
    pub fn haystack(&self) -> String {
        format!("{} {}", self.group, self.label)
    }

    /// How well `query` matches this row, in either the displayed language or English.
    pub fn score(&self, query: &str) -> Option<i32> {
        best_score(query, &self.haystack(), self.english.as_deref())
    }
}

/// Format a shortcut string for the current platform (`secondary` -> `⌘` on macOS, `Ctrl+` elsewhere).
pub fn format_shortcut(spec: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        spec.replace("secondary-", "⌘")
            .replace("shift-", "⇧")
            .replace("alt-", "⌥")
            .replace("ctrl-", "⌃")
            .replace("space", "Space")
            .replace("delete", "⌫")
            .replace("home", "Home")
            .replace("left", "←")
            .replace("right", "→")
            .to_uppercase()
            .replace("SPACE", "Space")
            .replace("HOME", "Home")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut parts = Vec::new();
        for token in spec.split('-') {
            let formatted = match token {
                "secondary" | "ctrl" => "Ctrl".to_string(),
                "shift" => "Shift".to_string(),
                "alt" => "Alt".to_string(),
                "space" => "Space".to_string(),
                "delete" => "Del".to_string(),
                "home" => "Home".to_string(),
                "left" => "←".to_string(),
                "right" => "→".to_string(),
                other => other.to_uppercase(),
            };
            parts.push(formatted);
        }
        parts.join("+")
    }
}

/// Returns the English `"{group} {label}"` haystack when `language` is not English.
pub fn english_haystack(language: Language, group: Key, label: &str) -> Option<String> {
    (language != Language::English).then(|| format!("{} {}", t(group, Language::English), label))
}

struct ActionSpec {
    action: CommandAction,
    group: Key,
    label: Key,
    shortcut: Option<&'static str>,
}

const ACTION_SPECS: &[ActionSpec] = &[
    // File
    ActionSpec {
        action: CommandAction::NewProject,
        group: Key::PaletteGroupFile,
        label: Key::MenuNewProject,
        shortcut: Some("secondary-n"),
    },
    ActionSpec {
        action: CommandAction::OpenProject,
        group: Key::PaletteGroupFile,
        label: Key::MenuOpenProject,
        shortcut: Some("secondary-o"),
    },
    ActionSpec {
        action: CommandAction::SaveProject,
        group: Key::PaletteGroupFile,
        label: Key::MenuSave,
        shortcut: Some("secondary-s"),
    },
    ActionSpec {
        action: CommandAction::ImportMedia,
        group: Key::PaletteGroupFile,
        label: Key::MenuImportMedia,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::ImportSrt,
        group: Key::PaletteGroupFile,
        label: Key::PaletteCmdImportSrt,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::ExportVideo,
        group: Key::PaletteGroupFile,
        label: Key::MenuExportVideo,
        shortcut: None,
    },
    // Edit
    ActionSpec {
        action: CommandAction::Undo,
        group: Key::PaletteGroupEdit,
        label: Key::MenuUndo,
        shortcut: Some("secondary-z"),
    },
    ActionSpec {
        action: CommandAction::Redo,
        group: Key::PaletteGroupEdit,
        label: Key::MenuRedo,
        shortcut: Some("secondary-shift-z"),
    },
    ActionSpec {
        action: CommandAction::CopyClip,
        group: Key::PaletteGroupEdit,
        label: Key::PaletteCmdCopyClip,
        shortcut: Some("secondary-c"),
    },
    ActionSpec {
        action: CommandAction::PasteClip,
        group: Key::PaletteGroupEdit,
        label: Key::PaletteCmdPasteClip,
        shortcut: Some("secondary-v"),
    },
    ActionSpec {
        action: CommandAction::SplitClip,
        group: Key::PaletteGroupEdit,
        label: Key::TimelineSplit,
        shortcut: Some("s"),
    },
    ActionSpec {
        action: CommandAction::DeleteClip,
        group: Key::PaletteGroupEdit,
        label: Key::TimelineDelete,
        shortcut: Some("delete"),
    },
    // Playback
    ActionSpec {
        action: CommandAction::TogglePlay,
        group: Key::PaletteGroupPlayback,
        label: Key::PaletteCmdTogglePlay,
        shortcut: Some("space"),
    },
    ActionSpec {
        action: CommandAction::ReturnToStart,
        group: Key::PaletteGroupPlayback,
        label: Key::PaletteCmdReturnToStart,
        shortcut: Some("home"),
    },
    ActionSpec {
        action: CommandAction::StepBack,
        group: Key::PaletteGroupPlayback,
        label: Key::PaletteCmdStepBack,
        shortcut: Some("left"),
    },
    ActionSpec {
        action: CommandAction::StepForward,
        group: Key::PaletteGroupPlayback,
        label: Key::PaletteCmdStepForward,
        shortcut: Some("right"),
    },
    // Timeline
    ActionSpec {
        action: CommandAction::AddVideoTrack,
        group: Key::PaletteGroupTimeline,
        label: Key::TimelineAddVideoTrack,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::AddAudioTrack,
        group: Key::PaletteGroupTimeline,
        label: Key::TimelineAddAudioTrack,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::AddTextClip,
        group: Key::PaletteGroupTimeline,
        label: Key::TimelineAddTextClip,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::AddColorClip,
        group: Key::PaletteGroupTimeline,
        label: Key::PaletteCmdAddColorClip,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::AddMarker,
        group: Key::PaletteGroupTimeline,
        label: Key::PaletteCmdAddMarker,
        shortcut: Some("m"),
    },
    ActionSpec {
        action: CommandAction::ZoomIn,
        group: Key::PaletteGroupTimeline,
        label: Key::PaletteCmdZoomIn,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::ZoomOut,
        group: Key::PaletteGroupTimeline,
        label: Key::PaletteCmdZoomOut,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::ZoomReset,
        group: Key::PaletteGroupTimeline,
        label: Key::PaletteCmdZoomReset,
        shortcut: None,
    },
    // View
    ActionSpec {
        action: CommandAction::ShowInspector,
        group: Key::PaletteGroupView,
        label: Key::PanelsInspector,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::ShowDialogue,
        group: Key::PaletteGroupView,
        label: Key::PanelsDialogue,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::ShowAgent,
        group: Key::PaletteGroupView,
        label: Key::PanelsAgent,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::OpenEmbeddedShell,
        group: Key::PaletteGroupView,
        label: Key::PaletteCmdOpenShell,
        shortcut: None,
    },
    ActionSpec {
        action: CommandAction::CheckVoicevox,
        group: Key::PaletteGroupView,
        label: Key::PaletteCmdCheckVoicevox,
        shortcut: None,
    },
];

/// Every command the palette offers, localized to `language` with English aliases.
pub fn entries(language: Language) -> Vec<PaletteEntry> {
    let mut rows: Vec<PaletteEntry> = ACTION_SPECS
        .iter()
        .map(|spec| PaletteEntry {
            command: PaletteCommand::Action(spec.action),
            group: t(spec.group, language),
            label: t(spec.label, language).into(),
            keystroke: spec.shortcut.map(format_shortcut),
            english: english_haystack(language, spec.group, t(spec.label, Language::English)),
        })
        .collect();

    // Appearance choices (Dark / Light).
    for (appearance, label_key) in [
        (Appearance::Dark, Key::PaletteAppearanceDark),
        (Appearance::Light, Key::PaletteAppearanceLight),
    ] {
        rows.push(PaletteEntry {
            command: PaletteCommand::Appearance(appearance),
            group: t(Key::PaletteGroupAppearance, language),
            label: t(label_key, language).into(),
            keystroke: None,
            english: english_haystack(
                language,
                Key::PaletteGroupAppearance,
                t(label_key, Language::English),
            ),
        });
    }

    // Language choices: each names itself under a heading in its own language (`Language · English`,
    // `言語 · 日本語`) so a user stuck in an unfamiliar language can always find their own.
    for choice in Language::ALL {
        rows.push(PaletteEntry {
            command: PaletteCommand::Language(choice),
            group: t(Key::PaletteGroupLanguage, choice),
            label: choice.endonym().into(),
            keystroke: None,
            english: english_haystack(choice, Key::PaletteGroupLanguage, choice.endonym()),
        });
    }

    rows
}

/// How well `query` matches `drawn` or its optional English alias `english`.
///
/// Takes the better of the two scores rather than their sum so bilingual rows never artificially
/// out-rank single-language rows.
pub fn best_score(query: &str, drawn: &str, english: Option<&str>) -> Option<i32> {
    let drawn = match_score(query, drawn);
    let english = english.and_then(|text| match_score(query, text));
    match (drawn, english) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (found, other) => found.or(other),
    }
}

/// Subsequence fuzzy match score for `query` against `text`, or `None` when it does not match.
///
/// Word-start matches (+8) and consecutive character runs (+5) are heavily favored, with a mild
/// length penalty so short exact names rank ahead of longer strings containing the same letters.
pub fn match_score(query: &str, text: &str) -> Option<i32> {
    let needle: Vec<char> = query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if needle.is_empty() {
        return Some(0);
    }
    let haystack: Vec<char> = text.to_lowercase().chars().collect();

    let mut score = 0;
    let mut cursor = 0;
    let mut previous: Option<usize> = None;
    for wanted in needle {
        let found = cursor + haystack[cursor..].iter().position(|c| *c == wanted)?;
        score += 1;
        if found == 0 || !haystack[found - 1].is_alphanumeric() {
            score += 8;
        }
        if found > 0 && previous == Some(found - 1) {
            score += 5;
        }
        previous = Some(found);
        cursor = found + 1;
    }
    Some(score - haystack.len() as i32 / 8)
}

/// Indices into `entries` matching `query`, sorted best-first with stable tie-breaking.
pub fn matches(entries: &[PaletteEntry], query: &str) -> Vec<usize> {
    let mut scored: Vec<(usize, i32)> = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| entry.score(query).map(|score| (index, score)))
        .collect();
    scored.sort_by_key(|(_, score)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(index, _)| index).collect()
}

/// Row `delta` steps from `from`, wrapping cleanly at both ends.
pub fn next_row(from: usize, delta: isize, count: usize) -> usize {
    if count == 0 {
        return 0;
    }
    let count = count as isize;
    (from as isize + delta).rem_euclid(count) as usize
}

/// Slice of matches currently visible, scrolling smoothly one row at a time with `selected`.
pub fn visible_window(count: usize, selected: usize, rows: usize) -> Range<usize> {
    if count <= rows {
        return 0..count;
    }
    let half = rows / 2;
    let start = selected.saturating_sub(half).min(count - rows);
    start..start + rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsequence_initials_match_and_empty_matches_all() {
        assert!(match_score("avt", "Timeline Add Video Track").is_some());
        assert!(match_score("zzz", "Timeline Add Video Track").is_none());
        assert_eq!(match_score("", "anything"), Some(0));
        assert_eq!(
            match_score("SAVE", "File Save"),
            match_score("save", "File Save")
        );
    }

    #[test]
    fn exact_and_contiguous_matches_outrank_scattered_matches() {
        let save = match_score("save", "File Save").expect("Save matches");
        let scattered = match_score("save", "Timeline Add Video Track").unwrap_or(i32::MIN);
        assert!(save > scattered, "{save} vs {scattered}");

        let run = match_score("undo", "Edit Undo").expect("Undo matches");
        let spread = match_score("undo", "Edit Under the Door").unwrap_or(i32::MIN);
        assert!(run > spread, "{run} vs {spread}");
    }

    #[test]
    fn empty_query_preserves_declaration_order_and_all_rows_are_non_empty() {
        let all = entries(Language::English);
        assert_eq!(matches(&all, "").len(), all.len());
        assert!(all.len() > ACTION_SPECS.len());
        for entry in &all {
            assert!(!entry.label.is_empty() && !entry.group.is_empty());
        }
        assert_eq!(matches(&all, "")[..3], [0, 1, 2]);
    }

    #[test]
    fn value_commands_for_appearance_and_language_are_included_and_searchable() {
        let all = entries(Language::English);
        let commands: Vec<PaletteCommand> = all.iter().map(|e| e.command).collect();
        assert!(commands.contains(&PaletteCommand::Appearance(Appearance::Dark)));
        assert!(commands.contains(&PaletteCommand::Appearance(Appearance::Light)));
        for lang in Language::ALL {
            assert!(commands.contains(&PaletteCommand::Language(lang)));
        }

        let first = |q: &str| all[matches(&all, q)[0]].command;
        assert_eq!(
            first("light"),
            PaletteCommand::Appearance(Appearance::Light)
        );
        assert_eq!(
            first("日本語"),
            PaletteCommand::Language(Language::Japanese)
        );
    }

    #[test]
    fn japanese_ui_still_matches_english_command_names() {
        let ja = entries(Language::Japanese);
        let en = entries(Language::English);
        let first = |rows: &[PaletteEntry], q: &str| rows[matches(rows, q)[0]].command;

        for query in ["save", "undo", "export", "inspector", "light"] {
            assert_eq!(
                first(&ja, query),
                first(&en, query),
                "`{query}` resolved differently in Japanese UI"
            );
        }
        assert!(!matches(&ja, "保存").is_empty());
        assert!(!matches(&ja, "書き出す").is_empty());
    }

    #[test]
    fn language_rows_are_discoverable_by_english_from_any_language() {
        for lang in Language::ALL {
            let rows = entries(lang);
            let found: Vec<PaletteCommand> = matches(&rows, "language")
                .iter()
                .map(|i| rows[*i].command)
                .collect();
            for choice in Language::ALL {
                assert!(
                    found.contains(&PaletteCommand::Language(choice)),
                    "{choice:?} not found by `language` in {lang:?}"
                );
            }
        }
    }

    #[test]
    fn bilingual_match_does_not_double_score() {
        let once = best_score("save", "File Save", None).expect("matches");
        let twice = best_score("save", "File Save", Some("File Save")).expect("matches");
        assert_eq!(once, twice);
        assert_eq!(
            best_score("save", "ファイル 保存", Some("File Save")),
            Some(once)
        );
    }

    #[test]
    fn next_row_wraps_at_both_ends_and_handles_empty() {
        assert_eq!(next_row(0, 1, 5), 1);
        assert_eq!(next_row(4, 1, 5), 0);
        assert_eq!(next_row(0, -1, 5), 4);
        assert_eq!(next_row(3, 1, 0), 0);
    }

    #[test]
    fn visible_window_tracks_selection_smoothly() {
        assert_eq!(visible_window(4, 0, 9), 0..4);
        assert_eq!(visible_window(9, 8, 9), 0..9);
        assert_eq!(visible_window(40, 0, 9), 0..9);
        assert_eq!(visible_window(40, 39, 9), 31..40);

        let mut prev = visible_window(40, 0, 9);
        for selected in 1..40 {
            let win = visible_window(40, selected, 9);
            assert!(win.contains(&selected));
            assert!(win.start - prev.start <= 1);
            prev = win;
        }
    }
}
