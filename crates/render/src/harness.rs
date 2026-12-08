//! Headless wgpu device, offscreen render target, and PNG snapshot utilities (issue #12, D10).

use std::io::Cursor;
use thiserror::Error;

/// Errors from headless rendering or PNG snapshot encoding/decoding.
#[derive(Debug, Error)]
pub enum RenderError {
    #[error("no suitable wgpu adapter found")]
    NoAdapter,
    #[error("failed to request wgpu device: {0}")]
    Device(String),
    #[error("failed to map readback buffer: {0}")]
    BufferMap(String),
    #[error("PNG encoding error: {0}")]
    PngEncode(String),
    #[error("PNG decoding error: {0}")]
    PngDecode(String),
    #[error("image dimension mismatch: expected {expected_w}x{expected_h}, got {actual_w}x{actual_h}")]
    DimensionMismatch {
        expected_w: u32,
        expected_h: u32,
        actual_w: u32,
        actual_h: u32,
    },
    #[error("RGBA buffer length mismatch: expected {expected} bytes, got {actual} bytes")]
    LengthMismatch { expected: usize, actual: usize },
    #[error("RGBA buffer length {0} is not a whole number of 4-byte pixels")]
    PartialPixel(usize),
    #[error("GPU error: {0}")]
    Gpu(String),
}

/// A headless `wgpu` device + queue suitable for offscreen rendering and CI snapshot tests.
pub struct HeadlessContext {
    pub adapter_info: wgpu::AdapterInfo,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

impl HeadlessContext {
    /// Initialise a headless `wgpu` device, preferring a hardware adapter unless
    /// `QUICKBRICK_FORCE_FALLBACK_ADAPTER=1` is set, and falling back to a software adapter
    /// (such as Mesa lavapipe) automatically.
    pub fn new() -> Result<Self, RenderError> {
        Self::with_power_preference(wgpu::PowerPreference::LowPower)
    }

    /// Initialise a headless `wgpu` device preferring a high-performance discrete GPU adapter
    /// (used by compute-heavy workloads like the offline path tracer).
    pub fn new_high_performance() -> Result<Self, RenderError> {
        Self::with_power_preference(wgpu::PowerPreference::HighPerformance)
    }

    /// Like [`Self::new_high_performance`] / [`Self::new`], but requests the adapter's real
    /// `max_storage_buffer_binding_size` and `max_buffer_size` instead of the WebGPU defaults
    /// (128 MiB / 256 MiB), so compute workloads with large storage buffers (the path tracer's
    /// scene BVH) fit. Every other limit stays at its default. The viewport and snapshot renderers
    /// keep using [`Self::new`], whose device is unchanged.
    pub fn new_compute(power_preference: wgpu::PowerPreference) -> Result<Self, RenderError> {
        Self::create(power_preference, true)
    }

    fn with_power_preference(power_preference: wgpu::PowerPreference) -> Result<Self, RenderError> {
        Self::create(power_preference, false)
    }

    fn create(power_preference: wgpu::PowerPreference, raise_buffer_limits: bool) -> Result<Self, RenderError> {
        let instance = wgpu::Instance::default();
        let prefer_fallback = std::env::var("QUICKBRICK_FORCE_FALLBACK_ADAPTER")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

        let adapter = if prefer_fallback {
            request_adapter(&instance, power_preference, true)
                .or_else(|_| request_adapter(&instance, power_preference, false))?
        } else {
            request_adapter(&instance, power_preference, false)
                .or_else(|_| request_adapter(&instance, power_preference, true))?
        };

        let adapter_info = adapter.get_info();
        let mut descriptor = wgpu::DeviceDescriptor::default();
        if raise_buffer_limits {
            let supported = adapter.limits();
            descriptor.required_limits.max_storage_buffer_binding_size = supported.max_storage_buffer_binding_size;
            descriptor.required_limits.max_buffer_size = supported.max_buffer_size;
        }
        let (device, queue) =
            pollster::block_on(adapter.request_device(&descriptor)).map_err(|e| RenderError::Device(e.to_string()))?;

        Ok(Self {
            adapter_info,
            device,
            queue,
        })
    }
}

fn request_adapter(
    instance: &wgpu::Instance,
    power_preference: wgpu::PowerPreference,
    force_fallback_adapter: bool,
) -> Result<wgpu::Adapter, RenderError> {
    pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference,
        compatible_surface: None,
        force_fallback_adapter,
        apply_limit_buckets: false,
    }))
    .map_err(|_| RenderError::NoAdapter)
}

/// An offscreen `Rgba8Unorm` render target with CPU readback.
pub struct OffscreenTarget {
    pub width: u32,
    pub height: u32,
    pub format: wgpu::TextureFormat,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl OffscreenTarget {
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("quickbrick-offscreen-color"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            width,
            height,
            format,
            texture,
            view,
        }
    }

    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Copy the rendered texture back to CPU memory as tightly-packed RGBA8 bytes.
    pub fn read_rgba(&self, ctx: &HeadlessContext) -> Result<Vec<u8>, RenderError> {
        let bytes_per_pixel = 4u32;
        let unpadded_row = self.width * bytes_per_pixel;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_row = unpadded_row.div_ceil(align) * align;
        let buffer_size = u64::from(padded_row) * u64::from(self.height);

        let readback = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("quickbrick-offscreen-readback"),
            size: buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = ctx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("quickbrick-readback-encoder"),
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        ctx.queue.submit(Some(encoder.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .map_err(|e| RenderError::BufferMap(e.to_string()))?
            .map_err(|e| RenderError::BufferMap(e.to_string()))?;

        let mapped = slice
            .get_mapped_range()
            .map_err(|e| RenderError::BufferMap(e.to_string()))?;
        let mut rgba = Vec::with_capacity((unpadded_row * self.height) as usize);
        for row in 0..self.height {
            let start = (row * padded_row) as usize;
            let end = start + unpadded_row as usize;
            rgba.extend_from_slice(&mapped[start..end]);
        }
        drop(mapped);
        readback.unmap();
        Ok(rgba)
    }
}

/// Encode tightly-packed RGBA8 pixels into PNG bytes.
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, RenderError> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| RenderError::PngEncode(e.to_string()))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| RenderError::PngEncode(e.to_string()))?;
    }
    Ok(out)
}

