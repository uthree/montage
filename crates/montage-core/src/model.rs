//! Project, track, clip, asset, effect, and text overlay data structures.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::time::FrameRate;

/// Current `.montage` JSON project schema version.
pub const PROJECT_SCHEMA_VERSION: u32 = 1;

macro_rules! define_id {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(
            Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            /// Generates a new random UUID-based identifier.
            pub fn new() -> Self {
                Self(Uuid::new_v4().to_string())
            }

            /// Returns the underlying identifier string.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_string())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

define_id!(AssetId, "Unique identifier for an imported media asset.");
define_id!(TrackId, "Unique identifier for a timeline track.");
define_id!(ClipId, "Unique identifier for a clip placed on a track.");
define_id!(
    GroupId,
    "Unique identifier linking multiple clips so they move and delete together."
);
define_id!(MarkerId, "Unique identifier for a named timeline marker.");
define_id!(
    CharacterId,
    "Unique identifier for a YMM-style voice/subtitle character."
);

/// Media category of an imported asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    /// Video file (may also contain an audio stream).
    Video,
    /// Still image (PNG, JPEG, WebP, etc.).
    Image,
    /// Audio-only file (WAV, MP3, AAC, FLAC, etc.).
    Audio,
}

/// An external media file registered in the project's media library.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MediaAsset {
    /// Unique asset identifier.
    pub id: AssetId,
    /// Human-readable display name (defaults to file stem).
    pub name: String,
    /// Path to the media file on disk.
    pub path: PathBuf,
    /// Media category.
    pub kind: MediaKind,
    /// Video or image width in pixels, if applicable.
    pub width: Option<u32>,
    /// Video or image height in pixels, if applicable.
    pub height: Option<u32>,
    /// Native video frame rate, if applicable.
    pub fps: Option<FrameRate>,
    /// Media duration in seconds (still images use a default nominal duration).
    pub duration_secs: f64,
    /// Whether the asset contains an audio stream.
    pub has_audio: bool,
    /// Audio sample rate in Hz, if applicable.
    pub sample_rate: Option<u32>,
    /// Audio channel count, if applicable.
    pub channels: Option<u16>,
}

/// Sequence output geometry and timing configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CanvasSettings {
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Sequence frame rate.
    pub fps: FrameRate,
    /// Sequence audio sample rate in Hz.
    pub sample_rate: u32,
    /// Background clear color as linear/sRGB RGBA in `0.0..=1.0`.
    pub background_color: [f32; 4],
}

impl Default for CanvasSettings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: FrameRate::FPS_30,
            sample_rate: 48_000,
            background_color: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

/// Track category on the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    /// Visual track (video, still image, text overlay, color matte).
    Video,
    /// Audio-only track.
    Audio,
}

/// Horizontal text alignment for text overlays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextAlign {
    /// Align text to the left edge of its box.
    Left,
    /// Center text horizontally.
    #[default]
    Center,
    /// Align text to the right edge of its box.
    Right,
}

/// Text overlay (title / subtitle) configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TextOverlay {
    /// UTF-8 text content (supports multi-line and CJK).
    pub text: String,
    /// Optional font family name; `None` uses the system sans-serif fallback.
    pub font_family: Option<String>,
    /// Font size in logical pixels at the canvas resolution.
    pub font_size: f32,
    /// Text fill color RGBA in `0.0..=1.0`.
    pub color: [f32; 4],
    /// Optional backdrop plate color RGBA behind the text box.
    pub background_color: Option<[f32; 4]>,
    /// Optional outline (stroke / 袋文字) color RGBA in `0.0..=1.0`.
    #[serde(default)]
    pub outline_color: Option<[f32; 4]>,
    /// Outline radius in pixels (`0.0` disables outline).
    #[serde(default)]
    pub outline_width: f32,
    /// Optional drop shadow color RGBA in `0.0..=1.0`.
    #[serde(default)]
    pub shadow_color: Option<[f32; 4]>,
    /// Drop shadow offset `[dx, dy]` in pixels.
    #[serde(default)]
    pub shadow_offset: [f32; 2],
    /// Horizontal alignment.
    pub align: TextAlign,
    /// Line height multiplier (e.g., `1.3`).
    pub line_height: f32,
    /// Optional maximum text box width in pixels (defaults to 85% of canvas width).
    pub box_width: Option<f32>,
}

impl Default for TextOverlay {
    fn default() -> Self {
        Self {
            text: "Title".to_string(),
            font_family: None,
            font_size: 64.0,
            color: [1.0, 1.0, 1.0, 1.0],
            background_color: Some([0.0, 0.0, 0.0, 0.45]),
            outline_color: Some([0.0, 0.0, 0.0, 0.92]),
            outline_width: 4.0,
            shadow_color: Some([0.0, 0.0, 0.0, 0.55]),
            shadow_offset: [3.0, 4.0],
            align: TextAlign::Center,
            line_height: 1.3,
            box_width: None,
        }
    }
}

