//! Subtitle file (`.srt` / `.vtt`) parsing and local Whisper CLI transcription workflow.

use std::path::{Path, PathBuf};
use std::process::Command;

use montage_core::{
    AudioParams, Clip, ClipAnimation, ClipEffects, ClipId, ClipSource, ColorGrade, FadeEnvelope,
    TextAlign, TextOverlay, TrackId, TrackKind, Transform2D, secs_to_frames,
};
use montage_media::FfmpegPaths;

use crate::command::EditCommand;
use crate::error::SessionError;
use crate::session::Session;

/// One timed subtitle entry parsed from `.srt`, `.vtt`, or Whisper output.
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleCue {
    /// Start timestamp in seconds.
    pub start_secs: f64,
    /// End timestamp in seconds.
    pub end_secs: f64,
    /// UTF-8 caption text (may contain multiple lines).
    pub text: String,
}

/// Parses SubRip (`.srt`) or WebVTT (`.vtt`) subtitle text into timed [`SubtitleCue`]s.
pub fn parse_srt_or_vtt(raw: &str) -> Vec<SubtitleCue> {
    let cleaned = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let mut cues = Vec::new();

    for block in cleaned.split("\n\n") {
        let lines: Vec<&str> = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            continue;
        }
        // Skip WebVTT header/metadata blocks.
        if lines[0].starts_with("WEBVTT") || lines[0].starts_with("NOTE") {
            continue;
        }
        // Find the timestamp line containing `-->`.
        let Some(ts_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let ts_line = lines[ts_idx];
        let mut parts = ts_line.split("-->");
        let (Some(start_raw), Some(end_raw)) = (parts.next(), parts.next()) else {
            continue;
        };
        // Strip optional WebVTT cue settings after the end timestamp.
        let end_token = end_raw.split_whitespace().next().unwrap_or("");
        let (Some(start_secs), Some(end_secs)) = (
            parse_timestamp(start_raw.trim()),
            parse_timestamp(end_token),
        ) else {
            continue;
        };
        if end_secs <= start_secs {
            continue;
        }
        let text = lines[ts_idx + 1..].join("\n");
        if text.trim().is_empty() {
            continue;
        }
        cues.push(SubtitleCue {
            start_secs,
            end_secs,
            text,
        });
    }

    cues
}

fn parse_timestamp(s: &str) -> Option<f64> {
    let normalized = s.replace(',', ".");
    let parts: Vec<&str> = normalized.split(':').collect();
    match parts.len() {
        3 => {
            let h: f64 = parts[0].parse().ok()?;
            let m: f64 = parts[1].parse().ok()?;
            let sec: f64 = parts[2].parse().ok()?;
            Some(h * 3600.0 + m * 60.0 + sec)
        }
        2 => {
            let m: f64 = parts[0].parse().ok()?;
            let sec: f64 = parts[1].parse().ok()?;
            Some(m * 60.0 + sec)
        }
        _ => None,
    }
}

/// Reads and parses a `.srt` or `.vtt` file from disk.
pub fn load_subtitle_file(path: &Path) -> Result<Vec<SubtitleCue>, SessionError> {
    let raw = std::fs::read_to_string(path).map_err(|e| {
        SessionError::Media(format!(
            "failed to read subtitle file {}: {e}",
            path.display()
        ))
    })?;
    Ok(parse_srt_or_vtt(&raw))
}

/// Discovers a locally installed Whisper CLI (`MONTAGE_WHISPER_CMD`, `whisper-cli`, or `whisper`).
pub fn discover_whisper_cli(override_cmd: Option<&str>) -> Option<PathBuf> {
    if let Some(cmd) = override_cmd
        && !cmd.trim().is_empty()
    {
        return Some(PathBuf::from(cmd.trim()));
    }
    if let Ok(env_cmd) = std::env::var("MONTAGE_WHISPER_CMD")
        && !env_cmd.trim().is_empty()
    {
        return Some(PathBuf::from(env_cmd.trim()));
    }
    let candidates = if cfg!(windows) {
        &["whisper-cli.exe", "whisper.exe", "whisper-cli", "whisper"][..]
    } else {
        &["whisper-cli", "whisper"][..]
    };
    for cand in candidates {
        if Command::new(cand).arg("--help").output().is_ok() {
            return Some(PathBuf::from(cand));
        }
    }
    None
}