/// Decode PNG bytes into `(width, height, rgba8)`.
pub fn decode_png(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), RenderError> {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().map_err(|e| RenderError::PngDecode(e.to_string()))?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| RenderError::PngDecode("unknown output buffer size".to_owned()))?;
    let mut buf = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| RenderError::PngDecode(e.to_string()))?;
    buf.truncate(info.buffer_size());
    Ok((info.width, info.height, buf))
}

/// Result of comparing two RGBA8 images with a per-channel tolerance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotDiff {
    pub differing_pixels: usize,
    pub max_channel_diff: u8,
}

/// Compare two RGBA8 buffers, counting pixels where any channel differs by more than
/// `tolerance`.
///
/// Returns [`RenderError::LengthMismatch`] when the buffers differ in length (different image
/// sizes must never pass as "no differences"), and [`RenderError::PartialPixel`] when the length
/// is not a multiple of 4.
pub fn compare_rgba(expected: &[u8], actual: &[u8], tolerance: u8) -> Result<SnapshotDiff, RenderError> {
    if expected.len() != actual.len() {
        return Err(RenderError::LengthMismatch {
            expected: expected.len(),
            actual: actual.len(),
        });
    }
    if !expected.len().is_multiple_of(4) {
        return Err(RenderError::PartialPixel(expected.len()));
    }
    let mut differing_pixels = 0usize;
    let mut max_channel_diff = 0u8;
    for (ep, ap) in expected.as_chunks::<4>().0.iter().zip(actual.as_chunks::<4>().0.iter()) {
        let mut pixel_max = 0u8;
        for i in 0..4 {
            let d = ep[i].abs_diff(ap[i]);
            if d > pixel_max {
                pixel_max = d;
            }
        }
        if pixel_max > max_channel_diff {
            max_channel_diff = pixel_max;
        }
        if pixel_max > tolerance {
            differing_pixels += 1;
        }
    }
    Ok(SnapshotDiff {
        differing_pixels,
        max_channel_diff,
    })
}

const TEST_TRIANGLE_WGSL: &str = r"
@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> @builtin(position) vec4<f32> {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 0.5),
        vec2<f32>(-0.5, -0.5),
        vec2<f32>(0.5, -0.5),
    );
    let p = positions[idx];
    return vec4<f32>(p, 0.0, 1.0);
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(0.8, 0.1, 0.05, 1.0);
}
";

/// Render a diagnostic clear + solid red triangle into an offscreen target and return PNG bytes.
///
/// Used by the headless snapshot smoke test (#12) to verify wgpu + lavapipe end-to-end in CI.
pub fn render_smoke_triangle_png(ctx: &HeadlessContext, width: u32, height: u32) -> Result<Vec<u8>, RenderError> {
    let target = OffscreenTarget::new(&ctx.device, width, height);
    let shader = ctx.device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("quickbrick-smoke-shader"),
        source: wgpu::ShaderSource::Wgsl(TEST_TRIANGLE_WGSL.into()),
    });

    let pipeline_layout = ctx.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("quickbrick-smoke-layout"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });

    let pipeline = ctx.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("quickbrick-smoke-pipeline"),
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
                format: target.format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let mut encoder = ctx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("quickbrick-smoke-encoder"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("quickbrick-smoke-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target.view(),
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.1,
                        g: 0.2,
                        b: 0.4,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&pipeline);
        pass.draw(0..3, 0..1);
    }
    ctx.queue.submit(Some(encoder.finish()));

    let rgba = target.read_rgba(ctx)?;
    encode_png(width, height, &rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_rgba_rejects_length_mismatch() {
        let a = [0u8; 16];
        let b = [0u8; 8];
        assert!(matches!(
            compare_rgba(&a, &b, 0),
            Err(RenderError::LengthMismatch {
                expected: 16,
                actual: 8
            })
        ));
        assert!(matches!(
            compare_rgba(&b, &a, 0),
            Err(RenderError::LengthMismatch {
                expected: 8,
                actual: 16
            })
        ));
    }

    #[test]
    fn compare_rgba_rejects_partial_pixels() {
        let a = [0u8; 6];
        assert!(matches!(compare_rgba(&a, &a, 0), Err(RenderError::PartialPixel(6))));
    }

    #[test]
    fn compare_rgba_counts_differences_for_equal_lengths() {
        let a = [10u8, 20, 30, 255, 40, 50, 60, 255];
        let mut b = a;
        b[5] = 59;
        assert_eq!(
            compare_rgba(&a, &b, 2).ok(),
            Some(SnapshotDiff {
                differing_pixels: 1,
                max_channel_diff: 9,
            })
        );
    }
}
