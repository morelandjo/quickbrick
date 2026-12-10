//! 3D viewport integration via `egui_wgpu::CallbackTrait` with 4x MSAA and Depth32Float (issue #16).

use eframe::egui;
use eframe::egui_wgpu;
use eframe::wgpu;
use quickbrick_core::{Affine3A, ColorId, Vec3};
use quickbrick_render::{
    Camera, ConditionalLineVertex, EdgeVertex, GpuMesh, GroundConfig, GroundMode, InstancedRenderer, LineRenderer,
    MeshVertex, RenderInstance, StudLodConfig, StudLodLevel, build_baseplate, build_ground_grid_vertices,
    select_stud_lod, select_stud_lod_with_hysteresis,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Minimum interval between LOD-only line buffer re-uploads during rapid camera zoom so
/// zooming across thousands of parts never stalls uploading multi-MB edge buffers every frame.
const LINE_LOD_REUPLOAD_INTERVAL: Duration = Duration::from_millis(180);

/// Number of LOD mesh tiers stored consecutively per distinct part (`Full`, `Simplified`, `Omitted`).
pub const STUD_LOD_TIERS: usize = 3;

/// User-selectable Stud LOD mode in the View menu (issue #19).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StudLodMode {
    /// Dynamically choose per-instance stud detail from projected screen-space pixel size.
    #[default]
    Auto,
    /// Always render full `stud*.dat` geometry.
    ForceFull,
    /// Always render simplified 6-sided prism studs.
    ForceSimplified,
    /// Always omit male stud geometry.
    ForceOmitted,
}

/// World-space edge and conditional line vertices of the model's part instances, one
/// contiguous run per instance in instance order.
#[derive(Clone, Default)]
pub struct LineSet {
    pub edges: Vec<EdgeVertex>,
    pub conds: Vec<ConditionalLineVertex>,
    /// Per instance, the exclusive end offsets of its run in `edges` and `conds`.
    pub ends: Vec<(usize, usize)>,
}

impl LineSet {
    /// Close the current instance's run (everything pushed since the previous call).
    pub fn end_instance(&mut self) {
        self.ends.push((self.edges.len(), self.conds.len()));
    }

    /// Edge and conditional line runs of instance `i` (empty if out of range).
    fn instance_runs(&self, i: usize) -> (&[EdgeVertex], &[ConditionalLineVertex]) {
        let Some(&(edge_end, cond_end)) = self.ends.get(i) else {
            return (&[], &[]);
        };
        let (edge_start, cond_start) = i
            .checked_sub(1)
            .and_then(|p| self.ends.get(p))
            .copied()
            .unwrap_or((0, 0));
        (
            self.edges.get(edge_start..edge_end).unwrap_or(&[]),
            self.conds.get(cond_start..cond_end).unwrap_or(&[]),
        )
    }
}

/// Part lines at the two detail levels the stud LOD tiers need.
///
/// Flattening at `StudDetail::Simplified` and `StudDetail::Omitted` drops every edge and
/// conditional line of male `stud*.dat` sub-files (the simplified prism has no lines), so both
/// reduced tiers share one line set. Each instance draws `full` at the `Full` tier and `reduced`
/// otherwise, so stud outlines never float above omitted studs and line cost drops with distance.
#[derive(Clone, Default)]
pub struct PartLines {
    pub full: LineSet,
    pub reduced: LineSet,
    /// Lines of edge-only parts, which have no mesh instance to pair a run (or an LOD tier) with;
    /// always drawn.
    pub unmeshed: LineSet,
}

/// Append each part instance's lines to `edges`/`conds`: its `full` run when `is_full(i)`, its
/// `reduced` run otherwise; then the lines of parts without an instance.
pub fn assemble_part_lines(
    lines: &PartLines,
    is_full: impl Fn(usize) -> bool,
    edges: &mut Vec<EdgeVertex>,
    conds: &mut Vec<ConditionalLineVertex>,
) {
    for i in 0..lines.full.ends.len() {
        let set = if is_full(i) { &lines.full } else { &lines.reduced };
        let (e, c) = set.instance_runs(i);
        edges.extend_from_slice(e);
        conds.extend_from_slice(c);
    }
    edges.extend_from_slice(&lines.unmeshed.edges);
    conds.extend_from_slice(&lines.unmeshed.conds);
}

