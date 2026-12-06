//! 3D viewport integration via `egui_wgpu::CallbackTrait` with 4x MSAA and Depth32Float (issue #16).

use eframe::egui_wgpu;
use eframe::wgpu;
use quickbrick_core::Vec3;
use quickbrick_render::{
    Camera, ConditionalLineVertex, EdgeVertex, GpuMesh, GroundConfig, GroundMode, InstancedRenderer, LineRenderer,
    MeshVertex, RenderInstance, build_baseplate, build_ground_grid_vertices,
};
use std::sync::Arc;

/// CPU-side scene snapshot sent to the wgpu viewport callback each frame.
#[derive(Clone, Default)]
pub struct SceneData {
    pub version: u64,
    pub mesh_vertices: Vec<Vec<MeshVertex>>,
    pub instances: Vec<RenderInstance>,
    pub edges: Vec<EdgeVertex>,
    pub conds: Vec<ConditionalLineVertex>,
    pub model_center_xz: (f32, f32),
}

const BLIT_WGSL: &str = r"
@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 3.0, -1.0),
        vec2<f32>(-1.0,  3.0),
    );
    var uvs = array<vec2<f32>, 3>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(2.0, 1.0),
        vec2<f32>(0.0, -1.0),
    );
    var out: VsOut;
    out.pos = vec4<f32>(positions[idx], 0.0, 1.0);
    out.uv = uvs[idx];
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(src_tex, src_sampler, in.uv);
}
";

const MSAA_SAMPLES: u32 = 4;
const SCENE_COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Persistent GPU resources stored in `egui_wgpu::Renderer::callback_resources`.
pub struct ViewportResources {
    instanced: InstancedRenderer,
    lines: LineRenderer,
    blit_pipeline: wgpu::RenderPipeline,
    blit_bgl: wgpu::BindGroupLayout,
    blit_sampler: wgpu::Sampler,
    target_size: (u32, u32),
    msaa_view: Option<wgpu::TextureView>,
    resolved_view: Option<wgpu::TextureView>,
    blit_bind_group: Option<wgpu::BindGroup>,
    uploaded_version: u64,
    gpu_meshes: Vec<GpuMesh>,
}

impl ViewportResources {
    pub fn new(device: &wgpu::Device, egui_target_format: wgpu::TextureFormat) -> Self {
        let instanced = InstancedRenderer::new_with_msaa(device, SCENE_COLOR_FORMAT, MSAA_SAMPLES);
        let lines = LineRenderer::new(device, SCENE_COLOR_FORMAT, MSAA_SAMPLES);

        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("quickbrick-viewport-blit-shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });

        let blit_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quickbrick-blit-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quickbrick-blit-layout"),
            bind_group_layouts: &[Some(&blit_bgl)],
            immediate_size: 0,
        });

        let blit_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("quickbrick-blit-pipeline"),
            layout: Some(&blit_layout),
            vertex: wgpu::VertexState {
                module: &blit_shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &blit_shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: egui_target_format,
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

        let blit_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("quickbrick-blit-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });

        Self {
            instanced,
            lines,
            blit_pipeline,
            blit_bgl,
            blit_sampler,
            target_size: (0, 0),
            msaa_view: None,
            resolved_view: None,
            blit_bind_group: None,
            uploaded_version: 0,
            gpu_meshes: Vec::new(),
        }
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        if self.target_size == (w, h) && self.resolved_view.is_some() {
            return;
        }
        self.target_size = (w, h);

        let msaa_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("quickbrick-viewport-msaa"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: MSAA_SAMPLES,
            dimension: wgpu::TextureDimension::D2,
            format: SCENE_COLOR_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });

        let resolved_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("quickbrick-viewport-resolved"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SCENE_COLOR_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });

        let resolved_view = resolved_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let blit_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("quickbrick-blit-bg"),
            layout: &self.blit_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&resolved_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.blit_sampler),
                },
            ],
        });

        self.msaa_view = Some(msaa_tex.create_view(&wgpu::TextureViewDescriptor::default()));
        self.resolved_view = Some(resolved_view);
        self.blit_bind_group = Some(blit_bg);
    }

    fn sync_meshes(&mut self, device: &wgpu::Device, scene: &SceneData) {
        if self.uploaded_version == scene.version && !self.gpu_meshes.is_empty() {
            return;
        }
        self.uploaded_version = scene.version;
        self.gpu_meshes = scene
            .mesh_vertices
            .iter()
            .enumerate()
            .map(|(i, verts)| {
                if verts.is_empty() {
                    GpuMesh::from_box(
                        device,
                        &format!("fallback-box-{i}"),
                        Vec3::new(-40.0, 0.0, -20.0),
                        Vec3::new(40.0, 24.0, 20.0),
                    )
                } else {
                    GpuMesh::from_vertices(device, &format!("part-mesh-{i}"), verts)
                }
            })
            .collect();
    }
}

/// `egui_wgpu::CallbackTrait` implementation rendering the 3D viewport into an MSAA target
/// and blitting it into egui's central panel.
pub struct ViewportCallback {
    pub camera: Camera,
    pub ground: GroundConfig,
    pub scene: Arc<SceneData>,
    pub width: u32,
    pub height: u32,
}

impl egui_wgpu::CallbackTrait for ViewportCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &egui_wgpu::ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(res) = callback_resources.get_mut::<ViewportResources>() else {
            return Vec::new();
        };

        res.ensure_targets(device, self.width, self.height);
        res.sync_meshes(device, &self.scene);

        let mut meshes_extra: Option<GpuMesh> = None;
        let mut instances = self.scene.instances.clone();
        if self.ground.mode == GroundMode::Baseplate {
            let baseplate_id = res.gpu_meshes.len();
            let (bp_mesh, bp_inst) = build_baseplate(
                device,
                &self.ground,
                self.scene.model_center_xz.0,
                self.scene.model_center_xz.1,
                baseplate_id,
            );
            meshes_extra = Some(bp_mesh);
            instances.push(bp_inst);
        }

        let mut all_edges =
            build_ground_grid_vertices(&self.ground, self.scene.model_center_xz.0, self.scene.model_center_xz.1);
        all_edges.extend_from_slice(&self.scene.edges);

        // Temporarily append baseplate mesh if active so `InstancedRenderer` sees one contiguous slice.
        if let Some(bp) = meshes_extra {
            res.gpu_meshes.push(bp);
        }

        if let (Some(resolved_view), Some(msaa_view)) = (&res.resolved_view, &res.msaa_view) {
            res.instanced.render_scene(
                device,
                queue,
                resolved_view,
                Some(msaa_view),
                self.width.max(1),
                self.height.max(1),
                wgpu::Color {
                    r: 0.11,
                    g: 0.13,
                    b: 0.16,
                    a: 1.0,
                },
                &self.camera,
                &res.gpu_meshes,
                &instances,
                Some(&res.lines),
                &all_edges,
                &self.scene.conds,
            );
        }

        if self.ground.mode == GroundMode::Baseplate {
            let _ = res.gpu_meshes.pop();
        }

        Vec::new()
    }

    fn paint(
        &self,
        _info: eframe::egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &egui_wgpu::CallbackResources,
    ) {
        let Some(res) = callback_resources.get::<ViewportResources>() else {
            return;
        };
        let Some(bg) = &res.blit_bind_group else {
            return;
        };
        render_pass.set_pipeline(&res.blit_pipeline);
        render_pass.set_bind_group(0, bg, &[]);
        render_pass.draw(0..3, 0..1);
    }
}
