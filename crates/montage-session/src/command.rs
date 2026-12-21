//! Undoable edit commands for [`crate::Session`].

use montage_core::{
    AssetId, AudioParams, CanvasSettings, Character, CharacterId, Clip, ClipAnimation, ClipEffects,
    ClipId, ColorGrade, DuckingConfig, FadeEnvelope, MarkerId, MediaAsset, PortraitExpression,
    TextOverlay, TrackId, TrackKind, Transform2D, Transition,
};

/// Every mutating operation on a [`montage_core::Project`] goes through an [`EditCommand`]
/// so GUI interactions, CLI scripts, and live AI agents share one consistent Undo history.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum EditCommand {
    /// Rename the project.
    RenameProject {
        /// New project title.
        name: String,
    },
    /// Update sequence canvas dimensions, frame rate, or background color.
    SetCanvas {
        /// New canvas configuration.
        canvas: CanvasSettings,
    },
    /// Append a new video or audio track.
    AddTrack {
        /// Video or audio.
        kind: TrackKind,
        /// Display name.
        name: String,
    },
    /// Remove a track and all of its clips.
    RemoveTrack {
        /// Track to remove.
        track_id: TrackId,
    },
    /// Update mute / hidden / locked flags on a track.
    SetTrackFlags {
        /// Target track.
        track_id: TrackId,
        /// Optional new muted state.
        muted: Option<bool>,
        /// Optional new hidden state.
        hidden: Option<bool>,
        /// Optional new locked state.
        locked: Option<bool>,
    },
    /// Configure automatic sidechain ducking on an audio track.
    SetTrackDucking {
        /// Target track.
        track_id: TrackId,
        /// Ducking configuration (`None` disables ducking).
        ducking: Option<DuckingConfig>,
    },
    /// Register an imported media asset in the project library.
    ImportAsset {
        /// Asset metadata.
        asset: MediaAsset,
    },
    /// Remove a media asset from the library (and any clips referencing it).
    RemoveAsset {
        /// Asset to remove.
        asset_id: AssetId,
    },
    /// Add a clip to a specific track.
    AddClip {
        /// Target track ID.
        track_id: TrackId,
        /// Clip to insert.
        clip: Clip,
    },
    /// Move a clip to a new start frame and optionally a different track.
    MoveClip {
        /// Clip to move.
        clip_id: ClipId,
        /// Destination track ID (`None` keeps the current track).
        target_track_id: Option<TrackId>,
        /// New start frame on the timeline.
        start_frame: u64,
    },
    /// Trim a clip's timeline start, duration, and optional source in-point.
    TrimClip {
        /// Clip to trim.
        clip_id: ClipId,
        /// New start frame on the timeline.
        start_frame: u64,
        /// New duration in frames (must be >= 1).
        duration_frames: u64,
        /// Optional new source in-frame (applies to `ClipSource::Media`).
        source_in_frame: Option<u64>,
    },
    /// Split a clip into two consecutive clips at `at_frame`.
    SplitClip {
        /// Clip to split.
        clip_id: ClipId,
        /// Timeline frame at which to split (must lie strictly inside the clip).
        at_frame: u64,
    },
    /// Delete a clip from its track.
    DeleteClip {
        /// Clip to remove.
        clip_id: ClipId,
    },
    /// Link multiple clips into a shared group so they move and delete together.
    GroupClips {
        /// Clips to link together.
        clip_ids: Vec<ClipId>,
    },
    /// Remove group linkage from the given clips.
    UngroupClips {
        /// Clips to unlink.
        clip_ids: Vec<ClipId>,
    },
    /// Add a named marker at a timeline frame.
    AddMarker {
        /// Frame position.
        frame: u64,
        /// Marker label.
        label: String,
        /// Marker RGBA color.
        color: [f32; 4],
    },
    /// Remove a timeline marker by ID.
    RemoveMarker {
        /// Marker ID.
        marker_id: MarkerId,
    },
    /// Replace a clip's 2-D spatial transform and opacity.
    UpdateClipTransform {
        /// Target clip.
        clip_id: ClipId,
        /// New transform.
        transform: Transform2D,
    },
    /// Replace a clip's color grading parameters.
    UpdateClipColor {
        /// Target clip.
        clip_id: ClipId,
        /// New color grade.
        color: ColorGrade,
    },
    /// Replace a clip's GPU shader effects (crop, rounded mask, blur, mosaic, chroma key).
    UpdateClipEffects {
        /// Target clip.
        clip_id: ClipId,
        /// New GPU shader effects.
        effects: ClipEffects,
    },
    /// Replace a clip's video fade-in / fade-out envelope.
    UpdateClipVideoFade {
        /// Target clip.
        clip_id: ClipId,
        /// New fade envelope.
        fade: FadeEnvelope,
    },
    /// Replace a clip's audio parameters.
    UpdateClipAudio {
        /// Target clip.
        clip_id: ClipId,
        /// New audio parameters.
        audio: AudioParams,
    },
    /// Replace a text clip's overlay configuration.
    UpdateClipText {
        /// Target clip (must have `ClipSource::Text`).
        clip_id: ClipId,
        /// New text overlay settings.
        text: TextOverlay,
    },
    /// Replace a clip's keyframe animation tracks.
    UpdateClipAnimation {
        /// Target clip.
        clip_id: ClipId,
        /// New keyframe animation.
        animation: ClipAnimation,
    },
    /// Replace a clip's entry transition.
    UpdateClipTransition {
        /// Target clip.
        clip_id: ClipId,
        /// New entry transition (`None` clears transition).
        transition_in: Option<Transition>,
    },
    /// Change a clip's playback speed (`0.0` = freeze frame, `0.25..=8.0` = slow/fast).
    UpdateClipSpeed {
        /// Target clip.
        clip_id: ClipId,
        /// New speed multiplier.
        speed: f32,
        /// When `true` and both old/new speeds are > 0, adjusts `duration_frames` inversely.
        adjust_duration: bool,
    },
    /// Insert a freeze-frame segment at `at_frame` inside `clip_id`, shifting the tail right by `hold_frames`.
    FreezeFrame {
        /// Target clip to freeze.
        clip_id: ClipId,
        /// Timeline frame at which to freeze.
        at_frame: u64,
        /// Duration of the frozen hold in frames.
        hold_frames: u64,
    },
    /// Update a standing-character portrait clip's expression, parts, or blink settings.
    UpdatePortraitExpression {
        /// Target clip (must have `ClipSource::Portrait`).
        clip_id: ClipId,
        /// Optional replacement expression.
        expression: Option<PortraitExpression>,
        /// Optional blink enabled toggle.
        blink_enabled: Option<bool>,
        /// Optional average seconds between blinks.
        blink_interval_secs: Option<f32>,
    },
    /// Cut a timeline range `[start_frame, end_frame)` across tracks, optionally rippling later clips left.
    CutRange {
        /// Inclusive start frame of the cut.
        start_frame: u64,
        /// Exclusive end frame of the cut.
        end_frame: u64,
        /// When `true`, shifts subsequent clips left to close the gap.
        ripple: bool,
        /// Optional subset of tracks (`None` applies to all unlocked tracks).
        track_ids: Option<Vec<TrackId>>,
    },
    /// Insert multiple clips onto a track as a single Undo step (used for batch subtitles).
    AddBatchClips {
        /// Target track ID.
        track_id: TrackId,
        /// Clips to insert.
        clips: Vec<Clip>,
    },
    /// Add or update a YMM-style character profile.
    UpsertCharacter {
        /// Character definition.
        character: Character,
    },
    /// Remove a character profile.
    RemoveCharacter {
        /// Target character ID.
        character_id: CharacterId,
    },
    /// Update the VOICEVOX Engine URL stored in the project.
    SetVoicevoxUrl {
        /// New base URL (e.g., `"http://127.0.0.1:50021"`).
        url: String,
    },
    /// Atomically place a synthesized dialogue line (voice asset/clip + subtitle clip + optional portrait) as one Undo step.
    PlaceDialogueLine(Box<PlaceDialoguePayload>),
}

