//! LDraw edge lines (type 2) and conditional silhouette lines (type 5) renderer (issue #14).

use crate::camera::Camera;
use crate::pipeline::InstancedRenderer;
use bytemuck::{Pod, Zeroable};
use quickbrick_core::{Mat4, Vec3};
use wgpu::util::DeviceExt;

/// One endpoint of an LDraw type-2 edge line (or ground grid line).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct EdgeVertex {
    pub position: [f32; 3],
    pub color: [f32; 4],
}

impl EdgeVertex {
    const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 12,
                shader_location: 1,
                format: wgpu::VertexFormat::Float32x4,
            },
        ],
    };
}

/// One endpoint of an LDraw type-5 conditional (silhouette) line.
///
/// Both endpoints carry `v1`, `v2`, `c1`, and `c2` so the vertex shader can evaluate the
/// 2D screen-space silhouette test identically at both ends.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct ConditionalLineVertex {
    pub pos: [f32; 3],
    pub v1: [f32; 3],
    pub v2: [f32; 3],
    pub c1: [f32; 3],
    pub c2: [f32; 3],
    pub color: [f32; 4],
}

impl ConditionalLineVertex {
    /// Emit the 2 vertices for a single LDraw type-5 conditional line.
    pub fn pair(v1: Vec3, v2: Vec3, c1: Vec3, c2: Vec3, color: [f32; 4]) -> [Self; 2] {
        let a = v1.to_array();
        let b = v2.to_array();
        let p = c1.to_array();
        let q = c2.to_array();
        [
            Self {
                pos: a,
                v1: a,
                v2: b,
                c1: p,
                c2: q,
                color,
            },
            Self {
                pos: b,
                v1: a,
                v2: b,
                c1: p,
                c2: q,
                color,
            },
        ]
    }

    const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 12,
                shader_location: 1,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 24,
                shader_location: 2,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 36,
                shader_location: 3,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 48,
                shader_location: 4,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 60,
                shader_location: 5,
                format: wgpu::VertexFormat::Float32x4,
            },
        ],
    };
}

/// Smallest clip-space `w` treated as in front of the camera by the conditional line test.
const MIN_CLIP_W: f32 = 1e-6;