/// Japanese vowel / mouth shape category used for lip-sync animation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Vowel {
    /// Mouth closed / silent.
    #[default]
    Silence,
    /// Wide open "a" (あ).
    A,
    /// Horizontal "i" (い).
    I,
    /// Rounded narrow "u" (う).
    U,
    /// Mid-open "e" (え).
    E,
    /// Rounded open "o" (お).
    O,
    /// Nasal closed "n" (ん).
    N,
}

impl Vowel {
    /// Parses a VOICEVOX phoneme vowel string (`"a"`, `"i"`, `"u"`, `"e"`, `"o"`, `"N"`, etc.).
    pub fn from_voicevox(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "a" => Self::A,
            "i" => Self::I,
            "u" => Self::U,
            "e" => Self::E,
            "o" => Self::O,
            "n" => Self::N,
            _ => Self::Silence,
        }
    }

    /// Relative mouth openness in `0.0..=1.0` for multi-stage mouth sprites (`00.png`, `00.0.png`, `00.1.png`).
    pub fn openness(self) -> f32 {
        match self {
            Self::Silence | Self::N => 0.0,
            Self::I | Self::U => 0.5,
            Self::E => 0.75,
            Self::A | Self::O => 1.0,
        }
    }
}

/// One timed mouth-shape span extracted from VOICEVOX `audio_query` or audio envelope analysis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LipSyncSpan {
    /// Span start time relative to clip start, in seconds.
    pub start_secs: f64,
    /// Span end time relative to clip start, in seconds.
    pub end_secs: f64,
    /// Target mouth shape.
    pub vowel: Vowel,
    /// Mouth openness in `0.0..=1.0`.
    pub openness: f32,
}

/// Supported standing-character (立ち絵) asset formats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "format", rename_all = "snake_case")]
pub enum PortraitRigKind {
    /// Single static image (PNG / WebP / JPEG).
    StaticImage {
        /// Path to the image file.
        path: PathBuf,
    },
    /// YMM4 "Moving Portrait" (動く立ち絵) part-folder hierarchy (`後/体/顔/眉/目/口/髪/他`).
    YmmFolder {
        /// Root folder containing part subdirectories.
        root_dir: PathBuf,
    },
    /// Layered `.psd` character sheet following PSDTool conventions (`*` exclusive, `!` always-on).
    PsdFile {
        /// Path to the `.psd` file.
        path: PathBuf,
    },
}

/// Facial expression and part selection for a standing-character clip.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PortraitExpression {
    /// Preset or expression label (e.g., `"normal"`, `"happy"`, `"angry"`).
    pub name: String,
    /// Part/group overrides: for YMM4 folders `{ "目": "01", "眉": "02", "口": "00" }`;
    /// for PSD files `{ "目": "にっこり", "眉": "普通" }`.
    #[serde(default)]
    pub parts: BTreeMap<String, String>,
    /// Additional non-exclusive layers to force visible (e.g., `["頬染め", "汗"]` in PSD).
    #[serde(default)]
    pub enable_layers: Vec<String>,
}

/// Dynamic standing-character clip with expression, lip-sync, and automatic blinking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PortraitClip {
    /// Owning character ID.
    pub character_id: CharacterId,
    /// Rig source (YMM4 folder, PSD file, or static image).
    pub rig: PortraitRigKind,
    /// Active facial expression / part overrides.
    pub expression: PortraitExpression,
    /// Timed lip-sync spans relative to the start of this clip.
    #[serde(default)]
    pub lip_sync: Vec<LipSyncSpan>,
    /// Whether automatic blinking is enabled.
    #[serde(default = "default_true")]
    pub blink_enabled: bool,
    /// Average seconds between blinks.
    #[serde(default = "default_blink_interval")]
    pub blink_interval_secs: f32,
}

fn default_true() -> bool {
    true
}

fn default_blink_interval() -> f32 {
    3.5
}

/// What a timeline clip renders or plays.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClipSource {
    /// Reference to an imported video, image, or audio asset.
    Media {
        /// Referenced asset ID.
        asset_id: AssetId,
        /// Start offset within the source media, in sequence frames.
        source_in_frame: u64,
    },
    /// Rasterized text overlay (subtitle, title, caption).
    Text(TextOverlay),
    /// Solid color matte.
    Color {
        /// Fill color RGBA in `0.0..=1.0`.
        rgba: [f32; 4],
    },
    /// Dynamic standing character (YMM4 folder / PSDTool PSD / static image) with lip-sync and blinking.
    Portrait(PortraitClip),
}

/// 2-D spatial transform and opacity for visual clips.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Transform2D {
    /// Horizontal offset from canvas center in pixels.
    pub x: f32,
    /// Vertical offset from canvas center in pixels (positive = down).
    pub y: f32,
    /// Horizontal scale factor (`1.0` = fit/native).
    pub scale_x: f32,
    /// Vertical scale factor (`1.0` = fit/native).
    pub scale_y: f32,
    /// Clockwise rotation in degrees.
    pub rotation_deg: f32,
    /// Clip opacity in `0.0..=1.0`.
    pub opacity: f32,
}

