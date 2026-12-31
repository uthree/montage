//! Persistent application settings for Montage (UI-independent).
//!
//! Stored as pretty-printed JSON at `<config_dir>/montage/settings.json` (or under
//! `MONTAGE_CONFIG_DIR` when set) using atomic temp-file replacement so a crash never leaves a
//! truncated configuration file.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use atelier_bridge::{CliPaths, ReasoningEffort};
use montage_i18n::Language;
use montage_tts::DEFAULT_VOICEVOX_URL;
use serde::{Deserialize, Serialize};

use crate::voicevox_engine::find_voicevox_engines;

/// Folder name under the OS configuration directory.
const APP_FOLDER: &str = "montage";

/// Environment variable overriding the configuration directory (useful for tests).
pub const CONFIG_DIR_VAR: &str = "MONTAGE_CONFIG_DIR";

/// Hand-editable settings files must not exceed 8 MiB.
const CONFIG_TEXT_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Serializes config reads and atomic renames within this process (important on Windows).
static CONFIG_FILE_LOCK: Mutex<()> = Mutex::new(());

/// Returns the Montage configuration directory.
pub fn config_dir() -> PathBuf {
    if let Ok(over) = std::env::var(CONFIG_DIR_VAR)
        && !over.trim().is_empty()
    {
        return PathBuf::from(over);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_FOLDER)
}

/// Reads a UTF-8 configuration file with a bounded size limit.
pub fn read_config_text(path: &Path) -> std::io::Result<String> {
    let _guard = CONFIG_FILE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    if size > CONFIG_TEXT_MAX_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "configuration file is larger than 8 MiB",
        ));
    }
    let mut text = String::new();
    file.take(CONFIG_TEXT_MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > CONFIG_TEXT_MAX_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "configuration file exceeded 8 MiB while reading",
        ));
    }
    Ok(text)
}

/// Atomically writes configuration bytes through a sibling temporary file.
pub fn write_config_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.len() as u64 > CONFIG_TEXT_MAX_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "configuration file is larger than 8 MiB",
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(bytes)?;
    staged.flush()?;
    staged.as_file().sync_all()?;

    let _guard = CONFIG_FILE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    staged.persist(path).map(drop).map_err(|error| error.error)
}

/// Light or dark color scheme preference (UI-toolkit-independent).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeAppearance {
    /// Dark Glass theme (default).
    #[default]
    Dark,
    /// Light Glass theme.
    Light,
}

/// Supported VOICEVOX-compatible HTTP TTS backend presets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceBackendKind {
    /// Official VOICEVOX Engine (`http://127.0.0.1:50021`).
    #[default]
    Voicevox,
    /// AivisSpeech Engine (`http://127.0.0.1:10101`).
    AivisSpeech,
    /// COEIROINK v2 / VOICEVOX-compatible endpoint (`http://127.0.0.1:50032`).
    Coeiroink,
    /// Custom VOICEVOX-compatible HTTP endpoint.
    Custom,
}

impl VoiceBackendKind {
    /// All presets in UI display order.
    pub const ALL: [Self; 4] = [
        Self::Voicevox,
        Self::AivisSpeech,
        Self::Coeiroink,
        Self::Custom,
    ];

    /// Default HTTP endpoint URL for this preset.
    pub fn default_url(self) -> &'static str {
        match self {
            Self::Voicevox => DEFAULT_VOICEVOX_URL,
            Self::AivisSpeech => "http://127.0.0.1:10101",
            Self::Coeiroink => "http://127.0.0.1:50032",
            Self::Custom => DEFAULT_VOICEVOX_URL,
        }
    }

    /// Display name for the preset.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Voicevox => "VOICEVOX",
            Self::AivisSpeech => "AivisSpeech",
            Self::Coeiroink => "COEIROINK",
            Self::Custom => "Custom",
        }
    }
}

/// Speech synthesis backend preferences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceBackendPreferences {
    /// Selected VOICEVOX-compatible engine preset.
    pub backend: VoiceBackendKind,
    /// HTTP base URL of the TTS engine (e.g. `http://127.0.0.1:50021`).
    pub endpoint_url: String,
    /// Optional explicit path to the local VOICEVOX Engine executable (`run.exe` / `run`).
    /// When `None`, Montage searches standard installation locations.
    pub engine_executable: Option<PathBuf>,
    /// Start the local engine automatically when synthesis is requested and nothing answers.
    pub start_when_needed: bool,
}

