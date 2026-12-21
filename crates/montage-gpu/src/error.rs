//! Error types for the wgpu compositor and text rasterizer.

use thiserror::Error;

/// Errors returned by `montage-gpu`.
#[derive(Debug, Error)]
pub enum GpuError {
    /// No compatible wgpu adapter was found on this machine.
    #[error("no compatible GPU adapter found")]
    NoAdapter,
    /// Failed to request a wgpu logical device.
    #[error("failed to create GPU device: {0}")]
    DeviceRequest(String),
    /// Invalid render target or layer dimensions.
    #[error("invalid render dimensions: {0}")]
    InvalidDimensions(String),
    /// Failed to map the readback staging buffer.
    #[error("GPU readback failed: {0}")]
    Readback(String),
}
