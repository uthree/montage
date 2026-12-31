//! Customizable keyboard shortcuts modeled after Auris Studio's Keymap.
//!
//! Only overrides that differ from shipped defaults are persisted. An empty list for a command
//! means deliberately unbound.

use std::collections::BTreeMap;

use gpui::Keystroke;
use montage_i18n::Key;
use montage_session::KeymapOverrides;

/// Every user-bindable editor command in Montage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandId {
    NewProject,
    OpenProject,
    SaveProject,
    ExportVideo,
    OpenSettings,
    Undo,
    Redo,
    CopyClip,
    PasteClip,
    DeleteClip,
    PlayPause,
    StepBack,
    StepForward,
    JumpStart,
    JumpEnd,
    SplitClip,
    AddMarker,
    ZoomIn,
    ZoomOut,
    ToggleTheme,
}

/// Static metadata for one bindable command row in Settings -> Key Bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BindableCommand {
    /// Stable serialized command identifier (e.g. `"edit.undo"`).
    pub id: &'static str,
    /// Strongly-typed command enum variant.
    pub command: CommandId,
    /// Section group label key.
    pub group: Key,
    /// Human-readable command label key.
    pub label: Key,
    /// Default portable keystrokes (`secondary-` maps to `cmd-` on macOS, `ctrl-` elsewhere).
    pub defaults: &'static [&'static str],
}

/// All bindable commands in display order, grouped by category.
pub const BINDABLE_COMMANDS: &[BindableCommand] = &[
    // File
    BindableCommand {
        id: "file.new",
        command: CommandId::NewProject,
        group: Key::SettingsKeysGroupFile,
        label: Key::SettingsCmdNewProject,
        defaults: &["secondary-n"],
    },
    BindableCommand {
        id: "file.open",
        command: CommandId::OpenProject,
        group: Key::SettingsKeysGroupFile,
        label: Key::SettingsCmdOpenProject,
        defaults: &["secondary-o"],
    },
    BindableCommand {
        id: "file.save",
        command: CommandId::SaveProject,
        group: Key::SettingsKeysGroupFile,
        label: Key::SettingsCmdSaveProject,
        defaults: &["secondary-s"],
    },
    BindableCommand {
        id: "file.export",
        command: CommandId::ExportVideo,
        group: Key::SettingsKeysGroupFile,
        label: Key::SettingsCmdExportVideo,
        defaults: &["secondary-e"],
    },
    BindableCommand {
        id: "app.settings",
        command: CommandId::OpenSettings,
        group: Key::SettingsKeysGroupFile,
        label: Key::SettingsCmdOpenSettings,
        defaults: &["secondary-,"],
    },
    // Edit
    BindableCommand {
        id: "edit.undo",
        command: CommandId::Undo,
        group: Key::SettingsKeysGroupEdit,
        label: Key::SettingsCmdUndo,
        defaults: &["secondary-z"],
    },
    BindableCommand {
        id: "edit.redo",
        command: CommandId::Redo,
        group: Key::SettingsKeysGroupEdit,
        label: Key::SettingsCmdRedo,
        defaults: &["secondary-shift-z", "secondary-y"],
    },
    BindableCommand {
        id: "edit.copy",
        command: CommandId::CopyClip,
        group: Key::SettingsKeysGroupEdit,
        label: Key::SettingsCmdCopyClip,
        defaults: &["secondary-c"],
    },
    BindableCommand {
        id: "edit.paste",
        command: CommandId::PasteClip,
        group: Key::SettingsKeysGroupEdit,
        label: Key::SettingsCmdPasteClip,
        defaults: &["secondary-v"],
    },
    BindableCommand {
        id: "edit.delete",
        command: CommandId::DeleteClip,
        group: Key::SettingsKeysGroupEdit,
        label: Key::SettingsCmdDeleteClip,
        defaults: &["delete", "backspace"],
    },
    // Transport
    BindableCommand {
        id: "transport.play_pause",
        command: CommandId::PlayPause,
        group: Key::SettingsKeysGroupTransport,
        label: Key::SettingsCmdPlayPause,
        defaults: &["space"],
    },
    BindableCommand {
        id: "transport.step_back",
        command: CommandId::StepBack,
        group: Key::SettingsKeysGroupTransport,
        label: Key::SettingsCmdStepBack,
        defaults: &["left"],
    },
    BindableCommand {
        id: "transport.step_forward",
        command: CommandId::StepForward,
        group: Key::SettingsKeysGroupTransport,
        label: Key::SettingsCmdStepForward,
        defaults: &["right"],
    },
    BindableCommand {
        id: "transport.jump_start",
        command: CommandId::JumpStart,
        group: Key::SettingsKeysGroupTransport,
        label: Key::SettingsCmdJumpStart,
        defaults: &["home"],
    },
    BindableCommand {
        id: "transport.jump_end",
        command: CommandId::JumpEnd,
        group: Key::SettingsKeysGroupTransport,
        label: Key::SettingsCmdJumpEnd,
        defaults: &["end"],
    },
    // Timeline
    BindableCommand {
        id: "timeline.split",
        command: CommandId::SplitClip,
        group: Key::SettingsKeysGroupTimeline,
        label: Key::SettingsCmdSplitClip,
        defaults: &["s"],
    },
    BindableCommand {
        id: "timeline.add_marker",
        command: CommandId::AddMarker,
        group: Key::SettingsKeysGroupTimeline,
        label: Key::SettingsCmdAddMarker,
        defaults: &["m"],
    },
    BindableCommand {
        id: "timeline.zoom_in",
        command: CommandId::ZoomIn,
        group: Key::SettingsKeysGroupTimeline,
        label: Key::SettingsCmdZoomIn,
        defaults: &["secondary-="],
    },
    BindableCommand {
        id: "timeline.zoom_out",
        command: CommandId::ZoomOut,
        group: Key::SettingsKeysGroupTimeline,
        label: Key::SettingsCmdZoomOut,
        defaults: &["secondary--"],
    },
    // View
    BindableCommand {
        id: "view.toggle_theme",
        command: CommandId::ToggleTheme,
        group: Key::SettingsKeysGroupView,
        label: Key::SettingsCmdToggleTheme,
        defaults: &["secondary-shift-t"],
    },
];

