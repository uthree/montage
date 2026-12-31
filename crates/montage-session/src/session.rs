//! Headless editing session managing the active project, selection, and Undo/Redo history.

use std::path::{Path, PathBuf};

use montage_core::{Clip, ClipId, ClipSource, CoreError, Project, Track, TrackId};
use montage_io::{load_project, save_project};

use crate::command::{CommandOutcome, EditCommand};
use crate::error::SessionError;

const MAX_UNDO_STEPS: usize = 200;

#[derive(Debug, Clone)]
struct UndoEntry {
    label: String,
    before: Project,
    after: Project,
}

/// Headless editing session shared by the GPUI desktop app, CLI, and MCP server.
#[derive(Debug)]
pub struct Session {
    project: Project,
    project_path: Option<PathBuf>,
    dirty: bool,
    undo_stack: Vec<UndoEntry>,
    redo_stack: Vec<UndoEntry>,
    playhead_frame: u64,
    selected_clip_id: Option<ClipId>,
    selected_track_id: Option<TrackId>,
}

impl Session {
    /// Creates a new unsaved session with a fresh starter project.
    pub fn new(name: impl Into<String>) -> Self {
        let project = Project::new(name);
        let selected_track_id = project.tracks.first().map(|t| t.id.clone());
        Self {
            project,
            project_path: None,
            dirty: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            playhead_frame: 0,
            selected_clip_id: None,
            selected_track_id,
        }
    }

    /// Opens an existing `.montage` project file from disk.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SessionError> {
        let path = path.as_ref().to_path_buf();
        let project = load_project(&path)?;
        let selected_track_id = project.tracks.first().map(|t| t.id.clone());
        Ok(Self {
            project,
            project_path: Some(path),
            dirty: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            playhead_frame: 0,
            selected_clip_id: None,
            selected_track_id,
        })
    }

    /// Returns an immutable reference to the active project.
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// Returns the saved file path of the project, if any.
    pub fn project_path(&self) -> Option<&Path> {
        self.project_path.as_deref()
    }

    /// Returns `true` if there are unsaved changes.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Current playhead position in sequence frames.
    pub fn playhead_frame(&self) -> u64 {
        self.playhead_frame
    }

    /// Moves the playhead to `frame`.
    pub fn seek(&mut self, frame: u64) {
        self.playhead_frame = frame;
    }

    /// Currently selected clip ID, if any.
    pub fn selected_clip_id(&self) -> Option<&ClipId> {
        self.selected_clip_id.as_ref()
    }

    /// Sets the selected clip ID.
    pub fn select_clip(&mut self, clip_id: Option<ClipId>) {
        self.selected_clip_id = clip_id;
    }

    /// Currently selected track ID, if any.
    pub fn selected_track_id(&self) -> Option<&TrackId> {
        self.selected_track_id.as_ref()
    }

    /// Sets the selected track ID.
    pub fn select_track(&mut self, track_id: Option<TrackId>) {
        self.selected_track_id = track_id;
    }

    /// Returns `true` if an Undo step is available.
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Returns `true` if a Redo step is available.
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Label of the next Undo action, if any.
    pub fn undo_label(&self) -> Option<&str> {
        self.undo_stack.last().map(|e| e.label.as_str())
    }

    /// Label of the next Redo action, if any.
    pub fn redo_label(&self) -> Option<&str> {
        self.redo_stack.last().map(|e| e.label.as_str())
    }

    /// Saves the project to its existing path.
    pub fn save(&mut self) -> Result<PathBuf, SessionError> {
        let Some(path) = self.project_path.clone() else {
            return Err(SessionError::NoProjectPath);
        };
        save_project(&self.project, &path)?;
        self.dirty = false;
        Ok(path)
    }

    /// Saves the project to `path` and updates the session's path.
    pub fn save_as(&mut self, path: impl AsRef<Path>) -> Result<PathBuf, SessionError> {
        let path = path.as_ref().to_path_buf();
        save_project(&self.project, &path)?;
        self.project_path = Some(path.clone());
        self.dirty = false;
        Ok(path)
    }

    /// Applies an [`EditCommand`] as a single Undo step.
    pub fn apply(&mut self, cmd: EditCommand) -> Result<CommandOutcome, SessionError> {
        let label = cmd.label().to_string();
        let before = self.project.clone();
        let mut candidate = before.clone();

        let outcome = apply_to_project(&mut candidate, cmd)?;

        self.project = candidate.clone();
        self.dirty = true;
        self.redo_stack.clear();
        self.undo_stack.push(UndoEntry {
            label,
            before,
            after: candidate,
        });
        if self.undo_stack.len() > MAX_UNDO_STEPS {
            self.undo_stack.remove(0);
        }

        // Keep selection valid if the selected clip was removed.
        if let Some(sel) = &self.selected_clip_id
            && self.project.find_clip(sel).is_none()
        {
            self.selected_clip_id = None;
        }

        Ok(outcome)
    }

    /// Reverts the last [`EditCommand`], returning its label if successful.
    pub fn undo(&mut self) -> Option<String> {
        let entry = self.undo_stack.pop()?;
        let label = entry.label.clone();
        self.project = entry.before.clone();
        self.dirty = true;
        self.redo_stack.push(entry);
        if let Some(sel) = &self.selected_clip_id
            && self.project.find_clip(sel).is_none()
        {
            self.selected_clip_id = None;
        }
        Some(label)
    }

    /// Re-applies the last undone [`EditCommand`], returning its label if successful.
    pub fn redo(&mut self) -> Option<String> {
        let entry = self.redo_stack.pop()?;
        let label = entry.label.clone();
        self.project = entry.after.clone();
        self.dirty = true;
        self.undo_stack.push(entry);
        Some(label)
    }
}

