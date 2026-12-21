//! Live bridge wire messages, MCP server specification, and safety catalog built on `atelier-bridge`.

use std::path::PathBuf;

use atelier_bridge::{BridgeEndpoint, BridgeErrorCode, McpServerSpec, ToolSafetyCatalog};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Read-only Montage MCP tools.
pub const READ_ONLY_TOOLS: &[&str] = &[
    "inspect_project",
    "inspect_timeline",
    "list_assets",
    "live_context",
    "preview_frame",
    "contact_sheet",
    "analyze_audio",
    "voicevox_speakers",
    "list_characters",
    "inspect_portrait",
];

/// Undo-reversible live editing tools.
pub const REVERSIBLE_TOOLS: &[&str] = &[
    "add_track",
    "set_track_flags",
    "set_track_ducking",
    "add_media_clip",
    "add_text_clip",
    "add_subtitles",
    "import_subtitles",
    "transcribe_to_subtitles",
    "add_color_clip",
    "add_character",
    "add_dialogue",
    "add_dialogue_script",
    "move_clip",
    "trim_clip",
    "split_clip",
    "cut_range",
    "delete_clip",
    "group_clips",
    "ungroup_clips",
    "add_marker",
    "remove_marker",
    "set_clip_transform",
    "set_clip_color",
    "set_clip_effects",
    "set_clip_fade",
    "set_clip_animation",
    "set_clip_transition",
    "set_clip_speed",
    "insert_freeze_frame",
    "set_clip_audio",
    "set_clip_text",
    "set_portrait_expression",
    "seek_playhead",
    "undo",
    "redo",
];

/// Disk and external-side-effect tools requiring explicit confirmation.
pub const CONFIRMATION_TOOLS: &[&str] = &["import_media", "save_project", "export_video"];

/// Primary MCP server name registered in external coding agents.
pub const MONTAGE_SERVER_NAME: &str = "montage-live";

/// Environment variable overriding the live-bridge endpoint discovery file path.
pub const MONTAGE_BRIDGE_ENV: &str = "MONTAGE_LIVE_BRIDGE_FILE";

/// Default filename under Montage's config directory for the live-bridge endpoint.
pub const MONTAGE_BRIDGE_FILE: &str = "live-bridge.json";

/// Resolves the live-bridge discovery file path for Montage.
pub fn default_bridge_endpoint_path() -> PathBuf {
    let config_dir = dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("montage");
    BridgeEndpoint::default_path_for(MONTAGE_BRIDGE_ENV, &config_dir, MONTAGE_BRIDGE_FILE)
}

/// Builds the [`McpServerSpec`] used by `atelier-bridge` to register `montage-mcp --live`.
pub fn montage_mcp_spec(mcp_binary: impl Into<String>) -> McpServerSpec {
    McpServerSpec::new(
        MONTAGE_SERVER_NAME,
        mcp_binary,
        vec!["--live".to_string()],
        "montage-mcp",
    )
}

/// Builds the [`ToolSafetyCatalog`] categorizing every Montage MCP tool into ReadOnly, Reversible, or Confirmation.
pub fn tool_safety_catalog() -> ToolSafetyCatalog<'static> {
    ToolSafetyCatalog {
        read_only: READ_ONLY_TOOLS,
        reversible: REVERSIBLE_TOOLS,
        confirmation: CONFIRMATION_TOOLS,
    }
}

/// Request sent from `montage-mcp --live` to the running Montage desktop window over loopback TCP.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum LiveRequest {
    /// Invoke a Montage toolbox tool against the active desktop session.
    CallTool {
        /// Tool name (must match [`crate::tools::all_tools`]).
        tool: String,
        /// JSON object arguments.
        arguments: Value,
        /// Client identifier for presence tracking.
        #[serde(default)]
        client_id: Option<String>,
        /// Client display name for presence tracking.
        #[serde(default)]
        client_name: Option<String>,
    },
    /// Lightweight presence heartbeat.
    Heartbeat {
        /// Stable client ID.
        client_id: String,
        /// Human-readable client name.
        client_name: String,
    },
    /// Graceful disconnect notification.
    Disconnect {
        /// Stable client ID.
        client_id: String,
    },
}

/// Reply returned from the running Montage desktop window to `montage-mcp --live`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LiveResponse {
    /// Successful tool execution result.
    ToolOk {
        /// Text/JSON result returned to the LLM.
        text: String,
        /// Optional base64-encoded PNG image (for `preview_frame` / `contact_sheet`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        image_png_base64: Option<String>,
    },
    /// Acknowledgement for heartbeat / disconnect.
    Ack,
    /// Error response.
    Error {
        /// Standard bridge error category.
        code: BridgeErrorCode,
        /// Human-readable diagnostic message.
        message: String,
    },
}

impl LiveResponse {
    /// Convenience constructor matching `LoopbackServer::start`'s error builder signature.
    pub fn error(code: BridgeErrorCode, message: String) -> Self {
        Self::Error { code, message }
    }
}