impl Default for Transform2D {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation_deg: 0.0,
            opacity: 1.0,
        }
    }
}

/// Basic color grading parameters applied in the wgpu shader.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ColorGrade {
    /// Additive brightness offset in `-1.0..=1.0` (`0.0` = neutral).
    pub brightness: f32,
    /// Contrast multiplier (`1.0` = neutral).
    pub contrast: f32,
    /// Saturation multiplier (`1.0` = neutral, `0.0` = grayscale).
    pub saturation: f32,
}

impl Default for ColorGrade {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
        }
    }
}

/// Linear fade-in / fade-out envelope measured in frames.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FadeEnvelope {
    /// Number of frames to fade in from `0.0` to `1.0`.
    pub fade_in_frames: u64,
    /// Number of frames to fade out from `1.0` to `0.0`.
    pub fade_out_frames: u64,
}

impl FadeEnvelope {
    /// Evaluates the envelope multiplier in `0.0..=1.0` at `local_frame` within a clip of `duration_frames`.
    pub fn evaluate(&self, local_frame: u64, duration_frames: u64) -> f32 {
        let mut factor = 1.0_f32;
        if self.fade_in_frames > 0 && local_frame < self.fade_in_frames {
            factor *= (local_frame as f32) / (self.fade_in_frames as f32);
        }
        if self.fade_out_frames > 0 && duration_frames > 0 {
            let remaining = duration_frames.saturating_sub(local_frame);
            if remaining <= self.fade_out_frames {
                factor *= (remaining.saturating_sub(1) as f32) / (self.fade_out_frames as f32);
            }
        }
        factor.clamp(0.0, 1.0)
    }
}

/// Audio gain and fade settings for a clip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AudioParams {
    /// Linear gain (`1.0` = unity, `0.0` = silent, up to `2.0` = +6 dB).
    pub volume: f32,
    /// Whether this clip's audio is muted.
    pub muted: bool,
    /// Fade-in / fade-out envelope in frames.
    pub fade: FadeEnvelope,
}

impl Default for AudioParams {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
            fade: FadeEnvelope::default(),
        }
    }
}

/// Easing curve for keyframe interpolation and clip transitions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Easing {
    /// Constant speed interpolation.
    Linear,
    /// Slow start, fast end (cubic).
    EaseIn,
    /// Fast start, smooth settle (cubic).
    #[default]
    EaseOut,
    /// Smooth acceleration and deceleration (cubic).
    EaseInOut,
    /// Playful overshoot bounce settle (great for standing portraits).
    BounceOut,
}

impl Easing {
    /// Applies the easing curve to a normalized progress `t` in `0.0..=1.0`.
    pub fn apply(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::EaseIn => t * t * t,
            Self::EaseOut => {
                let u = 1.0 - t;
                1.0 - u * u * u
            }
            Self::EaseInOut => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    let u = -2.0 * t + 2.0;
                    1.0 - (u * u * u) / 2.0
                }
            }
            Self::BounceOut => {
                let n1 = 7.5625_f32;
                let d1 = 2.75_f32;
                if t < 1.0 / d1 {
                    n1 * t * t
                } else if t < 2.0 / d1 {
                    let u = t - 1.5 / d1;
                    n1 * u * u + 0.75
                } else if t < 2.5 / d1 {
                    let u = t - 2.25 / d1;
                    n1 * u * u + 0.9375
                } else {
                    let u = t - 2.625 / d1;
                    n1 * u * u + 0.984_375
                }
            }
        }
    }
}

/// Single scalar keyframe positioned at a clip-local frame offset.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Keyframe {
    /// Frame offset relative to the clip's `start_frame`.
    pub frame: u64,
    /// Target property value at this frame (offsets for `x`/`y`/`rotation_deg`, multipliers for `scale`/`opacity`).
    pub value: f32,
    /// Easing curve used when interpolating from the previous keyframe into this one.
    #[serde(default)]
    pub easing: Easing,
}

/// Keyframe animation tracks layered on top of a clip's base [`Transform2D`].
///
/// `x`, `y`, and `rotation_deg` keyframes act as additive offsets; `scale_x`, `scale_y`, and `opacity`
/// keyframes act as multipliers (defaulting to `1.0` when empty).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClipAnimation {
    /// Additive X translation offset in canvas pixels.
    #[serde(default)]
    pub x: Vec<Keyframe>,
    /// Additive Y translation offset in canvas pixels.
    #[serde(default)]
    pub y: Vec<Keyframe>,
    /// Multiplicative X scale factor.
    #[serde(default)]
    pub scale_x: Vec<Keyframe>,
    /// Multiplicative Y scale factor.
    #[serde(default)]
    pub scale_y: Vec<Keyframe>,
    /// Additive rotation offset in degrees.
    #[serde(default)]
    pub rotation_deg: Vec<Keyframe>,
    /// Multiplicative opacity factor.
    #[serde(default)]
    pub opacity: Vec<Keyframe>,
}

