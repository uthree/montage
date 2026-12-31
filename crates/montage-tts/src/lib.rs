//! UI-independent TTS backend (VOICEVOX Engine HTTP API) for YMM-style narration and dialogue.

use std::io::Cursor;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Default local VOICEVOX Engine endpoint URL (matching Auris Studio).
pub const DEFAULT_VOICEVOX_URL: &str = "http://127.0.0.1:50021";

/// Errors returned by TTS synthesis or speaker discovery.
#[derive(Debug, Error)]
pub enum TtsError {
    /// Could not connect to or receive a valid response from the TTS server.
    #[error("VOICEVOX request failed ({url}): {message}")]
    Http {
        /// Request URL.
        url: String,
        /// Diagnostic detail.
        message: String,
    },
    /// Invalid URL or response payload.
    #[error("TTS protocol error: {0}")]
    Protocol(String),
    /// Invalid or unreadable WAV payload returned by the engine.
    #[error("WAV decode error: {0}")]
    Wav(String),
}

/// One style variant exposed by a VOICEVOX speaker (e.g., "ノーマル", "あまあま").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsStyle {
    /// Style display name.
    pub name: String,
    /// Numeric speaker/style ID passed to `/audio_query` and `/synthesis`.
    pub id: u32,
}

/// A speaker returned by VOICEVOX Engine `/speakers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsSpeaker {
    /// Character name (e.g., "ずんだもん").
    pub name: String,
    /// Available voice styles.
    pub styles: Vec<TtsStyle>,
}

/// Prosody and volume overrides applied to a VOICEVOX `audio_query`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TtsParams {
    /// Speech rate multiplier (`1.0` = normal).
    pub speed_scale: f32,
    /// Pitch shift (`0.0` = neutral).
    pub pitch_scale: f32,
    /// Intonation strength (`1.0` = normal).
    pub intonation_scale: f32,
    /// Output volume scale (`1.0` = normal).
    pub volume_scale: f32,
}

impl Default for TtsParams {
    fn default() -> Self {
        Self {
            speed_scale: 1.0,
            pitch_scale: 0.0,
            intonation_scale: 1.0,
            volume_scale: 1.0,
        }
    }
}

/// One timed vowel span extracted from a VOICEVOX `audio_query` response.
#[derive(Debug, Clone, PartialEq)]
pub struct MoraTiming {
    /// Span start time in seconds (scaled by `speedScale`).
    pub start_secs: f64,
    /// Span end time in seconds (scaled by `speedScale`).
    pub end_secs: f64,
    /// VOICEVOX vowel token (`"a"`, `"i"`, `"u"`, `"e"`, `"o"`, `"N"`, or `"pau"`).
    pub vowel: String,
}

/// Synthesized WAV output and measured timing metadata.
#[derive(Debug, Clone)]
pub struct SynthesizedSpeech {
    /// Raw WAV file bytes.
    pub wav_bytes: Vec<u8>,
    /// Exact audio duration in seconds.
    pub duration_secs: f64,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Channel count.
    pub channels: u16,
    /// Timed vowel/mora spans for frame-accurate lip-sync.
    pub lip_sync: Vec<MoraTiming>,
}

/// Pluggable TTS backend trait (currently implemented by [`VoicevoxClient`]).
pub trait TtsBackend {
    /// Lists available speakers and their style IDs.
    fn list_speakers(&self) -> Result<Vec<TtsSpeaker>, TtsError>;

    /// Synthesizes `text` using `speaker_id` and `params` into a WAV payload.
    fn synthesize(
        &self,
        text: &str,
        speaker_id: u32,
        params: &TtsParams,
    ) -> Result<SynthesizedSpeech, TtsError>;
}

/// HTTP client talking to a locally running VOICEVOX Engine (`http://127.0.0.1:50021`).
#[derive(Debug, Clone)]
pub struct VoicevoxClient {
    base_url: String,
}

impl Default for VoicevoxClient {
    fn default() -> Self {
        Self::new(DEFAULT_VOICEVOX_URL)
    }
}

impl VoicevoxClient {
    /// Creates a client targeting `base_url` (trailing slash is normalized).
    pub fn new(base_url: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        Self { base_url }
    }

    /// Returns the configured VOICEVOX Engine base URL.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Queries `GET /version` to verify connectivity.
    pub fn version(&self) -> Result<String, TtsError> {
        let url = format!("{}/version", self.base_url);
        let mut resp = ureq::get(&url).call().map_err(|e| TtsError::Http {
            url: url.clone(),
            message: e.to_string(),
        })?;
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| TtsError::Protocol(e.to_string()))?;
        Ok(text.trim().trim_matches('"').to_string())
    }
}

impl TtsBackend for VoicevoxClient {
    fn list_speakers(&self) -> Result<Vec<TtsSpeaker>, TtsError> {
        let url = format!("{}/speakers", self.base_url);
        let mut resp = ureq::get(&url).call().map_err(|e| TtsError::Http {
            url: url.clone(),
            message: e.to_string(),
        })?;
        let speakers: Vec<TtsSpeaker> = resp
            .body_mut()
            .read_json()
            .map_err(|e| TtsError::Protocol(e.to_string()))?;
        Ok(speakers)
    }