/// Looks up a bindable command descriptor by its stable ID.
pub fn find_command(id: &str) -> Option<&'static BindableCommand> {
    BINDABLE_COMMANDS.iter().find(|cmd| cmd.id == id)
}

/// Normalizes a portable keystroke string (canonical modifier order, lowercase key).
pub fn normalize_portable(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_lowercase();
    if trimmed.is_empty() {
        return None;
    }

    let mut secondary = false;
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut key: Option<String> = None;

    // Handle trailing `-` key (e.g. `secondary--`).
    let (prefix, trailing_dash) = if let Some(p) = trimmed.strip_suffix("--") {
        (p, true)
    } else if trimmed == "-" {
        ("", true)
    } else {
        (trimmed.as_str(), false)
    };

    if trailing_dash {
        key = Some("-".to_string());
    }

    for part in prefix.split('-').filter(|p| !p.is_empty()) {
        match part {
            "secondary" => secondary = true,
            "ctrl" | "control" => {
                if cfg!(target_os = "macos") {
                    ctrl = true;
                } else {
                    secondary = true;
                }
            }
            "cmd" | "super" | "platform" | "meta" => {
                if cfg!(target_os = "macos") {
                    secondary = true;
                } else {
                    ctrl = true;
                }
            }
            "alt" | "option" => alt = true,
            "shift" => shift = true,
            other => {
                if key.is_some() {
                    return None;
                }
                key = Some(other.to_string());
            }
        }
    }

    let key = key?;
    if is_modifier_only_key(&key) {
        return None;
    }

    let mut parts = Vec::new();
    if secondary {
        parts.push("secondary");
    }
    if ctrl {
        parts.push("ctrl");
    }
    if alt {
        parts.push("alt");
    }
    if shift {
        parts.push("shift");
    }
    parts.push(&key);
    Some(parts.join("-"))
}

fn is_modifier_only_key(key: &str) -> bool {
    matches!(
        key,
        "control" | "ctrl" | "shift" | "alt" | "option" | "platform" | "meta" | "super" | "cmd"
    )
}

/// Converts a live GPUI [`Keystroke`] into a normalized portable keystroke string.
pub fn keystroke_to_portable(ks: &Keystroke) -> Option<String> {
    let key = ks.key.to_lowercase();
    if key.is_empty() || is_modifier_only_key(&key) {
        return None;
    }

    let mut parts: Vec<String> = Vec::new();
    let is_secondary = if cfg!(target_os = "macos") {
        ks.modifiers.platform
    } else {
        ks.modifiers.control || ks.modifiers.platform
    };
    let is_ctrl = cfg!(target_os = "macos") && ks.modifiers.control;

    if is_secondary {
        parts.push("secondary".into());
    }
    if is_ctrl {
        parts.push("ctrl".into());
    }
    if ks.modifiers.alt {
        parts.push("alt".into());
    }
    if ks.modifiers.shift {
        parts.push("shift".into());
    }
    parts.push(key);
    Some(parts.join("-"))
}

