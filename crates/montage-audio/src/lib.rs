//! Offline audio mixdown and realtime `cpal` preview playback for Montage.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use montage_core::{AssetId, ClipSource, Project, frames_to_secs};
use thiserror::Error;

/// Errors returned by `montage-audio`.
#[derive(Debug, Error)]
pub enum AudioError {
    /// Failed to write a WAV mixdown file.
    #[error("WAV output error: {0}")]
    Wav(#[from] hound::Error),
    /// Realtime audio output device error.
    #[error("audio playback error: {0}")]
    Playback(String),
}

/// Mixes all audible clips in `project` into a stereo interleaved `f32` buffer at `sample_rate`.
pub fn mix_project_audio(
    project: &Project,
    pcm_assets: &HashMap<AssetId, Vec<f32>>,
    sample_rate: u32,
) -> Vec<f32> {
    let total_frames = project.duration_frames();
    if total_frames == 0 {
        return Vec::new();
    }

    let fps = project.canvas.fps;
    let total_secs = frames_to_secs(total_frames, fps);
    let total_samples_per_ch = (total_secs * f64::from(sample_rate)).ceil() as usize;
    let mut mix = vec![0.0_f32; total_samples_per_ch * 2];

    for track in &project.tracks {
        if track.muted {
            continue;
        }
        for clip in &track.clips {
            if clip.audio.muted || clip.audio.volume <= 0.0 {
                continue;
            }
            let ClipSource::Media {
                asset_id,
                source_in_frame,
            } = &clip.source
            else {
                continue;
            };
            let Some(src_pcm) = pcm_assets.get(asset_id) else {
                continue;
            };

            let dst_start =
                (frames_to_secs(clip.start_frame, fps) * f64::from(sample_rate)).round() as usize;
            let src_start =
                (frames_to_secs(*source_in_frame, fps) * f64::from(sample_rate)).round() as usize;
            let clip_samples = (frames_to_secs(clip.duration_frames, fps) * f64::from(sample_rate))
                .round() as usize;

            let fade_in_samples = (frames_to_secs(clip.audio.fade.fade_in_frames, fps)
                * f64::from(sample_rate))
            .round() as usize;
            let fade_out_samples = (frames_to_secs(clip.audio.fade.fade_out_frames, fps)
                * f64::from(sample_rate))
            .round() as usize;

            let src_frames_avail = src_pcm.len() / 2;
            for i in 0..clip_samples {
                let dst_f = dst_start + i;
                let src_f = src_start + i;
                if dst_f >= total_samples_per_ch || src_f >= src_frames_avail {
                    break;
                }
                let mut env = clip.audio.volume;
                if fade_in_samples > 0 && i < fade_in_samples {
                    env *= i as f32 / fade_in_samples as f32;
                }
                if fade_out_samples > 0 {
                    let rem = clip_samples.saturating_sub(i);
                    if rem <= fade_out_samples {
                        env *= rem.saturating_sub(1) as f32 / fade_out_samples as f32;
                    }
                }
                mix[dst_f * 2] += src_pcm[src_f * 2] * env;
                mix[dst_f * 2 + 1] += src_pcm[src_f * 2 + 1] * env;
            }
        }
    }

    for sample in &mut mix {
        *sample = sample.clamp(-1.0, 1.0);
    }
    mix
}

/// Writes a stereo interleaved `f32` PCM buffer to a 16-bit PCM WAV file for `ffmpeg` muxing.
pub fn write_wav(path: &Path, stereo_samples: &[f32], sample_rate: u32) -> Result<(), AudioError> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for &s in stereo_samples {
        let clamped = s.clamp(-1.0, 1.0);
        writer.write_sample((clamped * f32::from(i16::MAX)) as i16)?;
    }
    writer.finalize()?;
    Ok(())
}

/// Lightweight `cpal` stereo audio player for timeline preview playback.
pub struct AudioPreviewPlayer {
    _stream: cpal::Stream,
    playing: Arc<AtomicBool>,
    cursor: Arc<AtomicUsize>,
    buffer: Arc<parking_lot_compat::RwLock<Vec<f32>>>,
}

mod parking_lot_compat {
    pub use std::sync::RwLock;
}

