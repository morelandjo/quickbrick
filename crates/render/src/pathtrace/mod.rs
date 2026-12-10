//! M11 offline & photoreal path tracer (RFC 0002): shared flat 2-level BVH + PBR materials with
//! both a `wgpu` WGSL compute GPU backend and a multi-core CPU reference/fallback backend.

pub mod animation;
pub mod bvh;
pub mod cpu;
pub mod gpu;
pub mod hdri;

use crate::camera::Camera;
use crate::harness::{RenderError, encode_png};
pub use animation::{PtAnimatedScene, VideoAnimationConfig, VideoBuildAnimation, VideoBuildOrder};
pub use bvh::PtMaterial;
use bvh::{BvhNode, PtInstance, PtTriangle, build_blas, build_tlas, transform_aabb};
use cpu::CpuPathTracer;
use gpu::GpuPathTracer;
pub use hdri::{HdriError, MAX_FLOOR_TEXTURE_FILE_BYTES, MAX_HDRI_FILE_BYTES, PtEnvMap, PtFloorTexture};
use quickbrick_core::{Affine3A, Vec3};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Execution backend for path tracing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderBackend {
    /// Prefer high-performance GPU, falling back to integrated/low-power GPU, then multi-core CPU.
    #[default]
    Auto,
    /// Prefer discrete/high-performance GPU, falling back to integrated GPU, then CPU on error.
    Gpu,
    /// Prefer integrated/low-power GPU, falling back to multi-core CPU on error.
    GpuLowPower,
    /// Run directly on all available CPU cores.
    Cpu,
}

impl RenderBackend {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Gpu, Self::GpuLowPower, Self::Cpu];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (GPU -> iGPU -> CPU)",
            Self::Gpu => "Discrete GPU (-> iGPU -> CPU)",
            Self::GpuLowPower => "Integrated GPU (-> CPU)",
            Self::Cpu => "CPU (Multi-core)",
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gpu => "gpu",
            Self::GpuLowPower => "igpu",
            Self::Cpu => "cpu",
        }
    }

    #[must_use]
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "gpu" | "dgpu" | "discrete" => Self::Gpu,
            "igpu" | "internal" | "integrated" | "low_power" | "low-power" => Self::GpuLowPower,
            "cpu" => Self::Cpu,
            _ => Self::Auto,
        }
    }
}

/// Studio lighting rig preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StudioPreset {
    #[default]
    StudioLight,
    StudioDark,
    StudioWarm,
    ThreePoint,
    OutdoorDaylight,
}

impl StudioPreset {
    pub const ALL: [Self; 5] = [
        Self::StudioLight,
        Self::StudioDark,
        Self::StudioWarm,
        Self::ThreePoint,
        Self::OutdoorDaylight,
    ];

    #[must_use]
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::StudioLight => 0,
            Self::StudioDark => 1,
            Self::StudioWarm => 2,
            Self::ThreePoint => 3,
            Self::OutdoorDaylight => 4,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::StudioLight => "Studio Light",
            Self::StudioDark => "Studio Dark",
            Self::StudioWarm => "Warm Key",
            Self::ThreePoint => "Three-Point Rig",
            Self::OutdoorDaylight => "Outdoor Daylight",
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StudioLight => "light",
            Self::StudioDark => "dark",
            Self::StudioWarm => "warm",
            Self::ThreePoint => "three_point",
            Self::OutdoorDaylight => "daylight",
        }
    }

    #[must_use]
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::StudioDark,
            "warm" => Self::StudioWarm,
            "three_point" | "three-point" | "3point" => Self::ThreePoint,
            "daylight" | "outdoor" | "sun" => Self::OutdoorDaylight,
            _ => Self::StudioLight,
        }
    }

    /// Default sRGB background colour for this studio preset.
    #[must_use]
    pub const fn default_background_color(self) -> [u8; 3] {
        match self {
            Self::StudioLight => [225, 228, 233],
            Self::StudioDark => [32, 37, 46],
            Self::StudioWarm => [222, 212, 198],
            Self::ThreePoint => [48, 54, 66],
            Self::OutdoorDaylight => [206, 222, 240],
        }
    }
}

/// Studio backdrop mode behind the rendered model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundMode {
    /// Seamless lit studio cyclorama floor + matching backdrop tinted by `background_color`.
    #[default]
    Cyclorama,
    /// Flat static `background_color` behind the model (no studio floor, exact `#RRGGBB` fill).
    SolidColor,
    /// Visible environment dome or loaded HDRI behind the model (with optional studio floor).
    Environment,
}

impl BackgroundMode {
    pub const ALL: [Self; 3] = [Self::Cyclorama, Self::SolidColor, Self::Environment];

