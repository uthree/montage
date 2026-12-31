//! Montage AI agent tool catalog and dispatcher.

use std::collections::BTreeMap;
use std::path::PathBuf;

use atelier_bridge::ToolSafety;
use base64::Engine;
use montage_core::{
    AssetId, AudioParams, Character, CharacterId, ChromaKey, Clip, ClipAnimation, ClipEffects,
    ClipId, ClipSource, ColorGrade, DuckingConfig, Easing, FadeEnvelope, FrameRate, Keyframe,
    MarkerId, PortraitRigKind, TextAlign, TextOverlay, TrackId, TrackKind, Transform2D, Transition,
    TransitionKind, format_timecode, frames_to_secs, secs_to_frames,
};
use montage_media::{ExportFormat, ExportQuality, VideoCodec, VideoEncoder};
use montage_session::{
    DialogueLineRequest, EditCommand, ExportOptions, RenderEngine, Session, list_voicevox_speakers,
    load_subtitle_file, place_subtitle_cues, synthesize_and_place_dialogue,
    transcribe_media_with_whisper,
};
use serde_json::{Value, json};
use thiserror::Error;

/// Errors returned when validating or executing an agent tool call.
#[derive(Debug, Error)]
pub enum ToolboxError {
    /// Unknown tool name.
    #[error("unknown tool: {0}")]
    UnknownTool(String),
    /// Missing or invalid tool argument.
    #[error("invalid argument: {0}")]
    InvalidArg(String),
    /// Underlying session or rendering failure.
    #[error("{0}")]
    Session(String),
}

/// Static descriptor for a single Montage AI tool.
#[derive(Debug, Clone)]
pub struct ToolDef {
    /// Tool name exposed over MCP.
    pub name: &'static str,
    /// Short description shown to the model.
    pub description: &'static str,
    /// JSON Schema for the tool's input object.
    pub input_schema: Value,
    /// Safety tier used for MCP annotations and external agent auto-approval rules.
    pub safety: ToolSafety,
}

/// Result returned from executing a tool.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    /// Structured JSON or concise text response.
    pub text: String,
    /// Optional base64-encoded PNG image (returned by `preview_frame` and `contact_sheet`).
    pub image_png_base64: Option<String>,
}

impl ToolOutput {
    fn json(value: Value) -> Self {
        Self {
            text: serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
            image_png_base64: None,
        }
    }
}

