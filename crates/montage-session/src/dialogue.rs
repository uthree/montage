//! YMM-style dialogue synthesis and automatic voice + subtitle + portrait placement.

use std::collections::BTreeMap;
use std::path::PathBuf;

use montage_core::{
    AssetId, AudioParams, Clip, ClipId, ClipSource, ColorGrade, FadeEnvelope, LipSyncSpan,
    MediaAsset, MediaKind, PortraitClip, PortraitExpression, PortraitRigKind, TextAlign,
    TextOverlay, TrackId, TrackKind, Transform2D, Vowel, secs_to_frames,
};
use montage_tts::{TtsBackend, TtsParams, TtsSpeaker, VoicevoxClient};

use crate::command::EditCommand;
use crate::error::SessionError;
use crate::render::RenderEngine;
use crate::session::Session;

/// Request to synthesize one character dialogue line and place it on the timeline.
#[derive(Debug, Clone)]
pub struct DialogueLineRequest {
    /// Character ID or exact character name (e.g., `"ずんだもん"`).
    pub character: String,
    /// Spoken line text (also displayed as subtitle).
    pub text: String,
    /// Optional explicit start frame; `None` appends after the last clip on the Voice track (plus `gap_secs`).
    pub start_frame: Option<u64>,
    /// Gap inserted before an auto-appended line in seconds (e.g., `0.2`).
    pub gap_secs: f64,
    /// Optional expression preset name (e.g., `"happy"`, `"angry"`).
    pub expression: Option<String>,
    /// Optional per-part / per-group overrides for this line (e.g., `{"目": "01", "眉": "02"}`).
    pub parts: Option<BTreeMap<String, String>>,
    /// Optional additional PSD layers to enable for this line (e.g., `["頬染め"]`).
    pub enable_layers: Vec<String>,
}

/// Summary of a synthesized and placed dialogue line.
#[derive(Debug, Clone)]
pub struct DialoguePlacement {
    /// Character name used.
    pub character_name: String,
    /// Start frame on the timeline.
    pub start_frame: u64,
    /// Exclusive end frame on the timeline.
    pub end_frame: u64,
    /// Duration in sequence frames.
    pub duration_frames: u64,
    /// Exact audio duration in seconds.
    pub duration_secs: f64,
    /// Created audio clip ID.
    pub voice_clip_id: ClipId,
    /// Created subtitle clip ID.
    pub subtitle_clip_id: ClipId,
    /// Created portrait clip ID, if the character has a portrait image.
    pub portrait_clip_id: Option<ClipId>,
    /// Path where the synthesized WAV file was saved.
    pub wav_path: PathBuf,
}

/// Queries the project's configured VOICEVOX Engine for version and available speakers.
pub fn list_voicevox_speakers(
    project_url: &str,
) -> Result<(String, Vec<TtsSpeaker>), SessionError> {
    let client = VoicevoxClient::new(project_url);
    let version = client
        .version()
        .map_err(|e| SessionError::Audio(e.to_string()))?;
    let speakers = client
        .list_speakers()
        .map_err(|e| SessionError::Audio(e.to_string()))?;
    Ok((version, speakers))
}