/// CPU reference implementation of the LDraw type-5 conditional line silhouette test:
/// returns `true` iff projected control points `c1` and `c2` fall on the same side of
/// the projected edge `(v1, v2)`.
///
/// Points are projected by dividing by the signed clip-space `w`, exactly like the shader. If any
/// of the four points is at or behind the camera plane (`w <= 0`) the projected sides are
/// meaningless, so the line is treated as not visible.
pub fn is_conditional_line_visible(view_proj: Mat4, v1: Vec3, v2: Vec3, c1: Vec3, c2: Vec3) -> bool {
    let project = |p: Vec3| {
        let clip = view_proj * p.extend(1.0);
        (clip.w > MIN_CLIP_W).then(|| (clip.x / clip.w, clip.y / clip.w))
    };
    let (Some(p1), Some(p2), Some(q1), Some(q2)) = (project(v1), project(v2), project(c1), project(c2)) else {
        return false;
    };

    let ex = p2.0 - p1.0;
    let ey = p2.1 - p1.1;
    let d1 = ex * (q1.1 - p1.1) - ey * (q1.0 - p1.0);
    let d2 = ex * (q2.1 - p1.1) - ey * (q2.0 - p1.0);
    d1 * d2 > 0.0
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct LineCameraUniform {
    view_proj: [[f32; 4]; 4],
}

const EDGE_LINE_WGSL: &str = r"
struct CameraUniform {
    view_proj: mat4x4<f32>,
};

@group(0) @binding(0)
var<uniform> camera: CameraUniform;

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_main(v: VertexIn) -> VertexOut {
    // No depth offset here: the opaque mesh pipeline pushes faces back with a slope-scaled depth
    // bias (see InstancedRenderer::FACE_DEPTH_BIAS), so lines on a face win the depth test.
    var out: VertexOut;
    out.clip_pos = camera.view_proj * vec4<f32>(v.position, 1.0);
    out.color = v.color;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    return in.color;
}
";

const CONDITIONAL_LINE_WGSL: &str = r"
struct CameraUniform {
    view_proj: mat4x4<f32>,
};

@group(0) @binding(0)
var<uniform> camera: CameraUniform;

struct VertexIn {
    @location(0) pos: vec3<f32>,
    @location(1) v1: vec3<f32>,
    @location(2) v2: vec3<f32>,
    @location(3) c1: vec3<f32>,
    @location(4) c2: vec3<f32>,
    @location(5) color: vec4<f32>,
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

// Must match MIN_CLIP_W and is_conditional_line_visible on the CPU.
const MIN_CLIP_W: f32 = 1e-6;

@vertex
fn vs_main(v: VertexIn) -> VertexOut {
    let a = camera.view_proj * vec4<f32>(v.v1, 1.0);
    let b = camera.view_proj * vec4<f32>(v.v2, 1.0);
    let c = camera.view_proj * vec4<f32>(v.c1, 1.0);
    let d = camera.view_proj * vec4<f32>(v.c2, 1.0);
    // A point at or behind the camera plane has no meaningful projected side: hide the line.
    let in_front = min(min(a.w, b.w), min(c.w, d.w)) > MIN_CLIP_W;
    // Divide by the signed w, like the CPU reference. Guard the divisor so a hidden line
    // never divides by zero.
    let p1 = a.xy / max(a.w, MIN_CLIP_W);
    let p2 = b.xy / max(b.w, MIN_CLIP_W);
    let q1 = c.xy / max(c.w, MIN_CLIP_W);
    let q2 = d.xy / max(d.w, MIN_CLIP_W);

    let e = p2 - p1;
    let d1 = e.x * (q1.y - p1.y) - e.y * (q1.x - p1.x);
    let d2 = e.x * (q2.y - p1.y) - e.y * (q2.x - p1.x);

    var out: VertexOut;
    out.color = v.color;
    if (in_front && d1 * d2 > 0.0) {
        out.clip_pos = camera.view_proj * vec4<f32>(v.pos, 1.0);
    } else {
        // Cull non-silhouette conditional line outside the [0, 1] clip depth range.
        out.clip_pos = vec4<f32>(0.0, 0.0, 2.0, 1.0);
    }
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    return in.color;
}
";

/// Smallest line vertex buffer allocated, in bytes.
const MIN_LINE_BUFFER_BYTES: u64 = 4096;

/// A vertex buffer that is kept between uploads and only reallocated, doubling, when the data no
/// longer fits.
#[derive(Default)]
struct GrowthBuffer {
    buffer: Option<wgpu::Buffer>,
    capacity: u64,
    /// Number of vertices last uploaded.
    count: u32,
}

impl GrowthBuffer {
    /// Upload `bytes` holding `count` vertices. Returns `true` if a new buffer was allocated.
    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, label: &str, bytes: &[u8], count: u32) -> bool {
        self.count = count;
        if bytes.is_empty() {
            return false;
        }
        let needed = bytes.len() as u64;
        let mut allocated = false;
        if self.buffer.is_none() || needed > self.capacity {
            let mut capacity = self.capacity.max(MIN_LINE_BUFFER_BYTES);
            while capacity < needed {
                capacity = capacity.saturating_mul(2);
            }
            self.buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: capacity,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.capacity = capacity;
            allocated = true;
        }
        if let Some(buffer) = &self.buffer {
            queue.write_buffer(buffer, 0, bytes);
        }
        allocated
    }

    /// The uploaded buffer and vertex count, if anything was uploaded.
    fn get(&self) -> Option<(&wgpu::Buffer, u32)> {
        match &self.buffer {
            Some(buffer) if self.count > 0 => Some((buffer, self.count)),
            _ => None,
        }
    }
}

/// GPU renderer for type-2 edge lines, type-5 conditional lines, and ground grid lines.
///
/// Line vertices are uploaded with [`LineRenderer::upload`] into buffers the renderer keeps, so
/// a frame that draws the same lines again allocates and uploads nothing.
pub struct LineRenderer {
    edge_pipeline: wgpu::RenderPipeline,
    cond_pipeline: wgpu::RenderPipeline,
    camera_buffer: wgpu::Buffer,
    camera_bind_group: wgpu::BindGroup,
    edges: GrowthBuffer,
    conds: GrowthBuffer,
    /// Number of vertex buffers created by [`LineRenderer::upload`] so far.
    allocations: u64,
}

impl LineRenderer {
    pub fn new(device: &wgpu::Device, color_format: wgpu::TextureFormat, sample_count: u32) -> Self {
        let edge_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("quickbrick-edge-line-shader"),
            source: wgpu::ShaderSource::Wgsl(EDGE_LINE_WGSL.into()),
        });
        let cond_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("quickbrick-cond-line-shader"),
            source: wgpu::ShaderSource::Wgsl(CONDITIONAL_LINE_WGSL.into()),
        });

        let camera_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("quickbrick-line-camera-uniform"),
            contents: bytemuck::bytes_of(&LineCameraUniform {
                view_proj: Mat4::IDENTITY.to_cols_array_2d(),
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quickbrick-line-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let camera_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("quickbrick-line-bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_buffer.as_entire_binding(),
            }],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quickbrick-line-layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let depth_stencil = Some(wgpu::DepthStencilState {
            format: InstancedRenderer::DEPTH_FORMAT,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        });

        let multisample = wgpu::MultisampleState {
            count: sample_count.max(1),
            ..wgpu::MultisampleState::default()
        };

        let edge_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("quickbrick-edge-line-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &edge_shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(EdgeVertex::LAYOUT)],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &edge_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: color_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::LineList,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: depth_stencil.clone(),
            multisample,
            multiview_mask: None,
            cache: None,
        });

        let cond_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("quickbrick-cond-line-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &cond_shader,
                entry_point: Some("vs_main"),
                buffers: &[Some(ConditionalLineVertex::LAYOUT)],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &cond_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: color_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::LineList,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil,
            multisample,
            multiview_mask: None,
            cache: None,
        });

        Self {
            edge_pipeline,
            cond_pipeline,
            camera_buffer,
            camera_bind_group,
            edges: GrowthBuffer::default(),
            conds: GrowthBuffer::default(),
            allocations: 0,
        }
    }

    /// Replace the edge and conditional line vertices drawn by [`LineRenderer::draw`]. Call it
    /// only when the lines change; the buffers are reused and grow only when the data outgrows
    /// them.
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        edges: &[EdgeVertex],
        conds: &[ConditionalLineVertex],
    ) {
        let edge_count = u32::try_from(edges.len()).unwrap_or(u32::MAX);
        let cond_count = u32::try_from(conds.len()).unwrap_or(u32::MAX);
        if self.edges.upload(
            device,
            queue,
            "quickbrick-edge-buf",
            bytemuck::cast_slice(edges),
            edge_count,
        ) {
            self.allocations += 1;
        }
        if self.conds.upload(
            device,
            queue,
            "quickbrick-cond-buf",
            bytemuck::cast_slice(conds),
            cond_count,
        ) {
            self.allocations += 1;
        }
    }

    /// Number of vertex buffers [`LineRenderer::upload`] has created so far.
    pub fn allocations(&self) -> u64 {
        self.allocations
    }

    /// Number of `(edge, conditional)` line vertices last uploaded.
    pub fn vertex_counts(&self) -> (u32, u32) {
        (self.edges.count, self.conds.count)
    }

    /// Update the line camera uniform for the current frame.
    pub fn update_camera(&self, queue: &wgpu::Queue, camera: &Camera, aspect: f32) {
        let uniform = LineCameraUniform {
            view_proj: camera.view_proj(aspect).to_cols_array_2d(),
        };
        queue.write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&uniform));
    }

    /// Draw the uploaded edge and conditional lines into an active render pass that has a depth
    /// buffer.
    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        pass.set_bind_group(0, &self.camera_bind_group, &[]);
        if let Some((buf, count)) = self.edges.get() {
            pass.set_pipeline(&self.edge_pipeline);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..count, 0..1);
        }
        if let Some((buf, count)) = self.conds.get() {
            pass.set_pipeline(&self.cond_pipeline);
            pass.set_vertex_buffer(0, buf.slice(..));
            pass.draw(0..count, 0..1);
        }
    }

    /// Convenience helper to render edge and conditional lines into a fresh pass over an existing
    /// colour + depth target (preserving existing colour and depth contents).
    #[allow(clippy::too_many_arguments)]
    pub fn render_overlay(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        color_view: &wgpu::TextureView,
        depth_view: &wgpu::TextureView,
        camera: &Camera,
        aspect: f32,
        edges: &[EdgeVertex],
        conds: &[ConditionalLineVertex],
    ) {
        if edges.is_empty() && conds.is_empty() {
            return;
        }
        self.update_camera(queue, camera, aspect);
        self.upload(device, queue, edges, conds);

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("quickbrick-lines-encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("quickbrick-lines-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            self.draw(&mut pass);
        }
        queue.submit(Some(encoder.finish()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::CameraPreset;

    #[test]
    fn conditional_line_visibility_distinguishes_silhouette_from_interior() {
        let mut cam = Camera::default();
        cam.set_preset(CameraPreset::Front);
        cam.distance = 200.0;
        let vp = cam.view_proj(1.0);

        let v1 = Vec3::new(0.0, -20.0, 0.0);
        let v2 = Vec3::new(0.0, 20.0, 0.0);

        // Both control points to the right (+X) -> silhouette -> visible!
        assert!(is_conditional_line_visible(
            vp,
            v1,
            v2,
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(20.0, 5.0, 0.0),
        ));

        // Control points on opposite sides (-X and +X) -> interior -> hidden!
        assert!(!is_conditional_line_visible(
            vp,
            v1,
            v2,
            Vec3::new(-10.0, 0.0, 0.0),
            Vec3::new(10.0, 0.0, 0.0),
        ));
    }

    #[test]
    fn conditional_line_with_a_point_behind_the_camera_is_hidden() {
        let mut cam = Camera::default();
        cam.set_preset(CameraPreset::Front);
        cam.distance = 200.0;
        let vp = cam.view_proj(1.0);
        // The Front eye is at z = -200; z = -300 is behind it.
        let v1 = Vec3::new(0.0, -20.0, 0.0);
        let v2 = Vec3::new(0.0, 20.0, 0.0);
        let front = Vec3::new(10.0, 0.0, 0.0);
        let behind = Vec3::new(10.0, 0.0, -300.0);
        assert!(is_conditional_line_visible(vp, v1, v2, front, front + Vec3::Y));
        // Dividing by |w| would mirror `behind` back to the +X side and call this visible.
        assert!(!is_conditional_line_visible(vp, v1, v2, front, behind));
        assert!(!is_conditional_line_visible(
            vp,
            v1,
            Vec3::new(0.0, 20.0, -300.0),
            front,
            front
        ));
    }
}