/// Formats a portable keystroke string for human-readable UI display.
pub fn format_keystroke_display(portable: &str) -> String {
    let Some(norm) = normalize_portable(portable) else {
        return portable.to_string();
    };

    let (prefix, trailing_dash) = if let Some(p) = norm.strip_suffix("--") {
        (p, true)
    } else if norm == "-" {
        ("", true)
    } else {
        (norm.as_str(), false)
    };

    let mut tokens: Vec<String> = prefix
        .split('-')
        .filter(|p| !p.is_empty())
        .map(|part| match part {
            "secondary" => {
                if cfg!(target_os = "macos") {
                    "Cmd".into()
                } else {
                    "Ctrl".into()
                }
            }
            "ctrl" => "Ctrl".into(),
            "alt" => {
                if cfg!(target_os = "macos") {
                    "Opt".into()
                } else {
                    "Alt".into()
                }
            }
            "shift" => "Shift".into(),
            "space" => "Space".into(),
            "delete" => "Del".into(),
            "backspace" => "Backspace".into(),
            "left" => "Left".into(),
            "right" => "Right".into(),
            "up" => "Up".into(),
            "down" => "Down".into(),
            "home" => "Home".into(),
            "end" => "End".into(),
            "escape" => "Esc".into(),
            "enter" => "Enter".into(),
            "tab" => "Tab".into(),
            single if single.len() == 1 => single.to_uppercase(),
            other => other.to_string(),
        })
        .collect();

    if trailing_dash {
        tokens.push("-".into());
    }
    tokens.join("+")
}

/// Active keymap storing only user overrides on top of [`BINDABLE_COMMANDS`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keymap {
    overrides: BTreeMap<String, Vec<String>>,
}

impl Keymap {
    /// Constructs a keymap from persisted overrides, discarding unknown commands or invalid keys.
    pub fn from_overrides(overrides: &KeymapOverrides) -> Self {
        let mut map = Self {
            overrides: overrides.bindings.clone(),
        };
        map.discard_unusable();
        map
    }

    /// Exports current overrides for persistence in [`montage_session::AppSettings`].
    pub fn to_overrides(&self) -> KeymapOverrides {
        KeymapOverrides {
            bindings: self.overrides.clone(),
        }
    }

    fn discard_unusable(&mut self) {
        self.overrides.retain(|id, keys| {
            let Some(cmd) = find_command(id) else {
                return false;
            };
            let normalized: Vec<String> =
                keys.iter().filter_map(|k| normalize_portable(k)).collect();
            *keys = normalized;
            !matches_defaults(cmd, keys)
        });
    }

    /// Returns all active portable keystrokes bound to `command`.
    pub fn keystrokes(&self, command: &BindableCommand) -> Vec<String> {
        match self.overrides.get(command.id) {
            Some(keys) => keys.clone(),
            None => command
                .defaults
                .iter()
                .filter_map(|k| normalize_portable(k))
                .collect(),
        }
    }

    /// Returns human-readable display strings for `command`'s bindings.
    pub fn displays(&self, command: &BindableCommand) -> Vec<String> {
        self.keystrokes(command)
            .iter()
            .map(|k| format_keystroke_display(k))
            .collect()
    }

    /// Returns the primary display shortcut for `command`, or an empty string when unbound.
    pub fn primary_display(&self, command: CommandId) -> String {
        BINDABLE_COMMANDS
            .iter()
            .find(|entry| entry.command == command)
            .and_then(|entry| self.displays(entry).into_iter().next())
            .unwrap_or_default()
    }

    /// Returns `true` if `command` differs from its shipped default.
    pub fn is_overridden(&self, command: &BindableCommand) -> bool {
        self.overrides.contains_key(command.id)
    }

    /// Returns `true` if `command` currently has no keystrokes bound.
    pub fn is_unbound(&self, command: &BindableCommand) -> bool {
        self.keystrokes(command).is_empty()
    }

    /// Replaces the keystroke at `slot` (or appends when `slot >= len`).
    pub fn set_at(&mut self, command: &BindableCommand, slot: usize, raw_keystroke: &str) -> bool {
        let Some(norm) = normalize_portable(raw_keystroke) else {
            return false;
        };
        let mut keys = self.keystrokes(command);
        if keys
            .iter()
            .enumerate()
            .any(|(i, existing)| i != slot && *existing == norm)
        {
            return false;
        }
        if let Some(target) = keys.get_mut(slot) {
            *target = norm;
        } else {
            keys.push(norm);
        }
        self.store(command, keys);
        true
    }