/// Transcribes `media_path` using a locally installed Whisper CLI (`whisper` or `whisper-cli`)
/// and returns timestamped [`SubtitleCue`]s.
pub fn transcribe_media_with_whisper(
    ffmpeg_paths: Option<&FfmpegPaths>,
    media_path: &Path,
    language: Option<&str>,
    model: Option<&str>,
    whisper_cmd: Option<&str>,
) -> Result<Vec<SubtitleCue>, SessionError> {
    let cli = discover_whisper_cli(whisper_cmd).ok_or_else(|| {
        SessionError::Media(
            "Whisper CLI not found (install `whisper` or `whisper-cli`, set MONTAGE_WHISPER_CMD, or import an .srt/.vtt file directly)".into(),
        )
    })?;

    let tmp_dir = std::env::temp_dir().join(format!("montage-whisper-{}", uuid_stamp()));
    std::fs::create_dir_all(&tmp_dir)
        .map_err(|e| SessionError::Media(format!("failed to create temp dir: {e}")))?;

    // Extract 16kHz mono WAV if ffmpeg is available so both `whisper-cli` (whisper.cpp) and Python `whisper` accept it cleanly.
    let audio_input = if let Some(paths) = ffmpeg_paths {
        let wav_path = tmp_dir.join("input.wav");
        let status = Command::new(&paths.ffmpeg)
            .args(["-y", "-i"])
            .arg(media_path)
            .args(["-vn", "-ac", "1", "-ar", "16000", "-f", "wav"])
            .arg(&wav_path)
            .status()
            .map_err(|e| SessionError::Media(format!("ffmpeg audio extraction failed: {e}")))?;
        if status.success() && wav_path.is_file() {
            wav_path
        } else {
            media_path.to_path_buf()
        }
    } else {
        media_path.to_path_buf()
    };

    let cli_name = cli
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_cpp = cli_name.contains("whisper-cli");

    let mut cmd = Command::new(&cli);
    let expected_srt = if is_cpp {
        let out_prefix = tmp_dir.join("transcript");
        if let Some(m) = model {
            cmd.args(["-m", m]);
        }
        if let Some(lang) = language {
            cmd.args(["-l", lang]);
        }
        cmd.arg("-osrt")
            .arg("-of")
            .arg(&out_prefix)
            .arg("-f")
            .arg(&audio_input);
        tmp_dir.join("transcript.srt")
    } else {
        cmd.arg(&audio_input)
            .args(["--output_format", "srt", "--output_dir"])
            .arg(&tmp_dir);
        if let Some(lang) = language {
            cmd.args(["--language", lang]);
        }
        if let Some(m) = model {
            cmd.args(["--model", m]);
        }
        let stem = audio_input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("input");
        tmp_dir.join(format!("{stem}.srt"))
    };

    let output = cmd
        .output()
        .map_err(|e| SessionError::Media(format!("failed to execute {}: {e}", cli.display())))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(SessionError::Media(format!(
            "Whisper CLI failed ({}): {}",
            output.status,
            stderr.trim()
        )));
    }

    let srt_path = if expected_srt.is_file() {
        expected_srt
    } else {
        // Fallback: pick the first `.srt` file written into `tmp_dir`.
        std::fs::read_dir(&tmp_dir)
            .ok()
            .and_then(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .find(|p| p.extension().and_then(|e| e.to_str()) == Some("srt"))
            })
            .ok_or_else(|| {
                SessionError::Media("Whisper completed but produced no .srt output".into())
            })?
    };

    let cues = load_subtitle_file(&srt_path)?;
    let _ = std::fs::remove_dir_all(&tmp_dir);
    Ok(cues)
}