impl ClipAnimation {
    /// Returns `true` if no keyframe tracks are populated.
    pub fn is_empty(&self) -> bool {
        self.x.is_empty()
            && self.y.is_empty()
            && self.scale_x.is_empty()
            && self.scale_y.is_empty()
            && self.rotation_deg.is_empty()
            && self.opacity.is_empty()
    }

    /// YMM4-style bouncy "ぴょこっ" hop-in animation for standing portraits.
    pub fn bounce_in(duration_frames: u64) -> Self {
        let d = duration_frames.max(4);
        let peak = (d / 3).max(1);
        Self {
            y: vec![
                Keyframe {
                    frame: 0,
                    value: 28.0,
                    easing: Easing::Linear,
                },
                Keyframe {
                    frame: peak,
                    value: -18.0,
                    easing: Easing::EaseOut,
                },
                Keyframe {
                    frame: d,
                    value: 0.0,
                    easing: Easing::BounceOut,
                },
            ],
            ..Self::default()
        }
    }

    /// Smooth upward slide-in + fade-in for captions and overlays.
    pub fn slide_up_in(duration_frames: u64, offset_px: f32) -> Self {
        let d = duration_frames.max(2);
        Self {
            y: vec![
                Keyframe {
                    frame: 0,
                    value: offset_px,
                    easing: Easing::Linear,
                },
                Keyframe {
                    frame: d,
                    value: 0.0,
                    easing: Easing::EaseOut,
                },
            ],
            opacity: vec![
                Keyframe {
                    frame: 0,
                    value: 0.0,
                    easing: Easing::Linear,
                },
                Keyframe {
                    frame: d,
                    value: 1.0,
                    easing: Easing::EaseOut,
                },
            ],
            ..Self::default()
        }
    }

    /// Smooth Ken Burns zoom across the clip duration.
    pub fn zoom_in(duration_frames: u64, start_scale: f32, end_scale: f32) -> Self {
        let d = duration_frames.max(2);
        let track = vec![
            Keyframe {
                frame: 0,
                value: start_scale,
                easing: Easing::Linear,
            },
            Keyframe {
                frame: d,
                value: end_scale,
                easing: Easing::EaseInOut,
            },
        ];
        Self {
            scale_x: track.clone(),
            scale_y: track,
            ..Self::default()
        }
    }

    /// Smooth slide-in from the right edge.
    pub fn slide_left_in(duration_frames: u64, offset_px: f32) -> Self {
        let d = duration_frames.max(2);
        Self {
            x: vec![
                Keyframe {
                    frame: 0,
                    value: offset_px,
                    easing: Easing::Linear,
                },
                Keyframe {
                    frame: d,
                    value: 0.0,
                    easing: Easing::EaseOut,
                },
            ],
            ..Self::default()
        }
    }

    /// Evaluates one sorted keyframe list at clip-local `frame`, returning `default_val` if empty.
    pub fn eval_track(keys: &[Keyframe], frame: u64, default_val: f32) -> f32 {
        if keys.is_empty() {
            return default_val;
        }
        if frame <= keys[0].frame {
            return keys[0].value;
        }
        for pair in keys.windows(2) {
            let a = pair[0];
            let b = pair[1];
            if frame <= b.frame {
                let span = b.frame.saturating_sub(a.frame).max(1) as f32;
                let t = (frame.saturating_sub(a.frame) as f32 / span).clamp(0.0, 1.0);
                let e = b.easing.apply(t);
                return a.value + (b.value - a.value) * e;
            }
        }
        keys[keys.len() - 1].value
    }
}

/// Built-in clip entry transition style.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    /// No transition.
    #[default]
    None,
    /// Opacity cross-dissolve.
    CrossDissolve,
    /// Slide in from the right.
    SlideLeft,
    /// Slide in from the left.
    SlideRight,
    /// Slide in from the bottom.
    SlideUp,
    /// Scale zoom-in with opacity fade.
    ZoomIn,
}

/// Entry transition applied at the start of a clip.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Transition {
    /// Transition visual style.
    pub kind: TransitionKind,
    /// Duration in sequence frames.
    pub duration_frames: u64,
    /// Easing curve.
    #[serde(default)]
    pub easing: Easing,
}

/// Chroma-key (green screen / blue screen) keying parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ChromaKey {
    /// Key RGB color in `0.0..=1.0` (e.g., green `[0.0, 0.85, 0.0]`, blue `[0.0, 0.25, 0.95]`).
    pub color: [f32; 3],
    /// Chroma distance threshold below which pixels become fully transparent (`0.0..=1.0`, typical `0.18`).
    pub similarity: f32,
    /// Feather width above `similarity` for smooth anti-aliased edges (`0.0..=1.0`, typical `0.08`).
    pub smoothness: f32,
}