    #[must_use]
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Cyclorama => 0,
            Self::SolidColor => 1,
            Self::Environment => 2,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cyclorama => "Cyclorama",
            Self::SolidColor => "Static Color",
            Self::Environment => "Environment / HDRI",
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cyclorama => "cyclorama",
            Self::SolidColor => "solid",
            Self::Environment => "environment",
        }
    }

    #[must_use]
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "solid" | "static" => Self::SolidColor,
            "environment" | "env" | "hdri" => Self::Environment,
            _ => Self::Cyclorama,
        }
    }
}

/// Invert the ACES filmic curve for a target linear colour `y` in `[0, 1]` so static-colour
/// backgrounds survive tonemapping and anti-alias cleanly at brick silhouettes.
pub(crate) fn inv_aces_linear(rgb: [f32; 3]) -> [f32; 3] {
    [inv_aces_ch(rgb[0]), inv_aces_ch(rgb[1]), inv_aces_ch(rgb[2])]
}

fn inv_aces_ch(y_in: f32) -> f32 {
    let y = y_in.clamp(0.0, 0.992);
    // Solve (a*x^2 + b*x) / (c*x^2 + d*x + e) = y  =>  (a - c*y)*x^2 + (b - d*y)*x - e*y = 0
    let qa = 2.51 - 2.43 * y;
    let qb = 0.03 - 0.59 * y;
    let qc = -0.14 * y;
    let disc = (qb * qb - 4.0 * qa * qc).max(0.0);
    ((-qb + disc.sqrt()) / (2.0 * qa)).max(0.0)
}

/// Adjustable studio lighting & tonemapping parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PtLighting {
    /// Exposure compensation in stops (EV), applied as `2^exposure_ev` before ACES tonemapping.
    pub exposure_ev: f32,
    /// Multiplier on the studio key light intensity (`0.0` = ambient only, `1.0` = balanced studio).
    pub key_intensity: f32,
    /// Horizontal angle of the key light in degrees (`0..=360`).
    pub key_azimuth_deg: f32,
    /// Vertical elevation of the key light above the horizon in degrees (`0..=89`).
    pub key_elevation_deg: f32,
    /// Angular softness radius of the key light (`0.0` = sharp sun, `0.25` = soft studio softbox).
    pub shadow_softness: f32,
    /// Artistic shadow contrast (`0.0` = pure physical, `1.0` = suppress ambient fill inside occluded
    /// key-light shadows for crisp, dark dramatic shadows even in bright studios).
    pub shadow_contrast: f32,
    /// Multiplier on the surrounding studio dome / HDRI environment (`0.0..=2.0`).
    pub env_intensity: f32,
    /// Strength of procedural brick micro-bevels and seam darkening (`0.0` = off, `0.45` = default, `1.0` = strong).
    pub brick_seams: f32,
    /// Horizontal rotation of a loaded equirectangular HDRI environment in degrees (`0..=360`).
    pub hdri_rotation_deg: f32,
    /// Vertical horizon tilt of a loaded equirectangular HDRI in degrees (`-45..=45`). Positive
    /// values pull the upper sky/clouds downward into frame behind a downward-pitched camera.
    pub hdri_horizon_tilt_deg: f32,
    /// Brightness multiplier on the visible HDRI background (`0.1..=3.0`, default `1.0`),
    /// independent of `env_intensity` (which controls ambient/indirect brick lighting).
    pub hdri_bg_brightness: f32,
    /// World-space tile size in LDU for a custom floor texture (`20..=2000`, default `240` = 12 studs).
    pub floor_tile_ldu: f32,
    /// Horizontal radius in LDU of the studio floor disc around the model center (`0.0` = infinite).
    pub floor_distance_ldu: f32,
}

impl Default for PtLighting {
    fn default() -> Self {
        Self {
            exposure_ev: 0.0,
            key_intensity: 1.0,
            key_azimuth_deg: 38.0,
            key_elevation_deg: 50.0,
            shadow_softness: 0.08,
            shadow_contrast: 0.0,
            env_intensity: 0.85,
            brick_seams: 0.45,
            hdri_rotation_deg: 0.0,
            hdri_horizon_tilt_deg: 0.0,
            hdri_bg_brightness: 1.0,
            floor_tile_ldu: 240.0,
            floor_distance_ldu: 0.0,
        }
    }
}

impl PtLighting {
    /// Unit vector pointing from the scene *toward* the key light in LDraw coordinates (`-Y` is up).
    #[must_use]
    pub fn key_direction(self) -> Vec3 {
        let az = self.key_azimuth_deg.to_radians();
        let el = self.key_elevation_deg.clamp(0.0, 89.0).to_radians();
        let cos_el = el.cos();
        Vec3::new(az.sin() * cos_el, -el.sin(), -az.cos() * cos_el).normalize_or_zero()
    }

    /// Linear exposure multiplier (`2^exposure_ev`).
    #[must_use]
    pub fn exposure_scale(self) -> f32 {
        2.0_f32.powf(self.exposure_ev.clamp(-4.0, 4.0))
    }
}

