//! Instanced mesh pipeline: per-(mesh, colour) batches, lighting, and sorted transparency (issue #13).

use crate::RenderStats;
use crate::camera::Camera;
use crate::lines::{ConditionalLineVertex, EdgeVertex, LineRenderer};
use bytemuck::{Pod, Zeroable};
use quickbrick_core::{Affine3A, ColorId, Mat4, Vec3};
use std::collections::BTreeMap;
use wgpu::util::DeviceExt;

/// Per-vertex geometry attributes uploaded once per unique part mesh.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct MeshVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
}

impl MeshVertex {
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
        ],
    };
}

/// Per-instance GPU data (4x4 transform columns + RGBA colour).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct InstanceGpu {
    model: [[f32; 4]; 4],
    color: [f32; 4],
}

impl InstanceGpu {
    const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &[
            wgpu::VertexAttribute {
                offset: 0,
                shader_location: 2,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 16,
                shader_location: 3,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 32,
                shader_location: 4,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 48,
                shader_location: 5,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 64,
                shader_location: 6,
                format: wgpu::VertexFormat::Float32x4,
            },
        ],
    };
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct CameraUniform {
    view_proj: [[f32; 4]; 4],
    /// Normalized direction *toward* the key light in world LDU space (`-Y` up).
    light_dir: [f32; 4],
}

/// A part mesh uploaded to GPU vertex memory.
pub struct GpuMesh {
    pub vertex_buffer: wgpu::Buffer,
    pub vertex_count: u32,
}

impl GpuMesh {
    /// Upload a list of vertices (3 per triangle) to a GPU vertex buffer.
    pub fn from_vertices(device: &wgpu::Device, label: &str, vertices: &[MeshVertex]) -> Self {
        let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: bytemuck::cast_slice(vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        Self {
            vertex_buffer,
            vertex_count: vertices.len() as u32,
        }
    }

    /// Build a box mesh spanning `min..max` in LDU (useful for unit/snapshot tests and placeholders).
    pub fn from_box(device: &wgpu::Device, label: &str, min: Vec3, max: Vec3) -> Self {
        let faces: [([Vec3; 4], Vec3); 6] = [
            // Top (-Y in LDraw)
            (
                [
                    Vec3::new(min.x, min.y, min.z),
                    Vec3::new(max.x, min.y, min.z),
                    Vec3::new(max.x, min.y, max.z),
                    Vec3::new(min.x, min.y, max.z),
                ],
                Vec3::NEG_Y,
            ),
            // Bottom (+Y in LDraw)
            (
                [
                    Vec3::new(min.x, max.y, max.z),
                    Vec3::new(max.x, max.y, max.z),
                    Vec3::new(max.x, max.y, min.z),
                    Vec3::new(min.x, max.y, min.z),
                ],
                Vec3::Y,
            ),
            // Back (+Z; the front view looks from -Z)
            (
                [
                    Vec3::new(min.x, min.y, max.z),
                    Vec3::new(max.x, min.y, max.z),
                    Vec3::new(max.x, max.y, max.z),
                    Vec3::new(min.x, max.y, max.z),
                ],
                Vec3::Z,
            ),
            // Front (-Z)
            (
                [
                    Vec3::new(max.x, min.y, min.z),
                    Vec3::new(min.x, min.y, min.z),
                    Vec3::new(min.x, max.y, min.z),
                    Vec3::new(max.x, max.y, min.z),
                ],
                Vec3::NEG_Z,
            ),
            // Right (+X)
            (
                [
                    Vec3::new(max.x, min.y, max.z),
                    Vec3::new(max.x, min.y, min.z),
                    Vec3::new(max.x, max.y, min.z),
                    Vec3::new(max.x, max.y, max.z),
                ],
                Vec3::X,
            ),
            // Left (-X)
            (
                [
                    Vec3::new(min.x, min.y, min.z),
                    Vec3::new(min.x, min.y, max.z),
                    Vec3::new(min.x, max.y, max.z),
                    Vec3::new(min.x, max.y, min.z),
                ],
                Vec3::NEG_X,
            ),
        ];

        let mut verts = Vec::with_capacity(36);
        for (quad, normal) in faces {
            let n = normal.to_array();
            for &idx in &[0usize, 1, 2, 0, 2, 3] {
                verts.push(MeshVertex {
                    position: quad[idx].to_array(),
                    normal: n,
                });
            }
        }
        Self::from_vertices(device, label, &verts)
    }
}

/// One part instance to draw in a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderInstance {
    /// Index into the `meshes` slice passed to [`InstancedRenderer::render`].
    pub mesh_id: usize,
    /// LDraw colour code used as part of the `(mesh, colour)` batch key.
    pub color_id: ColorId,
    /// Normalized RGBA colour (`0.0..=1.0`); `rgba[3] < 0.999` routes to the sorted transparent pass.
    pub rgba: [f32; 4],
    /// World-space LDraw transform.
    pub transform: Affine3A,
}