/// Returns the complete catalog of Montage MVP tools.
pub fn all_tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "inspect_project",
            description: "Inspect project settings, canvas resolution/FPS, duration, asset count, and track summary.",
            input_schema: json!({ "type": "object", "properties": {} }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "inspect_timeline",
            description: "List every track and clip with frame ranges, timecodes, transforms, color grades, and text overlays.",
            input_schema: json!({ "type": "object", "properties": {} }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "list_assets",
            description: "List all imported media assets with their IDs, paths, kinds, dimensions, and durations.",
            input_schema: json!({ "type": "object", "properties": {} }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "live_context",
            description: "Read the current playhead position, selected clip/track, dirty state, and Undo/Redo availability.",
            input_schema: json!({ "type": "object", "properties": {} }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "preview_frame",
            description: "Render the composited frame at a timeline frame index or timestamp (seconds) and return it as a PNG image.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "frame": { "type": "integer", "minimum": 0, "description": "Timeline frame index (defaults to current playhead)" },
                    "sec": { "type": "number", "minimum": 0.0, "description": "Optional timestamp in seconds (overrides frame when provided)" },
                    "width": { "type": "integer", "minimum": 64, "maximum": 1920, "description": "Optional preview width (defaults to 640)" }
                }
            }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "contact_sheet",
            description: "Render a grid of evenly sampled frames across a timeline range as a single PNG contact sheet, alongside frame/timecode metadata for each cell.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "start_frame": { "type": "integer", "minimum": 0 },
                    "end_frame": { "type": "integer", "minimum": 0 },
                    "start_sec": { "type": "number", "minimum": 0.0 },
                    "end_sec": { "type": "number", "minimum": 0.0 },
                    "cols": { "type": "integer", "minimum": 1, "maximum": 8, "default": 4 },
                    "rows": { "type": "integer", "minimum": 1, "maximum": 8, "default": 3 }
                }
            }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "analyze_audio",
            description: "Analyze an audio-bearing asset to detect silence intervals and active speech segments for rough-cut and subtitle planning.",
            input_schema: json!({
                "type": "object",
                "required": ["asset_id"],
                "properties": {
                    "asset_id": { "type": "string" },
                    "silence_threshold_db": { "type": "number", "default": -35.0 },
                    "min_silence_secs": { "type": "number", "default": 0.4 }
                }
            }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "voicevox_speakers",
            description: "Query the locally running VOICEVOX Engine (default http://127.0.0.1:50021) for available speakers and style IDs.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Optional VOICEVOX Engine base URL override" }
                }
            }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "list_characters",
            description: "List YMM-style character profiles (VOICEVOX speaker IDs, subtitle colors, and portrait settings) configured in the project.",
            input_schema: json!({ "type": "object", "properties": {} }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "inspect_portrait",
            description: "Inspect a YMM4 moving-portrait folder, PSDTool `.psd` file, or character's portrait rig to list available part groups and layer names for expression control.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "character": { "type": "string", "description": "Inspect the rig attached to this character name/ID" },
                    "path": { "type": "string", "description": "Or directly inspect a YMM4 folder path or `.psd` file path" }
                }
            }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "add_track",
            description: "Add a new video or audio track to the timeline.",
            input_schema: json!({
                "type": "object",
                "required": ["kind", "name"],
                "properties": {
                    "kind": { "type": "string", "enum": ["video", "audio"] },
                    "name": { "type": "string" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_track_flags",
            description: "Toggle mute, hidden, or locked flags on a track.",
            input_schema: json!({
                "type": "object",
                "required": ["track_id"],
                "properties": {
                    "track_id": { "type": "string" },
                    "muted": { "type": "boolean" },
                    "hidden": { "type": "boolean" },
                    "locked": { "type": "boolean" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_track_ducking",
            description: "Enable or disable automatic sidechain ducking on an audio track (e.g., lower BGM whenever Voice speaks).",
            input_schema: json!({
                "type": "object",
                "required": ["track_id", "enabled"],
                "properties": {
                    "track_id": { "type": "string" },
                    "enabled": { "type": "boolean" },
                    "source_track_id": { "type": "string", "description": "Optional trigger track ID; omit to auto-detect Voice track" },
                    "threshold_db": { "type": "number", "default": -30.0 },
                    "reduction_db": { "type": "number", "default": -12.0 },
                    "attack_ms": { "type": "number", "default": 40.0 },
                    "release_ms": { "type": "number", "default": 250.0 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "add_media_clip",
            description: "Place an imported media asset onto a track.",
            input_schema: json!({
                "type": "object",
                "required": ["track_id", "asset_id", "start_frame"],
                "properties": {
                    "track_id": { "type": "string" },
                    "asset_id": { "type": "string" },
                    "start_frame": { "type": "integer", "minimum": 0 },
                    "duration_frames": { "type": "integer", "minimum": 1 },
                    "source_in_frame": { "type": "integer", "minimum": 0, "default": 0 },
                    "name": { "type": "string" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "add_text_clip",
            description: "Add a text overlay (subtitle, title, caption) clip onto a video track.",
            input_schema: json!({
                "type": "object",
                "required": ["track_id", "text", "start_frame", "duration_frames"],
                "properties": {
                    "track_id": { "type": "string" },
                    "text": { "type": "string" },
                    "start_frame": { "type": "integer", "minimum": 0 },
                    "duration_frames": { "type": "integer", "minimum": 1 },
                    "font_size": { "type": "number", "default": 64.0 },
                    "x": { "type": "number", "default": 0.0 },
                    "y": { "type": "number", "default": 0.0 },
                    "align": { "type": "string", "enum": ["left", "center", "right"], "default": "center" },
                    "name": { "type": "string" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "add_subtitles",
            description: "Place a batch of timestamped subtitles onto a dedicated subtitle video track in a single Undo step.",
            input_schema: json!({
                "type": "object",
                "required": ["entries"],
                "properties": {
                    "track_id": { "type": "string", "description": "Optional video track ID; creates or reuses a 'Subtitles' track when omitted" },
                    "font_size": { "type": "number", "default": 52.0 },
                    "y_offset": { "type": "number", "description": "Vertical offset from center in canvas pixels (defaults to lower-third)" },
                    "entries": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["start_sec", "end_sec", "text"],
                            "properties": {
                                "start_sec": { "type": "number", "minimum": 0.0 },
                                "end_sec": { "type": "number", "minimum": 0.0 },
                                "text": { "type": "string" }
                            }
                        }
                    }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "cut_range",
            description: "Cut a timeline interval [start, end) across unlocked tracks and optionally ripple subsequent clips left to close the gap (single Undo step).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "start_frame": { "type": "integer", "minimum": 0 },
                    "end_frame": { "type": "integer", "minimum": 1 },
                    "start_sec": { "type": "number", "minimum": 0.0 },
                    "end_sec": { "type": "number", "minimum": 0.0 },
                    "ripple": { "type": "boolean", "default": true },
                    "track_ids": { "type": "array", "items": { "type": "string" } }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "add_character",
            description: "Add or update a YMM-style character profile with a VOICEVOX speaker_id, subtitle color, standing portrait rig (YMM4 folder, PSDTool `.psd`, or static PNG), and expression presets.",
            input_schema: json!({
                "type": "object",
                "required": ["name", "speaker_id"],
                "properties": {
                    "name": { "type": "string" },
                    "speaker_id": { "type": "integer", "minimum": 0 },
                    "speed_scale": { "type": "number", "default": 1.0 },
                    "pitch_scale": { "type": "number", "default": 0.0 },
                    "intonation_scale": { "type": "number", "default": 1.0 },
                    "subtitle_color": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4 },
                    "font_size": { "type": "number", "default": 52.0 },
                    "portrait_path": { "type": "string", "description": "Path to a YMM4 moving-portrait folder, a PSDTool `.psd` file, or a static PNG/WebP" },
                    "portrait_x": { "type": "number", "default": 0.0 },
                    "portrait_y": { "type": "number", "default": 180.0 },
                    "portrait_scale": { "type": "number", "default": 0.7 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "add_dialogue",
            description: "Synthesize one character dialogue line via VOICEVOX Engine and automatically place the voice audio, styled subtitle, and lip-synced/blinking standing portrait on the timeline.",
            input_schema: json!({
                "type": "object",
                "required": ["character", "text"],
                "properties": {
                    "character": { "type": "string", "description": "Character name or ID (e.g., 'ずんだもん', '四国めたん')" },
                    "text": { "type": "string" },
                    "start_sec": { "type": "number", "minimum": 0.0, "description": "Optional start time in seconds; omits to append after the previous voice line" },
                    "gap_secs": { "type": "number", "minimum": 0.0, "default": 0.25 },
                    "expression": { "type": "string", "description": "Optional expression preset name (e.g., 'normal', 'happy', 'angry')" },
                    "parts": { "type": "object", "description": "Optional per-part/group overrides (e.g., {'目': '01', '眉': '02'} or PSD layer names)" },
                    "enable_layers": { "type": "array", "items": { "type": "string" }, "description": "Optional extra PSD layers to turn on (e.g., ['頬染め'])" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "add_dialogue_script",
            description: "Synthesize and place a multi-line YMM-style dialogue script sequentially using VOICEVOX, automatically spacing voice, subtitles, and lip-synced/blinking portraits with per-line expressions.",
            input_schema: json!({
                "type": "object",
                "required": ["lines"],
                "properties": {
                    "start_sec": { "type": "number", "minimum": 0.0 },
                    "gap_secs": { "type": "number", "minimum": 0.0, "default": 0.25 },
                    "lines": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["character", "text"],
                            "properties": {
                                "character": { "type": "string" },
                                "text": { "type": "string" },
                                "gap_secs": { "type": "number", "minimum": 0.0 },
                                "expression": { "type": "string" },
                                "parts": { "type": "object" },
                                "enable_layers": { "type": "array", "items": { "type": "string" } }
                            }
                        }
                    }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "import_subtitles",
            description: "Import a SubRip (.srt) or WebVTT (.vtt) subtitle file directly onto the Subtitles track in a single Undo step.",
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Path to .srt or .vtt subtitle file" },
                    "track_id": { "type": "string" },
                    "font_size": { "type": "number", "default": 52.0 },
                    "y_offset": { "type": "number" },
                    "time_offset_secs": { "type": "number", "default": 0.0 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "transcribe_to_subtitles",
            description: "Transcribe an audio/video asset or file with local Whisper CLI (`whisper` / `whisper-cli`) and place timestamped subtitles onto the Subtitles track.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "asset_id": { "type": "string", "description": "Imported media asset ID to transcribe" },
                    "path": { "type": "string", "description": "Direct media file path (alternative to asset_id)" },
                    "language": { "type": "string", "description": "Optional language code (e.g., 'ja', 'en')" },
                    "model": { "type": "string", "description": "Optional Whisper model name or path" },
                    "whisper_cmd": { "type": "string", "description": "Optional Whisper CLI executable path" },
                    "track_id": { "type": "string" },
                    "font_size": { "type": "number", "default": 52.0 },
                    "time_offset_secs": { "type": "number", "default": 0.0 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "add_color_clip",
            description: "Add a solid color matte clip onto a video track.",
            input_schema: json!({
                "type": "object",
                "required": ["track_id", "start_frame", "duration_frames", "rgba"],
                "properties": {
                    "track_id": { "type": "string" },
                    "start_frame": { "type": "integer", "minimum": 0 },
                    "duration_frames": { "type": "integer", "minimum": 1 },
                    "rgba": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4 },
                    "name": { "type": "string" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "move_clip",
            description: "Move a clip to a new start frame and optionally a different track.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id", "start_frame"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "start_frame": { "type": "integer", "minimum": 0 },
                    "target_track_id": { "type": "string" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "trim_clip",
            description: "Adjust a clip's timeline start, duration, and optional source in-frame.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id", "start_frame", "duration_frames"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "start_frame": { "type": "integer", "minimum": 0 },
                    "duration_frames": { "type": "integer", "minimum": 1 },
                    "source_in_frame": { "type": "integer", "minimum": 0 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "split_clip",
            description: "Split a clip into two clips at the specified timeline frame.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id", "at_frame"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "at_frame": { "type": "integer", "minimum": 1 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "delete_clip",
            description: "Delete a clip from the timeline.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id"],
                "properties": { "clip_id": { "type": "string" } }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "group_clips",
            description: "Link multiple clips into a shared group so moving or deleting one moves/deletes all linked clips.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_ids"],
                "properties": {
                    "clip_ids": { "type": "array", "items": { "type": "string" } }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "ungroup_clips",
            description: "Remove group linkage from one or more clips.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_ids"],
                "properties": {
                    "clip_ids": { "type": "array", "items": { "type": "string" } }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "add_marker",
            description: "Pin a named marker on the timeline (chapter, cue, or cut note).",
            input_schema: json!({
                "type": "object",
                "required": ["label"],
                "properties": {
                    "frame": { "type": "integer", "minimum": 0, "description": "Frame position (defaults to playhead)" },
                    "sec": { "type": "number", "minimum": 0.0, "description": "Optional position in seconds" },
                    "label": { "type": "string" },
                    "color": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "remove_marker",
            description: "Remove a timeline marker by its ID.",
            input_schema: json!({
                "type": "object",
                "required": ["marker_id"],
                "properties": {
                    "marker_id": { "type": "string" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_clip_transform",
            description: "Set a clip's position (x, y), scale (scale_x, scale_y), rotation_deg, and opacity.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "scale_x": { "type": "number" },
                    "scale_y": { "type": "number" },
                    "rotation_deg": { "type": "number" },
                    "opacity": { "type": "number", "minimum": 0.0, "maximum": 1.0 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_clip_color",
            description: "Adjust a clip's brightness (-1..1), contrast (0..3), and saturation (0..3).",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "brightness": { "type": "number" },
                    "contrast": { "type": "number" },
                    "saturation": { "type": "number" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_clip_effects",
            description: "Configure GPU shader effects on a clip: edge crop, rounded corner mask, blur, mosaic pixelation, and green/blue-screen chroma key.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "crop": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4, "description": "[left, top, right, bottom] in 0.0..0.49" },
                    "corner_radius": { "type": "number", "minimum": 0.0, "maximum": 0.5 },
                    "mosaic_size": { "type": "number", "minimum": 0.0, "maximum": 128.0 },
                    "blur_radius": { "type": "number", "minimum": 0.0, "maximum": 32.0 },
                    "chroma_key": { "type": "string", "enum": ["none", "green", "blue"], "description": "Quick green/blue screen preset, or pass chroma_color" },
                    "chroma_similarity": { "type": "number", "minimum": 0.0, "maximum": 1.0 },
                    "chroma_smoothness": { "type": "number", "minimum": 0.001, "maximum": 1.0 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_clip_fade",
            description: "Set video fade-in / fade-out durations in frames (also used for cross-dissolves).",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "fade_in_frames": { "type": "integer", "minimum": 0 },
                    "fade_out_frames": { "type": "integer", "minimum": 0 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_clip_animation",
            description: "Set keyframe animations on a clip using a preset ('none', 'bounce_in', 'slide_up', 'zoom_in', 'slide_left') or custom keyframe arrays.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "preset": { "type": "string", "enum": ["none", "bounce_in", "slide_up", "zoom_in", "slide_left"] },
                    "duration_frames": { "type": "integer", "minimum": 1, "default": 15 },
                    "x": { "type": "array" },
                    "y": { "type": "array" },
                    "scale_x": { "type": "array" },
                    "scale_y": { "type": "array" },
                    "rotation_deg": { "type": "array" },
                    "opacity": { "type": "array" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_clip_transition",
            description: "Set an entry transition on a clip ('none', 'cross_dissolve', 'slide_left', 'slide_right', 'slide_up', 'zoom_in').",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id", "kind"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "kind": { "type": "string", "enum": ["none", "cross_dissolve", "slide_left", "slide_right", "slide_up", "zoom_in"] },
                    "duration_frames": { "type": "integer", "minimum": 1, "default": 15 },
                    "easing": { "type": "string", "enum": ["linear", "ease_in", "ease_out", "ease_in_out", "bounce_out"], "default": "ease_out" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_clip_speed",
            description: "Change a clip's playback speed (e.g., 0.5 for slow motion, 2.0 for 2x fast-forward, 0.0 for freeze frame).",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id", "speed"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "speed": { "type": "number", "minimum": 0.0, "maximum": 16.0 },
                    "adjust_duration": { "type": "boolean", "default": true, "description": "Automatically scale clip duration inversely with speed" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "insert_freeze_frame",
            description: "Freeze a clip at the specified frame or time for a given hold duration, pushing the rest of the clip right.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "at_frame": { "type": "integer", "minimum": 0, "description": "Timeline frame to freeze (defaults to current playhead)" },
                    "hold_secs": { "type": "number", "minimum": 0.1, "default": 2.0, "description": "Duration of the freeze frame in seconds" }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_clip_audio",
            description: "Set a clip's audio volume (0..2), mute flag, and audio fades.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "volume": { "type": "number", "minimum": 0.0, "maximum": 2.0 },
                    "muted": { "type": "boolean" },
                    "fade_in_frames": { "type": "integer", "minimum": 0 },
                    "fade_out_frames": { "type": "integer", "minimum": 0 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_clip_text",
            description: "Update a text overlay clip's text, font size, alignment, or colors.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "text": { "type": "string" },
                    "font_size": { "type": "number" },
                    "align": { "type": "string", "enum": ["left", "center", "right"] },
                    "color": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "set_portrait_expression",
            description: "Update the facial expression, YMM4 part overrides, PSD layers, or automatic blinking of an existing standing-character portrait clip.",
            input_schema: json!({
                "type": "object",
                "required": ["clip_id"],
                "properties": {
                    "clip_id": { "type": "string" },
                    "expression": { "type": "string", "description": "Expression name or character preset" },
                    "parts": { "type": "object", "additionalProperties": { "type": "string" }, "description": "YMM4 part or PSD group overrides (e.g., {\"眉\": \"01\", \"目\": \"02\"})" },
                    "enable_layers": { "type": "array", "items": { "type": "string" }, "description": "Additional non-exclusive PSD layers to enable" },
                    "blink_enabled": { "type": "boolean" },
                    "blink_interval_secs": { "type": "number", "minimum": 0.5, "maximum": 30.0 }
                }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "seek_playhead",
            description: "Move the timeline playhead to a specific frame index.",
            input_schema: json!({
                "type": "object",
                "required": ["frame"],
                "properties": { "frame": { "type": "integer", "minimum": 0 } }
            }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "undo",
            description: "Undo the most recent editing command.",
            input_schema: json!({ "type": "object", "properties": {} }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "redo",
            description: "Redo the most recently undone editing command.",
            input_schema: json!({ "type": "object", "properties": {} }),
            safety: ToolSafety::ReversibleEdit,
        },
        ToolDef {
            name: "import_media",
            description: "Probe a video, image, or audio file on disk and add it to the project's media library.",
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": { "path": { "type": "string" } }
            }),
            safety: ToolSafety::ExternalOrDisk,
        },
        ToolDef {
            name: "save_project",
            description: "Save the project to its current path or a new `.montage` path.",
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } }
            }),
            safety: ToolSafety::ExternalOrDisk,
        },
        ToolDef {
            name: "export_video",
            description: "Render and encode the timeline to a video file (mp4, mov, webm, mkv, gif) using wgpu and system ffmpeg.",
            input_schema: json!({
                "type": "object",
                "required": ["output_path"],
                "properties": {
                    "output_path": { "type": "string" },
                    "format": { "type": "string", "enum": ["mp4", "mov", "webm", "mkv", "gif"] },
                    "codec": { "type": "string", "enum": ["h264", "h265", "prores", "vp9", "gif"] },
                    "quality": { "type": "string", "enum": ["low", "medium", "high", "maximum"] },
                    "fps": { "type": "integer", "minimum": 1, "maximum": 120 },
                    "width": { "type": "integer", "minimum": 64 },
                    "height": { "type": "integer", "minimum": 64 },
                    "encoder": { "type": "string" }
                }
            }),
            safety: ToolSafety::ExternalOrDisk,
        },
    ]
}

/// Dispatches a tool call against `session` and `renderer`.
pub fn dispatch_tool(
    session: &mut Session,
    renderer: &mut RenderEngine,
    name: &str,
    args: Value,
) -> Result<ToolOutput, ToolboxError> {
    match name {
        "inspect_project" => {
            let p = session.project();
            let dur = p.duration_frames();
            Ok(ToolOutput::json(json!({
                "name": p.name,
                "path": session.project_path().map(|p| p.display().to_string()),
                "dirty": session.is_dirty(),
                "canvas": p.canvas,
                "duration_frames": dur,
                "duration_timecode": format_timecode(dur, p.canvas.fps),
                "asset_count": p.assets.len(),
                "tracks": p.tracks.iter().map(|t| json!({
                    "id": t.id,
                    "name": t.name,
                    "kind": t.kind,
                    "muted": t.muted,
                    "hidden": t.hidden,
                    "locked": t.locked,
                    "clip_count": t.clips.len(),
                })).collect::<Vec<_>>(),
            })))
        }
        "inspect_timeline" => {
            let p = session.project();
            let fps = p.canvas.fps;
            Ok(ToolOutput::json(json!({
                "fps": fps,
                "duration_frames": p.duration_frames(),
                "tracks": p.tracks.iter().map(|t| json!({
                    "id": t.id,
                    "name": t.name,
                    "kind": t.kind,
                    "muted": t.muted,
                    "hidden": t.hidden,
                    "clips": t.clips.iter().map(|c| json!({
                        "id": c.id,
                        "name": c.name,
                        "start_frame": c.start_frame,
                        "end_frame": c.end_frame(),
                        "duration_frames": c.duration_frames,
                        "start_tc": format_timecode(c.start_frame, fps),
                        "end_tc": format_timecode(c.end_frame(), fps),
                        "source": c.source,
                        "transform": c.transform,
                        "color": c.color,
                        "video_fade": c.video_fade,
                        "audio": c.audio,
                    })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            })))
        }
        "list_assets" => Ok(ToolOutput::json(json!({
            "assets": session.project().assets,
        }))),
        "live_context" => {
            let p = session.project();
            let frame = session.playhead_frame();
            Ok(ToolOutput::json(json!({
                "playhead_frame": frame,
                "playhead_timecode": format_timecode(frame, p.canvas.fps),
                "selected_clip_id": session.selected_clip_id(),
                "selected_track_id": session.selected_track_id(),
                "dirty": session.is_dirty(),
                "can_undo": session.can_undo(),
                "undo_label": session.undo_label(),
                "can_redo": session.can_redo(),
                "redo_label": session.redo_label(),
            })))
        }
        "preview_frame" => {
            let p = session.project();
            let fps = p.canvas.fps;
            let frame = if let Some(sec) = args.get("sec").and_then(Value::as_f64) {
                secs_to_frames(sec, fps)
            } else {
                args.get("frame")
                    .and_then(Value::as_u64)
                    .unwrap_or_else(|| session.playhead_frame())
            };
            let width = args
                .get("width")
                .and_then(Value::as_u64)
                .unwrap_or(640)
                .clamp(64, 1920) as u32;
            let aspect = p.canvas.height.max(1) as f32 / p.canvas.width.max(1) as f32;
            let height = ((width as f32 * aspect).round() as u32).max(36);

            let png = renderer
                .render_frame_png(p, frame, width, height)
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(png);
            Ok(ToolOutput {
                text: json!({
                    "frame": frame,
                    "sec": frames_to_secs(frame, fps),
                    "timecode": format_timecode(frame, fps),
                    "width": width,
                    "height": height,
                })
                .to_string(),
                image_png_base64: Some(b64),
            })
        }
        "contact_sheet" => {
            let p = session.project();
            let fps = p.canvas.fps;
            let start = if let Some(s) = args.get("start_sec").and_then(Value::as_f64) {
                secs_to_frames(s, fps)
            } else {
                args.get("start_frame").and_then(Value::as_u64).unwrap_or(0)
            };
            let end = if let Some(e) = args.get("end_sec").and_then(Value::as_f64) {
                secs_to_frames(e, fps)
            } else {
                args.get("end_frame")
                    .and_then(Value::as_u64)
                    .unwrap_or_else(|| p.duration_frames().saturating_sub(1))
            };
            let cols = args
                .get("cols")
                .and_then(Value::as_u64)
                .unwrap_or(4)
                .clamp(1, 8) as u32;
            let rows = args
                .get("rows")
                .and_then(Value::as_u64)
                .unwrap_or(3)
                .clamp(1, 8) as u32;

            let png = renderer
                .render_contact_sheet_png(p, start, end, cols, rows, 240)
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(png);
            let count = (cols * rows) as usize;
            let span = end.saturating_sub(start);
            let cells: Vec<Value> = (0..count)
                .map(|i| {
                    let f = if count <= 1 {
                        start
                    } else {
                        start + (span * i as u64) / (count as u64 - 1)
                    };
                    json!({
                        "index": i,
                        "row": i as u32 / cols,
                        "col": i as u32 % cols,
                        "frame": f,
                        "sec": frames_to_secs(f, fps),
                        "timecode": format_timecode(f, fps),
                    })
                })
                .collect();

            Ok(ToolOutput {
                text: json!({
                    "start_frame": start,
                    "end_frame": end,
                    "cols": cols,
                    "rows": rows,
                    "cells": cells,
                })
                .to_string(),
                image_png_base64: Some(b64),
            })
        }
        "analyze_audio" => {
            let asset_id = AssetId::from(req_str(&args, "asset_id")?);
            let threshold_db = args
                .get("silence_threshold_db")
                .and_then(Value::as_f64)
                .unwrap_or(-35.0) as f32;
            let min_silence = args
                .get("min_silence_secs")
                .and_then(Value::as_f64)
                .unwrap_or(0.4);
            let analysis = renderer
                .analyze_asset_audio(session.project(), &asset_id, threshold_db, min_silence)
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "asset_id": asset_id,
                "duration_secs": analysis.duration_secs,
                "silence_segments": analysis.silence_segments.iter().map(|s| json!({
                    "start_sec": s.start_secs,
                    "end_sec": s.end_secs,
                    "rms_db": s.rms_db,
                })).collect::<Vec<_>>(),
                "active_segments": analysis.active_segments.iter().map(|s| json!({
                    "start_sec": s.start_secs,
                    "end_sec": s.end_secs,
                    "rms_db": s.rms_db,
                })).collect::<Vec<_>>(),
            })))
        }
        "add_track" => {
            let kind = match req_str(&args, "kind")? {
                "video" => TrackKind::Video,
                "audio" => TrackKind::Audio,
                other => return Err(ToolboxError::InvalidArg(format!("invalid kind: {other}"))),
            };
            let name = req_str(&args, "name")?.to_string();
            let out = session
                .apply(EditCommand::AddTrack { kind, name })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "track_id": out.track_id })))
        }
        "set_track_flags" => {
            let track_id = TrackId::from(req_str(&args, "track_id")?);
            let out = session
                .apply(EditCommand::SetTrackFlags {
                    track_id,
                    muted: args.get("muted").and_then(Value::as_bool),
                    hidden: args.get("hidden").and_then(Value::as_bool),
                    locked: args.get("locked").and_then(Value::as_bool),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "track_id": out.track_id })))
        }
        "set_track_ducking" => {
            let track_id = TrackId::from(req_str(&args, "track_id")?);
            let enabled = args
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| ToolboxError::InvalidArg("missing boolean 'enabled'".into()))?;
            let ducking = if enabled {
                Some(DuckingConfig {
                    enabled: true,
                    source_track_id: args
                        .get("source_track_id")
                        .and_then(Value::as_str)
                        .map(TrackId::from),
                    threshold_db: args
                        .get("threshold_db")
                        .and_then(Value::as_f64)
                        .unwrap_or(-30.0) as f32,
                    reduction_db: args
                        .get("reduction_db")
                        .and_then(Value::as_f64)
                        .unwrap_or(-12.0) as f32,
                    attack_ms: args
                        .get("attack_ms")
                        .and_then(Value::as_f64)
                        .unwrap_or(40.0) as f32,
                    release_ms: args
                        .get("release_ms")
                        .and_then(Value::as_f64)
                        .unwrap_or(250.0) as f32,
                })
            } else {
                None
            };
            let out = session
                .apply(EditCommand::SetTrackDucking {
                    track_id,
                    ducking: ducking.clone(),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "track_id": out.track_id,
                "ducking": ducking,
            })))
        }
        "add_media_clip" => {
            let track_id = TrackId::from(req_str(&args, "track_id")?);
            let asset_id = AssetId::from(req_str(&args, "asset_id")?);
            let start_frame = req_u64(&args, "start_frame")?;
            let source_in_frame = args
                .get("source_in_frame")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let asset = session
                .project()
                .asset(&asset_id)
                .ok_or_else(|| ToolboxError::InvalidArg(format!("asset not found: {asset_id}")))?
                .clone();
            let fps = session.project().canvas.fps;
            let duration_frames = args
                .get("duration_frames")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| secs_to_frames(asset.duration_secs, fps).max(1));
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&asset.name)
                .to_string();

            let clip = Clip {
                id: ClipId::new(),
                name,
                source: ClipSource::Media {
                    asset_id,
                    source_in_frame,
                },
                start_frame,
                duration_frames,
                transform: Transform2D::default(),
                color: ColorGrade::default(),
                video_fade: FadeEnvelope::default(),
                effects: ClipEffects::default(),
                animation: ClipAnimation::default(),
                transition_in: None,
                speed: 1.0,
                group_id: None,
                audio: AudioParams::default(),
            };
            let out = session
                .apply(EditCommand::AddClip { track_id, clip })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "clip_id": out.clip_id })))
        }
        "add_text_clip" => {
            let track_id = TrackId::from(req_str(&args, "track_id")?);
            let text = req_str(&args, "text")?.to_string();
            let start_frame = req_u64(&args, "start_frame")?;
            let duration_frames = req_u64(&args, "duration_frames")?;
            let font_size = args
                .get("font_size")
                .and_then(Value::as_f64)
                .unwrap_or(64.0) as f32;
            let x = args.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let y = args.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let align = parse_align(args.get("align").and_then(Value::as_str));
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    let preview: String = text.chars().take(20).collect();
                    format!("Text: {preview}")
                });

            let mut overlay = TextOverlay {
                text,
                font_size,
                align,
                ..TextOverlay::default()
            };
            if args.get("outline_color").is_some() {
                overlay.outline_color = Some(parse_rgba(&args, "outline_color")?);
            }
            if let Some(w) = args.get("outline_width").and_then(Value::as_f64) {
                overlay.outline_width = (w as f32).clamp(0.0, 24.0);
            }
            if args.get("shadow_color").is_some() {
                overlay.shadow_color = Some(parse_rgba(&args, "shadow_color")?);
            }
            let clip = Clip {
                id: ClipId::new(),
                name,
                source: ClipSource::Text(overlay),
                start_frame,
                duration_frames,
                transform: Transform2D {
                    x,
                    y,
                    ..Transform2D::default()
                },
                color: ColorGrade::default(),
                video_fade: FadeEnvelope::default(),
                effects: ClipEffects::default(),
                animation: ClipAnimation::default(),
                transition_in: None,
                speed: 1.0,
                group_id: None,
                audio: AudioParams::default(),
            };
            let out = session
                .apply(EditCommand::AddClip { track_id, clip })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "clip_id": out.clip_id })))
        }
        "add_subtitles" => {
            let entries = args
                .get("entries")
                .and_then(Value::as_array)
                .ok_or_else(|| ToolboxError::InvalidArg("missing array field 'entries'".into()))?;
            let font_size = args
                .get("font_size")
                .and_then(Value::as_f64)
                .unwrap_or(52.0) as f32;
            let canvas_h = session.project().canvas.height as f32;
            let y_offset = args
                .get("y_offset")
                .and_then(Value::as_f64)
                .map(|v| v as f32)
                .unwrap_or(canvas_h * 0.36);
            let fps = session.project().canvas.fps;

            let track_id = if let Some(tid) = args.get("track_id").and_then(Value::as_str) {
                TrackId::from(tid)
            } else if let Some(existing) = session
                .project()
                .tracks
                .iter()
                .find(|t| t.kind == TrackKind::Video && t.name == "Subtitles")
            {
                existing.id.clone()
            } else {
                let out = session
                    .apply(EditCommand::AddTrack {
                        kind: TrackKind::Video,
                        name: "Subtitles".into(),
                    })
                    .map_err(|e| ToolboxError::Session(e.to_string()))?;
                out.track_id.ok_or_else(|| {
                    ToolboxError::Session("failed to create Subtitles track".into())
                })?
            };

            let mut clips = Vec::with_capacity(entries.len());
            let mut clip_ids = Vec::with_capacity(entries.len());
            for entry in entries {
                let start_sec = entry
                    .get("start_sec")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| ToolboxError::InvalidArg("entry missing 'start_sec'".into()))?;
                let end_sec = entry
                    .get("end_sec")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| ToolboxError::InvalidArg("entry missing 'end_sec'".into()))?;
                let text = entry
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolboxError::InvalidArg("entry missing 'text'".into()))?
                    .to_string();
                let start_frame = secs_to_frames(start_sec, fps);
                let end_frame = secs_to_frames(end_sec, fps).max(start_frame + 1);
                let preview: String = text.chars().take(18).collect();
                let cid = ClipId::new();
                clip_ids.push(cid.clone());
                clips.push(Clip {
                    id: cid,
                    name: format!("Sub: {preview}"),
                    source: ClipSource::Text(TextOverlay {
                        text,
                        font_size,
                        align: TextAlign::Center,
                        ..TextOverlay::default()
                    }),
                    start_frame,
                    duration_frames: end_frame - start_frame,
                    transform: Transform2D {
                        y: y_offset,
                        ..Transform2D::default()
                    },
                    color: ColorGrade::default(),
                    video_fade: FadeEnvelope::default(),
                    effects: ClipEffects::default(),
                    animation: ClipAnimation::default(),
                    transition_in: None,
                    speed: 1.0,
                    group_id: None,
                    audio: AudioParams::default(),
                });
            }

            session
                .apply(EditCommand::AddBatchClips {
                    track_id: track_id.clone(),
                    clips,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;

            Ok(ToolOutput::json(json!({
                "track_id": track_id,
                "added_count": clip_ids.len(),
                "clip_ids": clip_ids,
            })))
        }
        "import_subtitles" => {
            let path = PathBuf::from(req_str(&args, "path")?);
            let track_id = args
                .get("track_id")
                .and_then(Value::as_str)
                .map(TrackId::from);
            let font_size = args
                .get("font_size")
                .and_then(Value::as_f64)
                .unwrap_or(52.0) as f32;
            let y_offset = args
                .get("y_offset")
                .and_then(Value::as_f64)
                .map(|v| v as f32);
            let offset_secs = args
                .get("time_offset_secs")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let cues =
                load_subtitle_file(&path).map_err(|e| ToolboxError::Session(e.to_string()))?;
            let (tid, clip_ids) =
                place_subtitle_cues(session, &cues, track_id, font_size, y_offset, offset_secs)
                    .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "track_id": tid,
                "imported_count": clip_ids.len(),
                "clip_ids": clip_ids,
            })))
        }
        "transcribe_to_subtitles" => {
            let media_path = if let Some(p) = args.get("path").and_then(Value::as_str) {
                PathBuf::from(p)
            } else if let Some(aid) = args.get("asset_id").and_then(Value::as_str) {
                let asset = session
                    .project()
                    .asset(&AssetId::from(aid))
                    .ok_or_else(|| ToolboxError::InvalidArg(format!("asset not found: {aid}")))?;
                asset.path.clone()
            } else {
                return Err(ToolboxError::InvalidArg(
                    "provide 'asset_id' or 'path'".into(),
                ));
            };
            let language = args.get("language").and_then(Value::as_str);
            let model = args.get("model").and_then(Value::as_str);
            let whisper_cmd = args.get("whisper_cmd").and_then(Value::as_str);
            let track_id = args
                .get("track_id")
                .and_then(Value::as_str)
                .map(TrackId::from);
            let font_size = args
                .get("font_size")
                .and_then(Value::as_f64)
                .unwrap_or(52.0) as f32;
            let offset_secs = args
                .get("time_offset_secs")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);

            let cues = transcribe_media_with_whisper(
                renderer.ffmpeg_paths(),
                &media_path,
                language,
                model,
                whisper_cmd,
            )
            .map_err(|e| ToolboxError::Session(e.to_string()))?;
            let (tid, clip_ids) =
                place_subtitle_cues(session, &cues, track_id, font_size, None, offset_secs)
                    .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "track_id": tid,
                "cue_count": clip_ids.len(),
                "clip_ids": clip_ids,
            })))
        }
        "cut_range" => {
            let fps = session.project().canvas.fps;
            let start_frame = if let Some(s) = args.get("start_sec").and_then(Value::as_f64) {
                secs_to_frames(s, fps)
            } else {
                req_u64(&args, "start_frame")?
            };
            let end_frame = if let Some(e) = args.get("end_sec").and_then(Value::as_f64) {
                secs_to_frames(e, fps)
            } else {
                req_u64(&args, "end_frame")?
            };
            let ripple = args.get("ripple").and_then(Value::as_bool).unwrap_or(true);
            let track_ids = args.get("track_ids").and_then(Value::as_array).map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(TrackId::from)
                    .collect::<Vec<_>>()
            });

            session
                .apply(EditCommand::CutRange {
                    start_frame,
                    end_frame,
                    ripple,
                    track_ids,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;

            let new_dur = session.project().duration_frames();
            Ok(ToolOutput::json(json!({
                "cut_start_frame": start_frame,
                "cut_end_frame": end_frame,
                "ripple": ripple,
                "new_duration_frames": new_dur,
                "new_duration_timecode": format_timecode(new_dur, fps),
            })))
        }
        "voicevox_speakers" => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or(&session.project().voicevox_url)
                .to_string();
            let (version, speakers) =
                list_voicevox_speakers(&url).map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "url": url,
                "version": version,
                "speaker_count": speakers.len(),
                "speakers": speakers,
            })))
        }
        "list_characters" => Ok(ToolOutput::json(json!({
            "voicevox_url": session.project().voicevox_url,
            "characters": session.project().characters,
        }))),
        "inspect_portrait" => {
            let rig = if let Some(path_str) = args.get("path").and_then(Value::as_str) {
                detect_portrait_rig(PathBuf::from(path_str))
            } else if let Some(ch_name) = args.get("character").and_then(Value::as_str) {
                let ch = session.project().find_character(ch_name).ok_or_else(|| {
                    ToolboxError::InvalidArg(format!("character not found: {ch_name}"))
                })?;
                ch.portrait_rig
                    .clone()
                    .or_else(|| ch.portrait_path.clone().map(detect_portrait_rig))
                    .ok_or_else(|| {
                        ToolboxError::InvalidArg("character has no portrait configured".into())
                    })?
            } else {
                return Err(ToolboxError::InvalidArg(
                    "provide 'character' or 'path'".into(),
                ));
            };
            let info = renderer
                .inspect_portrait_rig(&rig)
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "format": info.format,
                "width": info.width,
                "height": info.height,
                "groups": info.groups,
            })))
        }
        "add_character" => {
            let name = req_str(&args, "name")?.to_string();
            let speaker_id = req_u64(&args, "speaker_id")? as u32;
            let existing = session.project().find_character(&name).cloned();
            let subtitle_color = if args.get("subtitle_color").is_some() {
                parse_rgba(&args, "subtitle_color")?
            } else {
                existing
                    .as_ref()
                    .map(|c| c.subtitle_color)
                    .unwrap_or([1.0, 1.0, 1.0, 1.0])
            };
            let new_portrait_path = args
                .get("portrait_path")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            let portrait_rig = new_portrait_path
                .clone()
                .map(detect_portrait_rig)
                .or_else(|| existing.as_ref().and_then(|c| c.portrait_rig.clone()));
            let character = Character {
                id: existing
                    .as_ref()
                    .map(|c| c.id.clone())
                    .unwrap_or_else(CharacterId::new),
                name,
                speaker_id,
                speed_scale: args
                    .get("speed_scale")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or_else(|| existing.as_ref().map(|c| c.speed_scale).unwrap_or(1.0)),
                pitch_scale: args
                    .get("pitch_scale")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or_else(|| existing.as_ref().map(|c| c.pitch_scale).unwrap_or(0.0)),
                intonation_scale: args
                    .get("intonation_scale")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or_else(|| {
                        existing.as_ref().map(|c| c.intonation_scale).unwrap_or(1.0)
                    }),
                volume_scale: existing.as_ref().map(|c| c.volume_scale).unwrap_or(1.0),
                subtitle_color,
                subtitle_bg_color: existing
                    .as_ref()
                    .map(|c| c.subtitle_bg_color)
                    .unwrap_or(None),
                subtitle_outline_color: if args.get("subtitle_outline_color").is_some() {
                    Some(parse_rgba(&args, "subtitle_outline_color")?)
                } else {
                    existing
                        .as_ref()
                        .map(|c| c.subtitle_outline_color)
                        .unwrap_or(Some([0.0, 0.0, 0.0, 0.92]))
                },
                subtitle_outline_width: args
                    .get("subtitle_outline_width")
                    .and_then(Value::as_f64)
                    .map(|v| (v as f32).clamp(0.0, 24.0))
                    .unwrap_or_else(|| {
                        existing
                            .as_ref()
                            .map(|c| c.subtitle_outline_width)
                            .unwrap_or(5.0)
                    }),
                subtitle_shadow_color: existing
                    .as_ref()
                    .map(|c| c.subtitle_shadow_color)
                    .unwrap_or(Some([0.0, 0.0, 0.0, 0.6])),
                font_size: args
                    .get("font_size")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or_else(|| existing.as_ref().map(|c| c.font_size).unwrap_or(52.0)),
                portrait_path: new_portrait_path
                    .or_else(|| existing.as_ref().and_then(|c| c.portrait_path.clone())),
                portrait_rig,
                expressions: existing
                    .as_ref()
                    .map(|c| c.expressions.clone())
                    .unwrap_or_default(),
                portrait_x: args
                    .get("portrait_x")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or_else(|| existing.as_ref().map(|c| c.portrait_x).unwrap_or(0.0)),
                portrait_y: args
                    .get("portrait_y")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or_else(|| existing.as_ref().map(|c| c.portrait_y).unwrap_or(180.0)),
                portrait_scale: args
                    .get("portrait_scale")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or_else(|| existing.as_ref().map(|c| c.portrait_scale).unwrap_or(0.7)),
            };
            session
                .apply(EditCommand::UpsertCharacter {
                    character: character.clone(),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "character": character })))
        }
        "add_dialogue" => {
            let character = req_str(&args, "character")?.to_string();
            let text = req_str(&args, "text")?.to_string();
            let fps = session.project().canvas.fps;
            let start_frame = args
                .get("start_sec")
                .and_then(Value::as_f64)
                .map(|s| secs_to_frames(s, fps));
            let gap_secs = args.get("gap_secs").and_then(Value::as_f64).unwrap_or(0.25);
            let expression = args
                .get("expression")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let parts = parse_string_map(args.get("parts"));
            let enable_layers = parse_string_vec(args.get("enable_layers"));

            let placed = synthesize_and_place_dialogue(
                session,
                renderer,
                &DialogueLineRequest {
                    character,
                    text,
                    start_frame,
                    gap_secs,
                    expression,
                    parts,
                    enable_layers,
                },
            )
            .map_err(|e| ToolboxError::Session(e.to_string()))?;

            Ok(ToolOutput::json(json!({
                "character": placed.character_name,
                "start_frame": placed.start_frame,
                "end_frame": placed.end_frame,
                "duration_frames": placed.duration_frames,
                "duration_secs": placed.duration_secs,
                "start_tc": format_timecode(placed.start_frame, fps),
                "end_tc": format_timecode(placed.end_frame, fps),
                "voice_clip_id": placed.voice_clip_id,
                "subtitle_clip_id": placed.subtitle_clip_id,
                "portrait_clip_id": placed.portrait_clip_id,
                "wav_path": placed.wav_path.display().to_string(),
            })))
        }
        "add_dialogue_script" => {
            let lines = args
                .get("lines")
                .and_then(Value::as_array)
                .ok_or_else(|| ToolboxError::InvalidArg("missing array field 'lines'".into()))?;
            let fps = session.project().canvas.fps;
            let default_gap = args.get("gap_secs").and_then(Value::as_f64).unwrap_or(0.25);
            let mut next_start = args
                .get("start_sec")
                .and_then(Value::as_f64)
                .map(|s| secs_to_frames(s, fps));

            let mut results = Vec::with_capacity(lines.len());
            for line in lines {
                let character = line
                    .get("character")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolboxError::InvalidArg("line missing 'character'".into()))?
                    .to_string();
                let text = line
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolboxError::InvalidArg("line missing 'text'".into()))?
                    .to_string();
                let gap = line
                    .get("gap_secs")
                    .and_then(Value::as_f64)
                    .unwrap_or(default_gap);
                let expression = line
                    .get("expression")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let parts = parse_string_map(line.get("parts"));
                let enable_layers = parse_string_vec(line.get("enable_layers"));

                let placed = synthesize_and_place_dialogue(
                    session,
                    renderer,
                    &DialogueLineRequest {
                        character,
                        text,
                        start_frame: next_start.take(),
                        gap_secs: gap,
                        expression,
                        parts,
                        enable_layers,
                    },
                )
                .map_err(|e| ToolboxError::Session(e.to_string()))?;

                results.push(json!({
                    "character": placed.character_name,
                    "start_frame": placed.start_frame,
                    "end_frame": placed.end_frame,
                    "duration_secs": placed.duration_secs,
                    "voice_clip_id": placed.voice_clip_id,
                    "subtitle_clip_id": placed.subtitle_clip_id,
                    "portrait_clip_id": placed.portrait_clip_id,
                }));
            }

            let total_dur = session.project().duration_frames();
            Ok(ToolOutput::json(json!({
                "placed_count": results.len(),
                "total_duration_frames": total_dur,
                "total_duration_timecode": format_timecode(total_dur, fps),
                "lines": results,
            })))
        }
        "add_color_clip" => {
            let track_id = TrackId::from(req_str(&args, "track_id")?);
            let start_frame = req_u64(&args, "start_frame")?;
            let duration_frames = req_u64(&args, "duration_frames")?;
            let rgba = parse_rgba(&args, "rgba")?;
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("Color Matte")
                .to_string();

            let clip = Clip {
                id: ClipId::new(),
                name,
                source: ClipSource::Color { rgba },
                start_frame,
                duration_frames,
                transform: Transform2D::default(),
                color: ColorGrade::default(),
                video_fade: FadeEnvelope::default(),
                effects: ClipEffects::default(),
                animation: ClipAnimation::default(),
                transition_in: None,
                speed: 1.0,
                group_id: None,
                audio: AudioParams::default(),
            };
            let out = session
                .apply(EditCommand::AddClip { track_id, clip })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "clip_id": out.clip_id })))
        }
        "move_clip" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let start_frame = req_u64(&args, "start_frame")?;
            let target_track_id = args
                .get("target_track_id")
                .and_then(Value::as_str)
                .map(TrackId::from);
            let out = session
                .apply(EditCommand::MoveClip {
                    clip_id,
                    target_track_id,
                    start_frame,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "clip_id": out.clip_id,
                "track_id": out.track_id,
            })))
        }
        "trim_clip" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let start_frame = req_u64(&args, "start_frame")?;
            let duration_frames = req_u64(&args, "duration_frames")?;
            let source_in_frame = args.get("source_in_frame").and_then(Value::as_u64);
            let out = session
                .apply(EditCommand::TrimClip {
                    clip_id,
                    start_frame,
                    duration_frames,
                    source_in_frame,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "clip_id": out.clip_id })))
        }
        "split_clip" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let at_frame = req_u64(&args, "at_frame")?;
            let out = session
                .apply(EditCommand::SplitClip { clip_id, at_frame })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "left_clip_id": out.clip_id,
                "right_clip_id": out.secondary_clip_id,
            })))
        }
        "delete_clip" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            session
                .apply(EditCommand::DeleteClip {
                    clip_id: clip_id.clone(),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "deleted": clip_id })))
        }
        "group_clips" => {
            let ids: Vec<ClipId> = parse_string_vec(args.get("clip_ids"))
                .into_iter()
                .map(ClipId::from)
                .collect();
            session
                .apply(EditCommand::GroupClips {
                    clip_ids: ids.clone(),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "grouped_count": ids.len() })))
        }
        "ungroup_clips" => {
            let ids: Vec<ClipId> = parse_string_vec(args.get("clip_ids"))
                .into_iter()
                .map(ClipId::from)
                .collect();
            session
                .apply(EditCommand::UngroupClips {
                    clip_ids: ids.clone(),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "ungrouped_count": ids.len() })))
        }
        "add_marker" => {
            let fps = session.project().canvas.fps;
            let frame = if let Some(s) = args.get("sec").and_then(Value::as_f64) {
                secs_to_frames(s, fps)
            } else {
                args.get("frame")
                    .and_then(Value::as_u64)
                    .unwrap_or_else(|| session.playhead_frame())
            };
            let label = req_str(&args, "label")?.to_string();
            let color = if args.get("color").is_some() {
                parse_rgba(&args, "color")?
            } else {
                [1.0, 0.78, 0.2, 1.0]
            };
            session
                .apply(EditCommand::AddMarker {
                    frame,
                    label: label.clone(),
                    color,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "frame": frame,
                "timecode": format_timecode(frame, fps),
                "label": label,
            })))
        }
        "remove_marker" => {
            let marker_id = MarkerId::from(req_str(&args, "marker_id")?);
            session
                .apply(EditCommand::RemoveMarker {
                    marker_id: marker_id.clone(),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "removed": marker_id })))
        }
        "set_clip_transform" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let (_, clip) = session
                .project()
                .find_clip(&clip_id)
                .ok_or_else(|| ToolboxError::InvalidArg(format!("clip not found: {clip_id}")))?;
            let mut t = clip.transform;
            if let Some(v) = args.get("x").and_then(Value::as_f64) {
                t.x = v as f32;
            }
            if let Some(v) = args.get("y").and_then(Value::as_f64) {
                t.y = v as f32;
            }
            if let Some(v) = args.get("scale_x").and_then(Value::as_f64) {
                t.scale_x = v as f32;
            }
            if let Some(v) = args.get("scale_y").and_then(Value::as_f64) {
                t.scale_y = v as f32;
            }
            if let Some(v) = args.get("rotation_deg").and_then(Value::as_f64) {
                t.rotation_deg = v as f32;
            }
            if let Some(v) = args.get("opacity").and_then(Value::as_f64) {
                t.opacity = (v as f32).clamp(0.0, 1.0);
            }
            session
                .apply(EditCommand::UpdateClipTransform {
                    clip_id: clip_id.clone(),
                    transform: t,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(
                json!({ "clip_id": clip_id, "transform": t }),
            ))
        }
        "set_clip_color" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let (_, clip) = session
                .project()
                .find_clip(&clip_id)
                .ok_or_else(|| ToolboxError::InvalidArg(format!("clip not found: {clip_id}")))?;
            let mut c = clip.color;
            if let Some(v) = args.get("brightness").and_then(Value::as_f64) {
                c.brightness = (v as f32).clamp(-1.0, 1.0);
            }
            if let Some(v) = args.get("contrast").and_then(Value::as_f64) {
                c.contrast = (v as f32).clamp(0.0, 3.0);
            }
            if let Some(v) = args.get("saturation").and_then(Value::as_f64) {
                c.saturation = (v as f32).clamp(0.0, 3.0);
            }
            session
                .apply(EditCommand::UpdateClipColor {
                    clip_id: clip_id.clone(),
                    color: c,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "clip_id": clip_id, "color": c })))
        }
        "set_clip_effects" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let (_, clip) = session
                .project()
                .find_clip(&clip_id)
                .ok_or_else(|| ToolboxError::InvalidArg(format!("clip not found: {clip_id}")))?;
            let mut fx = clip.effects;
            if let Some(arr) = args.get("crop").and_then(Value::as_array)
                && arr.len() == 4
            {
                for (i, item) in arr.iter().enumerate() {
                    if let Some(v) = item.as_f64() {
                        fx.crop[i] = (v as f32).clamp(0.0, 0.49);
                    }
                }
            }
            if let Some(v) = args.get("corner_radius").and_then(Value::as_f64) {
                fx.corner_radius = (v as f32).clamp(0.0, 0.5);
            }
            if let Some(v) = args.get("mosaic_size").and_then(Value::as_f64) {
                fx.mosaic_size = (v as f32).clamp(0.0, 128.0);
            }
            if let Some(v) = args.get("blur_radius").and_then(Value::as_f64) {
                fx.blur_radius = (v as f32).clamp(0.0, 32.0);
            }
            if let Some(mode) = args.get("chroma_key").and_then(Value::as_str) {
                fx.chroma_key = match mode {
                    "none" | "off" => None,
                    "green" | "gb" => Some(ChromaKey::green_screen()),
                    "blue" | "bb" => Some(ChromaKey::blue_screen()),
                    other => {
                        return Err(ToolboxError::InvalidArg(format!(
                            "unknown chroma_key preset: {other}"
                        )));
                    }
                };
            }
            if let Some(ref mut ck) = fx.chroma_key {
                if let Some(v) = args.get("chroma_similarity").and_then(Value::as_f64) {
                    ck.similarity = (v as f32).clamp(0.0, 1.0);
                }
                if let Some(v) = args.get("chroma_smoothness").and_then(Value::as_f64) {
                    ck.smoothness = (v as f32).clamp(0.001, 1.0);
                }
            }
            session
                .apply(EditCommand::UpdateClipEffects {
                    clip_id: clip_id.clone(),
                    effects: fx,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(
                json!({ "clip_id": clip_id, "effects": fx }),
            ))
        }
        "set_clip_fade" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let (_, clip) = session
                .project()
                .find_clip(&clip_id)
                .ok_or_else(|| ToolboxError::InvalidArg(format!("clip not found: {clip_id}")))?;
            let mut fade = clip.video_fade;
            if let Some(v) = args.get("fade_in_frames").and_then(Value::as_u64) {
                fade.fade_in_frames = v;
            }
            if let Some(v) = args.get("fade_out_frames").and_then(Value::as_u64) {
                fade.fade_out_frames = v;
            }
            session
                .apply(EditCommand::UpdateClipVideoFade {
                    clip_id: clip_id.clone(),
                    fade,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(
                json!({ "clip_id": clip_id, "video_fade": fade }),
            ))
        }
        "set_clip_animation" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let (_, clip) = session
                .project()
                .find_clip(&clip_id)
                .ok_or_else(|| ToolboxError::InvalidArg(format!("clip not found: {clip_id}")))?;
            let dur = args
                .get("duration_frames")
                .and_then(Value::as_u64)
                .unwrap_or(15)
                .max(1);
            let mut animation = if let Some(preset) = args.get("preset").and_then(Value::as_str) {
                match preset {
                    "none" => ClipAnimation::default(),
                    "bounce_in" => ClipAnimation::bounce_in(dur),
                    "slide_up" => ClipAnimation::slide_up_in(dur, 48.0),
                    "zoom_in" => ClipAnimation::zoom_in(clip.duration_frames.max(2), 1.0, 1.15),
                    "slide_left" => ClipAnimation::slide_left_in(dur, 120.0),
                    other => {
                        return Err(ToolboxError::InvalidArg(format!(
                            "unknown animation preset: {other}"
                        )));
                    }
                }
            } else {
                clip.animation.clone()
            };
            if let Some(v) = args.get("x") {
                animation.x = parse_keyframes(v)?;
            }
            if let Some(v) = args.get("y") {
                animation.y = parse_keyframes(v)?;
            }
            if let Some(v) = args.get("scale_x") {
                animation.scale_x = parse_keyframes(v)?;
            }
            if let Some(v) = args.get("scale_y") {
                animation.scale_y = parse_keyframes(v)?;
            }
            if let Some(v) = args.get("rotation_deg") {
                animation.rotation_deg = parse_keyframes(v)?;
            }
            if let Some(v) = args.get("opacity") {
                animation.opacity = parse_keyframes(v)?;
            }
            session
                .apply(EditCommand::UpdateClipAnimation {
                    clip_id: clip_id.clone(),
                    animation: animation.clone(),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(
                json!({ "clip_id": clip_id, "animation": animation }),
            ))
        }
        "set_clip_transition" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let kind = match req_str(&args, "kind")? {
                "none" => TransitionKind::None,
                "cross_dissolve" => TransitionKind::CrossDissolve,
                "slide_left" => TransitionKind::SlideLeft,
                "slide_right" => TransitionKind::SlideRight,
                "slide_up" => TransitionKind::SlideUp,
                "zoom_in" => TransitionKind::ZoomIn,
                other => {
                    return Err(ToolboxError::InvalidArg(format!(
                        "unknown transition kind: {other}"
                    )));
                }
            };
            let duration_frames = args
                .get("duration_frames")
                .and_then(Value::as_u64)
                .unwrap_or(15)
                .max(1);
            let easing = parse_easing(args.get("easing").and_then(Value::as_str));
            let transition_in = if kind == TransitionKind::None {
                None
            } else {
                Some(Transition {
                    kind,
                    duration_frames,
                    easing,
                })
            };
            session
                .apply(EditCommand::UpdateClipTransition {
                    clip_id: clip_id.clone(),
                    transition_in,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(
                json!({ "clip_id": clip_id, "transition_in": transition_in }),
            ))
        }
        "set_clip_speed" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let speed = args
                .get("speed")
                .and_then(Value::as_f64)
                .ok_or_else(|| ToolboxError::InvalidArg("missing number 'speed'".into()))?
                as f32;
            let adjust_duration = args
                .get("adjust_duration")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            session
                .apply(EditCommand::UpdateClipSpeed {
                    clip_id: clip_id.clone(),
                    speed,
                    adjust_duration,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            let dur = session
                .project()
                .find_clip(&clip_id)
                .map(|(_, c)| c.duration_frames)
                .unwrap_or(0);
            Ok(ToolOutput::json(json!({
                "clip_id": clip_id,
                "speed": speed,
                "duration_frames": dur,
            })))
        }
        "insert_freeze_frame" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let fps = session.project().canvas.fps;
            let at_frame = args
                .get("at_frame")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| session.playhead_frame());
            let hold_secs = args
                .get("hold_secs")
                .and_then(Value::as_f64)
                .unwrap_or(2.0)
                .max(0.1);
            let hold_frames = secs_to_frames(hold_secs, fps).max(1);
            let out = session
                .apply(EditCommand::FreezeFrame {
                    clip_id,
                    at_frame,
                    hold_frames,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "freeze_clip_id": out.clip_id,
                "at_frame": at_frame,
                "hold_frames": hold_frames,
            })))
        }
        "set_clip_audio" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let (_, clip) = session
                .project()
                .find_clip(&clip_id)
                .ok_or_else(|| ToolboxError::InvalidArg(format!("clip not found: {clip_id}")))?;
            let mut audio = clip.audio;
            if let Some(v) = args.get("volume").and_then(Value::as_f64) {
                audio.volume = (v as f32).clamp(0.0, 2.0);
            }
            if let Some(v) = args.get("muted").and_then(Value::as_bool) {
                audio.muted = v;
            }
            if let Some(v) = args.get("fade_in_frames").and_then(Value::as_u64) {
                audio.fade.fade_in_frames = v;
            }
            if let Some(v) = args.get("fade_out_frames").and_then(Value::as_u64) {
                audio.fade.fade_out_frames = v;
            }
            session
                .apply(EditCommand::UpdateClipAudio {
                    clip_id: clip_id.clone(),
                    audio,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(
                json!({ "clip_id": clip_id, "audio": audio }),
            ))
        }
        "set_clip_text" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let (_, clip) = session
                .project()
                .find_clip(&clip_id)
                .ok_or_else(|| ToolboxError::InvalidArg(format!("clip not found: {clip_id}")))?;
            let ClipSource::Text(mut overlay) = clip.source.clone() else {
                return Err(ToolboxError::InvalidArg(
                    "clip is not a text overlay".into(),
                ));
            };
            if let Some(v) = args.get("text").and_then(Value::as_str) {
                overlay.text = v.to_string();
            }
            if let Some(v) = args.get("font_size").and_then(Value::as_f64) {
                overlay.font_size = v as f32;
            }
            if let Some(v) = args.get("align").and_then(Value::as_str) {
                overlay.align = parse_align(Some(v));
            }
            if args.get("color").is_some() {
                overlay.color = parse_rgba(&args, "color")?;
            }
            if args.get("outline_color").is_some() {
                overlay.outline_color = Some(parse_rgba(&args, "outline_color")?);
            }
            if let Some(v) = args.get("outline_width").and_then(Value::as_f64) {
                overlay.outline_width = (v as f32).clamp(0.0, 24.0);
            }
            if args.get("shadow_color").is_some() {
                overlay.shadow_color = Some(parse_rgba(&args, "shadow_color")?);
            }
            if let Some(arr) = args.get("shadow_offset").and_then(Value::as_array)
                && arr.len() == 2
                && let (Some(dx), Some(dy)) = (arr[0].as_f64(), arr[1].as_f64())
            {
                overlay.shadow_offset = [dx as f32, dy as f32];
            }
            session
                .apply(EditCommand::UpdateClipText {
                    clip_id: clip_id.clone(),
                    text: overlay.clone(),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(
                json!({ "clip_id": clip_id, "text": overlay }),
            ))
        }
        "set_portrait_expression" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let (_, clip) = session
                .project()
                .find_clip(&clip_id)
                .ok_or_else(|| ToolboxError::InvalidArg(format!("clip not found: {clip_id}")))?;
            let ClipSource::Portrait(existing) = clip.source.clone() else {
                return Err(ToolboxError::InvalidArg(
                    "clip is not a portrait clip".into(),
                ));
            };
            let mut expr = existing.expression.clone();
            if let Some(name) = args.get("expression").and_then(Value::as_str) {
                if let Some(ch) = session
                    .project()
                    .characters
                    .iter()
                    .find(|c| c.id == existing.character_id)
                    && let Some(preset) = ch.expressions.get(name)
                {
                    expr = preset.clone();
                } else {
                    expr.name = name.to_string();
                }
            }
            if let Some(parts) = parse_string_map(args.get("parts")) {
                for (k, v) in parts {
                    expr.parts.insert(k, v);
                }
            }
            if args.get("enable_layers").is_some() {
                expr.enable_layers = parse_string_vec(args.get("enable_layers"));
            }
            let blink_enabled = args.get("blink_enabled").and_then(Value::as_bool);
            let blink_interval_secs = args
                .get("blink_interval_secs")
                .and_then(Value::as_f64)
                .map(|v| v as f32);

            session
                .apply(EditCommand::UpdatePortraitExpression {
                    clip_id: clip_id.clone(),
                    expression: Some(expr.clone()),
                    blink_enabled,
                    blink_interval_secs,
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "clip_id": clip_id,
                "expression": expr,
                "blink_enabled": blink_enabled.unwrap_or(existing.blink_enabled),
                "blink_interval_secs": blink_interval_secs.unwrap_or(existing.blink_interval_secs),
            })))
        }
        "seek_playhead" => {
            let frame = req_u64(&args, "frame")?;
            session.seek(frame);
            Ok(ToolOutput::json(json!({
                "playhead_frame": frame,
                "timecode": format_timecode(frame, session.project().canvas.fps),
            })))
        }
        "undo" => {
            let undone = session.undo();
            Ok(ToolOutput::json(json!({ "undone": undone })))
        }
        "redo" => {
            let redone = session.redo();
            Ok(ToolOutput::json(json!({ "redone": redone })))
        }
        "import_media" => {
            let path = PathBuf::from(req_str(&args, "path")?);
            let asset = renderer
                .probe_asset(&path)
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            let out = session
                .apply(EditCommand::ImportAsset {
                    asset: asset.clone(),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "asset_id": out.asset_id,
                "asset": asset,
            })))
        }
        "save_project" => {
            let saved = if let Some(path) = args.get("path").and_then(Value::as_str) {
                session.save_as(path)
            } else {
                session.save()
            }
            .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(
                json!({ "saved": saved.display().to_string() }),
            ))
        }
        "export_video" => {
            let output_path = PathBuf::from(req_str(&args, "output_path")?);
            let format = args
                .get("format")
                .and_then(Value::as_str)
                .map(|s| {
                    ExportFormat::from_name(s)
                        .ok_or_else(|| ToolboxError::InvalidArg(format!("unknown format: {s}")))
                })
                .transpose()?;
            let codec = args
                .get("codec")
                .and_then(Value::as_str)
                .map(|s| {
                    VideoCodec::from_name(s)
                        .ok_or_else(|| ToolboxError::InvalidArg(format!("unknown codec: {s}")))
                })
                .transpose()?;
            let quality = args
                .get("quality")
                .and_then(Value::as_str)
                .map(|s| {
                    ExportQuality::from_name(s)
                        .ok_or_else(|| ToolboxError::InvalidArg(format!("unknown quality: {s}")))
                })
                .transpose()?
                .unwrap_or(ExportQuality::High);
            let fps = args
                .get("fps")
                .and_then(Value::as_u64)
                .filter(|&v| v > 0 && v <= 120)
                .map(|v| FrameRate::new(v as u32, 1));
            let width = args.get("width").and_then(Value::as_u64).map(|v| v as u32);
            let height = args.get("height").and_then(Value::as_u64).map(|v| v as u32);
            let encoder = args
                .get("encoder")
                .and_then(Value::as_str)
                .map(|s| {
                    VideoEncoder::from_name(s)
                        .ok_or_else(|| ToolboxError::InvalidArg(format!("unknown encoder: {s}")))
                })
                .transpose()?;
            let report = renderer
                .export_video(
                    session.project(),
                    &ExportOptions {
                        output_path,
                        format,
                        codec,
                        quality,
                        width,
                        height,
                        fps,
                        encoder,
                    },
                    |_, _| true,
                )
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "output_path": report.output_path.display().to_string(),
                "format": report.format.extension(),
                "quality": report.quality.as_str(),
                "frames_written": report.frames_written,
                "width": report.width,
                "height": report.height,
                "fps": report.fps.to_f64(),
                "encoder": report.encoder.ffmpeg_name(),
            })))
        }
        other => Err(ToolboxError::UnknownTool(other.to_string())),
    }
}