/// Maximum number of local point lights evaluated per render (fits comfortably in the GPU uniform
/// buffer without adding extra storage bindings beyond WebGPU's default limit of 8).
pub const MAX_PT_POINT_LIGHTS: usize = 32;

/// Local omnidirectional point/spherical light source (e.g., torch, lantern, interior window glow).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PtPointLight {
    /// World-space position in LDraw LDU coordinates (`-Y` is up).
    pub position: [f32; 3],
    /// sRGB colour tint of the emitted light.
    pub color: [u8; 3],
    /// Luminous power multiplier (`1.0` brightly illuminates roughly a 100 LDU / 5-stud radius).
    pub intensity: f32,
    /// Emitting bulb radius in LDU (clamped to `0.5..=100.0`); larger values cast softer local shadows.
    pub radius: f32,
}

impl Default for PtPointLight {
    fn default() -> Self {
        Self {
            position: [0.0, -40.0, 0.0],
            color: [255, 198, 122],
            intensity: 8.0,
            radius: 6.0,
        }
    }
}

/// Render parameters for an offline or progressive photoreal render.
#[derive(Debug, Clone, PartialEq)]
pub struct PtConfig {
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub max_bounces: u32,
    pub studio: StudioPreset,
    pub background: BackgroundMode,
    pub background_color: [u8; 3],
    pub floor_color: [u8; 3],
    pub show_floor: bool,
    pub floor_y: f32,
    pub backend: RenderBackend,
    pub lighting: PtLighting,
    /// Optional local point lights (up to [`MAX_PT_POINT_LIGHTS`] evaluated per render).
    pub point_lights: Vec<PtPointLight>,
}

impl Default for PtConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            samples: 64,
            max_bounces: 5,
            studio: StudioPreset::StudioLight,
            background: BackgroundMode::Cyclorama,
            background_color: StudioPreset::StudioLight.default_background_color(),
            floor_color: StudioPreset::StudioLight.default_background_color(),
            show_floor: true,
            floor_y: 24.0,
            backend: RenderBackend::Auto,
            lighting: PtLighting::default(),
            point_lights: Vec::new(),
        }
    }
}

/// Input mesh for building a BLAS in [`PtScene`]: list of `(v0, v1, v2, normal)` triangles.
#[derive(Debug, Clone, Default)]
pub struct PtMeshInput {
    pub triangles: Vec<([Vec3; 3], Vec3)>,
}

/// Input placement referencing a mesh index and material index.
#[derive(Debug, Clone, Copy)]
pub struct PtPlacementInput {
    pub mesh_index: usize,
    pub material_index: usize,
    pub transform: Affine3A,
    /// Zero-based instruction-manual build step index (`0` when no `0 STEP` markers exist).
    pub step: u32,
    /// Index of the model placement this entry came from. A multi-colour part is split into one
    /// entry per colour; entries with the same `source` move together in build animations.
    pub source: usize,
}

/// Flat 2-level BVH scene shared identically by GPU compute and CPU backends.
#[derive(Debug, Clone)]
pub struct PtScene {
    pub tlas_nodes: Vec<BvhNode>,
    pub blas_nodes: Vec<BvhNode>,
    pub triangles: Vec<PtTriangle>,
    pub instances: Vec<PtInstance>,
    pub materials: Vec<PtMaterial>,
    pub bounds: Option<(Vec3, Vec3)>,
    pub bvh_build_time: Duration,
    /// Optional equirectangular HDRI environment map (`.hdr`, `.exr`, `.png`, `.jpg`).
    pub env_map: Option<Arc<PtEnvMap>>,
    /// Optional tiled albedo texture mapped onto the studio floor plane.
    pub floor_texture: Option<Arc<PtFloorTexture>>,
}

impl PtScene {
    /// Horizontal `(x, z)` centre of the studio floor disc: the centre of the *completed* model's
    /// bounds, so the disc stays still while an animation adds bricks. Both backends use this.
    #[must_use]
    pub fn floor_center_xz(&self) -> (f32, f32) {
        self.bounds.map_or((0.0, 0.0), |(min, max)| {
            let center = (min + max) * 0.5;
            (center.x, center.z)
        })
    }