const INSTANCED_MESH_WGSL: &str = r"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    light_dir: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> camera: CameraUniform;

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
};

struct InstanceIn {
    @location(2) model_0: vec4<f32>,
    @location(3) model_1: vec4<f32>,
    @location(4) model_2: vec4<f32>,
    @location(5) model_3: vec4<f32>,
    @location(6) color: vec4<f32>,
};

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_normal: vec3<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_main(v: VertexIn, inst: InstanceIn) -> VertexOut {
    let model = mat4x4<f32>(inst.model_0, inst.model_1, inst.model_2, inst.model_3);
    let world_pos = model * vec4<f32>(v.position, 1.0);
    let normal_mat = mat3x3<f32>(inst.model_0.xyz, inst.model_1.xyz, inst.model_2.xyz);
    let world_normal = normalize(normal_mat * v.normal);

    var out: VertexOut;
    out.clip_pos = camera.view_proj * world_pos;
    out.world_normal = world_normal;
    out.color = inst.color;
    return out;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let n = normalize(in.world_normal);
    let l = normalize(camera.light_dir.xyz);
    let ndotl = max(dot(n, l), 0.0);
    // Subtle hemisphere fill + directional key light for crisp brick facets.
    let hemi = 0.35 + 0.10 * clamp(-n.y, -1.0, 1.0);
    let lit = clamp(hemi + 0.65 * ndotl, 0.0, 1.15);
    return vec4<f32>(min(in.color.rgb * lit, vec3<f32>(1.0)), in.color.a);
}
";

/// Instanced mesh renderer supporting opaque `(mesh, colour)` batching and back-to-front
/// sorted transparent rendering.
///
/// The instance buffer and depth texture are kept between frames: the buffer grows by doubling
/// when a frame needs more instances than it holds, and the depth texture is recreated only when
/// the target size changes.
pub struct InstancedRenderer {
    opaque_pipeline: wgpu::RenderPipeline,
    transparent_pipeline: wgpu::RenderPipeline,
    camera_buffer: wgpu::Buffer,
    camera_bind_group: wgpu::BindGroup,
    instance_buffer: Option<wgpu::Buffer>,
    /// Capacity of `instance_buffer` in instances.
    instance_capacity: u64,
    depth: Option<DepthTarget>,
    /// Number of GPU buffers and textures created by [`InstancedRenderer::render`] so far.
    frame_allocations: u64,
    sample_count: u32,
}

struct DepthTarget {
    // Kept alive for the view.
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    size: (u32, u32),
}

/// Smallest instance buffer allocated, in instances.
const MIN_INSTANCE_CAPACITY: u64 = 64;

impl InstancedRenderer {
    pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

