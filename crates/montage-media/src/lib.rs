//! System ffmpeg/ffprobe discovery, media probing, frame decoding, and video encoding.

pub mod decode;
pub mod error;
pub mod ffmpeg;
pub mod probe;

pub use decode::{DecodedFrame, FfmpegDecoder, FfmpegStreamDecoder, MediaDecoder};
pub use error::MediaError;
pub use ffmpeg::{
    FfmpegEncoder, FfmpegPaths, VideoEncoder, detect_encoders, discover_ffmpeg, install_command,
    install_page,
};
pub use probe::probe_media;
