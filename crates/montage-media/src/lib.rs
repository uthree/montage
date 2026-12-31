//! System ffmpeg/ffprobe discovery, media probing, frame decoding, and video encoding.

pub mod decode;
pub mod error;
pub mod ffmpeg;
pub mod probe;

pub use decode::{DecodedFrame, FfmpegDecoder, FfmpegStreamDecoder, MediaDecoder};
pub use error::MediaError;
pub use ffmpeg::{
    ExportFormat, ExportQuality, FfmpegEncoder, FfmpegPaths, VideoCodec, VideoEncoder,
    detect_all_encoders, detect_encoders, detect_encoders_for_codec, discover_ffmpeg,
    install_command, install_page,
};
pub use probe::probe_media;
