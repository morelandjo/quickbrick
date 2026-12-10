//! `wgpu` WGSL compute shader GPU path tracer sharing the exact flat 2-level BVH buffers of
//! [`super::PtScene`].
//!
//! Large images are rendered in tiles so the per-tile accumulation (`vec4<f32>`, 16 B/px) and
//! output buffers always fit the device's storage-binding and buffer-size limits. See
//! [`plan_tiles`] for the tile-size rule and [`GpuPathTracer::step_samples`] for how progress is
//! reported when there is more than one tile.

use super::bvh::{BvhNode, PtInstance, PtMaterial, PtTriangle, srgb_to_linear};
use super::{BackgroundMode, MAX_PT_POINT_LIGHTS, PtLighting, PtPointLight, PtScene, StudioPreset, inv_aces_linear};
use crate::harness::{HeadlessContext, RenderError};
use bytemuck::{Pod, Zeroable};
use quickbrick_core::Mat4;
use std::sync::{Arc, Mutex};
use wgpu::util::DeviceExt;

const SHADER_WGSL: &str = include_str!("pathtrace.wgsl");

/// Largest tile, in pixels, regardless of device limits: 2^23 px = 128 MiB of accumulation,
/// which is the WebGPU default storage-binding limit and still covers 3840x2160 in one tile. The
/// cap keeps tiling (and so GUI progress behaviour) identical across adapters and bounds the work
/// in one dispatch to what an untiled 4K render already did.
const MAX_TILE_PIXELS: u64 = 1 << 23;
/// Widest tile; wider images are split into columns as well as rows.
const MAX_TILE_WIDTH: u32 = 8192;
/// Accumulation buffer bytes per pixel (`vec4<f32>`).
const ACCUM_BYTES_PER_PIXEL: u64 = 16;
/// Internal knob: `QUICKBRICK_PT_MAX_TILE=WxH` (or `N` for NxN) caps the tile size, to check that
/// a tiled render is byte-identical to an untiled one.
const MAX_TILE_ENV: &str = "QUICKBRICK_PT_MAX_TILE";

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuPointLight {
    /// `[x, y, z, radius_ldu]`.
    pos_radius: [f32; 4],
    /// `[linear_r, linear_g, linear_b, intensity]`.
    color_intensity: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PtUniforms {
    inv_view_proj: [[f32; 4]; 4],
    /// Full image size (not the tile size).
    width: u32,
    height: u32,
    start_sample: u32,
    batch_samples: u32,
    max_bounces: u32,
    studio_preset: u32,
    show_floor: u32,
    instance_count: u32,
    floor_y: f32,
    exposure_scale: f32,
    key_intensity: f32,
    env_intensity: f32,
    key_dir_softness: [f32; 4],
    bg_color_mode: [f32; 4],
    tile_x: u32,
    tile_y: u32,
    tile_w: u32,
    tile_h: u32,
    /// `[env_width, env_height, hdri_rotation_rad, brick_seams]`.
    env_hdri_params: [f32; 4],
    /// `[shadow_contrast, point_light_count, floor_tile_ldu (0 = no floor texture), floor_distance_ldu (0 = infinite)]`.
    shadow_params: [f32; 4],
    /// `[floor_r, floor_g, floor_b, 0.0]` in linear RGB.
    floor_color_pad: [f32; 4],
    /// `[x, z, 0, 0]` centre of the floor disc (see `PtScene::floor_center_xz`).
    floor_center: [f32; 4],
    /// `[hdri_horizon_tilt_rad, hdri_bg_brightness, 0.0, 0.0]`.
    hdri_adjust: [f32; 4],
    point_lights: [GpuPointLight; MAX_PT_POINT_LIGHTS],
}

// Must match `PtUniforms` in pathtrace.wgsl: 240 + 32*32 = 1264 bytes, a multiple of 16.
const _: () = assert!(std::mem::size_of::<PtUniforms>() == 1264);

/// One rectangular region of the image, in full-image pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tile {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Tile {
    const fn pixels(self) -> u64 {
        self.w as u64 * self.h as u64
    }
}

/// The device limits that bound a tile.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TileLimits {
    pub max_storage_buffer_binding_size: u64,
    pub max_buffer_size: u64,
    pub max_compute_workgroups_per_dimension: u32,
}

impl TileLimits {
    fn from_device(limits: &wgpu::Limits) -> Self {
        Self {
            max_storage_buffer_binding_size: limits.max_storage_buffer_binding_size,
            max_buffer_size: limits.max_buffer_size,
            max_compute_workgroups_per_dimension: limits.max_compute_workgroups_per_dimension,
        }
    }

    /// Largest storage buffer that can be both created and bound whole.
    fn max_storage_bytes(self) -> u64 {
        self.max_storage_buffer_binding_size.min(self.max_buffer_size)
    }
}

