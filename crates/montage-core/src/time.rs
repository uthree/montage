//! Frame-accurate time representation and timecode formatting.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Rational frame rate (`num / den` frames per second).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct FrameRate {
    /// Numerator (e.g., 30, 60, 24000).
    pub num: u32,
    /// Denominator (e.g., 1, 1001).
    pub den: u32,
}

impl FrameRate {
    /// 15 fps frame rate (commonly used for animated GIFs).
    pub const FPS_15: Self = Self { num: 15, den: 1 };
    /// 24 fps cinema frame rate.
    pub const FPS_24: Self = Self { num: 24, den: 1 };
    /// 30 fps standard frame rate.
    pub const FPS_30: Self = Self { num: 30, den: 1 };
    /// 60 fps high frame rate.
    pub const FPS_60: Self = Self { num: 60, den: 1 };

    /// Creates a new rational frame rate, clamping zero values to 1.
    pub fn new(num: u32, den: u32) -> Self {
        Self {
            num: num.max(1),
            den: den.max(1),
        }
    }

    /// Returns the frame rate as a floating-point frames-per-second value.
    pub fn to_f64(self) -> f64 {
        f64::from(self.num) / f64::from(self.den.max(1))
    }

    /// Returns the duration of a single frame in seconds.
    pub fn frame_duration_secs(self) -> f64 {
        f64::from(self.den.max(1)) / f64::from(self.num.max(1))
    }

    /// Returns an `ffmpeg`-compatible rational string such as `"30/1"`.
    pub fn as_ffmpeg_str(self) -> String {
        format!("{}/{}", self.num.max(1), self.den.max(1))
    }
}

impl Default for FrameRate {
    fn default() -> Self {
        Self::FPS_30
    }
}

/// Converts a duration or position in seconds to the nearest frame index.
pub fn secs_to_frames(secs: f64, fps: FrameRate) -> u64 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    (secs * fps.to_f64()).round() as u64
}

/// Converts a frame index or frame count to seconds.
pub fn frames_to_secs(frames: u64, fps: FrameRate) -> f64 {
    frames as f64 * fps.frame_duration_secs()
}

/// Formats a frame index as SMPTE non-drop timecode `HH:MM:SS:FF`.
pub fn format_timecode(frame: u64, fps: FrameRate) -> String {
    let nominal_fps = fps.to_f64().round().max(1.0) as u64;
    let ff = frame % nominal_fps;
    let total_secs = frame / nominal_fps;
    let ss = total_secs % 60;
    let mm = (total_secs / 60) % 60;
    let hh = total_secs / 3600;
    format!("{hh:02}:{mm:02}:{ss:02}:{ff:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_secs_frames() {
        let fps = FrameRate::FPS_30;
        assert_eq!(secs_to_frames(2.5, fps), 75);
        assert!((frames_to_secs(75, fps) - 2.5).abs() < 1e-9);
    }

    #[test]
    fn formats_smpte_timecode() {
        assert_eq!(format_timecode(0, FrameRate::FPS_30), "00:00:00:00");
        assert_eq!(format_timecode(30, FrameRate::FPS_30), "00:00:01:00");
        assert_eq!(
            format_timecode(3661 * 30 + 15, FrameRate::FPS_30),
            "01:01:01:15"
        );
    }
}
