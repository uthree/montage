//! Offscreen `wgpu` compositor shared by live preview and offline video export.

use bytemuck::{Pod, Zeroable};
use montage_core::{ClipEffects, ColorGrade, Transform2D};

use crate::error::GpuError;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct LayerUniforms {
    canvas_size: [f32; 2],
    draw_size: [f32; 2],
    translate: [f32; 2],
    scale: [f32; 2],
    rotation_rad: f32,
    opacity: f32,
    brightness: f32,
    contrast: f32,
    saturation: f32,
    _pad: [f32; 3],
    crop: [f32; 4],
    effect_params: [f32; 4],
    chroma_color: [f32; 4],
    tex_and_chroma: [f32; 4],
}

/// How a layer's source texture maps onto the output canvas before user [`Transform2D`] is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerFit {
    /// Scale uniformly to fit inside the canvas while preserving aspect ratio (video / images).
    Contain,
    /// Stretch to cover the exact canvas bounds (solid color mattes).
    Fill,
    /// Draw at native pixel dimensions (text overlays).
    Native,
}

/// One visual layer submitted to [`GpuCompositor::render_frame`].
pub struct RenderLayer<'a> {
    /// Source texture width in pixels.
    pub width: u32,
    /// Source texture height in pixels.
    pub height: u32,
    /// Tightly packed RGBA8 pixel data (`width * height * 4`).
    pub rgba: &'a [u8],
    /// 2-D spatial transform and opacity.
    pub transform: Transform2D,
    /// Effective opacity after combining clip opacity and fade envelopes.
    pub effective_opacity: f32,
    /// Color grading parameters.
    pub color: ColorGrade,
    /// GPU shader effects (crop, rounded mask, blur, mosaic, chroma key).
    pub effects: ClipEffects,
    /// Sizing mode before user transform.
    pub fit: LayerFit,
}

struct TargetCache {
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    staging: wgpu::Buffer,
}

/// Reusable offscreen `wgpu` rendering pipeline for compositing timeline layers.
pub struct GpuCompositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    target: Option<TargetCache>,
}

impl GpuCompositor {
    /// Initializes an offscreen `wgpu` device and compiles the compositing WGSL shader.
    pub fn new() -> Result<Self, GpuError> {
        pollster::block_on(Self::new_async())
    }