impl AudioPreviewPlayer {
    /// Opens the default audio output stream at `sample_rate` (falling back to device default).
    pub fn new() -> Result<(Self, u32), AudioError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| AudioError::Playback("no default audio output device".into()))?;
        let config = device
            .default_output_config()
            .map_err(|e| AudioError::Playback(e.to_string()))?;
        let sample_rate = config.sample_rate().0;
        let channels = config.channels() as usize;

        let playing = Arc::new(AtomicBool::new(false));
        let cursor = Arc::new(AtomicUsize::new(0));
        let buffer: Arc<parking_lot_compat::RwLock<Vec<f32>>> =
            Arc::new(parking_lot_compat::RwLock::new(Vec::new()));

        let playing_c = Arc::clone(&playing);
        let cursor_c = Arc::clone(&cursor);
        let buffer_c = Arc::clone(&buffer);

        let stream = device
            .build_output_stream(
                &config.into(),
                move |data: &mut [f32], _| {
                    if !playing_c.load(Ordering::Relaxed) {
                        data.fill(0.0);
                        return;
                    }
                    let Ok(guard) = buffer_c.try_read() else {
                        data.fill(0.0);
                        return;
                    };
                    let total_stereo_frames = guard.len() / 2;
                    let mut pos = cursor_c.load(Ordering::Relaxed);
                    for frame in data.chunks_mut(channels.max(1)) {
                        if pos < total_stereo_frames {
                            let l = guard[pos * 2];
                            let r = guard[pos * 2 + 1];
                            for (ch, sample) in frame.iter_mut().enumerate() {
                                *sample = if ch == 0 { l } else { r };
                            }
                            pos += 1;
                        } else {
                            frame.fill(0.0);
                        }
                    }
                    cursor_c.store(pos, Ordering::Relaxed);
                },
                |err| log::warn!("audio stream error: {err}"),
                None,
            )
            .map_err(|e| AudioError::Playback(e.to_string()))?;

        stream
            .play()
            .map_err(|e| AudioError::Playback(e.to_string()))?;

        Ok((
            Self {
                _stream: stream,
                playing,
                cursor,
                buffer,
            },
            sample_rate,
        ))
    }

    /// Replaces the buffered stereo PCM data.
    pub fn set_buffer(&self, stereo_pcm: Vec<f32>) {
        if let Ok(mut guard) = self.buffer.write() {
            *guard = stereo_pcm;
        }
    }

    /// Seeks to `sample_frame` (stereo frame index) and starts playback.
    pub fn play_from(&self, sample_frame: usize) {
        self.cursor.store(sample_frame, Ordering::Relaxed);
        self.playing.store(true, Ordering::Relaxed);
    }

    /// Pauses playback.
    pub fn pause(&self) {
        self.playing.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use montage_core::{
        AudioParams, Clip, ClipId, ColorGrade, FadeEnvelope, MediaAsset, MediaKind, Transform2D,
    };
    use std::path::PathBuf;

    #[test]
    fn mixes_single_audio_clip_with_gain() {
        let mut project = Project::new("AudioTest");
        let asset_id = AssetId::new();
        project.assets.push(MediaAsset {
            id: asset_id.clone(),
            name: "tone".into(),
            path: PathBuf::from("tone.wav"),
            kind: MediaKind::Audio,
            width: None,
            height: None,
            fps: None,
            duration_secs: 1.0,
            has_audio: true,
            sample_rate: Some(48_000),
            channels: Some(2),
        });
        let a1 = project.tracks[2].id.clone();
        project.track_mut(&a1).unwrap().clips.push(Clip {
            id: ClipId::new(),
            name: "tone".into(),
            source: ClipSource::Media {
                asset_id: asset_id.clone(),
                source_in_frame: 0,
            },
            start_frame: 0,
            duration_frames: 15, // 0.5s at 30fps
            transform: Transform2D::default(),
            color: ColorGrade::default(),
            video_fade: FadeEnvelope::default(),
            audio: AudioParams {
                volume: 0.5,
                ..AudioParams::default()
            },
        });

        let mut map = HashMap::new();
        map.insert(asset_id, vec![0.8_f32; 48_000 * 2]);

        let mixed = mix_project_audio(&project, &map, 48_000);
        assert_eq!(mixed.len(), 24_000 * 2);
        assert!((mixed[100] - 0.4).abs() < 1e-5);
    }
}