fn req_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolboxError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolboxError::InvalidArg(format!("missing string field '{key}'")))
}

fn req_u64(args: &Value, key: &str) -> Result<u64, ToolboxError> {
    args.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| ToolboxError::InvalidArg(format!("missing integer field '{key}'")))
}

fn parse_align(raw: Option<&str>) -> TextAlign {
    match raw {
        Some("left") => TextAlign::Left,
        Some("right") => TextAlign::Right,
        _ => TextAlign::Center,
    }
}

fn detect_portrait_rig(path: PathBuf) -> PortraitRigKind {
    if path.is_dir() {
        PortraitRigKind::YmmFolder { root_dir: path }
    } else if path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.eq_ignore_ascii_case("psd"))
        .unwrap_or(false)
    {
        PortraitRigKind::PsdFile { path }
    } else {
        PortraitRigKind::StaticImage { path }
    }
}

fn parse_string_map(val: Option<&Value>) -> Option<BTreeMap<String, String>> {
    let obj = val?.as_object()?;
    let mut map = BTreeMap::new();
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            map.insert(k.clone(), s.to_string());
        }
    }
    Some(map)
}

fn parse_string_vec(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_easing(raw: Option<&str>) -> Easing {
    match raw.unwrap_or("ease_out") {
        "linear" => Easing::Linear,
        "ease_in" => Easing::EaseIn,
        "ease_in_out" => Easing::EaseInOut,
        "bounce_out" => Easing::BounceOut,
        _ => Easing::EaseOut,
    }
}

fn parse_keyframes(val: &Value) -> Result<Vec<Keyframe>, ToolboxError> {
    let arr = val
        .as_array()
        .ok_or_else(|| ToolboxError::InvalidArg("keyframes must be an array".into()))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let frame = item
            .get("frame")
            .and_then(Value::as_u64)
            .ok_or_else(|| ToolboxError::InvalidArg("keyframe missing integer 'frame'".into()))?;
        let value = item
            .get("value")
            .and_then(Value::as_f64)
            .ok_or_else(|| ToolboxError::InvalidArg("keyframe missing number 'value'".into()))?
            as f32;
        let easing = parse_easing(item.get("easing").and_then(Value::as_str));
        out.push(Keyframe {
            frame,
            value,
            easing,
        });
    }
    out.sort_by_key(|k| k.frame);
    Ok(out)
}