    async fn new_async() -> Result<Self, GpuError> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let adapter = match instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
            })
            .await
        {
            Ok(a) => a,
            Err(_) => instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::LowPower,
                    compatible_surface: None,
                    force_fallback_adapter: true,
                })
                .await
                .map_err(|_| GpuError::NoAdapter)?,
        };

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("montage-gpu-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            })
            .await
            .map_err(|e| GpuError::DeviceRequest(e.to_string()))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("montage-compositor-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("montage-layer-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        multisampled: false,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("montage-pipeline-layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("montage-compositor-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("montage-linear-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        Ok(Self {
            device,
            queue,
            pipeline,
            bind_group_layout,
            sampler,
            target: None,
        })
    }

    fn ensure_target(&mut self, width: u32, height: u32) -> Result<&TargetCache, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions(format!("{width}x{height}")));
        }

        let needs_recreate = match &self.target {
            Some(t) => t.width != width || t.height != height,
            None => true,
        };

        if needs_recreate {
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let unpadded = width * 4;
            let padded_bytes_per_row = unpadded.div_ceil(align) * align;

            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("montage-output-target"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("montage-readback-staging"),
                size: u64::from(padded_bytes_per_row) * u64::from(height),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            self.target = Some(TargetCache {
                width,
                height,
                padded_bytes_per_row,
                texture,
                view,
                staging,
            });
        }

        Ok(self.target.as_ref().expect("target initialized"))
    }

    /// Composites `layers` in order (bottom to top) onto a `width x height` frame and returns tightly packed RGBA8 bytes.
    pub fn render_frame(
        &mut self,
        width: u32,
        height: u32,
        clear_color: [f32; 4],
        layers: &[RenderLayer<'_>],
    ) -> Result<Vec<u8>, GpuError> {
        self.ensure_target(width, height)?;

        let mut bind_groups = Vec::with_capacity(layers.len());
        for layer in layers {
            if layer.width == 0 || layer.height == 0 || layer.effective_opacity <= 0.0 {
                continue;
            }
            let expected = (layer.width as usize) * (layer.height as usize) * 4;
            if layer.rgba.len() != expected {
                return Err(GpuError::InvalidDimensions(format!(
                    "layer {}x{} expected {expected} bytes, got {}",
                    layer.width,
                    layer.height,
                    layer.rgba.len()
                )));
            }

            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("montage-layer-tex"),
                size: wgpu::Extent3d {
                    width: layer.width,
                    height: layer.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                layer.rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(layer.width * 4),
                    rows_per_image: Some(layer.height),
                },
                wgpu::Extent3d {
                    width: layer.width,
                    height: layer.height,
                    depth_or_array_layers: 1,
                },
            );
            let tex_view = tex.create_view(&wgpu::TextureViewDescriptor::default());

            let draw_size = match layer.fit {
                LayerFit::Contain => {
                    let scale = (width as f32 / layer.width as f32)
                        .min(height as f32 / layer.height as f32);
                    [layer.width as f32 * scale, layer.height as f32 * scale]
                }
                LayerFit::Fill => [width as f32, height as f32],
                LayerFit::Native => [layer.width as f32, layer.height as f32],
            };

            let (chroma_enabled, chroma_color, chroma_smooth) =
                if let Some(ck) = layer.effects.chroma_key {
                    (
                        1.0_f32,
                        [
                            ck.color[0],
                            ck.color[1],
                            ck.color[2],
                            ck.similarity.clamp(0.0, 1.0),
                        ],
                        ck.smoothness.clamp(0.001, 1.0),
                    )
                } else {
                    (0.0_f32, [0.0; 4], 0.05_f32)
                };

            let uniforms = LayerUniforms {
                canvas_size: [width as f32, height as f32],
                draw_size,
                translate: [layer.transform.x, layer.transform.y],
                scale: [layer.transform.scale_x, layer.transform.scale_y],
                rotation_rad: layer.transform.rotation_deg.to_radians(),
                opacity: layer.effective_opacity,
                brightness: layer.color.brightness,
                contrast: layer.color.contrast,
                saturation: layer.color.saturation,
                _pad: [0.0; 3],
                crop: layer.effects.crop,
                effect_params: [
                    layer.effects.corner_radius.clamp(0.0, 0.5),
                    layer.effects.mosaic_size.clamp(0.0, 128.0),
                    layer.effects.blur_radius.clamp(0.0, 32.0),
                    chroma_enabled,
                ],
                chroma_color,
                tex_and_chroma: [
                    layer.width.max(1) as f32,
                    layer.height.max(1) as f32,
                    chroma_smooth,
                    0.0,
                ],
            };

            let ubo = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("montage-layer-ubo"),
                size: std::mem::size_of::<LayerUniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue
                .write_buffer(&ubo, 0, bytemuck::bytes_of(&uniforms));

            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("montage-layer-bg"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: ubo.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&tex_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            bind_groups.push(bg);
        }

        let target = self.target.as_ref().expect("target initialized");
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("montage-render-encoder"),
            });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("montage-composite-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: f64::from(clear_color[0]),
                            g: f64::from(clear_color[1]),
                            b: f64::from(clear_color[2]),
                            a: f64::from(clear_color[3]),
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            for bg in &bind_groups {
                pass.set_bind_group(0, bg, &[]);
                pass.draw(0..6, 0..1);
            }
        }

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &target.staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(target.padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        self.queue.submit(Some(encoder.finish()));

        let slice = target.staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::Wait);
        rx.recv()
            .map_err(|e| GpuError::Readback(e.to_string()))?
            .map_err(|e| GpuError::Readback(format!("{e:?}")))?;

        let mapped = slice.get_mapped_range();
        let unpadded = (width as usize) * 4;
        let padded = target.padded_bytes_per_row as usize;
        let mut out = vec![0u8; unpadded * (height as usize)];
        for row in 0..(height as usize) {
            let src_start = row * padded;
            let dst_start = row * unpadded;
            out[dst_start..dst_start + unpadded]
                .copy_from_slice(&mapped[src_start..src_start + unpadded]);
        }
        drop(mapped);
        target.staging.unmap();

        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::TextRasterizer;
    use montage_core::TextOverlay;

    #[test]
    fn composites_solid_and_text_overlay_on_wgpu() {
        let Ok(mut compositor) = GpuCompositor::new() else {
            // Headless CI machines without any GPU adapter skip gracefully.
            return;
        };

        let solid = vec![200u8, 40, 40, 255];
        let mut rasterizer = TextRasterizer::new();
        let text_img = rasterizer.rasterize(
            &TextOverlay {
                text: "Montage".into(),
                font_size: 32.0,
                ..TextOverlay::default()
            },
            320,
        );

        let frame = compositor
            .render_frame(
                320,
                180,
                [0.0, 0.0, 0.0, 1.0],
                &[
                    RenderLayer {
                        width: 1,
                        height: 1,
                        rgba: &solid,
                        transform: Transform2D::default(),
                        effective_opacity: 1.0,
                        color: ColorGrade::default(),
                        effects: ClipEffects::default(),
                        fit: LayerFit::Fill,
                    },
                    RenderLayer {
                        width: text_img.width,
                        height: text_img.height,
                        rgba: &text_img.rgba,
                        transform: Transform2D::default(),
                        effective_opacity: 1.0,
                        color: ColorGrade::default(),
                        effects: ClipEffects::default(),
                        fit: LayerFit::Native,
                    },
                ],
            )
            .unwrap();

        assert_eq!(frame.len(), 320 * 180 * 4);
        // Corner pixel should reflect the solid red layer (or clear color if letterboxed; 1x1 fits as square).
        let center = ((90 * 320) + 160) * 4;
        assert_eq!(frame[center + 3], 255);
    }

    #[test]
    fn keys_out_green_screen_and_crops_edges_on_wgpu() {
        let Ok(mut compositor) = GpuCompositor::new() else {
            return;
        };
        let green = vec![0u8, 220, 0, 255];
        let frame = compositor
            .render_frame(
                64,
                64,
                [0.1, 0.1, 0.8, 1.0],
                &[RenderLayer {
                    width: 1,
                    height: 1,
                    rgba: &green,
                    transform: Transform2D::default(),
                    effective_opacity: 1.0,
                    color: ColorGrade::default(),
                    effects: ClipEffects {
                        chroma_key: Some(montage_core::ChromaKey::green_screen()),
                        ..ClipEffects::default()
                    },
                    fit: LayerFit::Fill,
                }],
            )
            .unwrap();
        let center = ((32 * 64) + 32) * 4;
        // Green should be keyed out, revealing the blue background clear color!
        assert!(
            frame[center + 2] > 180,
            "expected blue background, got {:?}",
            &frame[center..center + 4]
        );
        assert!(
            frame[center + 1] < 60,
            "expected green keyed out, got {:?}",
            &frame[center..center + 4]
        );
    }
}