/// Boxed payload for [`EditCommand::PlaceDialogueLine`] to keep [`EditCommand`] compact.
#[derive(Debug, Clone)]
pub struct PlaceDialoguePayload {
    /// Synthesized WAV media asset.
    pub voice_asset: MediaAsset,
    /// Target audio track ID.
    pub voice_track_id: TrackId,
    /// Audio clip for the voice.
    pub voice_clip: Clip,
    /// Target subtitle video track ID.
    pub subtitle_track_id: TrackId,
    /// Text overlay clip for the subtitle.
    pub subtitle_clip: Clip,
    /// Optional portrait image asset to register if not already present.
    pub portrait_asset: Option<MediaAsset>,
    /// Optional video track ID for the standing portrait.
    pub portrait_track_id: Option<TrackId>,
    /// Optional standing portrait clip.
    pub portrait_clip: Option<Clip>,
}

impl EditCommand {
    /// Short human-readable label recorded in the Undo stack.
    pub fn label(&self) -> &'static str {
        match self {
            Self::RenameProject { .. } => "Rename project",
            Self::SetCanvas { .. } => "Change canvas settings",
            Self::AddTrack { .. } => "Add track",
            Self::RemoveTrack { .. } => "Remove track",
            Self::SetTrackFlags { .. } => "Update track flags",
            Self::SetTrackDucking { .. } => "Configure track ducking",
            Self::ImportAsset { .. } => "Import media",
            Self::RemoveAsset { .. } => "Remove media",
            Self::AddClip { .. } => "Add clip",
            Self::MoveClip { .. } => "Move clip",
            Self::TrimClip { .. } => "Trim clip",
            Self::SplitClip { .. } => "Split clip",
            Self::DeleteClip { .. } => "Delete clip",
            Self::GroupClips { .. } => "Group clips",
            Self::UngroupClips { .. } => "Ungroup clips",
            Self::AddMarker { .. } => "Add marker",
            Self::RemoveMarker { .. } => "Remove marker",
            Self::UpdateClipTransform { .. } => "Update transform",
            Self::UpdateClipColor { .. } => "Update color",
            Self::UpdateClipEffects { .. } => "Update clip effects",
            Self::UpdateClipVideoFade { .. } => "Update fade",
            Self::UpdateClipAudio { .. } => "Update audio",
            Self::UpdateClipText { .. } => "Update text overlay",
            Self::UpdateClipAnimation { .. } => "Update clip animation",
            Self::UpdateClipTransition { .. } => "Update clip transition",
            Self::UpdateClipSpeed { .. } => "Change clip speed",
            Self::FreezeFrame { .. } => "Insert freeze frame",
            Self::UpdatePortraitExpression { .. } => "Update portrait expression",
            Self::CutRange { .. } => "Cut timeline range",
            Self::AddBatchClips { .. } => "Add clips",
            Self::UpsertCharacter { .. } => "Update character",
            Self::RemoveCharacter { .. } => "Remove character",
            Self::SetVoicevoxUrl { .. } => "Set VOICEVOX URL",
            Self::PlaceDialogueLine { .. } => "Add dialogue line",
        }
    }
}

/// Identifiers created or affected by applying an [`EditCommand`].
#[derive(Debug, Clone, Default)]
pub struct CommandOutcome {
    /// Created track ID, if any.
    pub track_id: Option<TrackId>,
    /// Created asset ID, if any.
    pub asset_id: Option<AssetId>,
    /// Primary affected or created clip ID, if any.
    pub clip_id: Option<ClipId>,
    /// Secondary clip ID created by a split operation, if any.
    pub secondary_clip_id: Option<ClipId>,
}
