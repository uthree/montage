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

/// Mixes all audible clips in `project` into a stereo interleaved `f32` buffer at `sample_rate`,
/// applying track-level automatic sidechain ducking (e.g., BGM ducked by Voice) when configured.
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
    if total_samples_per_ch == 0 {
        return Vec::new();
    }

    // Pass 1: Mix each unmuted track into its own stereo buffer so sidechain ducking can inspect sources.
    let mut track_buffers: Vec<Option<Vec<f32>>> = Vec::with_capacity(project.tracks.len());

    for track in &project.tracks {
        if track.muted {
            track_buffers.push(None);
            continue;
        }
        let mut buf: Option<Vec<f32>> = None;
        for clip in &track.clips {
            if clip.audio.muted || clip.audio.volume <= 0.0 || clip.speed <= 0.001 {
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

            let track_buf = buf.get_or_insert_with(|| vec![0.0_f32; total_samples_per_ch * 2]);
            let src_frames_avail = src_pcm.len() / 2;
            let speed = f64::from(clip.speed.clamp(0.05, 16.0));
            for i in 0..clip_samples {
                let dst_f = dst_start + i;
                let src_pos = src_start as f64 + (i as f64) * speed;
                let src_f = src_pos.floor() as usize;
                if dst_f >= total_samples_per_ch || src_f >= src_frames_avail {
                    break;
                }
                let frac = (src_pos - src_f as f64) as f32;
                let next_f = (src_f + 1).min(src_frames_avail - 1);
                let l = src_pcm[src_f * 2] * (1.0 - frac) + src_pcm[next_f * 2] * frac;
                let r = src_pcm[src_f * 2 + 1] * (1.0 - frac) + src_pcm[next_f * 2 + 1] * frac;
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
                track_buf[dst_f * 2] += l * env;
                track_buf[dst_f * 2 + 1] += r * env;
            }
        }
        track_buffers.push(buf);
    }

    // Pass 2: Apply sidechain auto-ducking to any track with ducking enabled, then sum into final mix.
    let mut mix = vec![0.0_f32; total_samples_per_ch * 2];

    for (idx, track) in project.tracks.iter().enumerate() {
        let Some(ref tbuf) = track_buffers[idx] else {
            continue;
        };
        if let Some(ref duck) = track.ducking
            && duck.enabled
        {
            // Determine sidechain source track indices.
            let source_indices: Vec<usize> = if let Some(ref src_id) = duck.source_track_id {
                project
                    .tracks
                    .iter()
                    .enumerate()
                    .filter(|(i, t)| *i != idx && &t.id == src_id && track_buffers[*i].is_some())
                    .map(|(i, _)| i)
                    .collect()
            } else {
                // Prefer any track whose name contains "voice" (case-insensitive); else all other non-ducked tracks.
                let voice_matches: Vec<usize> = project
                    .tracks
                    .iter()
                    .enumerate()
                    .filter(|(i, t)| {
                        *i != idx
                            && track_buffers[*i].is_some()
                            && t.name.to_ascii_lowercase().contains("voice")
                    })
                    .map(|(i, _)| i)
                    .collect();
                if !voice_matches.is_empty() {
                    voice_matches
                } else {
                    project
                        .tracks
                        .iter()
                        .enumerate()
                        .filter(|(i, t)| {
                            *i != idx
                                && track_buffers[*i].is_some()
                                && !t.ducking.as_ref().is_some_and(|d| d.enabled)
                        })
                        .map(|(i, _)| i)
                        .collect()
                }
            };

            if !source_indices.is_empty() {
                let threshold_lin = 10.0_f32.powf(duck.threshold_db.clamp(-80.0, 0.0) / 20.0);
                let target_gain = 10.0_f32.powf(duck.reduction_db.clamp(-48.0, 0.0) / 20.0);
                let sr_f = sample_rate.max(1) as f32;
                let attack_coeff = (-1.0 / ((duck.attack_ms.max(1.0) / 1000.0) * sr_f)).exp();
                let release_coeff = (-1.0 / ((duck.release_ms.max(5.0) / 1000.0) * sr_f)).exp();

                // Evaluate sidechain peak in 5ms windows for stability, then smooth gain per sample.
                let win = ((sample_rate as f32 * 0.005).round() as usize).max(1);
                let mut gain = 1.0_f32;
                let mut f = 0;
                while f < total_samples_per_ch {
                    let end = (f + win).min(total_samples_per_ch);
                    let mut sc_peak = 0.0_f32;
                    for &si in &source_indices {
                        if let Some(ref sbuf) = track_buffers[si] {
                            for k in f..end {
                                let mag = sbuf[k * 2].abs().max(sbuf[k * 2 + 1].abs());
                                if mag > sc_peak {
                                    sc_peak = mag;
                                }
                            }
                        }
                    }
                    let desired = if sc_peak >= threshold_lin {
                        target_gain
                    } else {
                        1.0
                    };
                    for k in f..end {
                        let coeff = if desired < gain {
                            attack_coeff
                        } else {
                            release_coeff
                        };
                        gain = desired + (gain - desired) * coeff;
                        mix[k * 2] += tbuf[k * 2] * gain;
                        mix[k * 2 + 1] += tbuf[k * 2 + 1] * gain;
                    }
                    f = end;
                }
                continue;
            }
        }

        for (m, &s) in mix.iter_mut().zip(tbuf.iter()) {
            *m += s;
        }
    }

    for sample in &mut mix {
        *sample = sample.clamp(-1.0, 1.0);
    }
    mix
}