    /// Appends a new alternate keystroke to `command`.
    pub fn add(&mut self, command: &BindableCommand, raw_keystroke: &str) -> bool {
        let Some(norm) = normalize_portable(raw_keystroke) else {
            return false;
        };
        let keys = self.keystrokes(command);
        if keys.contains(&norm) {
            return false;
        }
        self.set_at(command, keys.len(), &norm)
    }

    /// Removes one keystroke slot from `command`.
    pub fn remove_at(&mut self, command: &BindableCommand, slot: usize) {
        let mut keys = self.keystrokes(command);
        if slot < keys.len() {
            keys.remove(slot);
            self.store(command, keys);
        }
    }

    /// Deliberately unbinds `command` so no keystroke triggers it.
    pub fn unbind(&mut self, command: &BindableCommand) {
        self.store(command, Vec::new());
    }

    /// Restores a single command to its shipped default.
    pub fn clear(&mut self, command: &BindableCommand) {
        self.overrides.remove(command.id);
    }

    /// Restores all commands in `group` to their shipped defaults.
    pub fn reset_group(&mut self, group: Key) {
        for cmd in BINDABLE_COMMANDS.iter().filter(|c| c.group == group) {
            self.overrides.remove(cmd.id);
        }
    }

    /// Restores all commands to their shipped defaults.
    pub fn reset(&mut self) {
        self.overrides.clear();
    }

    fn store(&mut self, command: &BindableCommand, keys: Vec<String>) {
        if matches_defaults(command, &keys) {
            self.overrides.remove(command.id);
        } else {
            self.overrides.insert(command.id.to_string(), keys);
        }
    }

    /// Returns every other command currently bound to `portable_keystroke`.
    pub fn conflicts(
        &self,
        portable_keystroke: &str,
        except: &BindableCommand,
    ) -> Vec<&'static BindableCommand> {
        let Some(norm) = normalize_portable(portable_keystroke) else {
            return Vec::new();
        };
        BINDABLE_COMMANDS
            .iter()
            .filter(|cmd| cmd.id != except.id && self.keystrokes(cmd).iter().any(|k| k == &norm))
            .collect()
    }

    /// Resolves a live GPUI [`Keystroke`] to the matching [`CommandId`], if any.
    pub fn match_command(&self, ks: &Keystroke) -> Option<CommandId> {
        let norm = keystroke_to_portable(ks)?;
        BINDABLE_COMMANDS
            .iter()
            .find(|cmd| self.keystrokes(cmd).iter().any(|k| k == &norm))
            .map(|cmd| cmd.command)
    }
}

fn matches_defaults(command: &BindableCommand, keys: &[String]) -> bool {
    let shipped: Vec<String> = command
        .defaults
        .iter()
        .filter_map(|k| normalize_portable(k))
        .collect();
    keys == shipped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_keymap_has_no_overrides_and_detects_conflicts() {
        let mut km = Keymap::default();
        let split = find_command("timeline.split").unwrap();
        let marker = find_command("timeline.add_marker").unwrap();

        assert!(!km.is_overridden(split));
        assert_eq!(km.keystrokes(split), vec!["s"]);
        assert!(km.conflicts("s", split).is_empty());

        assert!(km.set_at(marker, 0, "s"));
        assert!(km.is_overridden(marker));
        let clashes = km.conflicts("s", marker);
        assert_eq!(clashes.len(), 1);
        assert_eq!(clashes[0].id, "timeline.split");

        km.clear(marker);
        assert!(!km.is_overridden(marker));
    }

    #[test]
    fn unbind_persists_empty_override_and_restoring_default_clears_override() {
        let mut km = Keymap::default();
        let play = find_command("transport.play_pause").unwrap();

        km.unbind(play);
        assert!(km.is_overridden(play));
        assert!(km.is_unbound(play));

        assert!(km.set_at(play, 0, "space"));
        assert!(!km.is_overridden(play));
        assert!(!km.is_unbound(play));
    }

    #[test]
    fn normalizes_dash_and_modifiers() {
        assert_eq!(
            normalize_portable("secondary--").as_deref(),
            Some("secondary--")
        );
        assert_eq!(
            format_keystroke_display("secondary--"),
            if cfg!(target_os = "macos") {
                "Cmd+-"
            } else {
                "Ctrl+-"
            }
        );
        assert_eq!(
            normalize_portable("shift-ctrl-z").as_deref(),
            Some(if cfg!(target_os = "macos") {
                "ctrl-shift-z"
            } else {
                "secondary-shift-z"
            })
        );
    }
}
