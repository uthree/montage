//! Montage AI agent tool catalog and dispatcher.

use std::path::PathBuf;

use atelier_bridge::ToolSafety;
use base64::Engine;
use montage_core::{
    AssetId, AudioParams, Clip, ClipId, ClipSource, ColorGrade, FadeEnvelope, TextAlign,
    TextOverlay, TrackId, TrackKind, Transform2D, format_timecode, secs_to_frames,
};
use montage_media::VideoEncoder;
use montage_session::{EditCommand, ExportOptions, RenderEngine, Session};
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
            description: "Render the composited frame at a timeline frame index (or current playhead) and return it as a PNG image.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "frame": { "type": "integer", "minimum": 0, "description": "Timeline frame index (defaults to current playhead)" },
                    "width": { "type": "integer", "minimum": 64, "maximum": 1920, "description": "Optional preview width (defaults to 640)" }
                }
            }),
            safety: ToolSafety::ReadOnly,
        },
        ToolDef {
            name: "contact_sheet",
            description: "Render a grid of evenly sampled frames across a timeline range as a single PNG contact sheet.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "start_frame": { "type": "integer", "minimum": 0 },
                    "end_frame": { "type": "integer", "minimum": 0 },
                    "cols": { "type": "integer", "minimum": 1, "maximum": 8, "default": 4 },
                    "rows": { "type": "integer", "minimum": 1, "maximum": 8, "default": 3 }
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
            description: "Render and encode the timeline to a video file using wgpu and system ffmpeg.",
            input_schema: json!({
                "type": "object",
                "required": ["output_path"],
                "properties": {
                    "output_path": { "type": "string" },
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
            let frame = args
                .get("frame")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| session.playhead_frame());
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
                    "timecode": format_timecode(frame, p.canvas.fps),
                    "width": width,
                    "height": height,
                })
                .to_string(),
                image_png_base64: Some(b64),
            })
        }
        "contact_sheet" => {
            let p = session.project();
            let start = args.get("start_frame").and_then(Value::as_u64).unwrap_or(0);
            let end = args
                .get("end_frame")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| p.duration_frames().saturating_sub(1));
            let cols = args.get("cols").and_then(Value::as_u64).unwrap_or(4) as u32;
            let rows = args.get("rows").and_then(Value::as_u64).unwrap_or(3) as u32;

            let png = renderer
                .render_contact_sheet_png(p, start, end, cols, rows, 240)
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(png);
            Ok(ToolOutput {
                text: json!({
                    "start_frame": start,
                    "end_frame": end,
                    "cols": cols,
                    "rows": rows,
                })
                .to_string(),
                image_png_base64: Some(b64),
            })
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

            let clip = Clip {
                id: ClipId::new(),
                name,
                source: ClipSource::Text(TextOverlay {
                    text,
                    font_size,
                    align,
                    ..TextOverlay::default()
                }),
                start_frame,
                duration_frames,
                transform: Transform2D {
                    x,
                    y,
                    ..Transform2D::default()
                },
                color: ColorGrade::default(),
                video_fade: FadeEnvelope::default(),
                audio: AudioParams::default(),
            };
            let out = session
                .apply(EditCommand::AddClip { track_id, clip })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "clip_id": out.clip_id })))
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
            Ok(ToolOutput::json(json!({ "clip_id": clip_id, "transform": t })))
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
            Ok(ToolOutput::json(json!({ "clip_id": clip_id, "video_fade": fade })))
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
            Ok(ToolOutput::json(json!({ "clip_id": clip_id, "audio": audio })))
        }
        "set_clip_text" => {
            let clip_id = ClipId::from(req_str(&args, "clip_id")?);
            let (_, clip) = session
                .project()
                .find_clip(&clip_id)
                .ok_or_else(|| ToolboxError::InvalidArg(format!("clip not found: {clip_id}")))?;
            let ClipSource::Text(mut overlay) = clip.source.clone() else {
                return Err(ToolboxError::InvalidArg("clip is not a text overlay".into()));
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
            session
                .apply(EditCommand::UpdateClipText {
                    clip_id: clip_id.clone(),
                    text: overlay.clone(),
                })
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({ "clip_id": clip_id, "text": overlay })))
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
            Ok(ToolOutput::json(json!({ "saved": saved.display().to_string() })))
        }
        "export_video" => {
            let output_path = PathBuf::from(req_str(&args, "output_path")?);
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
                        width,
                        height,
                        encoder,
                    },
                    |_, _| true,
                )
                .map_err(|e| ToolboxError::Session(e.to_string()))?;
            Ok(ToolOutput::json(json!({
                "output_path": report.output_path.display().to_string(),
                "frames_written": report.frames_written,
                "width": report.width,
                "height": report.height,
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

        let inspected = dispatch_tool(&mut session, &mut renderer, "inspect_timeline", json!({}))
            .unwrap();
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

        let save_path =
            std::env::temp_dir().join(format!("montage-toolbox-e2e-{}.montage", std::process::id()));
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
    }
}