/// Computes normalized `0.0..=1.0` waveform peak buckets from stereo interleaved `f32` PCM samples.
pub fn compute_waveform_peaks(stereo_pcm: &[f32], num_bins: usize) -> Vec<f32> {
    if stereo_pcm.is_empty() || num_bins == 0 {
        return Vec::new();
    }
    let total_frames = stereo_pcm.len() / 2;
    if total_frames == 0 {
        return vec![0.0; num_bins];
    }
    let mut peaks = vec![0.0_f32; num_bins];
    for (bin, out) in peaks.iter_mut().enumerate() {
        let start = (bin * total_frames) / num_bins;
        let end = (((bin + 1) * total_frames) / num_bins)
            .max(start + 1)
            .min(total_frames);
        let mut peak = 0.0_f32;
        for f in start..end {
            let v = stereo_pcm[f * 2].abs().max(stereo_pcm[f * 2 + 1].abs());
            if v > peak {
                peak = v;
            }
        }
        *out = peak.clamp(0.0, 1.0);
    }
    peaks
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
            effects: montage_core::ClipEffects::default(),
            animation: montage_core::ClipAnimation::default(),
            transition_in: None,
            speed: 1.0,
            group_id: None,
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

    #[test]
    fn ducks_bgm_track_when_voice_track_is_active() {
        let mut project = Project::new("DuckTest");
        let bgm_asset = AssetId::new();
        let voice_asset = AssetId::new();
        for (id, name) in [(bgm_asset.clone(), "bgm"), (voice_asset.clone(), "voice")] {
            project.assets.push(MediaAsset {
                id,
                name: name.into(),
                path: PathBuf::from(format!("{name}.wav")),
                kind: MediaKind::Audio,
                width: None,
                height: None,
                fps: None,
                duration_secs: 2.0,
                has_audio: true,
                sample_rate: Some(48_000),
                channels: Some(2),
            });
        }

        // BGM on A1 with ducking enabled (-12 dB reduction -> ~0.25x gain)
        let bgm_tid = project.tracks[2].id.clone();
        project.track_mut(&bgm_tid).unwrap().ducking = Some(montage_core::DuckingConfig {
            enabled: true,
            source_track_id: None,
            threshold_db: -24.0,
            reduction_db: -12.0,
            attack_ms: 10.0,
            release_ms: 50.0,
        });
        project.track_mut(&bgm_tid).unwrap().clips.push(Clip {
            id: ClipId::new(),
            name: "bgm".into(),
            source: ClipSource::Media {
                asset_id: bgm_asset.clone(),
                source_in_frame: 0,
            },
            start_frame: 0,
            duration_frames: 60, // 2.0s
            transform: Transform2D::default(),
            color: ColorGrade::default(),
            video_fade: FadeEnvelope::default(),
            effects: montage_core::ClipEffects::default(),
            animation: montage_core::ClipAnimation::default(),
            transition_in: None,
            speed: 1.0,
            group_id: None,
            audio: AudioParams::default(),
        });

        // Voice track active from 0.5s to 1.5s (frames 15..45)
        let mut voice_track = montage_core::Track::new(montage_core::TrackKind::Audio, "Voice");
        voice_track.clips.push(Clip {
            id: ClipId::new(),
            name: "voice".into(),
            source: ClipSource::Media {
                asset_id: voice_asset.clone(),
                source_in_frame: 0,
            },
            start_frame: 15,
            duration_frames: 30,
            transform: Transform2D::default(),
            color: ColorGrade::default(),
            video_fade: FadeEnvelope::default(),
            effects: montage_core::ClipEffects::default(),
            animation: montage_core::ClipAnimation::default(),
            transition_in: None,
            speed: 1.0,
            group_id: None,
            audio: AudioParams::default(),
        });
        project.tracks.push(voice_track);

        let mut map = HashMap::new();
        map.insert(bgm_asset, vec![0.4_f32; 96_000 * 2]);
        map.insert(voice_asset, vec![0.3_f32; 96_000 * 2]);

        let mixed = mix_project_audio(&project, &map, 48_000);
        // At t=0.1s (before voice), BGM should remain at 0.4
        let before = mixed[4_800 * 2];
        assert!(
            (before - 0.4).abs() < 0.02,
            "expected ~0.4 before voice, got {before}"
        );
        // At t=1.0s (during voice), BGM is ducked to ~0.4 * 0.25 = 0.10, plus voice 0.30 = ~0.40 (much lower than unducked 0.70!)
        let during = mixed[48_000 * 2];
        assert!(during < 0.45, "expected ducked sum < 0.45, got {during}");
    }

    #[test]
    fn computes_normalized_waveform_peaks() {
        let mut pcm = vec![0.0_f32; 400 * 2];
        for i in 0..100 {
            pcm[i * 2] = 0.25;
        }
        for i in 200..300 {
            pcm[i * 2 + 1] = -0.9;
        }
        let peaks = compute_waveform_peaks(&pcm, 4);
        assert_eq!(peaks.len(), 4);
        assert!((peaks[0] - 0.25).abs() < 1e-5);
        assert!((peaks[1] - 0.0).abs() < 1e-5);
        assert!((peaks[2] - 0.9).abs() < 1e-5);
    }
}