impl ChromaKey {
    /// Standard green-screen (GB) chroma key preset.
    pub fn green_screen() -> Self {
        Self {
            color: [0.0, 0.85, 0.0],
            similarity: 0.20,
            smoothness: 0.08,
        }
    }

    /// Standard blue-screen (BB) chroma key preset.
    pub fn blue_screen() -> Self {
        Self {
            color: [0.0, 0.25, 0.95],
            similarity: 0.20,
            smoothness: 0.08,
        }
    }
}

/// GPU shader effects applied per clip (crop, rounded mask, blur, mosaic, chroma key).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClipEffects {
    /// Normalized edge crop `[left, top, right, bottom]` in `0.0..=0.49`.
    #[serde(default)]
    pub crop: [f32; 4],
    /// Rounded-rectangle corner radius as a fraction of the shorter cropped edge (`0.0..=0.5`).
    #[serde(default)]
    pub corner_radius: f32,
    /// Mosaic / pixelation block size in source pixels (`0.0` disables mosaic).
    #[serde(default)]
    pub mosaic_size: f32,
    /// Soft blur radius in source pixels (`0.0` disables blur).
    #[serde(default)]
    pub blur_radius: f32,
    /// Optional chroma-key (green/blue screen) transparency filter.
    #[serde(default)]
    pub chroma_key: Option<ChromaKey>,
}

/// A single item placed on a timeline track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Clip {
    /// Unique clip identifier.
    pub id: ClipId,
    /// Human-readable clip label.
    pub name: String,
    /// Media, text overlay, or solid color source.
    pub source: ClipSource,
    /// Start position on the timeline in sequence frames.
    pub start_frame: u64,
    /// Clip length on the timeline in sequence frames (must be >= 1).
    pub duration_frames: u64,
    /// Visual transform and opacity.
    pub transform: Transform2D,
    /// Basic color grading.
    pub color: ColorGrade,
    /// Video fade-in / fade-out envelope (also used for cross-dissolves across overlapping layers).
    pub video_fade: FadeEnvelope,
    /// GPU shader effects (crop, rounded mask, blur, mosaic, chroma key).
    #[serde(default)]
    pub effects: ClipEffects,
    /// Optional keyframe animation layered on top of `transform`.
    #[serde(default)]
    pub animation: ClipAnimation,
    /// Entry transition applied at the start of the clip.
    #[serde(default)]
    pub transition_in: Option<Transition>,
    /// Playback speed multiplier (`1.0` = normal, `2.0` = 2x fast, `0.5` = half speed, `0.0` = freeze frame).
    #[serde(default = "default_speed")]
    pub speed: f32,
    /// Optional link/group identifier; clips sharing a `group_id` move and delete together.
    #[serde(default)]
    pub group_id: Option<GroupId>,
    /// Audio parameters.
    pub audio: AudioParams,
}

fn default_speed() -> f32 {
    1.0
}

impl Clip {
    /// Exclusive end frame on the timeline.
    pub fn end_frame(&self) -> u64 {
        self.start_frame.saturating_add(self.duration_frames)
    }

    /// Returns `true` if `frame` falls within `[start_frame, end_frame)`.
    pub fn contains_frame(&self, frame: u64) -> bool {
        frame >= self.start_frame && frame < self.end_frame()
    }

    /// Evaluates the effective opacity at timeline `frame` (combining transform opacity and video fade).
    pub fn effective_opacity(&self, frame: u64) -> f32 {
        if !self.contains_frame(frame) {
            return 0.0;
        }
        let local = frame - self.start_frame;
        let anim_op = ClipAnimation::eval_track(&self.animation.opacity, local, 1.0);
        (self.transform.opacity * anim_op * self.video_fade.evaluate(local, self.duration_frames))
            .clamp(0.0, 1.0)
    }

    /// Evaluates the full animated transform and effective opacity at timeline `frame`,
    /// combining base `transform`, `animation` keyframes, `transition_in`, and `video_fade`.
    pub fn evaluate_visual(&self, frame: u64, canvas_w: f32, canvas_h: f32) -> (Transform2D, f32) {
        self.evaluate_visual_with_transform(frame, canvas_w, canvas_h, self.transform)
    }