/// Split a `width`x`height` image into row-major tiles that cover it exactly.
///
/// Rule: a tile holds at most `min(MAX_TILE_PIXELS, max_storage_bytes / 16)` pixels (so its
/// `vec4<f32>` accumulation buffer, the largest per-tile buffer, fits the binding and buffer-size
/// limits) and at most `8 * max_compute_workgroups_per_dimension` pixels per side. An image within
/// those bounds is one tile, so small renders are unchanged. Otherwise tiles are up to
/// `MAX_TILE_WIDTH` wide and as tall as the pixel budget allows (rounded down to a multiple of
/// the 8-pixel workgroup). `max_tile` optionally caps the tile size further (test knob).
pub(crate) fn plan_tiles(width: u32, height: u32, limits: TileLimits, max_tile: Option<(u32, u32)>) -> Vec<Tile> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let max_px = MAX_TILE_PIXELS
        .min(limits.max_storage_bytes() / ACCUM_BYTES_PER_PIXEL)
        .max(1);
    let max_dim = limits.max_compute_workgroups_per_dimension.saturating_mul(8).max(8);
    let (cap_w, cap_h) = max_tile.unwrap_or((u32::MAX, u32::MAX));
    let w0 = width.min(cap_w.max(1)).min(max_dim);
    let h0 = height.min(cap_h.max(1)).min(max_dim);
    let (tile_w, tile_h) = if u64::from(w0) * u64::from(h0) <= max_px {
        (w0, h0)
    } else {
        let tile_w = w0.min(MAX_TILE_WIDTH).min(u32::try_from(max_px).unwrap_or(u32::MAX));
        let mut tile_h = u32::try_from(max_px / u64::from(tile_w))
            .unwrap_or(u32::MAX)
            .min(h0)
            .max(1);
        if tile_h >= 8 {
            tile_h -= tile_h % 8;
        }
        (tile_w, tile_h)
    };

    let mut tiles = Vec::new();
    let mut y = 0;
    while y < height {
        let h = tile_h.min(height - y);
        let mut x = 0;
        while x < width {
            let w = tile_w.min(width - x);
            tiles.push(Tile { x, y, w, h });
            x += w;
        }
        y += h;
    }
    tiles
}