/// Synthesizes one dialogue line with VOICEVOX and places voice, subtitle, and optional portrait clips together.
pub fn synthesize_and_place_dialogue(
    session: &mut Session,
    renderer: &mut RenderEngine,
    req: &DialogueLineRequest,
) -> Result<DialoguePlacement, SessionError> {
    let character = session
        .project()
        .find_character(&req.character)
        .ok_or_else(|| {
            SessionError::Media(format!(
                "character not found: '{}'. Register it with add_character or use a preset.",
                req.character
            ))
        })?
        .clone();

    let client = VoicevoxClient::new(session.project().voicevox_url.clone());
    let params = TtsParams {
        speed_scale: character.speed_scale,
        pitch_scale: character.pitch_scale,
        intonation_scale: character.intonation_scale,
        volume_scale: character.volume_scale,
    };
    let synth = client
        .synthesize(&req.text, character.speaker_id, &params)
        .map_err(|e| SessionError::Audio(e.to_string()))?;

    // Persist WAV alongside the project (or in a dedicated temp folder for unsaved projects).
    let voices_dir = session
        .project_path()
        .and_then(|p| p.parent())
        .map(|p| p.join("voices"))
        .unwrap_or_else(|| std::env::temp_dir().join("montage-voices"));
    std::fs::create_dir_all(&voices_dir)
        .map_err(|e| SessionError::Audio(format!("failed to create voices dir: {e}")))?;

    let asset_id = AssetId::new();
    let wav_path = voices_dir.join(format!("voice-{}.wav", asset_id.as_str()));
    std::fs::write(&wav_path, &synth.wav_bytes)
        .map_err(|e| SessionError::Audio(format!("failed to write synthesized WAV: {e}")))?;

    let preview_label: String = req.text.chars().take(16).collect();
    let voice_asset = MediaAsset {
        id: asset_id.clone(),
        name: format!("{}: {}", character.name, preview_label),
        path: wav_path.clone(),
        kind: MediaKind::Audio,
        width: None,
        height: None,
        fps: None,
        duration_secs: synth.duration_secs,
        has_audio: true,
        sample_rate: Some(synth.sample_rate),
        channels: Some(synth.channels),
    };

    // Ensure Portraits track sits beneath Subtitles so subtitles always render on top of characters.
    let resolved_rig = character.portrait_rig.clone().or_else(|| {
        character
            .portrait_path
            .as_ref()
            .filter(|p| p.is_file())
            .map(|p| {
                let is_psd = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.eq_ignore_ascii_case("psd"))
                    .unwrap_or(false);
                if is_psd {
                    PortraitRigKind::PsdFile { path: p.clone() }
                } else {
                    PortraitRigKind::StaticImage { path: p.clone() }
                }
            })
    });

    let portrait_track_id = if resolved_rig.is_some() {
        Some(ensure_track(session, TrackKind::Video, "Portraits")?)
    } else {
        None
    };

    let voice_track_id = ensure_track(session, TrackKind::Audio, "Voice")?;
    let subtitle_track_id = ensure_track(session, TrackKind::Video, "Subtitles")?;

    let fps = session.project().canvas.fps;
    let duration_frames = secs_to_frames(synth.duration_secs, fps).max(1);
    let gap_frames = secs_to_frames(req.gap_secs.max(0.0), fps);

    let start_frame = match req.start_frame {
        Some(f) => f,
        None => {
            let last_end = session
                .project()
                .track(&voice_track_id)
                .and_then(|t| t.clips.iter().map(Clip::end_frame).max());
            match last_end {
                Some(end) => end.saturating_add(gap_frames),
                None => session.playhead_frame(),
            }
        }
    };

    let group_id = Some(montage_core::GroupId::new());
    let voice_clip_id = ClipId::new();
    let voice_clip = Clip {
        id: voice_clip_id.clone(),
        name: format!("{}: {}", character.name, preview_label),
        source: ClipSource::Media {
            asset_id,
            source_in_frame: 0,
        },
        start_frame,
        duration_frames,
        transform: Transform2D::default(),
        color: ColorGrade::default(),
        video_fade: FadeEnvelope::default(),
        effects: montage_core::ClipEffects::default(),
        animation: montage_core::ClipAnimation::default(),
        transition_in: None,
        speed: 1.0,
        group_id: group_id.clone(),
        audio: AudioParams::default(),
    };

    let canvas_h = session.project().canvas.height as f32;
    let subtitle_clip_id = ClipId::new();
    let subtitle_clip = Clip {
        id: subtitle_clip_id.clone(),
        name: format!("[{}] {}", character.name, preview_label),
        source: ClipSource::Text(TextOverlay {
            text: req.text.clone(),
            font_family: None,
            font_size: character.font_size,
            color: character.subtitle_color,
            background_color: character.subtitle_bg_color,
            outline_color: character.subtitle_outline_color,
            outline_width: character.subtitle_outline_width,
            shadow_color: character.subtitle_shadow_color,
            shadow_offset: [3.0, 4.0],
            align: TextAlign::Center,
            line_height: 1.3,
            box_width: None,
        }),
        start_frame,
        duration_frames,
        transform: Transform2D {
            y: canvas_h * 0.36,
            ..Transform2D::default()
        },
        color: ColorGrade::default(),
        video_fade: FadeEnvelope::default(),
        effects: montage_core::ClipEffects::default(),
        animation: montage_core::ClipAnimation::default(),
        transition_in: None,
        speed: 1.0,
        group_id: group_id.clone(),
        audio: AudioParams::default(),
    };

    // Dynamic standing portrait clip with VOICEVOX phoneme lip-sync, expression, and automatic blinking.
    let mut portrait_clip = None;
    let mut portrait_clip_id = None;

    if let (Some(rig), Some(_)) = (resolved_rig, portrait_track_id.as_ref()) {
        let mut expression = req
            .expression
            .as_deref()
            .and_then(|name| character.expressions.get(name).cloned())
            .unwrap_or_else(|| PortraitExpression {
                name: req
                    .expression
                    .clone()
                    .unwrap_or_else(|| "normal".to_string()),
                ..PortraitExpression::default()
            });
        if let Some(ref overrides) = req.parts {
            for (k, v) in overrides {
                expression.parts.insert(k.clone(), v.clone());
            }
        }
        if !req.enable_layers.is_empty() {
            expression.enable_layers.extend(req.enable_layers.clone());
        }

        let lip_sync: Vec<LipSyncSpan> = synth
            .lip_sync
            .iter()
            .map(|m| {
                let vowel = Vowel::from_voicevox(&m.vowel);
                LipSyncSpan {
                    start_secs: m.start_secs,
                    end_secs: m.end_secs,
                    vowel,
                    openness: vowel.openness(),
                }
            })
            .collect();

        let p_cid = ClipId::new();
        portrait_clip_id = Some(p_cid.clone());
        portrait_clip = Some(Clip {
            id: p_cid,
            name: format!("Portrait: {} ({})", character.name, expression.name),
            source: ClipSource::Portrait(PortraitClip {
                character_id: character.id.clone(),
                rig,
                expression,
                lip_sync,
                blink_enabled: true,
                blink_interval_secs: 3.5,
            }),
            start_frame,
            duration_frames,
            transform: Transform2D {
                x: character.portrait_x,
                y: character.portrait_y,
                scale_x: character.portrait_scale,
                scale_y: character.portrait_scale,
                rotation_deg: 0.0,
                opacity: 1.0,
            },
            color: ColorGrade::default(),
            video_fade: FadeEnvelope::default(),
            effects: montage_core::ClipEffects::default(),
            animation: montage_core::ClipAnimation::default(),
            transition_in: None,
            speed: 1.0,
            group_id,
            audio: AudioParams::default(),
        });
    }

    let _ = renderer;
    session.apply(EditCommand::PlaceDialogueLine(Box::new(
        crate::command::PlaceDialoguePayload {
            voice_asset,
            voice_track_id,
            voice_clip,
            subtitle_track_id,
            subtitle_clip,
            portrait_asset: None,
            portrait_track_id,
            portrait_clip,
        },
    )))?;

    Ok(DialoguePlacement {
        character_name: character.name,
        start_frame,
        end_frame: start_frame + duration_frames,
        duration_frames,
        duration_secs: synth.duration_secs,
        voice_clip_id,
        subtitle_clip_id,
        portrait_clip_id,
        wav_path,
    })
}

fn ensure_track(
    session: &mut Session,
    kind: TrackKind,
    name: &str,
) -> Result<TrackId, SessionError> {
    if let Some(existing) = session
        .project()
        .tracks
        .iter()
        .find(|t| t.kind == kind && t.name == name)
    {
        return Ok(existing.id.clone());
    }
    let out = session.apply(EditCommand::AddTrack {
        kind,
        name: name.to_string(),
    })?;
    out.track_id
        .ok_or_else(|| SessionError::Media(format!("failed to create track '{name}'")))
}