    /// Evaluates the full animated transform and effective opacity at timeline `frame`,
    /// substituting `base_transform` for `self.transform` (used for live interactive preview drags).
    pub fn evaluate_visual_with_transform(
        &self,
        frame: u64,
        canvas_w: f32,
        canvas_h: f32,
        base_transform: Transform2D,
    ) -> (Transform2D, f32) {
        if !self.contains_frame(frame) {
            return (base_transform, 0.0);
        }
        let local = frame - self.start_frame;
        let mut t = base_transform;
        if !self.animation.is_empty() {
            t.x += ClipAnimation::eval_track(&self.animation.x, local, 0.0);
            t.y += ClipAnimation::eval_track(&self.animation.y, local, 0.0);
            t.scale_x *= ClipAnimation::eval_track(&self.animation.scale_x, local, 1.0);
            t.scale_y *= ClipAnimation::eval_track(&self.animation.scale_y, local, 1.0);
            t.rotation_deg += ClipAnimation::eval_track(&self.animation.rotation_deg, local, 0.0);
        }

        let anim_op = ClipAnimation::eval_track(&self.animation.opacity, local, 1.0);
        let mut opacity = (base_transform.opacity
            * anim_op
            * self.video_fade.evaluate(local, self.duration_frames))
        .clamp(0.0, 1.0);

        if let Some(tr) = self.transition_in
            && tr.kind != TransitionKind::None
            && tr.duration_frames > 0
            && local < tr.duration_frames
        {
            let raw = (local as f32 / tr.duration_frames as f32).clamp(0.0, 1.0);
            let p = tr.easing.apply(raw);
            let inv = 1.0 - p;
            match tr.kind {
                TransitionKind::None => {}
                TransitionKind::CrossDissolve => {
                    opacity *= p;
                }
                TransitionKind::SlideLeft => {
                    t.x += canvas_w * inv;
                }
                TransitionKind::SlideRight => {
                    t.x -= canvas_w * inv;
                }
                TransitionKind::SlideUp => {
                    t.y += canvas_h * 0.35 * inv;
                    opacity *= p;
                }
                TransitionKind::ZoomIn => {
                    let s = 0.75 + 0.25 * p;
                    t.scale_x *= s;
                    t.scale_y *= s;
                    opacity *= p;
                }
            }
        }

        (t, opacity.clamp(0.0, 1.0))
    }
}

/// Automatic sidechain ducking configuration for an audio track (e.g., BGM ducked by Voice).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DuckingConfig {
    /// Whether auto-ducking is active on this track.
    pub enabled: bool,
    /// Optional trigger track ID; `None` automatically listens to tracks named `"Voice"` or other audio tracks.
    #[serde(default)]
    pub source_track_id: Option<TrackId>,
    /// Sidechain trigger threshold in dBFS (e.g., `-30.0`).
    #[serde(default = "default_duck_threshold_db")]
    pub threshold_db: f32,
    /// Gain reduction in dB when triggered (e.g., `-12.0`).
    #[serde(default = "default_duck_reduction_db")]
    pub reduction_db: f32,
    /// Attack time in milliseconds (e.g., `40.0`).
    #[serde(default = "default_duck_attack_ms")]
    pub attack_ms: f32,
    /// Release time in milliseconds (e.g., `250.0`).
    #[serde(default = "default_duck_release_ms")]
    pub release_ms: f32,
}

impl Default for DuckingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            source_track_id: None,
            threshold_db: default_duck_threshold_db(),
            reduction_db: default_duck_reduction_db(),
            attack_ms: default_duck_attack_ms(),
            release_ms: default_duck_release_ms(),
        }
    }
}

fn default_duck_threshold_db() -> f32 {
    -30.0
}

fn default_duck_reduction_db() -> f32 {
    -12.0
}

fn default_duck_attack_ms() -> f32 {
    40.0
}

fn default_duck_release_ms() -> f32 {
    250.0
}

/// A timeline track containing clips.
///
/// For video tracks, later tracks in `Project::tracks` composite on top of earlier tracks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Track {
    /// Unique track identifier.
    pub id: TrackId,
    /// Display name (e.g., `"V1"`, `"V2"`, `"A1"`).
    pub name: String,
    /// Video or audio track.
    pub kind: TrackKind,
    /// Whether audio on this track is muted.
    pub muted: bool,
    /// Whether visuals on this track are hidden.
    pub hidden: bool,
    /// Whether editing operations on this track are locked.
    pub locked: bool,
    /// Optional automatic sidechain ducking (typically used on BGM audio tracks).
    #[serde(default)]
    pub ducking: Option<DuckingConfig>,
    /// Clips belonging to this track.
    pub clips: Vec<Clip>,
}

impl Track {
    /// Creates an empty track with the given kind and name.
    pub fn new(kind: TrackKind, name: impl Into<String>) -> Self {
        Self {
            id: TrackId::new(),
            name: name.into(),
            kind,
            muted: false,
            hidden: false,
            locked: false,
            ducking: None,
            clips: Vec::new(),
        }
    }
}

/// Default VOICEVOX Engine URL stored in projects.
pub fn default_voicevox_url() -> String {
    "http://127.0.0.1:50021".to_string()
}