fn max_tile_from_env() -> Option<(u32, u32)> {
    let raw = std::env::var(MAX_TILE_ENV).ok()?;
    let raw = raw.trim();
    let (w, h) = raw.split_once(['x', 'X']).unwrap_or((raw, raw));
    let w = w.trim().parse::<u32>().ok()?;
    let h = h.trim().parse::<u32>().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

/// Return an error if a `bytes`-sized storage buffer cannot be created and bound on this device.
fn check_storage_fits(label: &str, bytes: u64, limits: TileLimits) -> Result<(), RenderError> {
    let max = limits.max_storage_bytes();
    if bytes > max {
        return Err(RenderError::Gpu(format!(
            "{label} buffer is {bytes} bytes, over this GPU's storage buffer limit of {max} bytes"
        )));
    }
    Ok(())
}

fn scope_error(err: Option<wgpu::Error>) -> Result<(), RenderError> {
    match err {
        Some(err) => Err(RenderError::Gpu(err.to_string())),
        None => Ok(()),
    }
}

/// Progressive GPU compute path-tracing session backed by a headless `wgpu` device.
pub struct GpuPathTracer {
    ctx: HeadlessContext,
    pipeline: wgpu::ComputePipeline,
    bind_group: wgpu::BindGroup,
    uniform_buf: wgpu::Buffer,
    rgba_buf: wgpu::Buffer,
    readback_buf: wgpu::Buffer,
    width: u32,
    height: u32,
    instance_count: u32,
    floor_center_xz: (f32, f32),
    env_dims: (u32, u32),
    has_floor_texture: bool,
    tiles: Vec<Tile>,
    /// Samples per pixel each tile is rendered to before moving on (multi-tile only).
    target_samples: u32,
    /// Index of the tile being rendered (multi-tile only); `tiles.len()` once all are done.
    tile_index: usize,
    /// Samples accumulated in the current tile (multi-tile only).
    tile_samples: u32,
    /// Tile-samples rendered across all tiles (multi-tile only).
    tile_samples_total: u64,
    samples_done: u32,
    /// Finished tiles, full-image RGBA8 (multi-tile only; empty for a single tile).
    image: Vec<u8>,
    /// Set by the device-lost callback.
    device_lost: Arc<Mutex<Option<String>>>,
    /// First runtime GPU error; once set, every later call returns it so callers fall back.
    fault: Option<String>,
}

impl GpuPathTracer {
    /// Initialise a GPU compute path-tracing session preferring a discrete/high-performance GPU.
    /// `target_samples` is the samples per pixel the caller will render (used to sequence tiles).
    pub fn new(scene: &PtScene, width: u32, height: u32, target_samples: u32) -> Result<Self, RenderError> {
        Self::new_high_performance(scene, width, height, target_samples)
    }

    /// Initialise a GPU compute path-tracing session preferring a discrete/high-performance GPU.
    pub fn new_high_performance(
        scene: &PtScene,
        width: u32,
        height: u32,
        target_samples: u32,
    ) -> Result<Self, RenderError> {
        let ctx = HeadlessContext::new_compute(wgpu::PowerPreference::HighPerformance)?;
        Self::with_context(ctx, scene, width, height, target_samples, max_tile_from_env())
    }

    /// Initialise a GPU compute path-tracing session preferring an integrated/low-power GPU.
    pub fn new_low_power(scene: &PtScene, width: u32, height: u32, target_samples: u32) -> Result<Self, RenderError> {
        let ctx = HeadlessContext::new_compute(wgpu::PowerPreference::LowPower)?;
        Self::with_context(ctx, scene, width, height, target_samples, max_tile_from_env())
    }

    fn with_context(
        ctx: HeadlessContext,
        scene: &PtScene,
        width: u32,
        height: u32,
        target_samples: u32,
        max_tile: Option<(u32, u32)>,
    ) -> Result<Self, RenderError> {
        let device = &ctx.device;
        let limits = TileLimits::from_device(&device.limits());

        // Ensure every storage buffer is non-empty (WebGPU/wgpu forbids 0-byte bindings).
        let dummy_node = [BvhNode::empty()];
        let dummy_tri = [PtTriangle::zeroed()];
        let dummy_inst = [PtInstance::zeroed()];
        let dummy_mat = [PtMaterial::zeroed()];
        let dummy_env = [[0.0f32; 4]];

        let (env_slice, env_dims): (&[[f32; 4]], (u32, u32)) = match &scene.env_map {
            Some(env) if env.width > 0 && env.height > 0 && !env.pixels.is_empty() => {
                (&env.pixels[..], (env.width, env.height))
            }
            _ => (&dummy_env[..], (0, 0)),
        };

        let tlas_slice = if scene.tlas_nodes.is_empty() {
            &dummy_node[..]
        } else {
            &scene.tlas_nodes[..]
        };
        let blas_slice = if scene.blas_nodes.is_empty() {
            &dummy_node[..]
        } else {
            &scene.blas_nodes[..]
        };
        let tri_slice = if scene.triangles.is_empty() {
            &dummy_tri[..]
        } else {
            &scene.triangles[..]
        };
        let inst_slice = if scene.instances.is_empty() {
            &dummy_inst[..]
        } else {
            &scene.instances[..]
        };
        let mat_slice = if scene.materials.is_empty() {
            &dummy_mat[..]
        } else {
            &scene.materials[..]
        };

        // Scene buffers cannot be tiled: refuse cleanly (so the caller falls back to the CPU)
        // instead of tripping a wgpu validation error, which would panic.
        check_storage_fits("TLAS", std::mem::size_of_val(tlas_slice) as u64, limits)?;
        check_storage_fits("BLAS", std::mem::size_of_val(blas_slice) as u64, limits)?;
        check_storage_fits("triangle", std::mem::size_of_val(tri_slice) as u64, limits)?;
        check_storage_fits("instance", std::mem::size_of_val(inst_slice) as u64, limits)?;
        check_storage_fits("material", std::mem::size_of_val(mat_slice) as u64, limits)?;
        check_storage_fits("environment", std::mem::size_of_val(env_slice) as u64, limits)?;

        let tiles = plan_tiles(width, height, limits, max_tile);
        let tile_pixels = tiles.iter().map(|t| t.pixels()).max().unwrap_or(1).max(1);
        let accum_bytes = tile_pixels * ACCUM_BYTES_PER_PIXEL;
        let rgba_bytes = tile_pixels * 4; // packed u32 RGBA8
        check_storage_fits("accumulation", accum_bytes, limits)?;

        let device_lost = Arc::new(Mutex::new(None));
        let lost_slot = Arc::clone(&device_lost);
        device.set_device_lost_callback(move |reason, message| {
            if let Ok(mut slot) = lost_slot.lock() {
                *slot = Some(format!("GPU device lost ({reason:?}): {message}"));
            }
        });

        // Backstop: capture any validation / out-of-memory error from resource creation as an
        // `Err` instead of letting it reach the uncaptured-error handler (which panics).
        let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pt-uniforms"),
            size: std::mem::size_of::<PtUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let tlas_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pt-tlas"),
            contents: bytemuck::cast_slice(tlas_slice),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let blas_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pt-blas"),
            contents: bytemuck::cast_slice(blas_slice),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let tri_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pt-triangles"),
            contents: bytemuck::cast_slice(tri_slice),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let inst_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pt-instances"),
            contents: bytemuck::cast_slice(inst_slice),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let mat_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pt-materials"),
            contents: bytemuck::cast_slice(mat_slice),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let env_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pt-env-map"),
            contents: bytemuck::cast_slice(env_slice),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let accum_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pt-accum"),
            size: accum_bytes,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let rgba_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pt-rgba-out"),
            size: rgba_bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pt-readback"),
            size: rgba_bytes,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let (has_floor_texture, floor_w, floor_h, floor_pixels): (bool, u32, u32, &[u8]) = match scene
            .floor_texture
            .as_deref()
        {
            Some(ft)
                if ft.width > 0 && ft.height > 0 && ft.rgba.len() >= (ft.width as usize * ft.height as usize * 4) =>
            {
                (true, ft.width, ft.height, &ft.rgba)
            }
            _ => (false, 1, 1, &[255u8, 255, 255, 255]),
        };
        let floor_tex = device.create_texture_with_data(
            &ctx.queue,
            &wgpu::TextureDescriptor {
                label: Some("pt-floor-tex"),
                size: wgpu::Extent3d {
                    width: floor_w,
                    height: floor_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            floor_pixels,
        );
        let floor_tex_view = floor_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let floor_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pt-floor-sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pt-compute-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER_WGSL.into()),
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pt-bgl"),
            entries: &[
                bgl_entry(0, wgpu::BufferBindingType::Uniform),
                bgl_entry(1, wgpu::BufferBindingType::Storage { read_only: true }),
                bgl_entry(2, wgpu::BufferBindingType::Storage { read_only: true }),
                bgl_entry(3, wgpu::BufferBindingType::Storage { read_only: true }),
                bgl_entry(4, wgpu::BufferBindingType::Storage { read_only: true }),
                bgl_entry(5, wgpu::BufferBindingType::Storage { read_only: true }),
                bgl_entry(6, wgpu::BufferBindingType::Storage { read_only: false }),
                bgl_entry(7, wgpu::BufferBindingType::Storage { read_only: false }),
                bgl_entry(8, wgpu::BufferBindingType::Storage { read_only: true }),
                wgpu::BindGroupLayoutEntry {
                    binding: 9,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 10,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pt-bg"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: tlas_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: blas_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: tri_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: inst_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: mat_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: accum_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: rgba_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: env_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: wgpu::BindingResource::TextureView(&floor_tex_view),
                },
                wgpu::BindGroupEntry {
                    binding: 10,
                    resource: wgpu::BindingResource::Sampler(&floor_sampler),
                },
            ],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pt-pipeline-layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("pt-compute-pipeline"),
            layout: Some(&layout),
            module: &shader,
            entry_point: Some("main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        scope_error(pollster::block_on(validation_scope.pop()))?;
        scope_error(pollster::block_on(oom_scope.pop()))?;

        let image = if tiles.len() > 1 {
            // Opaque black until each tile is finished.
            [0u8, 0, 0, 255].repeat(width as usize * height as usize)
        } else {
            Vec::new()
        };

        Ok(Self {
            ctx,
            pipeline,
            bind_group,
            uniform_buf,
            rgba_buf,
            readback_buf,
            width,
            height,
            instance_count: scene.instances.len() as u32,
            floor_center_xz: scene.floor_center_xz(),
            env_dims,
            has_floor_texture,
            tiles,
            target_samples: target_samples.max(1),
            tile_index: 0,
            tile_samples: 0,
            tile_samples_total: 0,
            samples_done: 0,
            image,
            device_lost,
            fault: None,
        })
    }

    #[must_use]
    pub fn adapter_name(&self) -> &str {
        &self.ctx.adapter_info.name
    }

    #[must_use]
    pub const fn samples_done(&self) -> u32 {
        self.samples_done
    }

    /// Reset sample accumulation counters so the already-uploaded GPU buffers can immediately
    /// trace a new camera pose or lighting setup.
    pub fn reset_samples(&mut self, target_samples: u32) {
        self.target_samples = target_samples.max(1);
        self.tile_index = 0;
        self.tile_samples = 0;
        self.tile_samples_total = 0;
        self.samples_done = 0;
    }

    /// Number of tiles the image is rendered in (1 for images that fit the device limits).
    #[must_use]
    pub fn tile_count(&self) -> usize {
        self.tiles.len().max(1)
    }

    /// Dispatch `batch_samples` per pixel on the GPU and wait for the compute pass to finish.
    ///
    /// Single tile: every call adds `batch_samples` to every pixel, unchanged from before tiling.
    ///
    /// Several tiles: tiles are rendered one after another, each to the full target sample count
    /// (so the accumulation buffers are allocated once and reused). A call does the same GPU work
    /// as `batch_samples` over the whole image, i.e. `batch_samples * tile_count` tile-samples,
    /// spent on the current tile and then the next ones (in dispatches of at most
    /// `batch_samples`). [`Self::samples_done`] reports `tile-samples rendered / tile_count`, so it
    /// advances by `batch_samples` per call and reaches the target exactly when the last tile is
    /// finished; callers that loop until `samples_done() >= target` therefore still terminate.
    /// The preview from [`Self::readback_rgba8`] shows finished tiles, the current tile at its
    /// partial sample count, and black for tiles not started. Calls after the last tile is done
    /// render nothing and return 0.
    ///
    /// Returns the increase in [`Self::samples_done`]. On a GPU error (validation, device lost,
    /// poll failure) no samples are counted, the error is returned, and every later call and
    /// readback returns it too so callers fall back to another backend.
    #[allow(clippy::too_many_arguments)]
    pub fn step_samples(
        &mut self,
        inv_view_proj: Mat4,
        studio: StudioPreset,
        background: BackgroundMode,
        background_color: [u8; 3],
        floor_color: [u8; 3],
        max_bounces: u32,
        floor_y: f32,
        show_floor: bool,
        lighting: PtLighting,
        point_lights: &[PtPointLight],
        batch_samples: u32,
    ) -> Result<u32, RenderError> {
        if let Some(fault) = &self.fault {
            return Err(RenderError::Gpu(fault.clone()));
        }
        if self.tiles.is_empty() || batch_samples == 0 {
            return Ok(0);
        }
        let key_dir = lighting.key_direction();
        let exposure_scale = lighting.exposure_scale();
        let bg_linear = [
            srgb_to_linear(f32::from(background_color[0]) / 255.0),
            srgb_to_linear(f32::from(background_color[1]) / 255.0),
            srgb_to_linear(f32::from(background_color[2]) / 255.0),
        ];
        let bg_rgb = match background {
            BackgroundMode::Cyclorama | BackgroundMode::Environment => bg_linear,
            BackgroundMode::SolidColor => {
                let inv = inv_aces_linear(bg_linear);
                let inv_exp = 1.0 / exposure_scale.max(1e-4);
                [inv[0] * inv_exp, inv[1] * inv_exp, inv[2] * inv_exp]
            }
        };
        let floor_linear = [
            srgb_to_linear(f32::from(floor_color[0]) / 255.0),
            srgb_to_linear(f32::from(floor_color[1]) / 255.0),
            srgb_to_linear(f32::from(floor_color[2]) / 255.0),
        ];
        let effective_floor = show_floor && background != BackgroundMode::SolidColor;
        let mut gpu_lights = [GpuPointLight::zeroed(); MAX_PT_POINT_LIGHTS];
        let light_count = point_lights.len().min(MAX_PT_POINT_LIGHTS);
        for (dst, src) in gpu_lights.iter_mut().zip(point_lights.iter().take(light_count)) {
            dst.pos_radius = [
                src.position[0],
                src.position[1],
                src.position[2],
                src.radius.clamp(0.5, 100.0),
            ];
            dst.color_intensity = [
                srgb_to_linear(f32::from(src.color[0]) / 255.0),
                srgb_to_linear(f32::from(src.color[1]) / 255.0),
                srgb_to_linear(f32::from(src.color[2]) / 255.0),
                src.intensity.max(0.0),
            ];
        }
        let base = PtUniforms {
            inv_view_proj: inv_view_proj.to_cols_array_2d(),
            width: self.width,
            height: self.height,
            start_sample: 0,
            batch_samples: 0,
            max_bounces,
            studio_preset: studio.as_u32(),
            show_floor: u32::from(effective_floor),
            instance_count: self.instance_count,
            floor_y,
            exposure_scale,
            key_intensity: lighting.key_intensity.max(0.0),
            env_intensity: lighting.env_intensity.max(0.0),
            key_dir_softness: [
                key_dir.x,
                key_dir.y,
                key_dir.z,
                lighting.shadow_softness.clamp(0.0, 0.5),
            ],
            bg_color_mode: [bg_rgb[0], bg_rgb[1], bg_rgb[2], background.as_u32() as f32],
            tile_x: 0,
            tile_y: 0,
            tile_w: 0,
            tile_h: 0,
            env_hdri_params: [
                self.env_dims.0 as f32,
                self.env_dims.1 as f32,
                lighting.hdri_rotation_deg.to_radians(),
                lighting.brick_seams.clamp(0.0, 1.0),
            ],
            shadow_params: [
                lighting.shadow_contrast.clamp(0.0, 1.0),
                light_count as f32,
                if self.has_floor_texture {
                    lighting.floor_tile_ldu.clamp(20.0, 2000.0)
                } else {
                    0.0
                },
                if lighting.floor_distance_ldu.is_finite() {
                    lighting.floor_distance_ldu.max(0.0)
                } else {
                    0.0
                },
            ],
            floor_color_pad: [floor_linear[0], floor_linear[1], floor_linear[2], 0.0],
            floor_center: [self.floor_center_xz.0, self.floor_center_xz.1, 0.0, 0.0],
            hdri_adjust: [
                if lighting.hdri_horizon_tilt_deg.is_finite() {
                    lighting.hdri_horizon_tilt_deg.clamp(-45.0, 45.0).to_radians()
                } else {
                    0.0
                },
                if lighting.hdri_bg_brightness.is_finite() {
                    lighting.hdri_bg_brightness.clamp(0.05, 4.0)
                } else {
                    1.0
                },
                0.0,
                0.0,
            ],
            point_lights: gpu_lights,
        };
        let result = self.step_tiles(base, batch_samples);
        if let Err(err) = &result {
            self.fault = Some(err.to_string());
        }
        result
    }

    fn step_tiles(&mut self, base: PtUniforms, batch_samples: u32) -> Result<u32, RenderError> {
        if let [tile] = self.tiles[..] {
            self.dispatch(base, tile, self.samples_done, batch_samples)?;
            self.samples_done += batch_samples;
            return Ok(batch_samples);
        }

        let tile_count = self.tiles.len() as u64;
        let before = self.samples_done;
        let mut budget = u64::from(batch_samples) * tile_count;
        while budget > 0 && self.tile_index < self.tiles.len() {
            let tile = self.tiles[self.tile_index];
            let remaining = self.target_samples - self.tile_samples;
            let step = u32::try_from(budget)
                .unwrap_or(u32::MAX)
                .min(remaining)
                .min(batch_samples);
            self.dispatch(base, tile, self.tile_samples, step)?;
            self.tile_samples += step;
            self.tile_samples_total += u64::from(step);
            budget -= u64::from(step);
            if self.tile_samples >= self.target_samples {
                let data = self.read_tile(tile)?;
                blit_tile(&mut self.image, self.width, tile, &data);
                self.tile_index += 1;
                self.tile_samples = 0;
            }
        }
        self.samples_done = u32::try_from(self.tile_samples_total / tile_count).unwrap_or(u32::MAX);
        Ok(self.samples_done - before)
    }

    fn check_device_lost(&self) -> Result<(), RenderError> {
        if let Ok(slot) = self.device_lost.lock()
            && let Some(msg) = slot.as_ref()
        {
            return Err(RenderError::Gpu(msg.clone()));
        }
        Ok(())
    }

    fn poll_wait(&self) -> Result<(), RenderError> {
        self.ctx
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|err| RenderError::Gpu(format!("GPU poll failed: {err}")))?;
        self.check_device_lost()
    }

    fn dispatch(&self, base: PtUniforms, tile: Tile, start_sample: u32, batch_samples: u32) -> Result<(), RenderError> {
        let uniforms = PtUniforms {
            start_sample,
            batch_samples,
            tile_x: tile.x,
            tile_y: tile.y,
            tile_w: tile.w,
            tile_h: tile.h,
            ..base
        };
        let device = &self.ctx.device;
        let validation_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.ctx
            .queue
            .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&uniforms));
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pt-compute-encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pt-compute-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.dispatch_workgroups(tile.w.div_ceil(8), tile.h.div_ceil(8), 1);
        }
        self.ctx.queue.submit([encoder.finish()]);
        scope_error(pollster::block_on(validation_scope.pop()))?;
        self.poll_wait()
    }

    /// Read back one tile's tonemapped RGBA8 pixels (row-major, `tile.w` wide).
    fn read_tile(&self, tile: Tile) -> Result<Vec<u8>, RenderError> {
        let byte_len = tile.pixels() * 4;
        if byte_len == 0 {
            return Ok(Vec::new());
        }
        let mut encoder = self.ctx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pt-readback-encoder"),
        });
        encoder.copy_buffer_to_buffer(&self.rgba_buf, 0, &self.readback_buf, 0, byte_len);
        self.ctx.queue.submit([encoder.finish()]);

        let slice = self.readback_buf.slice(0..byte_len);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.poll_wait()?;
        match rx.recv() {
            Ok(Ok(())) => {
                let data = slice
                    .get_mapped_range()
                    .map_err(|err| RenderError::BufferMap(err.to_string()))?
                    .to_vec();
                self.readback_buf.unmap();
                Ok(data)
            }
            Ok(Err(err)) => Err(RenderError::BufferMap(err.to_string())),
            Err(err) => Err(RenderError::BufferMap(err.to_string())),
        }
    }

    /// Read back the current tonemapped RGBA8 image from the GPU.
    pub fn readback_rgba8(&self) -> Result<Vec<u8>, RenderError> {
        if let Some(fault) = &self.fault {
            return Err(RenderError::Gpu(fault.clone()));
        }
        match self.tiles[..] {
            [] => Ok(Vec::new()),
            [tile] => self.read_tile(tile),
            _ => {
                let mut image = self.image.clone();
                if let Some(&tile) = self.tiles.get(self.tile_index)
                    && self.tile_samples > 0
                {
                    let data = self.read_tile(tile)?;
                    blit_tile(&mut image, self.width, tile, &data);
                }
                Ok(image)
            }
        }
    }
}