fn parse_rgba(args: &Value, key: &str) -> Result<[f32; 4], ToolboxError> {
    let arr = args
        .get(key)
        .and_then(Value::as_array)
        .filter(|a| a.len() == 4)
        .ok_or_else(|| ToolboxError::InvalidArg(format!("field '{key}' must be [r, g, b, a]")))?;
    let mut out = [0.0_f32; 4];
    for (i, item) in arr.iter().enumerate() {
        out[i] = item
            .as_f64()
            .ok_or_else(|| ToolboxError::InvalidArg(format!("field '{key}[{i}]' must be number")))?
            as f32;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_clip_and_preview_frame_tool_roundtrip() {
        let mut session = Session::new("AgentDemo");
        let mut renderer = RenderEngine::new(None);
        let v1 = session.project().tracks[0].id.as_str().to_string();

        let res = dispatch_tool(
            &mut session,
            &mut renderer,
            "add_text_clip",
            json!({
                "track_id": v1,
                "text": "AI Edited Title",
                "start_frame": 0,
                "duration_frames": 60,
            }),
        )
        .unwrap();
        assert!(res.text.contains("clip_id"));
        assert_eq!(session.project().duration_frames(), 60);

        let inspected =
            dispatch_tool(&mut session, &mut renderer, "inspect_timeline", json!({})).unwrap();
        assert!(inspected.text.contains("AI Edited Title"));

        // Verify wgpu visual feedback tools (`preview_frame` & `contact_sheet`) and JSON save roundtrip.
        if let Ok(preview) = dispatch_tool(
            &mut session,
            &mut renderer,
            "preview_frame",
            json!({ "frame": 10, "width": 160 }),
        ) {
            assert!(preview.image_png_base64.is_some());
        }

        if let Ok(sheet) = dispatch_tool(
            &mut session,
            &mut renderer,
            "contact_sheet",
            json!({ "start_frame": 0, "end_frame": 59, "cols": 2, "rows": 2 }),
        ) {
            assert!(sheet.image_png_base64.is_some());
        }

        let save_path = std::env::temp_dir().join(format!(
            "montage-toolbox-e2e-{}.montage",
            std::process::id()
        ));
        dispatch_tool(
            &mut session,
            &mut renderer,
            "save_project",
            json!({ "path": save_path.to_string_lossy() }),
        )
        .unwrap();
        let reopened = Session::open(&save_path).unwrap();
        assert_eq!(reopened.project().duration_frames(), 60);
        let _ = std::fs::remove_file(&save_path);

        // Verify cut_range (ripple) and batch add_subtitles tools.
        let cut = dispatch_tool(
            &mut session,
            &mut renderer,
            "cut_range",
            json!({ "start_frame": 15, "end_frame": 30, "ripple": true }),
        )
        .unwrap();
        assert!(cut.text.contains("\"new_duration_frames\": 45"));

        let subs = dispatch_tool(
            &mut session,
            &mut renderer,
            "add_subtitles",
            json!({
                "entries": [
                    { "start_sec": 0.0, "end_sec": 0.7, "text": "最初の字幕" },
                    { "start_sec": 0.8, "end_sec": 1.5, "text": "次の字幕" }
                ]
            }),
        )
        .unwrap();
        assert!(subs.text.contains("\"added_count\": 2"));
    }
}