/// CPU-side scene snapshot sent to the wgpu viewport callback each frame.
#[derive(Clone, Default)]
pub struct SceneData {
    /// Bumped on every change (instances, lines, ghost overlay).
    pub version: u64,
    /// Bumped only when `mesh_vertices` changes; the viewport re-creates GPU meshes only then.
    pub mesh_version: u64,
    /// Part meshes laid out as `[Full, Simplified, Omitted]` per distinct part (`STUD_LOD_TIERS` each).
    pub mesh_vertices: Arc<Vec<Vec<MeshVertex>>>,
    /// Part instances whose `mesh_id` is the `Full` base index (`part_index * STUD_LOD_TIERS`).
    pub instances: Vec<RenderInstance>,
    /// Overlay lines (selection highlight, gizmo spokes, ghost outline), drawn at every LOD tier.
    pub edges: Vec<EdgeVertex>,
    /// Shaded 3D overlay meshes (e.g. Move/Rotate gizmos), drawn without Stud LOD offsetting.
    pub overlay_meshes: Vec<(Vec<MeshVertex>, [f32; 4])>,
    /// Lines of the first `part_lines.full.ends.len()` part instances, chosen per LOD tier.
    pub part_lines: Arc<PartLines>,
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
    /// Scene version and ground settings that `gpu_meshes`, `instances` and the line buffers
    /// were last built for. Nothing is rebuilt or uploaded while they stay the same.
    uploaded: Option<(u64, GroundConfig)>,
    /// Scene mesh version the part meshes in `gpu_meshes` were uploaded for.
    meshes_version: Option<u64>,
    /// Three LOD meshes (`Full`, `Simplified`, `Omitted`) per scene part, followed by the
    /// baseplate mesh when the baseplate is shown.
    gpu_meshes: Vec<GpuMesh>,
    /// Scene instances (with base `Full` mesh IDs), followed by the baseplate instance when shown.
    instances: Vec<RenderInstance>,
    /// Number of scene part instances at the front of `instances` (excludes the baseplate).
    scene_instance_count: usize,
    /// Per-frame scratch buffer with per-instance LOD offsets applied.
    lod_instances: Vec<RenderInstance>,
    /// Previous frame's LOD tier per part instance (parallel to `instances`), for hysteresis.
    lod_levels: Vec<StudLodLevel>,
    /// Scene version, ground and per-instance "Full tier" flags the line buffers were last
    /// uploaded for; lines are re-assembled only when one of them changes.
    lines_uploaded: Option<(u64, GroundConfig)>,
    line_tiers_uploaded: Vec<bool>,
    /// Per-frame scratch buffer of per-instance "Full tier" flags.
    line_tiers: Vec<bool>,
    /// Reusable CPU scratch buffers for assembling edge & conditional line uploads without
    /// reallocating multi-megabyte vectors on every update.
    line_edges_scratch: Vec<EdgeVertex>,
    line_conds_scratch: Vec<ConditionalLineVertex>,
    /// Timestamp of the last GPU line upload, used to throttle LOD-only re-uploads during fast zoom.
    last_line_upload: Option<Instant>,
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
            uploaded: None,
            meshes_version: None,
            gpu_meshes: Vec::new(),
            instances: Vec::new(),
            scene_instance_count: 0,
            lod_instances: Vec::new(),
            lod_levels: Vec::new(),
            lines_uploaded: None,
            line_tiers_uploaded: Vec::new(),
            line_tiers: Vec::new(),
            line_edges_scratch: Vec::new(),
            line_conds_scratch: Vec::new(),
            last_line_upload: None,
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