/// Copy a tile's tightly packed RGBA8 rows into the full-image buffer.
fn blit_tile(image: &mut [u8], width: u32, tile: Tile, data: &[u8]) {
    let row_bytes = tile.w as usize * 4;
    for (row, src) in data.chunks_exact(row_bytes).take(tile.h as usize).enumerate() {
        let start = ((tile.y as usize + row) * width as usize + tile.x as usize) * 4;
        if let Some(dst) = image.get_mut(start..start + row_bytes) {
            dst.copy_from_slice(src);
        }
    }
}

fn bgl_entry(binding: u32, ty: wgpu::BufferBindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{Camera, CameraPreset};
    use crate::pathtrace::tests::unit_cube_mesh;
    use crate::pathtrace::{PtPlacementInput, PtScene};
    use quickbrick_core::{Affine3A, ColorFinish, Vec3};

    const DEFAULT_LIMITS: TileLimits = TileLimits {
        max_storage_buffer_binding_size: 128 << 20,
        max_buffer_size: 256 << 20,
        max_compute_workgroups_per_dimension: 65535,
    };

    fn assert_exact_cover(width: u32, height: u32, tiles: &[Tile], limits: TileLimits) {
        let mut covered = vec![0u8; width as usize * height as usize];
        for t in tiles {
            assert!(t.w > 0 && t.h > 0, "empty tile {t:?}");
            assert!(t.x + t.w <= width && t.y + t.h <= height, "tile {t:?} out of bounds");
            assert!(t.pixels() * ACCUM_BYTES_PER_PIXEL <= limits.max_storage_bytes());
            assert!(t.w.div_ceil(8) <= limits.max_compute_workgroups_per_dimension);
            assert!(t.h.div_ceil(8) <= limits.max_compute_workgroups_per_dimension);
            for y in t.y..t.y + t.h {
                for x in t.x..t.x + t.w {
                    covered[(y * width + x) as usize] += 1;
                }
            }
        }
        assert!(
            covered.iter().all(|&c| c == 1),
            "tiles must cover every pixel exactly once"
        );
    }

    #[test]
    fn pathtrace_shader_stack_size_matches_rust_constant() {
        let decl = "const BVH_STACK_SIZE: u32 = ";
        let start = SHADER_WGSL.find(decl).map(|i| i + decl.len());
        let value = start.and_then(|s| {
            let rest = &SHADER_WGSL[s..];
            rest[..rest.find('u')?].trim().parse::<usize>().ok()
        });
        assert_eq!(value, Some(super::super::bvh::BVH_STACK_SIZE));
        assert!(super::super::bvh::BVH_STACK_SIZE > super::super::bvh::BVH_MAX_DEPTH as usize);
        assert!(
            !SHADER_WGSL.contains("array<u32, 48>"),
            "traversal stacks must use BVH_STACK_SIZE"
        );
    }

    /// The shader's uniform struct must match the Rust one in size and field offsets.
    #[test]
    fn pathtrace_shader_uniform_layout_matches_rust() {
        let module = wgpu::naga::front::wgsl::parse_str(SHADER_WGSL).expect("shader parses");
        let (_, uniforms) = module
            .types
            .iter()
            .find(|(_, ty)| ty.name.as_deref() == Some("PtUniforms"))
            .expect("PtUniforms in the shader");
        let wgpu::naga::TypeInner::Struct { members, span } = &uniforms.inner else {
            panic!("PtUniforms is not a struct");
        };
        assert_eq!(*span as usize, std::mem::size_of::<PtUniforms>());
        for (name, offset) in [
            ("tile_x", std::mem::offset_of!(PtUniforms, tile_x)),
            ("shadow_params", std::mem::offset_of!(PtUniforms, shadow_params)),
            ("floor_color_pad", std::mem::offset_of!(PtUniforms, floor_color_pad)),
            ("floor_center", std::mem::offset_of!(PtUniforms, floor_center)),
            ("point_lights", std::mem::offset_of!(PtUniforms, point_lights)),
        ] {
            let member = members.iter().find(|m| m.name.as_deref() == Some(name)).expect(name);
            assert_eq!(member.offset as usize, offset, "{name}");
        }
    }

    #[test]
    fn pathtrace_tiles_single_for_small_and_4k_images() {
        for (w, h) in [(1, 1), (64, 48), (1280, 720), (1920, 1080), (3840, 2160)] {
            let tiles = plan_tiles(w, h, DEFAULT_LIMITS, None);
            assert_eq!(tiles, vec![Tile { x: 0, y: 0, w, h }], "{w}x{h}");
        }
        assert!(plan_tiles(0, 720, DEFAULT_LIMITS, None).is_empty());
    }

    #[test]
    fn pathtrace_tiles_cover_large_images_within_limits() {
        let tiny = TileLimits {
            max_storage_buffer_binding_size: 64 * 64 * 16,
            max_buffer_size: 1 << 30,
            max_compute_workgroups_per_dimension: 4,
        };
        let raised = TileLimits {
            max_storage_buffer_binding_size: u64::from(u32::MAX),
            max_buffer_size: u64::MAX,
            max_compute_workgroups_per_dimension: 65535,
        };
        for limits in [DEFAULT_LIMITS, tiny, raised] {
            for (w, h) in [
                (5120, 2880),
                (4096, 4096),
                (8192, 8192),
                (20000, 300),
                (3000, 37),
                (97, 53),
            ] {
                let tiles = plan_tiles(w, h, limits, None);
                assert_exact_cover(w, h, &tiles, limits);
            }
        }
        // 5120x2880 under default limits: two full-width strips (1632 rows, a multiple of 8).
        let tiles = plan_tiles(5120, 2880, DEFAULT_LIMITS, None);
        assert_eq!(tiles.len(), 2);
        assert_eq!(
            tiles[0],
            Tile {
                x: 0,
                y: 0,
                w: 5120,
                h: 1632
            }
        );
        // Raised limits do not change the plan (tile pixels are capped at 2^23).
        assert_eq!(plan_tiles(5120, 2880, raised, None), tiles);
        // The override knob caps the tile size.
        let forced = plan_tiles(64, 48, DEFAULT_LIMITS, Some((16, 8)));
        assert_eq!(forced.len(), 4 * 6);
        assert_exact_cover(64, 48, &forced, DEFAULT_LIMITS);
    }

    #[test]
    fn pathtrace_oversized_scene_buffer_is_an_error() {
        let limits = TileLimits {
            max_storage_buffer_binding_size: 1024,
            max_buffer_size: 4096,
            max_compute_workgroups_per_dimension: 65535,
        };
        assert!(check_storage_fits("triangle", 1024, limits).is_ok());
        let err = check_storage_fits("triangle", 1025, limits);
        assert!(matches!(err, Err(RenderError::Gpu(_))));
    }

    fn cube_scene() -> PtScene {
        PtScene::build(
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
        )
    }

    fn render(scene: &PtScene, width: u32, height: u32, spp: u32, max_tile: Option<(u32, u32)>) -> Option<Vec<u8>> {
        let ctx = HeadlessContext::new_compute(wgpu::PowerPreference::HighPerformance).ok()?;
        let mut tracer = GpuPathTracer::with_context(ctx, scene, width, height, spp, max_tile).ok()?;
        eprintln!("adapter {}, {} tile(s)", tracer.adapter_name(), tracer.tile_count());
        let mut camera = Camera::default();
        camera.set_preset(CameraPreset::Isometric);
        camera.fit_to_bounds(Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 24.0, 20.0), 1.0);
        let inv_view_proj = camera.view_proj(width as f32 / height as f32).inverse();
        let lighting = PtLighting::default();
        while tracer.samples_done() < spp {
            let step = 4.min(spp - tracer.samples_done());
            let added = tracer
                .step_samples(
                    inv_view_proj,
                    StudioPreset::StudioLight,
                    BackgroundMode::Cyclorama,
                    StudioPreset::StudioLight.default_background_color(),
                    StudioPreset::StudioLight.default_background_color(),
                    4,
                    24.0,
                    true,
                    lighting,
                    &[],
                    step,
                )
                .ok()?;
            assert_eq!(added, step, "samples_done must advance by the batch size");
        }
        assert_eq!(tracer.samples_done(), spp);
        tracer.readback_rgba8().ok()
    }

    /// Runs only when a wgpu adapter is available (like the other GPU tests in this module).
    #[test]
    fn pathtrace_tiled_gpu_render_is_byte_identical_to_untiled() {
        let scene = cube_scene();
        let (w, h, spp) = (61, 45, 6);
        let Some(untiled) = render(&scene, w, h, spp, None) else {
            return;
        };
        assert_eq!(untiled.len(), (w * h * 4) as usize);
        let tiled = render(&scene, w, h, spp, Some((16, 8))).expect("tiled render on the same adapter");
        assert_eq!(
            untiled, tiled,
            "tiled render must match the untiled render byte for byte"
        );
    }
}