    /// Build a 2-level BVH (per-mesh BLAS + scene TLAS) from unique part meshes, materials, and
    /// placed instances.
    #[must_use]
    pub fn build(meshes: &[PtMeshInput], materials: Vec<PtMaterial>, placements: &[PtPlacementInput]) -> Self {
        let start = Instant::now();
        let mut blas_nodes = Vec::new();
        let mut triangles = Vec::new();
        let mut blas_meta: Vec<Option<(u32, (Vec3, Vec3))>> = Vec::with_capacity(meshes.len());

        for mesh in meshes {
            if mesh.triangles.is_empty() {
                blas_meta.push(None);
                continue;
            }
            let base = triangles.len() as u32;
            for &(verts, normal) in &mesh.triangles {
                triangles.push(PtTriangle::new(verts[0], verts[1], verts[2], normal));
            }
            let slice = &mut triangles[base as usize..];
            let (root, local_aabb) = build_blas(slice, base, &mut blas_nodes);
            blas_meta.push(Some((root, local_aabb)));
        }

        let mut instances = Vec::with_capacity(placements.len());
        let mut world_aabbs = Vec::with_capacity(placements.len());
        let mut scene_bounds: Option<(Vec3, Vec3)> = None;

        for p in placements {
            let Some(Some((blas_root, (lmin, lmax)))) = blas_meta.get(p.mesh_index).copied() else {
                continue;
            };
            let mat_id = (p.material_index.min(materials.len().saturating_sub(1))) as u32;
            let Some(inst) = PtInstance::from_transform(p.transform, blas_root, mat_id) else {
                continue;
            };
            let (wmin, wmax) = transform_aabb(lmin, lmax, p.transform);
            scene_bounds = Some(match scene_bounds {
                Some((cmin, cmax)) => (cmin.min(wmin), cmax.max(wmax)),
                None => (wmin, wmax),
            });
            instances.push(inst);
            world_aabbs.push((wmin, wmax));
        }

        let mut tlas_nodes = Vec::new();
        build_tlas(&mut instances, &world_aabbs, &mut tlas_nodes);

        Self {
            tlas_nodes,
            blas_nodes,
            triangles,
            instances,
            materials,
            bounds: scene_bounds,
            bvh_build_time: start.elapsed(),
            env_map: None,
            floor_texture: None,
        }
    }

    /// Attach or replace an equirectangular HDRI environment map on this scene.
    #[must_use]
    pub fn with_env_map(mut self, env_map: Option<Arc<PtEnvMap>>) -> Self {
        self.env_map = env_map;
        self
    }

    /// Attach or replace a tiled floor albedo texture on this scene.
    #[must_use]
    pub fn with_floor_texture(mut self, floor_texture: Option<Arc<PtFloorTexture>>) -> Self {
        self.floor_texture = floor_texture;
        self
    }
}

/// Summary statistics returned by an offline render.
#[derive(Debug, Clone)]
pub struct PtStats {
    pub backend_used: &'static str,
    pub adapter_name: Option<String>,
    pub fallback_reason: Option<String>,
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub instances: usize,
    pub unique_triangles: usize,
    pub bvh_build_time: Duration,
    pub render_time: Duration,
    /// Number of GPU tiles the image was rendered in (1 when untiled or on the CPU).
    pub tiles: usize,
}

enum SessionInner {
    GpuHighPerf(Box<GpuPathTracer>),
    GpuLowPower(Box<GpuPathTracer>),
    Cpu(CpuPathTracer),
}

/// Progressive path-tracing session supporting GPU compute (discrete & integrated) and CPU
/// backends with automatic fallback (`discrete GPU -> integrated GPU -> CPU`).
pub struct PtSession {
    inner: SessionInner,
    config: PtConfig,
    inv_view_proj: quickbrick_core::Mat4,
    backend_used: &'static str,
    adapter_name: Option<String>,
    fallback_reason: Option<String>,
}

impl PtSession {
    /// Create a new progressive render session for `scene`, `camera`, and `config`.
    ///
    /// On GPU errors, automatically falls back from discrete/high-performance GPU to
    /// integrated/low-power GPU, and finally to multi-core CPU.
    pub fn new(scene: &PtScene, camera: &Camera, config: PtConfig) -> Result<Self, RenderError> {
        let aspect = (config.width.max(1) as f32) / (config.height.max(1) as f32);
        let inv_view_proj = camera.view_proj(aspect).inverse();

        let (inner, backend_used, adapter_name, fallback_reason) = match config.backend {
            RenderBackend::Auto | RenderBackend::Gpu => {
                match GpuPathTracer::new_high_performance(scene, config.width, config.height, config.samples) {
                    Ok(gpu) => {
                        let name = gpu.adapter_name().to_owned();
                        (SessionInner::GpuHighPerf(Box::new(gpu)), "gpu", Some(name), None)
                    }
                    Err(high_err) => {
                        match GpuPathTracer::new_low_power(scene, config.width, config.height, config.samples) {
                            Ok(igpu) => {
                                let name = igpu.adapter_name().to_owned();
                                (
                                    SessionInner::GpuLowPower(Box::new(igpu)),
                                    "igpu",
                                    Some(name),
                                    Some(format!(
                                        "High-performance GPU unavailable ({high_err}); fell back to integrated GPU"
                                    )),
                                )
                            }
                            Err(low_err) => (
                                SessionInner::Cpu(CpuPathTracer::new(config.width, config.height)),
                                "cpu",
                                None,
                                Some(format!(
                                    "GPU unavailable (high-perf: {high_err}; integrated: {low_err}); fell back to CPU"
                                )),
                            ),
                        }
                    }
                }
            }
            RenderBackend::GpuLowPower => {
                match GpuPathTracer::new_low_power(scene, config.width, config.height, config.samples) {
                    Ok(igpu) => {
                        let name = igpu.adapter_name().to_owned();
                        (SessionInner::GpuLowPower(Box::new(igpu)), "igpu", Some(name), None)
                    }
                    Err(low_err) => (
                        SessionInner::Cpu(CpuPathTracer::new(config.width, config.height)),
                        "cpu",
                        None,
                        Some(format!("Integrated GPU unavailable ({low_err}); fell back to CPU")),
                    ),
                }
            }
            RenderBackend::Cpu => (
                SessionInner::Cpu(CpuPathTracer::new(config.width, config.height)),
                "cpu",
                None,
                None,
            ),
        };

        Ok(Self {
            inner,
            config,
            inv_view_proj,
            backend_used,
            adapter_name,
            fallback_reason,
        })
    }