    /// Upload meshes and instances for `scene` with `ground`, only if either changed since the
    /// last upload. Lines are uploaded by [`Self::sync_lines`] once LOD tiers are known.
    fn sync_scene(&mut self, device: &wgpu::Device, scene: &SceneData, ground: &GroundConfig) {
        let key = (scene.version, *ground);
        if self.uploaded == Some(key) {
            return;
        }

        if self.meshes_version == Some(scene.mesh_version) {
            // Same parts; drop the old baseplate mesh, if any.
            self.gpu_meshes.truncate(scene.mesh_vertices.len());
        } else {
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
            self.meshes_version = Some(scene.mesh_version);
        }

        let (cx, cz) = scene.model_center_xz;
        self.instances.clear();
        self.instances.extend_from_slice(&scene.instances);
        self.scene_instance_count = scene.instances.len();
        if ground.mode == GroundMode::Baseplate {
            let (mesh, instance) = build_baseplate(device, ground, cx, cz, self.gpu_meshes.len());
            self.gpu_meshes.push(mesh);
            self.instances.push(instance);
        }
        for (i, (verts, rgba)) in scene.overlay_meshes.iter().enumerate() {
            if verts.is_empty() {
                continue;
            }
            let mesh_id = self.gpu_meshes.len();
            self.gpu_meshes
                .push(GpuMesh::from_vertices(device, &format!("overlay-mesh-{i}"), verts));
            self.instances.push(RenderInstance {
                mesh_id,
                color_id: ColorId(0),
                rgba: *rgba,
                transform: Affine3A::IDENTITY,
            });
        }

        self.uploaded = Some(key);
        self.lod_levels.clear();
    }

    /// Upload ground, part and overlay lines, choosing each part instance's line set from its
    /// resolved LOD tier in `lod_instances`.
    ///
    /// Scene or ground changes upload immediately. Pure LOD tier transitions during rapid camera
    /// zooming are throttled by [`LINE_LOD_REUPLOAD_INTERVAL`] (scheduling a trailing repaint so
    /// the final stud outlines snap cleanly once zooming settles).
    fn sync_lines(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &SceneData,
        ground: &GroundConfig,
        egui_ctx: &egui::Context,
    ) {
        let part_count = scene.part_lines.full.ends.len().min(self.lod_instances.len());
        self.line_tiers.clear();
        self.line_tiers.extend(
            self.lod_instances[..part_count]
                .iter()
                .zip(&self.instances)
                .map(|(lod, base)| lod.mesh_id == base.mesh_id),
        );
        let key = (scene.version, *ground);
        let scene_changed = self.lines_uploaded != Some(key);
        let tiers_changed = self.line_tiers != self.line_tiers_uploaded;
        if !scene_changed && !tiers_changed {
            return;
        }
        if !scene_changed
            && let Some(last) = self.last_line_upload
            && let Some(remaining) = LINE_LOD_REUPLOAD_INTERVAL.checked_sub(last.elapsed())
        {
            egui_ctx.request_repaint_after(remaining);
            return;
        }

        let (cx, cz) = scene.model_center_xz;
        self.line_edges_scratch.clear();
        self.line_conds_scratch.clear();
        self.line_edges_scratch
            .extend(build_ground_grid_vertices(ground, cx, cz));
        let tiers = &self.line_tiers;
        assemble_part_lines(
            &scene.part_lines,
            |i| tiers.get(i).copied().unwrap_or(true),
            &mut self.line_edges_scratch,
            &mut self.line_conds_scratch,
        );
        self.line_edges_scratch.extend_from_slice(&scene.edges);
        self.lines
            .upload(device, queue, &self.line_edges_scratch, &self.line_conds_scratch);

        self.lines_uploaded = Some(key);
        self.last_line_upload = Some(Instant::now());
        std::mem::swap(&mut self.line_tiers_uploaded, &mut self.line_tiers);
    }
}

/// Offset within a part's `[Full, Simplified, Omitted]` LOD triad.
pub fn lod_tier_offset(level: StudLodLevel) -> usize {
    match level {
        StudLodLevel::Full => 0,
        StudLodLevel::Simplified => 1,
        StudLodLevel::Omitted => 2,
    }
}

/// Populate `out` with `instances`, offsetting `mesh_id` for the first `scene_instance_count`
/// part instances according to `mode` and projected stud size in `camera`.
///
/// `levels` holds the previous tier per part instance. In `Auto` mode it is fed to the hysteresis
/// selector so tiers do not flicker at a threshold; when its length does not match the part count
/// (fresh scene) it is reseeded from the stateless selector.
///
/// Trailing non-part instances (such as the baseplate) keep their `mesh_id` unchanged.
pub fn resolve_lod_instances(
    instances: &[RenderInstance],
    scene_instance_count: usize,
    camera: &Camera,
    viewport_height_px: f32,
    mode: StudLodMode,
    levels: &mut Vec<StudLodLevel>,
    out: &mut Vec<RenderInstance>,
) {
    out.clear();
    out.extend_from_slice(instances);
    let config = StudLodConfig::default();
    let count = scene_instance_count.min(out.len());
    let fresh = levels.len() != count;
    if fresh {
        levels.clear();
        levels.resize(count, StudLodLevel::Full);
    }
    for (inst, prev) in out[..count].iter_mut().zip(levels.iter_mut()) {
        let pos = Vec3::from(inst.transform.translation);
        let level = match mode {
            StudLodMode::Auto if fresh => select_stud_lod(camera, pos, viewport_height_px, &config),
            StudLodMode::Auto => select_stud_lod_with_hysteresis(camera, pos, viewport_height_px, &config, *prev),
            StudLodMode::ForceFull => StudLodLevel::Full,
            StudLodMode::ForceSimplified => StudLodLevel::Simplified,
            StudLodMode::ForceOmitted => StudLodLevel::Omitted,
        };
        *prev = level;
        inst.mesh_id += lod_tier_offset(level);
    }
}