    /// Depth bias that pushes mesh faces back so the edge and conditional lines lying on them
    /// win the depth test (classic polygon offset for hidden-line drawing).
    ///
    /// Both terms are relative to the face's own depth: the constant term is in units of the depth
    /// format's precision at the face's depth, and the slope term scales with how fast the face's
    /// depth changes per pixel. So the offset tracks depth precision at any camera distance and
    /// near plane, and grows for faces seen at grazing angles, where lines would otherwise fight
    /// the face. A fixed offset in clip space grows as `depth^2 / near` in view space instead, and
    /// from far away it exceeds a brick's depth so hidden back edges show through. WebGPU allows
    /// depth bias only on triangle pipelines, which is why it sits on the faces, not the lines.
    pub const FACE_DEPTH_BIAS: wgpu::DepthBiasState = wgpu::DepthBiasState {
        constant: 4,
        slope_scale: 1.5,
        clamp: 0.0,
    };

    pub fn new(device: &wgpu::Device, color_format: wgpu::TextureFormat) -> Self {
        Self::new_with_msaa(device, color_format, 1)
    }

    pub fn new_with_msaa(device: &wgpu::Device, color_format: wgpu::TextureFormat, sample_count: u32) -> Self {
        let sample_count = sample_count.max(1);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("quickbrick-instanced-mesh-shader"),
            source: wgpu::ShaderSource::Wgsl(INSTANCED_MESH_WGSL.into()),
        });

        let camera_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("quickbrick-camera-uniform"),
            contents: bytemuck::bytes_of(&CameraUniform {
                view_proj: Mat4::IDENTITY.to_cols_array_2d(),
                light_dir: [0.4, -0.8, -0.45, 0.0],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quickbrick-camera-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let camera_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("quickbrick-camera-bg"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_buffer.as_entire_binding(),
            }],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quickbrick-instanced-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let make_pipeline = |label: &str, blend: wgpu::BlendState, depth_write: bool, bias: wgpu::DepthBiasState| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(MeshVertex::LAYOUT), Some(InstanceGpu::LAYOUT)],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: color_format,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    cull_mode: None,
                    ..wgpu::PrimitiveState::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: Self::DEPTH_FORMAT,
                    depth_write_enabled: Some(depth_write),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: wgpu::StencilState::default(),
                    bias,
                }),
                multisample: wgpu::MultisampleState {
                    count: sample_count,
                    ..wgpu::MultisampleState::default()
                },
                multiview_mask: None,
                cache: None,
            })
        };

        let opaque_pipeline = make_pipeline(
            "quickbrick-opaque-pipeline",
            wgpu::BlendState::REPLACE,
            true,
            Self::FACE_DEPTH_BIAS,
        );
        // Same bias as the opaque faces, so a transparent face coplanar with an opaque one keeps
        // losing the depth test exactly as it would without bias.
        let transparent_pipeline = make_pipeline(
            "quickbrick-transparent-pipeline",
            wgpu::BlendState::ALPHA_BLENDING,
            false,
            Self::FACE_DEPTH_BIAS,
        );

        Self {
            opaque_pipeline,
            transparent_pipeline,
            camera_buffer,
            camera_bind_group,
            instance_buffer: None,
            instance_capacity: 0,
            depth: None,
            frame_allocations: 0,
            sample_count,
        }
    }

    pub const fn sample_count(&self) -> u32 {
        self.sample_count
    }

    /// Capacity of the persistent instance buffer, in instances (`0` before the first draw).
    pub fn instance_capacity(&self) -> u64 {
        self.instance_capacity
    }

    /// Size of the persistent depth texture, if one has been created.
    pub fn depth_size(&self) -> Option<(u32, u32)> {
        self.depth.as_ref().map(|d| d.size)
    }

    /// Number of GPU buffers and textures [`InstancedRenderer::render`] has created so far.
    pub fn frame_allocations(&self) -> u64 {
        self.frame_allocations
    }

    /// Make sure the instance buffer holds at least `needed` instances, doubling its capacity
    /// until it does.
    fn ensure_instance_capacity(&mut self, device: &wgpu::Device, needed: u64) {
        if self.instance_buffer.is_some() && needed <= self.instance_capacity {
            return;
        }
        let mut capacity = self.instance_capacity.max(MIN_INSTANCE_CAPACITY);
        while capacity < needed {
            capacity = capacity.saturating_mul(2);
        }
        let stride = std::mem::size_of::<InstanceGpu>() as u64;
        self.instance_buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("quickbrick-instance-buffer"),
            size: capacity.saturating_mul(stride),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        self.instance_capacity = capacity;
        self.frame_allocations += 1;
    }

    /// Make sure the depth texture matches a `width` x `height` target, recreating it only on a
    /// size change.
    fn ensure_depth(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        let size = (width.max(1), height.max(1));
        if self.depth.as_ref().is_none_or(|d| d.size != size) {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("quickbrick-depth"),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: self.sample_count,
                dimension: wgpu::TextureDimension::D2,
                format: Self::DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.frame_allocations += 1;
            self.depth = Some(DepthTarget {
                _texture: texture,
                view,
                size,
            });
        }
    }

    /// Render `instances` referencing `meshes` into `color_view`, returning per-frame draw call
    /// and instance counts. Reuses the renderer's instance buffer and depth texture.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        color_view: &wgpu::TextureView,
        width: u32,
        height: u32,
        clear_color: wgpu::Color,
        camera: &Camera,
        meshes: &[GpuMesh],
        instances: &[RenderInstance],
    ) -> RenderStats {
        self.render_scene(
            device,
            queue,
            color_view,
            None,
            width,
            height,
            clear_color,
            camera,
            meshes,
            instances,
            None,
            &[],
            &[],
        )
    }

    /// Render instanced meshes plus optional edge lines and conditional lines in a single render
    /// pass (supporting optional MSAA when `msaa_view` is `Some` and `color_view` is the resolve target).
    #[allow(clippy::too_many_arguments)]
    pub fn render_scene(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        color_view: &wgpu::TextureView,
        msaa_view: Option<&wgpu::TextureView>,
        width: u32,
        height: u32,
        clear_color: wgpu::Color,
        camera: &Camera,
        meshes: &[GpuMesh],
        instances: &[RenderInstance],
        line_renderer: Option<&LineRenderer>,
        edges: &[EdgeVertex],
        conds: &[ConditionalLineVertex],
    ) -> RenderStats {
        let aspect = (width as f32) / (height.max(1) as f32);
        // Key light above, to the right of and in front of (-Z) the model, so the faces the Front
        // and Isometric presets show are lit.
        let key_light = Vec3::new(0.45, -0.8, -0.5).normalize();
        let uniform = CameraUniform {
            view_proj: camera.view_proj(aspect).to_cols_array_2d(),
            light_dir: [key_light.x, key_light.y, key_light.z, 0.0],
        };
        queue.write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&uniform));

        // 1. Partition into opaque (batched by (mesh_id, color_id)) and transparent (sorted back-to-front).
        let mut opaque_batches: BTreeMap<(usize, ColorId), Vec<InstanceGpu>> = BTreeMap::new();
        let mut transparent_items: Vec<(f32, usize, InstanceGpu)> = Vec::new();
        let eye = camera.eye();

        for inst in instances {
            if inst.mesh_id >= meshes.len() {
                continue;
            }
            let gpu = InstanceGpu {
                model: Mat4::from(inst.transform).to_cols_array_2d(),
                color: inst.rgba,
            };
            if inst.rgba[3] < 0.999 {
                let dist_sq = Vec3::from(inst.transform.translation).distance_squared(eye);
                transparent_items.push((dist_sq, inst.mesh_id, gpu));
            } else {
                opaque_batches
                    .entry((inst.mesh_id, inst.color_id))
                    .or_default()
                    .push(gpu);
            }
        }

        // Sort transparent instances back-to-front (farthest first).
        transparent_items.sort_by(|a, b| b.0.total_cmp(&a.0));

        // Flatten all InstanceGpu records into one vertex-step-instance buffer and record draw ranges.
        let mut gpu_instances: Vec<InstanceGpu> = Vec::with_capacity(instances.len());
        let mut opaque_draws: Vec<(usize, std::ops::Range<u32>)> = Vec::new();
        for ((mesh_id, _color_id), batch) in opaque_batches {
            let start = gpu_instances.len() as u32;
            gpu_instances.extend(batch);
            let end = gpu_instances.len() as u32;
            opaque_draws.push((mesh_id, start..end));
        }

        // Coalesce adjacent transparent instances sharing the same mesh_id while preserving back-to-front order.
        let mut transparent_draws: Vec<(usize, std::ops::Range<u32>)> = Vec::new();
        for (_dist, mesh_id, gpu) in transparent_items {
            let idx = gpu_instances.len() as u32;
            gpu_instances.push(gpu);
            if let Some((last_mesh, last_range)) = transparent_draws.last_mut()
                && *last_mesh == mesh_id
                && last_range.end == idx
            {
                last_range.end = idx + 1;
            } else {
                transparent_draws.push((mesh_id, idx..(idx + 1)));
            }
        }

        if !gpu_instances.is_empty() {
            self.ensure_instance_capacity(device, gpu_instances.len() as u64);
            if let Some(buffer) = &self.instance_buffer {
                queue.write_buffer(buffer, 0, bytemuck::cast_slice(&gpu_instances));
            }
        }
        self.ensure_depth(device, width, height);
        let Some(depth) = &self.depth else {
            return RenderStats::default();
        };
        let depth_view = &depth.view;
        let instance_buffer = if gpu_instances.is_empty() {
            None
        } else {
            self.instance_buffer.as_ref()
        };

        if let Some(lr) = line_renderer {
            lr.update_camera(queue, camera, aspect);
        }
        let edge_buf = (!edges.is_empty()).then(|| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("quickbrick-scene-edges"),
                contents: bytemuck::cast_slice(edges),
                usage: wgpu::BufferUsages::VERTEX,
            })
        });
        let cond_buf = (!conds.is_empty()).then(|| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("quickbrick-scene-conds"),
                contents: bytemuck::cast_slice(conds),
                usage: wgpu::BufferUsages::VERTEX,
            })
        });

        let (attach_view, resolve_target) = match msaa_view {
            Some(msaa) if self.sample_count > 1 => (msaa, Some(color_view)),
            _ => (color_view, None),
        };

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("quickbrick-instanced-encoder"),
        });

        let mut draw_calls = 0u32;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("quickbrick-instanced-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: attach_view,
                    depth_slice: None,
                    resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });

            if let Some(inst_buf) = instance_buffer {
                let used = gpu_instances.len() as u64 * std::mem::size_of::<InstanceGpu>() as u64;
                pass.set_bind_group(0, &self.camera_bind_group, &[]);
                pass.set_vertex_buffer(1, inst_buf.slice(..used));

                if !opaque_draws.is_empty() {
                    pass.set_pipeline(&self.opaque_pipeline);
                    for (mesh_id, range) in &opaque_draws {
                        let mesh = &meshes[*mesh_id];
                        pass.set_vertex_buffer(0, mesh.vertex_buffer.slice(..));
                        pass.draw(0..mesh.vertex_count, range.clone());
                        draw_calls += 1;
                    }
                }

                if !transparent_draws.is_empty() {
                    pass.set_pipeline(&self.transparent_pipeline);
                    for (mesh_id, range) in &transparent_draws {
                        let mesh = &meshes[*mesh_id];
                        pass.set_vertex_buffer(0, mesh.vertex_buffer.slice(..));
                        pass.draw(0..mesh.vertex_count, range.clone());
                        draw_calls += 1;
                    }
                }
            }

            if let Some(lr) = line_renderer {
                lr.draw(
                    &mut pass,
                    edge_buf.as_ref().map(|b| (b, edges.len() as u32)),
                    cond_buf.as_ref().map(|b| (b, conds.len() as u32)),
                );
            }
        }

        queue.submit(Some(encoder.finish()));

        RenderStats {
            draw_calls,
            instances: gpu_instances.len() as u32,
        }
    }
}
