//! `wgpu` WGSL compute shader GPU path tracer sharing the exact flat 2-level BVH buffers of
//! [`super::PtScene`].

use super::bvh::{BvhNode, PtInstance, PtMaterial, PtTriangle, srgb_to_linear};
use super::{BackgroundMode, PtLighting, PtScene, StudioPreset, inv_aces_linear};
use crate::harness::{HeadlessContext, RenderError};
use bytemuck::{Pod, Zeroable};
use quickbrick_core::Mat4;
use wgpu::util::DeviceExt;

const SHADER_WGSL: &str = include_str!("pathtrace.wgsl");

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PtUniforms {
    inv_view_proj: [[f32; 4]; 4],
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
    samples_done: u32,
}

impl GpuPathTracer {
    /// Initialise a GPU compute path-tracing session preferring a discrete/high-performance GPU.
    pub fn new(scene: &PtScene, width: u32, height: u32) -> Result<Self, RenderError> {
        Self::new_high_performance(scene, width, height)
    }

    /// Initialise a GPU compute path-tracing session preferring a discrete/high-performance GPU.
    pub fn new_high_performance(scene: &PtScene, width: u32, height: u32) -> Result<Self, RenderError> {
        let ctx = HeadlessContext::new_high_performance()?;
        Self::with_context(ctx, scene, width, height)
    }

    /// Initialise a GPU compute path-tracing session preferring an integrated/low-power GPU.
    pub fn new_low_power(scene: &PtScene, width: u32, height: u32) -> Result<Self, RenderError> {
        let ctx = HeadlessContext::new()?;
        Self::with_context(ctx, scene, width, height)
    }

    fn with_context(ctx: HeadlessContext, scene: &PtScene, width: u32, height: u32) -> Result<Self, RenderError> {
        let device = &ctx.device;

        let pixel_count = (width as u64).saturating_mul(height as u64).max(1);
        let accum_bytes = pixel_count * 16; // vec4<f32>
        let rgba_bytes = pixel_count * 4; // packed u32 RGBA8

        // Ensure every storage buffer is non-empty (WebGPU/wgpu forbids 0-byte bindings).
        let dummy_node = [BvhNode::empty()];
        let dummy_tri = [PtTriangle::zeroed()];
        let dummy_inst = [PtInstance::zeroed()];
        let dummy_mat = [PtMaterial::zeroed()];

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
            samples_done: 0,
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

    /// Dispatch `batch_samples` per pixel on the GPU and wait for the compute pass to finish.
    #[allow(clippy::too_many_arguments)]
    pub fn step_samples(
        &mut self,
        inv_view_proj: Mat4,
        studio: StudioPreset,
        background: BackgroundMode,
        background_color: [u8; 3],
        max_bounces: u32,
        floor_y: f32,
        show_floor: bool,
        lighting: PtLighting,
        batch_samples: u32,
    ) -> u32 {
        if self.width == 0 || self.height == 0 || batch_samples == 0 {
            return 0;
        }
        let key_dir = lighting.key_direction();
        let exposure_scale = lighting.exposure_scale();
        let bg_linear = [
            srgb_to_linear(f32::from(background_color[0]) / 255.0),
            srgb_to_linear(f32::from(background_color[1]) / 255.0),
            srgb_to_linear(f32::from(background_color[2]) / 255.0),
        ];
        let bg_rgb = match background {
            BackgroundMode::Cyclorama => bg_linear,
            BackgroundMode::SolidColor => {
                let inv = inv_aces_linear(bg_linear);
                let inv_exp = 1.0 / exposure_scale.max(1e-4);
                [inv[0] * inv_exp, inv[1] * inv_exp, inv[2] * inv_exp]
            }
        };
        let effective_floor = show_floor && background == BackgroundMode::Cyclorama;
        let uniforms = PtUniforms {
            inv_view_proj: inv_view_proj.to_cols_array_2d(),
            width: self.width,
            height: self.height,
            start_sample: self.samples_done,
            batch_samples,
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
        };
        self.ctx
            .queue
            .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&uniforms));

        let mut encoder = self.ctx.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("pt-compute-encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("pt-compute-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.dispatch_workgroups(self.width.div_ceil(8), self.height.div_ceil(8), 1);
        }
        self.ctx.queue.submit([encoder.finish()]);
        let _ = self.ctx.device.poll(wgpu::PollType::wait_indefinitely());

        self.samples_done += batch_samples;
        batch_samples
    }

    /// Read back the current tonemapped RGBA8 image from the GPU.
    pub fn readback_rgba8(&self) -> Result<Vec<u8>, RenderError> {
        let byte_len = (self.width as u64).saturating_mul(self.height as u64) * 4;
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
        let _ = self.ctx.device.poll(wgpu::PollType::wait_indefinitely());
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