/// `egui_wgpu::CallbackTrait` implementation rendering the 3D viewport into an MSAA target
/// and blitting it into egui's central panel.
pub struct ViewportCallback {
    pub camera: Camera,
    pub ground: GroundConfig,
    pub stud_lod: StudLodMode,
    pub scene: Arc<SceneData>,
    pub egui_ctx: egui::Context,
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

        let w = self.width.max(1);
        let h = self.height.max(1);
        res.ensure_targets(device, w, h);
        res.sync_scene(device, &self.scene, &self.ground);
        resolve_lod_instances(
            &res.instances,
            res.scene_instance_count,
            &self.camera,
            h as f32,
            self.stud_lod,
            &mut res.lod_levels,
            &mut res.lod_instances,
        );
        res.sync_lines(device, queue, &self.scene, &self.ground, &self.egui_ctx);

        if let (Some(resolved_view), Some(msaa_view)) = (&res.resolved_view, &res.msaa_view) {
            res.instanced.render_scene(
                device,
                queue,
                resolved_view,
                Some(msaa_view),
                w,
                h,
                wgpu::Color {
                    r: 0.11,
                    g: 0.13,
                    b: 0.16,
                    a: 1.0,
                },
                &self.camera,
                &res.gpu_meshes,
                &res.lod_instances,
                Some(&res.lines),
            );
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

#[cfg(test)]
mod tests {
    use super::*;
    use quickbrick_core::{Affine3A, ColorId};

    fn dummy_instance(mesh_id: usize, pos: Vec3) -> RenderInstance {
        RenderInstance {
            mesh_id,
            color_id: ColorId(4),
            rgba: [1.0, 0.0, 0.0, 1.0],
            transform: Affine3A::from_translation(pos),
        }
    }

    #[test]
    fn resolve_lod_selects_tiers_by_distance_and_leaves_baseplate_untouched() {
        // Two parts (base mesh IDs 0 and 3) plus a trailing baseplate at mesh_id 6.
        let instances = vec![
            dummy_instance(0, Vec3::ZERO),
            dummy_instance(STUD_LOD_TIERS, Vec3::ZERO),
            dummy_instance(2 * STUD_LOD_TIERS, Vec3::ZERO),
        ];
        let mut cam = Camera {
            target: Vec3::ZERO,
            distance: 150.0,
            ..Camera::default()
        };
        let mut out = Vec::new();
        let mut levels = Vec::new();

        // Close up -> Full (+0)
        resolve_lod_instances(&instances, 2, &cam, 800.0, StudLodMode::Auto, &mut levels, &mut out);
        assert_eq!(out[0].mesh_id, 0);
        assert_eq!(out[1].mesh_id, 3);
        assert_eq!(out[2].mesh_id, 6, "baseplate must not be LOD-offset");

        // Mid distance -> Simplified (+1)
        cam.distance = 2_000.0;
        resolve_lod_instances(&instances, 2, &cam, 800.0, StudLodMode::Auto, &mut levels, &mut out);
        assert_eq!(out[0].mesh_id, 1);
        assert_eq!(out[1].mesh_id, 4);
        assert_eq!(out[2].mesh_id, 6);

        // Far away -> Omitted (+2)
        cam.distance = 8_000.0;
        resolve_lod_instances(&instances, 2, &cam, 800.0, StudLodMode::Auto, &mut levels, &mut out);
        assert_eq!(out[0].mesh_id, 2);
        assert_eq!(out[1].mesh_id, 5);
        assert_eq!(out[2].mesh_id, 6);

        // Manual override ignores camera distance.
        resolve_lod_instances(
            &instances,
            2,
            &cam,
            800.0,
            StudLodMode::ForceFull,
            &mut levels,
            &mut out,
        );
        assert_eq!(out[0].mesh_id, 0);
        assert_eq!(out[1].mesh_id, 3);
        assert_eq!(out[2].mesh_id, 6);
    }

    #[test]
    fn resolve_lod_hysteresis_keeps_tier_when_size_oscillates_at_threshold() {
        let instances = vec![dummy_instance(0, Vec3::ZERO)];
        let cfg = StudLodConfig::default();
        let mut cam = Camera {
            target: Vec3::ZERO,
            ..Camera::default()
        };
        // Find the distance where the stateless selector flips Full -> Simplified.
        let flip = (1..20_000)
            .map(|d| d as f32)
            .find(|&d| {
                cam.distance = d;
                select_stud_lod(&cam, Vec3::ZERO, 800.0, &cfg) != StudLodLevel::Full
            })
            .unwrap_or(20_000.0);
        let mut levels = Vec::new();
        let mut out = Vec::new();
        cam.distance = flip - 10.0;
        resolve_lod_instances(&instances, 1, &cam, 800.0, StudLodMode::Auto, &mut levels, &mut out);
        let start = out[0].mesh_id;
        assert_eq!(start, 0, "starts Full just inside the threshold");
        // Jitter by about +/-1% around the threshold, well inside the 10% band.
        for i in 0..20 {
            cam.distance = flip * if i % 2 == 0 { 1.01 } else { 0.99 };
            resolve_lod_instances(&instances, 1, &cam, 800.0, StudLodMode::Auto, &mut levels, &mut out);
            assert_eq!(out[0].mesh_id, start, "tier flickered at frame {i}");
        }
    }

    #[test]
    fn instances_below_full_tier_draw_reduced_lines_without_stud_outlines() {
        let edge = |x: f32| EdgeVertex {
            position: [x, 0.0, 0.0],
            color: [0.0, 0.0, 0.0, 1.0],
        };
        let cond = |x: f32| {
            ConditionalLineVertex::pair(
                Vec3::new(x, 0.0, 0.0),
                Vec3::new(x, 1.0, 0.0),
                Vec3::ZERO,
                Vec3::ONE,
                [0.0; 4],
            )
        };
        // Instance 0: body edge 1 + stud edge 2 + stud cond 3; instance 1: body edge 10 + stud edge 20.
        let mut lines = PartLines::default();
        lines.full.edges.extend([edge(1.0), edge(1.0), edge(2.0), edge(2.0)]);
        lines.full.conds.extend(cond(3.0));
        lines.full.end_instance();
        lines
            .full
            .edges
            .extend([edge(10.0), edge(10.0), edge(20.0), edge(20.0)]);
        lines.full.end_instance();
        lines.reduced.edges.extend([edge(1.0), edge(1.0)]);
        lines.reduced.end_instance();
        lines.reduced.edges.extend([edge(10.0), edge(10.0)]);
        lines.reduced.end_instance();

        let xs = |e: &[EdgeVertex]| e.iter().map(|v| v.position[0]).collect::<Vec<_>>();

        let (mut edges, mut conds) = (Vec::new(), Vec::new());
        assemble_part_lines(&lines, |_| true, &mut edges, &mut conds);
        assert_eq!(xs(&edges), [1.0, 1.0, 2.0, 2.0, 10.0, 10.0, 20.0, 20.0]);
        assert_eq!(conds.len(), 2);

        // Instance 0 near (Full), instance 1 far (Simplified/Omitted): only 1 keeps stud lines.
        let (mut edges, mut conds) = (Vec::new(), Vec::new());
        assemble_part_lines(&lines, |i| i == 0, &mut edges, &mut conds);
        assert_eq!(xs(&edges), [1.0, 1.0, 2.0, 2.0, 10.0, 10.0]);
        assert_eq!(conds.len(), 2);

        // Everything far: no stud edges or conditional lines remain.
        let (mut edges, mut conds) = (Vec::new(), Vec::new());
        assemble_part_lines(&lines, |_| false, &mut edges, &mut conds);
        assert_eq!(xs(&edges), [1.0, 1.0, 10.0, 10.0]);
        assert!(conds.is_empty());
    }
}