/// Places `cues` onto a `Subtitles` video track in a single Undo-able batch command.
pub fn place_subtitle_cues(
    session: &mut Session,
    cues: &[SubtitleCue],
    track_id: Option<TrackId>,
    font_size: f32,
    y_offset: Option<f32>,
    time_offset_secs: f64,
) -> Result<(TrackId, Vec<ClipId>), SessionError> {
    let fps = session.project().canvas.fps;
    let canvas_h = session.project().canvas.height as f32;
    let y = y_offset.unwrap_or(canvas_h * 0.36);

    let resolved_track_id = if let Some(tid) = track_id {
        tid
    } else if let Some(existing) = session
        .project()
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Video && t.name == "Subtitles")
    {
        existing.id.clone()
    } else {
        let out = session.apply(EditCommand::AddTrack {
            kind: TrackKind::Video,
            name: "Subtitles".into(),
        })?;
        out.track_id
            .ok_or_else(|| SessionError::Media("failed to create Subtitles track".into()))?
    };

    let mut clips = Vec::with_capacity(cues.len());
    let mut ids = Vec::with_capacity(cues.len());
    for cue in cues {
        let start_frame = secs_to_frames((cue.start_secs + time_offset_secs).max(0.0), fps);
        let end_frame =
            secs_to_frames((cue.end_secs + time_offset_secs).max(0.0), fps).max(start_frame + 1);
        let preview: String = cue.text.chars().take(18).collect();
        let cid = ClipId::new();
        ids.push(cid.clone());
        clips.push(Clip {
            id: cid,
            name: format!("Sub: {preview}"),
            source: ClipSource::Text(TextOverlay {
                text: cue.text.clone(),
                font_size,
                align: TextAlign::Center,
                ..TextOverlay::default()
            }),
            start_frame,
            duration_frames: end_frame - start_frame,
            transform: Transform2D {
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
        });
    }

    session.apply(EditCommand::AddBatchClips {
        track_id: resolved_track_id.clone(),
        clips,
    })?;

    Ok((resolved_track_id, ids))
}

fn uuid_stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_japanese_srt_and_webvtt() {
        let srt = "\u{feff}1\r\n00:00:00,500 --> 00:00:02,250\r\nこんにちは世界！\r\n\r\n2\r\n00:00:03,000 --> 00:00:05,500\r\n2行目の\r\n字幕です\r\n";
        let cues = parse_srt_or_vtt(srt);
        assert_eq!(cues.len(), 2);
        assert!((cues[0].start_secs - 0.5).abs() < 1e-6);
        assert!((cues[0].end_secs - 2.25).abs() < 1e-6);
        assert_eq!(cues[0].text, "こんにちは世界！");
        assert_eq!(cues[1].text, "2行目の\n字幕です");

        let vtt = "WEBVTT\n\n00:01.000 --> 00:03.500 align:center\nWebVTT テスト\n";
        let vtt_cues = parse_srt_or_vtt(vtt);
        assert_eq!(vtt_cues.len(), 1);
        assert!((vtt_cues[0].start_secs - 1.0).abs() < 1e-6);
        assert!((vtt_cues[0].end_secs - 3.5).abs() < 1e-6);
        assert_eq!(vtt_cues[0].text, "WebVTT テスト");
    }

    #[test]
    fn places_parsed_cues_onto_subtitles_track() {
        let mut session = Session::new("SubTest");
        let cues = parse_srt_or_vtt("1\n00:00:00,000 --> 00:00:01,000\nテスト字幕\n");
        let (_tid, ids) = place_subtitle_cues(&mut session, &cues, None, 52.0, None, 0.0).unwrap();
        assert_eq!(ids.len(), 1);
        assert!(session.project().find_clip(&ids[0]).is_some());
    }
}