    #[must_use]
    pub const fn backend_used(&self) -> &'static str {
        self.backend_used
    }

    #[must_use]
    pub const fn is_gpu(&self) -> bool {
        matches!(self.inner, SessionInner::GpuHighPerf(_) | SessionInner::GpuLowPower(_))
    }

    #[must_use]
    pub fn adapter_name(&self) -> Option<&str> {
        self.adapter_name.as_deref()
    }

    #[must_use]
    pub fn fallback_reason(&self) -> Option<&str> {
        self.fallback_reason.as_deref()
    }

    /// If the active GPU backend hit a runtime error, step down to the next fallback tier
    /// (`discrete GPU -> integrated GPU -> CPU`). Returns `true` if a lower tier is now active.
    pub fn fallback_on_error(&mut self, scene: &PtScene, err: &RenderError) -> bool {
        match &self.inner {
            SessionInner::GpuHighPerf(_) => {
                match GpuPathTracer::new_low_power(scene, self.config.width, self.config.height, self.config.samples) {
                    Ok(igpu) => {
                        let name = igpu.adapter_name().to_owned();
                        self.inner = SessionInner::GpuLowPower(Box::new(igpu));
                        self.backend_used = "igpu";
                        self.adapter_name = Some(name);
                        self.fallback_reason = Some(format!(
                            "High-performance GPU error ({err}); fell back to integrated GPU"
                        ));
                    }
                    Err(low_err) => {
                        self.inner = SessionInner::Cpu(CpuPathTracer::new(self.config.width, self.config.height));
                        self.backend_used = "cpu";
                        self.adapter_name = None;
                        self.fallback_reason = Some(format!(
                            "GPU error ({err}; integrated GPU: {low_err}); fell back to CPU"
                        ));
                    }
                }
                true
            }
            SessionInner::GpuLowPower(_) => {
                self.inner = SessionInner::Cpu(CpuPathTracer::new(self.config.width, self.config.height));
                self.backend_used = "cpu";
                self.adapter_name = None;
                self.fallback_reason = Some(format!("Integrated GPU error ({err}); fell back to CPU"));
                true
            }
            SessionInner::Cpu(_) => false,
        }
    }

    /// Number of GPU tiles the image is rendered in (1 when untiled or on the CPU). With more
    /// than one tile, tiles are rendered one after another; see [`GpuPathTracer::step_samples`].
    #[must_use]
    pub fn tile_count(&self) -> usize {
        match &self.inner {
            SessionInner::GpuHighPerf(g) | SessionInner::GpuLowPower(g) => g.tile_count(),
            SessionInner::Cpu(_) => 1,
        }
    }

    #[must_use]
    pub const fn dimensions(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// Reuse the already-uploaded GPU/CPU buffers for a new camera pose or lighting/background
    /// config at the same `(width, height)`. Resets sample accumulation to 0 without re-uploading
    /// the BVH. Returns `false` if dimensions or backend changed and a new session is required.
    pub fn reset_view_and_config(&mut self, camera: &Camera, config: PtConfig) -> bool {
        if config.width != self.config.width
            || config.height != self.config.height
            || config.backend != self.config.backend
        {
            return false;
        }
        let aspect = (config.width.max(1) as f32) / (config.height.max(1) as f32);
        self.inv_view_proj = camera.view_proj(aspect).inverse();
        let new_samples = config.samples;
        self.config = config;
        match &mut self.inner {
            SessionInner::GpuHighPerf(g) | SessionInner::GpuLowPower(g) => g.reset_samples(new_samples),
            SessionInner::Cpu(c) => c.reset_samples(),
        }
        true
    }

    #[must_use]
    pub fn samples_done(&self) -> u32 {
        match &self.inner {
            SessionInner::GpuHighPerf(g) | SessionInner::GpuLowPower(g) => g.samples_done(),
            SessionInner::Cpu(c) => c.samples_done(),
        }
    }

    /// Accumulate `batch_samples` additional samples per pixel.
    ///
    /// A GPU error here counts no samples and returns 0; the GPU backend keeps the error and
    /// returns it from [`Self::readback_rgba8`], which is where callers run
    /// [`Self::fallback_on_error`].
    pub fn step_samples(&mut self, scene: &PtScene, batch_samples: u32, cancel: Option<&AtomicBool>) -> u32 {
        match &mut self.inner {
            SessionInner::GpuHighPerf(g) | SessionInner::GpuLowPower(g) => g
                .step_samples(
                    self.inv_view_proj,
                    self.config.studio,
                    self.config.background,
                    self.config.background_color,
                    self.config.floor_color,
                    self.config.max_bounces,
                    self.config.floor_y,
                    self.config.show_floor,
                    self.config.lighting,
                    &self.config.point_lights,
                    batch_samples,
                )
                .unwrap_or(0),
            SessionInner::Cpu(c) => c.step_samples(
                scene,
                self.inv_view_proj,
                self.config.studio,
                self.config.background,
                self.config.background_color,
                self.config.floor_color,
                self.config.max_bounces,
                self.config.floor_y,
                self.config.show_floor,
                self.config.lighting,
                &self.config.point_lights,
                batch_samples,
                cancel,
            ),
        }
    }

    /// Return the current tonemapped RGBA8 image.
    pub fn readback_rgba8(&self) -> Result<Vec<u8>, RenderError> {
        match &self.inner {
            SessionInner::GpuHighPerf(g) | SessionInner::GpuLowPower(g) => g.readback_rgba8(),
            SessionInner::Cpu(c) => Ok(c.tonemap_rgba8(self.config.lighting.exposure_scale())),
        }
    }
}