    fn synthesize(
        &self,
        text: &str,
        speaker_id: u32,
        params: &TtsParams,
    ) -> Result<SynthesizedSpeech, TtsError> {
        if text.trim().is_empty() {
            return Err(TtsError::Protocol("dialogue text cannot be empty".into()));
        }

        // 1. POST /audio_query?text=...&speaker=...
        let mut query_url = url::Url::parse(&format!("{}/audio_query", self.base_url))
            .map_err(|e| TtsError::Protocol(e.to_string()))?;
        query_url
            .query_pairs_mut()
            .append_pair("text", text)
            .append_pair("speaker", &speaker_id.to_string());

        let mut query_resp =
            ureq::post(query_url.as_str())
                .send_empty()
                .map_err(|e| TtsError::Http {
                    url: query_url.to_string(),
                    message: e.to_string(),
                })?;

        let mut audio_query: Value = query_resp
            .body_mut()
            .read_json()
            .map_err(|e| TtsError::Protocol(e.to_string()))?;

        if let Some(obj) = audio_query.as_object_mut() {
            obj.insert(
                "speedScale".into(),
                Value::from(f64::from(params.speed_scale)),
            );
            obj.insert(
                "pitchScale".into(),
                Value::from(f64::from(params.pitch_scale)),
            );
            obj.insert(
                "intonationScale".into(),
                Value::from(f64::from(params.intonation_scale)),
            );
            obj.insert(
                "volumeScale".into(),
                Value::from(f64::from(params.volume_scale)),
            );
        }

        let lip_sync = extract_lip_sync_from_query(&audio_query);

        // 2. POST /synthesis?speaker=...
        let synth_url = format!("{}/synthesis?speaker={speaker_id}", self.base_url);
        let mut synth_resp = ureq::post(&synth_url)
            .send_json(&audio_query)
            .map_err(|e| TtsError::Http {
                url: synth_url.clone(),
                message: e.to_string(),
            })?;

        let wav_bytes = synth_resp
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_vec()
            .map_err(|e| TtsError::Protocol(e.to_string()))?;

        let mut speech = measure_wav(wav_bytes)?;
        speech.lip_sync = lip_sync;
        Ok(speech)
    }
}

/// Extracts timed vowel spans from a VOICEVOX `/audio_query` JSON payload, accounting for `speedScale`.
pub fn extract_lip_sync_from_query(query: &Value) -> Vec<MoraTiming> {
    let speed = query
        .get("speedScale")
        .and_then(Value::as_f64)
        .filter(|s| *s > 0.0)
        .unwrap_or(1.0);
    let mut cursor = query
        .get("prePhonemeLength")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        / speed;

    let mut out = Vec::new();
    let Some(phrases) = query.get("accent_phrases").and_then(Value::as_array) else {
        return out;
    };

    for phrase in phrases {
        if let Some(moras) = phrase.get("moras").and_then(Value::as_array) {
            for mora in moras {
                let cons = mora
                    .get("consonant_length")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
                    / speed;
                let vow_len = mora
                    .get("vowel_length")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
                    / speed;
                let vowel = mora
                    .get("vowel")
                    .and_then(Value::as_str)
                    .unwrap_or("pau")
                    .to_string();
                let start = cursor + cons;
                let end = start + vow_len;
                if vow_len > 0.0 {
                    out.push(MoraTiming {
                        start_secs: start,
                        end_secs: end,
                        vowel,
                    });
                }
                cursor = end;
            }
        }
        if let Some(pause) = phrase.get("pause_mora").and_then(Value::as_object) {
            let pause_len = pause
                .get("vowel_length")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                / speed;
            cursor += pause_len;
        }
    }

    out
}

/// Parses a WAV buffer to determine its exact duration, sample rate, and channel count.
pub fn measure_wav(wav_bytes: Vec<u8>) -> Result<SynthesizedSpeech, TtsError> {
    let reader =
        hound::WavReader::new(Cursor::new(&wav_bytes)).map_err(|e| TtsError::Wav(e.to_string()))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1);
    let sample_rate = spec.sample_rate.max(1);
    let total_samples = reader.len();
    let frames = total_samples / u32::from(channels);
    let duration_secs = f64::from(frames) / f64::from(sample_rate);
    Ok(SynthesizedSpeech {
        wav_bytes,
        duration_secs,
        sample_rate,
        channels,
        lip_sync: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_generated_wav_duration() {
        let mut buf = Cursor::new(Vec::new());
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 24_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::new(&mut buf, spec).unwrap();
            for _ in 0..12_000 {
                writer.write_sample(0i16).unwrap();
            }
            writer.finalize().unwrap();
        }
        let res = measure_wav(buf.into_inner()).unwrap();
        assert_eq!(res.sample_rate, 24_000);
        assert_eq!(res.channels, 1);
        assert!((res.duration_secs - 0.5).abs() < 1e-6);
    }
}