fn apply_to_project(
    project: &mut Project,
    cmd: EditCommand,
) -> Result<CommandOutcome, SessionError> {
    let mut outcome = CommandOutcome::default();

    match cmd {
        EditCommand::RenameProject { name } => {
            if name.trim().is_empty() {
                return Err(
                    CoreError::InvalidOperation("project name cannot be empty".into()).into(),
                );
            }
            project.name = name;
        }
        EditCommand::SetCanvas { canvas } => {
            if canvas.width == 0 || canvas.height == 0 {
                return Err(
                    CoreError::InvalidOperation("canvas dimensions must be > 0".into()).into(),
                );
            }
            project.canvas = canvas;
        }
        EditCommand::AddTrack { kind, name } => {
            let track = Track::new(kind, name);
            outcome.track_id = Some(track.id.clone());
            project.tracks.push(track);
        }
        EditCommand::RemoveTrack { track_id } => {
            let pos = project
                .tracks
                .iter()
                .position(|t| t.id == track_id)
                .ok_or_else(|| CoreError::TrackNotFound(track_id.to_string()))?;
            project.tracks.remove(pos);
            outcome.track_id = Some(track_id);
        }
        EditCommand::SetTrackFlags {
            track_id,
            muted,
            hidden,
            locked,
        } => {
            let track = project
                .track_mut(&track_id)
                .ok_or_else(|| CoreError::TrackNotFound(track_id.to_string()))?;
            if let Some(v) = muted {
                track.muted = v;
            }
            if let Some(v) = hidden {
                track.hidden = v;
            }
            if let Some(v) = locked {
                track.locked = v;
            }
            outcome.track_id = Some(track_id);
        }
        EditCommand::SetTrackDucking { track_id, ducking } => {
            let track = project
                .track_mut(&track_id)
                .ok_or_else(|| CoreError::TrackNotFound(track_id.to_string()))?;
            track.ducking = ducking;
            outcome.track_id = Some(track_id);
        }
        EditCommand::ImportAsset { asset } => {
            outcome.asset_id = Some(asset.id.clone());
            project.assets.push(asset);
        }
        EditCommand::RemoveAsset { asset_id } => {
            let pos = project
                .assets
                .iter()
                .position(|a| a.id == asset_id)
                .ok_or_else(|| CoreError::AssetNotFound(asset_id.to_string()))?;
            project.assets.remove(pos);
            for track in &mut project.tracks {
                track.clips.retain(|c| match &c.source {
                    ClipSource::Media { asset_id: id, .. } => id != &asset_id,
                    _ => true,
                });
            }
            outcome.asset_id = Some(asset_id);
        }
        EditCommand::AddClip { track_id, clip } => {
            if clip.duration_frames == 0 {
                return Err(CoreError::InvalidOperation(
                    "clip duration must be at least 1 frame".into(),
                )
                .into());
            }
            if let ClipSource::Media { asset_id, .. } = &clip.source
                && project.asset(asset_id).is_none()
            {
                return Err(CoreError::AssetNotFound(asset_id.to_string()).into());
            }
            let track = project
                .track_mut(&track_id)
                .ok_or_else(|| CoreError::TrackNotFound(track_id.to_string()))?;
            if track.locked {
                return Err(CoreError::InvalidOperation("track is locked".into()).into());
            }
            outcome.clip_id = Some(clip.id.clone());
            outcome.track_id = Some(track_id);
            track.clips.push(clip);
            track.clips.sort_by_key(|c| c.start_frame);
        }
        EditCommand::MoveClip {
            clip_id,
            target_track_id,
            start_frame,
        } => {
            let src_idx = project
                .tracks
                .iter()
                .position(|t| t.clips.iter().any(|c| c.id == clip_id))
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            if project.tracks[src_idx].locked {
                return Err(CoreError::InvalidOperation("source track is locked".into()).into());
            }

            let dst_idx = match target_track_id {
                Some(ref tid) => project
                    .tracks
                    .iter()
                    .position(|t| &t.id == tid)
                    .ok_or_else(|| CoreError::TrackNotFound(tid.to_string()))?,
                None => src_idx,
            };
            if project.tracks[dst_idx].locked {
                return Err(CoreError::InvalidOperation("target track is locked".into()).into());
            }

            let clip_pos = project.tracks[src_idx]
                .clips
                .iter()
                .position(|c| c.id == clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            let old_start = project.tracks[src_idx].clips[clip_pos].start_frame;
            let group_id = project.tracks[src_idx].clips[clip_pos].group_id.clone();
            let delta = start_frame as i64 - old_start as i64;

            let mut clip = project.tracks[src_idx].clips.remove(clip_pos);
            clip.start_frame = start_frame;
            outcome.clip_id = Some(clip.id.clone());
            outcome.track_id = Some(project.tracks[dst_idx].id.clone());
            project.tracks[dst_idx].clips.push(clip);
            project.tracks[dst_idx].clips.sort_by_key(|c| c.start_frame);

            // Move any linked sibling clips sharing the same `group_id` by the same frame delta.
            if let Some(gid) = group_id
                && delta != 0
            {
                for track in &mut project.tracks {
                    if track.locked {
                        continue;
                    }
                    let mut changed = false;
                    for c in &mut track.clips {
                        if c.id != clip_id && c.group_id.as_ref() == Some(&gid) {
                            c.start_frame = (c.start_frame as i64 + delta).max(0) as u64;
                            changed = true;
                        }
                    }
                    if changed {
                        track.clips.sort_by_key(|c| c.start_frame);
                    }
                }
            }
        }
        EditCommand::TrimClip {
            clip_id,
            start_frame,
            duration_frames,
            source_in_frame,
        } => {
            if duration_frames == 0 {
                return Err(CoreError::InvalidOperation(
                    "clip duration must be at least 1 frame".into(),
                )
                .into());
            }
            let track_idx = project
                .tracks
                .iter()
                .position(|t| t.clips.iter().any(|c| c.id == clip_id))
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            if project.tracks[track_idx].locked {
                return Err(CoreError::InvalidOperation("track is locked".into()).into());
            }
            let clip = project.tracks[track_idx]
                .clips
                .iter_mut()
                .find(|c| c.id == clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            clip.start_frame = start_frame;
            clip.duration_frames = duration_frames;
            if let (
                Some(new_in),
                ClipSource::Media {
                    source_in_frame, ..
                },
            ) = (source_in_frame, &mut clip.source)
            {
                *source_in_frame = new_in;
            }
            project.tracks[track_idx]
                .clips
                .sort_by_key(|c| c.start_frame);
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::SplitClip { clip_id, at_frame } => {
            let track_idx = project
                .tracks
                .iter()
                .position(|t| t.clips.iter().any(|c| c.id == clip_id))
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            if project.tracks[track_idx].locked {
                return Err(CoreError::InvalidOperation("track is locked".into()).into());
            }
            let clip_pos = project.tracks[track_idx]
                .clips
                .iter()
                .position(|c| c.id == clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;

            let original = &project.tracks[track_idx].clips[clip_pos];
            if at_frame <= original.start_frame || at_frame >= original.end_frame() {
                return Err(CoreError::InvalidOperation(
                    "split frame must lie strictly inside the clip".into(),
                )
                .into());
            }

            let left_duration = at_frame - original.start_frame;
            let right_duration = original.duration_frames - left_duration;

            let mut right_source = original.source.clone();
            if let ClipSource::Media {
                source_in_frame, ..
            } = &mut right_source
            {
                *source_in_frame = source_in_frame.saturating_add(left_duration);
            }

            let right_clip = Clip {
                id: ClipId::new(),
                name: format!("{} (2)", original.name),
                source: right_source,
                start_frame: at_frame,
                duration_frames: right_duration,
                transform: original.transform,
                color: original.color,
                video_fade: original.video_fade,
                effects: original.effects,
                animation: original.animation.clone(),
                transition_in: None,
                speed: original.speed,
                group_id: None,
                audio: original.audio,
            };
            let right_id = right_clip.id.clone();

            project.tracks[track_idx].clips[clip_pos].duration_frames = left_duration;
            project.tracks[track_idx].clips.push(right_clip);
            project.tracks[track_idx]
                .clips
                .sort_by_key(|c| c.start_frame);

            outcome.clip_id = Some(clip_id);
            outcome.secondary_clip_id = Some(right_id);
        }
        EditCommand::DeleteClip { clip_id } => {
            let track_idx = project
                .tracks
                .iter()
                .position(|t| t.clips.iter().any(|c| c.id == clip_id))
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            if project.tracks[track_idx].locked {
                return Err(CoreError::InvalidOperation("track is locked".into()).into());
            }
            let group_id = project.tracks[track_idx]
                .clips
                .iter()
                .find(|c| c.id == clip_id)
                .and_then(|c| c.group_id.clone());
            project.tracks[track_idx].clips.retain(|c| c.id != clip_id);
            if let Some(gid) = group_id {
                for track in &mut project.tracks {
                    if !track.locked {
                        track.clips.retain(|c| c.group_id.as_ref() != Some(&gid));
                    }
                }
            }
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::GroupClips { clip_ids } => {
            if clip_ids.is_empty() {
                return Err(
                    CoreError::InvalidOperation("no clips specified to group".into()).into(),
                );
            }
            let gid = montage_core::GroupId::new();
            for cid in &clip_ids {
                if let Some(clip) = project.find_clip_mut(cid) {
                    clip.group_id = Some(gid.clone());
                }
            }
            outcome.clip_id = clip_ids.first().cloned();
        }
        EditCommand::UngroupClips { clip_ids } => {
            for cid in &clip_ids {
                if let Some(clip) = project.find_clip_mut(cid) {
                    clip.group_id = None;
                }
            }
            outcome.clip_id = clip_ids.first().cloned();
        }
        EditCommand::AddMarker {
            frame,
            label,
            color,
        } => {
            project.markers.push(montage_core::TimelineMarker {
                id: montage_core::MarkerId::new(),
                frame,
                label,
                color,
            });
            project.markers.sort_by_key(|m| m.frame);
        }
        EditCommand::RemoveMarker { marker_id } => {
            project.markers.retain(|m| m.id != marker_id);
        }
        EditCommand::UpdateClipTransform { clip_id, transform } => {
            let clip = project
                .find_clip_mut(&clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            clip.transform = transform;
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::UpdateClipColor { clip_id, color } => {
            let clip = project
                .find_clip_mut(&clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            clip.color = color;
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::UpdateClipEffects { clip_id, effects } => {
            let clip = project
                .find_clip_mut(&clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            clip.effects = effects;
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::UpdateClipVideoFade { clip_id, fade } => {
            let clip = project
                .find_clip_mut(&clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            clip.video_fade = fade;
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::UpdateClipAudio { clip_id, audio } => {
            let clip = project
                .find_clip_mut(&clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            clip.audio = audio;
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::UpdateClipAnimation { clip_id, animation } => {
            let clip = project
                .find_clip_mut(&clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            clip.animation = animation;
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::UpdateClipTransition {
            clip_id,
            transition_in,
        } => {
            let clip = project
                .find_clip_mut(&clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            clip.transition_in = transition_in;
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::UpdateClipSpeed {
            clip_id,
            speed,
            adjust_duration,
        } => {
            let clip = project
                .find_clip_mut(&clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            let new_speed = speed.clamp(0.0, 16.0);
            if adjust_duration && clip.speed > 0.001 && new_speed > 0.001 {
                let ratio = f64::from(clip.speed) / f64::from(new_speed);
                clip.duration_frames =
                    ((clip.duration_frames as f64) * ratio).round().max(1.0) as u64;
            }
            clip.speed = new_speed;
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::FreezeFrame {
            clip_id,
            at_frame,
            hold_frames,
        } => {
            let hold_frames = hold_frames.max(1);
            let mut found = None;
            for (ti, track) in project.tracks.iter().enumerate() {
                if let Some(ci) = track.clips.iter().position(|c| c.id == clip_id) {
                    found = Some((ti, ci));
                    break;
                }
            }
            let (ti, ci) = found.ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            let original = project.tracks[ti].clips[ci].clone();
            if !original.contains_frame(at_frame) {
                return Err(CoreError::InvalidOperation(
                    "freeze frame position must lie inside the clip".into(),
                )
                .into());
            }
            let offset = at_frame - original.start_frame;
            let freeze_source = match &original.source {
                ClipSource::Media {
                    asset_id,
                    source_in_frame,
                } => {
                    let src_delta =
                        ((offset as f64) * f64::from(original.speed.max(0.0))).round() as u64;
                    ClipSource::Media {
                        asset_id: asset_id.clone(),
                        source_in_frame: source_in_frame.saturating_add(src_delta),
                    }
                }
                other => other.clone(),
            };

            let freeze_id = ClipId::new();
            let freeze_clip = Clip {
                id: freeze_id.clone(),
                name: format!("{} (Freeze)", original.name),
                source: freeze_source.clone(),
                start_frame: at_frame,
                duration_frames: hold_frames,
                transform: original.transform,
                color: original.color,
                video_fade: montage_core::FadeEnvelope::default(),
                effects: original.effects,
                animation: montage_core::ClipAnimation::default(),
                transition_in: None,
                speed: 0.0,
                group_id: None,
                audio: montage_core::AudioParams {
                    muted: true,
                    ..original.audio
                },
            };

            let tail_dur = original.end_frame().saturating_sub(at_frame);
            let track = &mut project.tracks[ti];
            for c in &mut track.clips {
                if c.id != original.id && c.start_frame >= at_frame {
                    c.start_frame = c.start_frame.saturating_add(hold_frames);
                }
            }
            if offset > 0 {
                track.clips[ci].duration_frames = offset;
            } else {
                track.clips.remove(ci);
            }
            track.clips.push(freeze_clip);
            if tail_dur > 0 {
                let tail_clip = Clip {
                    id: ClipId::new(),
                    name: original.name.clone(),
                    source: freeze_source,
                    start_frame: at_frame.saturating_add(hold_frames),
                    duration_frames: tail_dur,
                    transform: original.transform,
                    color: original.color,
                    video_fade: original.video_fade,
                    effects: original.effects,
                    animation: montage_core::ClipAnimation::default(),
                    transition_in: None,
                    speed: original.speed,
                    group_id: None,
                    audio: original.audio,
                };
                track.clips.push(tail_clip);
            }
            track.clips.sort_by_key(|c| c.start_frame);
            outcome.clip_id = Some(freeze_id);
        }
        EditCommand::UpdatePortraitExpression {
            clip_id,
            expression,
            blink_enabled,
            blink_interval_secs,
        } => {
            let clip = project
                .find_clip_mut(&clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            match &mut clip.source {
                ClipSource::Portrait(p) => {
                    if let Some(expr) = expression {
                        p.expression = expr;
                    }
                    if let Some(b) = blink_enabled {
                        p.blink_enabled = b;
                    }
                    if let Some(iv) = blink_interval_secs {
                        p.blink_interval_secs = iv.clamp(0.5, 30.0);
                    }
                }
                _ => {
                    return Err(
                        CoreError::InvalidOperation("clip is not a portrait clip".into()).into(),
                    );
                }
            }
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::UpdateClipText { clip_id, text } => {
            let clip = project
                .find_clip_mut(&clip_id)
                .ok_or_else(|| CoreError::ClipNotFound(clip_id.to_string()))?;
            match &mut clip.source {
                ClipSource::Text(existing) => *existing = text,
                _ => {
                    return Err(
                        CoreError::InvalidOperation("clip is not a text overlay".into()).into(),
                    );
                }
            }
            outcome.clip_id = Some(clip_id);
        }
        EditCommand::CutRange {
            start_frame,
            end_frame,
            ripple,
            track_ids,
        } => {
            if end_frame <= start_frame {
                return Err(CoreError::InvalidOperation(
                    "end_frame must be greater than start_frame".into(),
                )
                .into());
            }
            let cut_len = end_frame - start_frame;

            for track in &mut project.tracks {
                if track.locked {
                    continue;
                }
                if let Some(ref filter) = track_ids
                    && !filter.contains(&track.id)
                {
                    continue;
                }

                let mut next_clips = Vec::with_capacity(track.clips.len() + 2);
                for clip in track.clips.drain(..) {
                    let c_start = clip.start_frame;
                    let c_end = clip.end_frame();

                    if c_end <= start_frame {
                        // Entirely before the cut.
                        next_clips.push(clip);
                    } else if c_start >= end_frame {
                        // Entirely after the cut.
                        let mut shifted = clip;
                        if ripple {
                            shifted.start_frame = shifted.start_frame.saturating_sub(cut_len);
                        }
                        next_clips.push(shifted);
                    } else if c_start >= start_frame && c_end <= end_frame {
                        // Entirely inside the cut -> remove.
                    } else if c_start < start_frame && c_end > end_frame {
                        // Clip spans the entire cut -> split into left and right pieces.
                        let left_dur = start_frame - c_start;
                        let right_dur = c_end - end_frame;
                        let right_offset_in_clip = end_frame - c_start;

                        let mut left = clip.clone();
                        left.duration_frames = left_dur;

                        let mut right = clip;
                        right.id = ClipId::new();
                        right.name = format!("{} (2)", right.name);
                        right.start_frame = if ripple { start_frame } else { end_frame };
                        right.duration_frames = right_dur;
                        if let ClipSource::Media {
                            source_in_frame, ..
                        } = &mut right.source
                        {
                            *source_in_frame = source_in_frame.saturating_add(right_offset_in_clip);
                        }

                        next_clips.push(left);
                        next_clips.push(right);
                    } else if c_start < start_frame {
                        // Overlaps the start of the cut -> trim right edge.
                        let mut trimmed = clip;
                        trimmed.duration_frames = start_frame - c_start;
                        next_clips.push(trimmed);
                    } else {
                        // Overlaps the end of the cut -> trim left edge.
                        let trim_amt = end_frame - c_start;
                        let mut trimmed = clip;
                        trimmed.start_frame = if ripple { start_frame } else { end_frame };
                        trimmed.duration_frames = c_end - end_frame;
                        if let ClipSource::Media {
                            source_in_frame, ..
                        } = &mut trimmed.source
                        {
                            *source_in_frame = source_in_frame.saturating_add(trim_amt);
                        }
                        next_clips.push(trimmed);
                    }
                }
                next_clips.sort_by_key(|c| c.start_frame);
                track.clips = next_clips;
            }
        }
        EditCommand::AddBatchClips { track_id, clips } => {
            let track = project
                .track_mut(&track_id)
                .ok_or_else(|| CoreError::TrackNotFound(track_id.to_string()))?;
            if track.locked {
                return Err(CoreError::InvalidOperation("track is locked".into()).into());
            }
            for clip in clips {
                if clip.duration_frames == 0 {
                    continue;
                }
                if outcome.clip_id.is_none() {
                    outcome.clip_id = Some(clip.id.clone());
                }
                track.clips.push(clip);
            }
            track.clips.sort_by_key(|c| c.start_frame);
            outcome.track_id = Some(track_id);
        }
        EditCommand::UpsertCharacter { character } => {
            if let Some(existing) = project
                .characters
                .iter_mut()
                .find(|c| c.id == character.id || c.name == character.name)
            {
                *existing = character;
            } else {
                project.characters.push(character);
            }
        }
        EditCommand::RemoveCharacter { character_id } => {
            project.characters.retain(|c| c.id != character_id);
        }
        EditCommand::SetVoicevoxUrl { url } => {
            project.voicevox_url = url;
        }
        EditCommand::PlaceDialogueLine(payload) => {
            let crate::command::PlaceDialoguePayload {
                voice_asset,
                voice_track_id,
                voice_clip,
                subtitle_track_id,
                subtitle_clip,
                portrait_asset,
                portrait_track_id,
                portrait_clip,
            } = *payload;
            outcome.asset_id = Some(voice_asset.id.clone());
            outcome.clip_id = Some(subtitle_clip.id.clone());
            outcome.secondary_clip_id = Some(voice_clip.id.clone());
            project.assets.push(voice_asset);

            if let Some(p_asset) = portrait_asset
                && project.asset(&p_asset.id).is_none()
            {
                project.assets.push(p_asset);
            }

            {
                let v_track = project
                    .track_mut(&voice_track_id)
                    .ok_or_else(|| CoreError::TrackNotFound(voice_track_id.to_string()))?;
                v_track.clips.push(voice_clip);
                v_track.clips.sort_by_key(|c| c.start_frame);
            }
            {
                let s_track = project
                    .track_mut(&subtitle_track_id)
                    .ok_or_else(|| CoreError::TrackNotFound(subtitle_track_id.to_string()))?;
                s_track.clips.push(subtitle_clip);
                s_track.clips.sort_by_key(|c| c.start_frame);
            }
            if let (Some(p_tid), Some(p_clip)) = (portrait_track_id, portrait_clip) {
                let p_track = project
                    .track_mut(&p_tid)
                    .ok_or_else(|| CoreError::TrackNotFound(p_tid.to_string()))?;
                p_track.clips.push(p_clip);
                p_track.clips.sort_by_key(|c| c.start_frame);
            }
        }
    }

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use montage_core::{AudioParams, ColorGrade, FadeEnvelope, TextOverlay, Transform2D};

    fn make_text_clip(start: u64, duration: u64) -> Clip {
        Clip {
            id: ClipId::new(),
            name: "Intro Title".into(),
            source: ClipSource::Text(TextOverlay {
                text: "Hello Montage".into(),
                ..TextOverlay::default()
            }),
            start_frame: start,
            duration_frames: duration,
            transform: Transform2D::default(),
            color: ColorGrade::default(),
            video_fade: FadeEnvelope::default(),
            effects: montage_core::ClipEffects::default(),
            animation: montage_core::ClipAnimation::default(),
            transition_in: None,
            speed: 1.0,
            group_id: None,
            audio: AudioParams::default(),
        }
    }

    #[test]
    fn add_split_undo_redo_flow() {
        let mut session = Session::new("Test Project");
        let v1 = session.project().tracks[0].id.clone();

        let clip = make_text_clip(0, 90);
        let clip_id = clip.id.clone();
        session
            .apply(EditCommand::AddClip {
                track_id: v1.clone(),
                clip,
            })
            .unwrap();
        assert_eq!(session.project().duration_frames(), 90);
        assert!(session.can_undo());

        let split = session
            .apply(EditCommand::SplitClip {
                clip_id: clip_id.clone(),
                at_frame: 30,
            })
            .unwrap();
        assert!(split.secondary_clip_id.is_some());
        assert_eq!(session.project().track(&v1).unwrap().clips.len(), 2);
        assert_eq!(
            session.project().track(&v1).unwrap().clips[0].duration_frames,
            30
        );
        assert_eq!(
            session.project().track(&v1).unwrap().clips[1].start_frame,
            30
        );
        assert_eq!(
            session.project().track(&v1).unwrap().clips[1].duration_frames,
            60
        );

        assert_eq!(session.undo().as_deref(), Some("Split clip"));
        assert_eq!(session.project().track(&v1).unwrap().clips.len(), 1);
        assert_eq!(
            session.project().track(&v1).unwrap().clips[0].duration_frames,
            90
        );

        assert_eq!(session.redo().as_deref(), Some("Split clip"));
        assert_eq!(session.project().track(&v1).unwrap().clips.len(), 2);
    }
}