/// Render `scene` offline to an RGBA8 image buffer plus timing statistics.
///
/// Automatically falls back `discrete GPU -> integrated GPU -> CPU` if a GPU error occurs during
/// initialisation or readback.
pub fn render_to_rgba8(scene: &PtScene, camera: &Camera, config: PtConfig) -> Result<(Vec<u8>, PtStats), RenderError> {
    let (width, height, target_samples) = (config.width, config.height, config.samples.max(1));
    let mut session = PtSession::new(scene, camera, config)?;
    let start = Instant::now();
    loop {
        // Run in small batches (4 samples on GPU, 2 on CPU) so GPUs never hit OS TDR timeouts.
        let batch = if session.is_gpu() { 4 } else { 2 };
        let mut remaining = target_samples;
        while remaining > 0 {
            let step = remaining.min(batch);
            session.step_samples(scene, step, None);
            remaining -= step;
        }
        match session.readback_rgba8() {
            Ok(rgba) => {
                let stats = PtStats {
                    backend_used: session.backend_used(),
                    adapter_name: session.adapter_name().map(str::to_owned),
                    fallback_reason: session.fallback_reason().map(str::to_owned),
                    width,
                    height,
                    samples: session.samples_done(),
                    instances: scene.instances.len(),
                    unique_triangles: scene.triangles.len(),
                    bvh_build_time: scene.bvh_build_time,
                    render_time: start.elapsed(),
                    tiles: session.tile_count(),
                };
                return Ok((rgba, stats));
            }
            Err(err) if session.fallback_on_error(scene, &err) => {
                // Retry on the lower tier (integrated GPU -> CPU).
            }
            Err(err) => return Err(err),
        }
    }
}