impl Default for VoiceBackendPreferences {
    fn default() -> Self {
        Self {
            backend: VoiceBackendKind::Voicevox,
            endpoint_url: DEFAULT_VOICEVOX_URL.to_string(),
            engine_executable: None,
            start_when_needed: true,
        }
    }
}

impl VoiceBackendPreferences {
    /// Returns the normalized endpoint URL, falling back to the preset default if blank.
    pub fn effective_url(&self) -> String {
        let trimmed = self.endpoint_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            self.backend.default_url().to_string()
        } else {
            trimmed.to_string()
        }
    }

    /// Returns the explicit engine executable if configured, otherwise the first auto-detected one.
    pub fn resolved_executable(&self) -> Option<PathBuf> {
        self.engine_executable
            .clone()
            .or_else(|| find_voicevox_engines().into_iter().next())
    }
}

/// External coding-agent launcher and live-MCP integration preferences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentPreferences {
    /// Optional per-agent CLI executable path overrides (keyed by `CLI_PATH_SPECS` keys).
    pub cli_paths: CliPaths,
    /// Default reasoning effort passed to external CLIs that support it.
    pub reasoning_effort: ReasoningEffort,
    /// Optional custom initial prompt template when launching an external agent.
    /// Empty uses Montage's built-in prompt.
    pub custom_prompt: String,
}

impl Default for AgentPreferences {
    fn default() -> Self {
        Self {
            cli_paths: CliPaths::new(),
            reasoning_effort: ReasoningEffort::Medium,
            custom_prompt: String::new(),
        }
    }
}

/// Key binding overrides stored as `command_id -> [keystroke, ...]`.
///
/// Only commands that differ from shipped defaults are stored; an empty list means
/// deliberately unbound.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct KeymapOverrides {
    /// Command ID to list of portable keystroke strings.
    pub bindings: BTreeMap<String, Vec<String>>,
}

/// Root application settings persisted to `<config_dir>/montage/settings.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// Interface language preference (`None` follows the OS locale).
    pub language: Option<Language>,
    /// Light or dark theme appearance.
    pub appearance: ThemeAppearance,
    /// Optional explicit path to `ffmpeg` (auto-discovered when `None`).
    pub ffmpeg_path: Option<PathBuf>,
    /// Speech synthesis backend connection and local engine preferences.
    pub voice: VoiceBackendPreferences,
    /// External AI agent CLI paths, reasoning effort, and launch prompt preferences.
    pub agent: AgentPreferences,
    /// User-customized keyboard shortcut overrides.
    pub keymap: KeymapOverrides,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: None,
            appearance: ThemeAppearance::Dark,
            ffmpeg_path: None,
            voice: VoiceBackendPreferences::default(),
            agent: AgentPreferences::default(),
            keymap: KeymapOverrides::default(),
        }
    }
}

impl AppSettings {
    /// Path to `settings.json` on disk.
    pub fn path() -> PathBuf {
        config_dir().join("settings.json")
    }

    /// Loads settings from disk, falling back to defaults on missing or malformed files.
    pub fn load() -> Self {
        let path = Self::path();
        let Ok(text) = read_config_text(&path) else {
            return Self::default();
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(settings) => settings,
            Err(error) => {
                log::warn!("ignoring malformed {}: {error}", path.display());
                Self::default()
            }
        }
    }

    /// Saves settings atomically to disk.
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        let text = serde_json::to_string_pretty(self)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        write_config_bytes(&path, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_json() {
        let mut settings = AppSettings {
            language: Some(Language::Japanese),
            appearance: ThemeAppearance::Light,
            ..Default::default()
        };
        settings.voice.backend = VoiceBackendKind::AivisSpeech;
        settings.voice.endpoint_url = "http://127.0.0.1:10101".into();
        settings
            .agent
            .cli_paths
            .set("codex", "/usr/local/bin/codex");
        settings.agent.reasoning_effort = ReasoningEffort::High;
        settings
            .keymap
            .bindings
            .insert("timeline.split".into(), vec!["k".into()]);

        let json = serde_json::to_string_pretty(&settings).unwrap();
        let decoded: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, settings);
    }

    #[test]
    fn voice_effective_url_falls_back_to_preset_default() {
        let prefs = VoiceBackendPreferences {
            backend: VoiceBackendKind::AivisSpeech,
            endpoint_url: "   ".into(),
            ..Default::default()
        };
        assert_eq!(prefs.effective_url(), "http://127.0.0.1:10101");
    }
}
