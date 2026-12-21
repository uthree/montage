//! wgpu offscreen video compositor, WGSL effect shaders, and text overlay rasterizer.

pub mod compositor;
pub mod error;
pub mod text;

pub use compositor::{GpuCompositor, LayerFit, RenderLayer};
pub use error::GpuError;
pub use text::{RasterizedText, TextRasterizer};