/// YMM-style character profile pairing a VOICEVOX speaker, subtitle styling, and optional standing portrait.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Character {
    /// Unique character identifier.
    pub id: CharacterId,
    /// Display name (e.g., "ずんだもん", "四国めたん").
    pub name: String,
    /// VOICEVOX Engine speaker/style ID.
    pub speaker_id: u32,
    /// Speech rate multiplier (`1.0` = normal).
    pub speed_scale: f32,
    /// Pitch shift (`0.0` = neutral).
    pub pitch_scale: f32,
    /// Intonation strength (`1.0` = normal).
    pub intonation_scale: f32,
    /// Voice volume multiplier (`1.0` = normal).
    pub volume_scale: f32,
    /// Subtitle text color RGBA in `0.0..=1.0`.
    pub subtitle_color: [f32; 4],
    /// Optional subtitle backdrop plate color RGBA.
    pub subtitle_bg_color: Option<[f32; 4]>,
    /// Optional subtitle outline (stroke / 袋文字) color RGBA.
    #[serde(default = "default_subtitle_outline_color")]
    pub subtitle_outline_color: Option<[f32; 4]>,
    /// Subtitle outline thickness in pixels.
    #[serde(default = "default_subtitle_outline_width")]
    pub subtitle_outline_width: f32,
    /// Optional subtitle drop shadow color RGBA.
    #[serde(default = "default_subtitle_shadow_color")]
    pub subtitle_shadow_color: Option<[f32; 4]>,
    /// Subtitle font size in canvas pixels.
    pub font_size: f32,
    /// Optional standing character portrait image path (PNG/WebP with alpha).
    pub portrait_path: Option<PathBuf>,
    /// Optional structured portrait rig (YMM4 part folder, PSDTool `.psd`, or static image).
    #[serde(default)]
    pub portrait_rig: Option<PortraitRigKind>,
    /// Named expression presets for this character (e.g., `"normal"`, `"happy"`, `"angry"`).
    #[serde(default)]
    pub expressions: BTreeMap<String, PortraitExpression>,
    /// Portrait horizontal offset from canvas center in pixels.
    pub portrait_x: f32,
    /// Portrait vertical offset from canvas center in pixels.
    pub portrait_y: f32,
    /// Portrait scale multiplier.
    pub portrait_scale: f32,
}

impl Character {
    /// Creates a starter Zundamon character profile (VOICEVOX style ID 3).
    pub fn zundamon() -> Self {
        Self {
            id: CharacterId::new(),
            name: "ずんだもん".to_string(),
            speaker_id: 3,
            speed_scale: 1.0,
            pitch_scale: 0.0,
            intonation_scale: 1.0,
            volume_scale: 1.0,
            subtitle_color: [1.0, 1.0, 1.0, 1.0],
            subtitle_bg_color: None,
            subtitle_outline_color: Some([0.14, 0.54, 0.22, 1.0]),
            subtitle_outline_width: 6.0,
            subtitle_shadow_color: Some([0.0, 0.0, 0.0, 0.65]),
            font_size: 56.0,
            portrait_path: None,
            portrait_rig: None,
            expressions: BTreeMap::new(),
            portrait_x: 560.0,
            portrait_y: 180.0,
            portrait_scale: 0.7,
        }
    }

    /// Creates a starter Shikoku Metan character profile (VOICEVOX style ID 2).
    pub fn metan() -> Self {
        Self {
            id: CharacterId::new(),
            name: "四国めたん".to_string(),
            speaker_id: 2,
            speed_scale: 1.0,
            pitch_scale: 0.0,
            intonation_scale: 1.0,
            volume_scale: 1.0,
            subtitle_color: [1.0, 1.0, 1.0, 1.0],
            subtitle_bg_color: None,
            subtitle_outline_color: Some([0.74, 0.20, 0.46, 1.0]),
            subtitle_outline_width: 6.0,
            subtitle_shadow_color: Some([0.0, 0.0, 0.0, 0.65]),
            font_size: 56.0,
            portrait_path: None,
            portrait_rig: None,
            expressions: BTreeMap::new(),
            portrait_x: -560.0,
            portrait_y: 180.0,
            portrait_scale: 0.7,
        }
    }
}

fn default_subtitle_outline_color() -> Option<[f32; 4]> {
    Some([0.0, 0.0, 0.0, 0.92])
}

fn default_subtitle_outline_width() -> f32 {
    5.0
}

fn default_subtitle_shadow_color() -> Option<[f32; 4]> {
    Some([0.0, 0.0, 0.0, 0.6])
}

/// A named marker pinned to a specific timeline frame (chapters, cues, cut points).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TimelineMarker {
    /// Unique marker identifier.
    pub id: MarkerId,
    /// Timeline frame position.
    pub frame: u64,
    /// Short display label.
    pub label: String,
    /// RGBA color in `0.0..=1.0`.
    pub color: [f32; 4],
}