/// Render `scene` offline directly to encoded PNG bytes plus timing statistics.
pub fn render_to_png(scene: &PtScene, camera: &Camera, config: PtConfig) -> Result<(Vec<u8>, PtStats), RenderError> {
    let (width, height) = (config.width, config.height);
    let (rgba, stats) = render_to_rgba8(scene, camera, config)?;
    let png_bytes = encode_png(width, height, &rgba)?;
    Ok((png_bytes, stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::CameraPreset;
    use quickbrick_core::ColorFinish;

    pub(super) fn unit_cube_mesh() -> PtMeshInput {
        let lo = Vec3::new(-20.0, 0.0, -20.0);
        let hi = Vec3::new(20.0, 24.0, 20.0);
        let faces = [
            // Top (-Y)
            (
                [
                    Vec3::new(lo.x, lo.y, lo.z),
                    Vec3::new(hi.x, lo.y, lo.z),
                    Vec3::new(hi.x, lo.y, hi.z),
                    Vec3::new(lo.x, lo.y, hi.z),
                ],
                Vec3::NEG_Y,
            ),
            // Bottom (+Y)
            (
                [
                    Vec3::new(lo.x, hi.y, lo.z),
                    Vec3::new(lo.x, hi.y, hi.z),
                    Vec3::new(hi.x, hi.y, hi.z),
                    Vec3::new(hi.x, hi.y, lo.z),
                ],
                Vec3::Y,
            ),
            // Front (-Z)
            (
                [
                    Vec3::new(lo.x, lo.y, lo.z),
                    Vec3::new(lo.x, hi.y, lo.z),
                    Vec3::new(hi.x, hi.y, lo.z),
                    Vec3::new(hi.x, lo.y, lo.z),
                ],
                Vec3::NEG_Z,
            ),
            // Back (+Z)
            (
                [
                    Vec3::new(lo.x, lo.y, hi.z),
                    Vec3::new(hi.x, lo.y, hi.z),
                    Vec3::new(hi.x, hi.y, hi.z),
                    Vec3::new(lo.x, hi.y, hi.z),
                ],
                Vec3::Z,
            ),
            // Left (-X)
            (
                [
                    Vec3::new(lo.x, lo.y, lo.z),
                    Vec3::new(lo.x, lo.y, hi.z),
                    Vec3::new(lo.x, hi.y, hi.z),
                    Vec3::new(lo.x, hi.y, lo.z),
                ],
                Vec3::NEG_X,
            ),
            // Right (+X)
            (
                [
                    Vec3::new(hi.x, lo.y, lo.z),
                    Vec3::new(hi.x, hi.y, lo.z),
                    Vec3::new(hi.x, hi.y, hi.z),
                    Vec3::new(hi.x, lo.y, hi.z),
                ],
                Vec3::X,
            ),
        ];
        let mut triangles = Vec::with_capacity(12);
        for (q, n) in faces {
            triangles.push(([q[0], q[1], q[2]], n));
            triangles.push(([q[0], q[2], q[3]], n));
        }
        PtMeshInput { triangles }
    }

    #[test]
    fn cpu_and_gpu_path_tracers_render_valid_png_with_brick_and_floor() {
        let meshes = vec![unit_cube_mesh()];
        let materials = vec![PtMaterial::from_rgba_and_finish(
            [0.79, 0.10, 0.04, 1.0],
            Some(&ColorFinish::Solid),
            0,
        )];
        let placements = vec![PtPlacementInput {
            mesh_index: 0,
            material_index: 0,
            transform: Affine3A::IDENTITY,
            step: 0,
            source: 0,
        }];
        let scene = PtScene::build(&meshes, materials, &placements);
        assert_eq!(scene.instances.len(), 1);
        assert_eq!(scene.triangles.len(), 12);

        let mut camera = Camera::default();
        camera.set_preset(CameraPreset::Isometric);
        camera.fit_to_bounds(Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 24.0, 20.0), 1.0);

        let cfg_cpu = PtConfig {
            width: 64,
            height: 64,
            samples: 4,
            max_bounces: 4,
            studio: StudioPreset::StudioLight,
            show_floor: true,
            floor_y: 24.0,
            backend: RenderBackend::Cpu,
            ..PtConfig::default()
        };
        let (png_cpu, stats_cpu) = render_to_png(&scene, &camera, cfg_cpu.clone()).unwrap();
        assert_eq!(stats_cpu.backend_used, "cpu");
        assert!(png_cpu.starts_with(b"\x89PNG\r\n\x1a\n"));

        // Exercise GPU compute backend when a headless wgpu adapter is available.
        let cfg_gpu = PtConfig {
            backend: RenderBackend::Gpu,
            ..cfg_cpu
        };
        if let Ok((png_gpu, stats_gpu)) = render_to_png(&scene, &camera, cfg_gpu) {
            assert!(matches!(stats_gpu.backend_used, "gpu" | "igpu" | "cpu"));
            assert!(png_gpu.starts_with(b"\x89PNG\r\n\x1a\n"));
        }
    }

    #[test]
    fn backend_string_round_trip_and_fallback_chain() {
        for backend in RenderBackend::ALL {
            assert_eq!(RenderBackend::from_str_lossy(backend.as_str()), backend);
        }
        assert_eq!(RenderBackend::from_str_lossy("unknown"), RenderBackend::Auto);

        let scene = PtScene::build(
            &[unit_cube_mesh()],
            vec![PtMaterial::from_rgba_and_finish(
                [0.79, 0.10, 0.04, 1.0],
                Some(&ColorFinish::Solid),
                0,
            )],
            &[PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::IDENTITY,
                step: 0,
                source: 0,
            }],
        );
        let camera = Camera::default();
        let mut session = PtSession::new(
            &scene,
            &camera,
            PtConfig {
                width: 16,
                height: 16,
                samples: 1,
                backend: RenderBackend::Auto,
                ..PtConfig::default()
            },
        )
        .unwrap();

        let simulated = RenderError::BufferMap("simulated GPU fault".to_owned());
        if session.backend_used() == "gpu" {
            assert!(session.fallback_on_error(&scene, &simulated));
            assert!(matches!(session.backend_used(), "igpu" | "cpu"));
            assert!(session.fallback_reason().is_some());
        }
        if session.backend_used() == "igpu" {
            assert!(session.fallback_on_error(&scene, &simulated));
            assert_eq!(session.backend_used(), "cpu");
            assert!(session.fallback_reason().is_some());
        }
        assert_eq!(session.backend_used(), "cpu");
        assert!(!session.fallback_on_error(&scene, &simulated));
    }

    #[test]
    fn point_light_illuminates_dark_scene() {
        let scene = PtScene::build(
            &[unit_cube_mesh()],
            vec![PtMaterial::from_rgba_and_finish(
                [0.85, 0.85, 0.85, 1.0],
                Some(&ColorFinish::Solid),
                0,
            )],
            &[PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::IDENTITY,
                step: 0,
                source: 0,
            }],
        );
        let mut camera = Camera::default();
        camera.set_preset(CameraPreset::Isometric);
        camera.fit_to_bounds(Vec3::new(-10.0, 0.0, -10.0), Vec3::new(10.0, 24.0, 10.0), 1.0);

        let dark_lighting = PtLighting {
            key_intensity: 0.0,
            env_intensity: 0.0,
            ..PtLighting::default()
        };
        let dark_cfg = PtConfig {
            width: 32,
            height: 32,
            samples: 4,
            max_bounces: 2,
            show_floor: true,
            floor_y: 24.0,
            backend: RenderBackend::Cpu,
            lighting: dark_lighting,
            point_lights: Vec::new(),
            ..PtConfig::default()
        };
        let (dark_rgba, _) = render_to_rgba8(&scene, &camera, dark_cfg.clone()).unwrap();
        let dark_sum: u64 = dark_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2]))
            .sum();

        let lit_cfg = PtConfig {
            point_lights: vec![PtPointLight {
                position: [25.0, -30.0, -25.0],
                color: [255, 190, 100],
                intensity: 12.0,
                radius: 4.0,
            }],
            ..dark_cfg
        };
        let (lit_rgba, _) = render_to_rgba8(&scene, &camera, lit_cfg).unwrap();
        let lit_sum: u64 = lit_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2]))
            .sum();
        assert!(
            lit_sum > dark_sum + 5000,
            "point light should brighten a dark scene (dark_sum={dark_sum}, lit_sum={lit_sum})"
        );
    }

    #[test]
    fn point_light_below_floor_does_not_light_through_it() {
        let scene = PtScene::build(
            &[unit_cube_mesh()],
            vec![PtMaterial::from_rgba_and_finish(
                [0.85, 0.85, 0.85, 1.0],
                Some(&ColorFinish::Solid),
                0,
            )],
            &[PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::IDENTITY,
                step: 0,
                source: 0,
            }],
        );
        let mut camera = Camera::default();
        camera.set_preset(CameraPreset::Isometric);
        camera.fit_to_bounds(Vec3::new(-10.0, 0.0, -10.0), Vec3::new(10.0, 24.0, 10.0), 1.0);
        let sum = |rgba: &[u8]| -> u64 {
            rgba.as_chunks::<4>()
                .0
                .iter()
                .map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2]))
                .sum()
        };

        for backend in [RenderBackend::Cpu, RenderBackend::Gpu] {
            let dark_cfg = PtConfig {
                width: 32,
                height: 32,
                samples: 4,
                max_bounces: 2,
                show_floor: true,
                floor_y: 24.0,
                backend,
                lighting: PtLighting {
                    key_intensity: 0.0,
                    env_intensity: 0.0,
                    ..PtLighting::default()
                },
                point_lights: Vec::new(),
                ..PtConfig::default()
            };
            let Ok((dark_rgba, stats)) = render_to_rgba8(&scene, &camera, dark_cfg.clone()) else {
                assert_eq!(backend, RenderBackend::Gpu, "CPU render must succeed");
                eprintln!("no GPU adapter: GPU half of the below-floor point-light test skipped");
                continue;
            };
            if backend == RenderBackend::Gpu && stats.backend_used == "cpu" {
                eprintln!("GPU fell back to CPU: GPU half of the below-floor point-light test skipped");
                continue;
            }
            // Entire bulb below the floor plane (LDraw +Y is down), beside the brick so its side
            // faces would see it if the floor did not block it.
            let below_cfg = PtConfig {
                point_lights: vec![PtPointLight {
                    position: [40.0, 50.0, 40.0],
                    color: [255, 255, 255],
                    intensity: 40.0,
                    radius: 4.0,
                }],
                ..dark_cfg
            };
            let (below_rgba, _) = render_to_rgba8(&scene, &camera, below_cfg).unwrap();
            let (dark_sum, below_sum) = (sum(&dark_rgba), sum(&below_rgba));
            assert!(
                below_sum <= dark_sum + 500,
                "{backend:?}: light below the floor must not light the scene (dark={dark_sum}, below={below_sum})"
            );
        }
    }
}