/// Root document model serialized to `.montage` files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Project {
    /// File format schema version.
    pub schema_version: u32,
    /// Project display title.
    pub name: String,
    /// Output canvas geometry and frame rate.
    pub canvas: CanvasSettings,
    /// Imported media assets.
    pub assets: Vec<MediaAsset>,
    /// Ordered list of tracks.
    pub tracks: Vec<Track>,
    /// Named timeline markers.
    #[serde(default)]
    pub markers: Vec<TimelineMarker>,
    /// YMM-style voice/subtitle character profiles.
    #[serde(default)]
    pub characters: Vec<Character>,
    /// Configured VOICEVOX Engine base URL.
    #[serde(default = "default_voicevox_url")]
    pub voicevox_url: String,
}

impl Project {
    /// Creates a new project with default 1080p30 settings and starter tracks (`V1`, `V2`, `A1`).
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            schema_version: PROJECT_SCHEMA_VERSION,
            name: name.into(),
            canvas: CanvasSettings::default(),
            assets: Vec::new(),
            tracks: vec![
                Track::new(TrackKind::Video, "V1"),
                Track::new(TrackKind::Video, "V2"),
                Track::new(TrackKind::Audio, "A1"),
            ],
            markers: Vec::new(),
            characters: vec![Character::zundamon(), Character::metan()],
            voicevox_url: default_voicevox_url(),
        }
    }

    /// Looks up a character profile by ID or exact name.
    pub fn find_character(&self, id_or_name: &str) -> Option<&Character> {
        self.characters
            .iter()
            .find(|c| c.id.as_str() == id_or_name || c.name == id_or_name)
    }

    /// Total timeline duration in frames (the furthest clip end frame).
    pub fn duration_frames(&self) -> u64 {
        self.tracks
            .iter()
            .flat_map(|t| t.clips.iter())
            .map(Clip::end_frame)
            .max()
            .unwrap_or(0)
    }

    /// Looks up a media asset by ID.
    pub fn asset(&self, id: &AssetId) -> Option<&MediaAsset> {
        self.assets.iter().find(|a| &a.id == id)
    }

    /// Looks up a track by ID.
    pub fn track(&self, id: &TrackId) -> Option<&Track> {
        self.tracks.iter().find(|t| &t.id == id)
    }

    /// Looks up a mutable track by ID.
    pub fn track_mut(&mut self, id: &TrackId) -> Option<&mut Track> {
        self.tracks.iter_mut().find(|t| &t.id == id)
    }

    /// Looks up a clip and its owning track ID.
    pub fn find_clip(&self, id: &ClipId) -> Option<(&Track, &Clip)> {
        for track in &self.tracks {
            if let Some(clip) = track.clips.iter().find(|c| &c.id == id) {
                return Some((track, clip));
            }
        }
        None
    }

    /// Looks up a mutable clip by ID.
    pub fn find_clip_mut(&mut self, id: &ClipId) -> Option<&mut Clip> {
        for track in &mut self.tracks {
            if let Some(clip) = track.clips.iter_mut().find(|c| &c.id == id) {
                return Some(clip);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_envelope_evaluates_edges() {
        let fade = FadeEnvelope {
            fade_in_frames: 10,
            fade_out_frames: 10,
        };
        assert_eq!(fade.evaluate(0, 100), 0.0);
        assert!((fade.evaluate(5, 100) - 0.5).abs() < 1e-6);
        assert_eq!(fade.evaluate(50, 100), 1.0);
        assert_eq!(fade.evaluate(99, 100), 0.0);
    }

    #[test]
    fn default_project_has_starter_tracks() {
        let p = Project::new("Demo");
        assert_eq!(p.tracks.len(), 3);
        assert_eq!(p.duration_frames(), 0);
    }

    #[test]
    fn evaluates_keyframe_animation_and_entry_transition() {
        let clip = Clip {
            id: ClipId::new(),
            name: "Animated".into(),
            source: ClipSource::Color {
                rgba: [1.0, 0.0, 0.0, 1.0],
            },
            start_frame: 10,
            duration_frames: 60,
            transform: Transform2D::default(),
            color: ColorGrade::default(),
            video_fade: FadeEnvelope::default(),
            effects: ClipEffects::default(),
            animation: ClipAnimation::bounce_in(15),
            transition_in: Some(Transition {
                kind: TransitionKind::CrossDissolve,
                duration_frames: 10,
                easing: Easing::Linear,
            }),
            speed: 1.0,
            group_id: None,
            audio: AudioParams::default(),
        };

        let (t0, op0) = clip.evaluate_visual(10, 1920.0, 1080.0);
        assert!((t0.y - 28.0).abs() < 1e-4);
        assert!((op0 - 0.0).abs() < 1e-4);

        let (t5, op5) = clip.evaluate_visual(15, 1920.0, 1080.0);
        assert!(
            t5.y < 0.0,
            "bounce_in should hop upward at peak, got {}",
            t5.y
        );
        assert!((op5 - 0.5).abs() < 1e-4);

        let (t30, op30) = clip.evaluate_visual(40, 1920.0, 1080.0);
        assert!((t30.y - 0.0).abs() < 1e-4);
        assert!((op30 - 1.0).abs() < 1e-4);
    }
}
