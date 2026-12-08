//! Multi-core CPU path tracer sharing the exact flat 2-level BVH, materials, studio lighting,
//! and ACES tonemapping of the WGSL GPU compute backend.

use super::bvh::{BvhNode, PtInstance, PtMaterial, PtTriangle, linear_to_srgb, srgb_to_linear};
use super::{BackgroundMode, PtLighting, PtScene, StudioPreset, inv_aces_linear};
use quickbrick_core::{Mat4, Vec3};
use std::sync::atomic::{AtomicBool, Ordering};

const BVH_STACK_CAP: usize = 64;
const RAY_EPS: f32 = 0.02; // 0.02 LDU (~0.008 mm) avoids self-intersection on adjacent brick faces.

/// Progressive CPU path-tracing accumulator (linear RGB + sample count per pixel).
pub struct CpuPathTracer {
    width: u32,
    height: u32,
    accum: Vec<[f32; 3]>,
    samples_done: u32,
}

impl CpuPathTracer {
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            accum: vec![[0.0; 3]; len],
            samples_done: 0,
        }
    }

    #[must_use]
    pub const fn samples_done(&self) -> u32 {
        self.samples_done
    }

    /// Accumulate `batch_samples` additional Monte Carlo samples per pixel across all CPU cores.
    /// Stops early between scanlines if `cancel` is set.
    #[allow(clippy::too_many_arguments)]
    pub fn step_samples(
        &mut self,
        scene: &PtScene,
        inv_view_proj: Mat4,
        studio: StudioPreset,
        background: BackgroundMode,
        background_color: [u8; 3],
        max_bounces: u32,
        floor_y: f32,
        show_floor: bool,
        lighting: PtLighting,
        batch_samples: u32,
        cancel: Option<&AtomicBool>,
    ) -> u32 {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || batch_samples == 0 {
            return 0;
        }
        let bg_linear = Vec3::new(
            srgb_to_linear(f32::from(background_color[0]) / 255.0),
            srgb_to_linear(f32::from(background_color[1]) / 255.0),
            srgb_to_linear(f32::from(background_color[2]) / 255.0),
        );
        let bg_rgb = match background {
            BackgroundMode::Cyclorama => bg_linear,
            BackgroundMode::SolidColor => {
                let inv = inv_aces_linear(bg_linear.to_array());
                let inv_exp = 1.0 / lighting.exposure_scale().max(1e-4);
                Vec3::from_array(inv) * inv_exp
            }
        };
        let effective_floor = show_floor && background == BackgroundMode::Cyclorama;
        let start_sample = self.samples_done;
        let threads = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .min(h);
        let rows_per_chunk = h.div_ceil(threads);
        let pixels_per_chunk = rows_per_chunk * w;

        std::thread::scope(|scope| {
            for (chunk_idx, slice) in self.accum.chunks_mut(pixels_per_chunk).enumerate() {
                let row_start = chunk_idx * rows_per_chunk;
                scope.spawn(move || {
                    for (local_row, row_pixels) in slice.chunks_mut(w).enumerate() {
                        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                            return;
                        }
                        let py = row_start + local_row;
                        for (px, dst) in row_pixels.iter_mut().enumerate() {
                            let mut sum = Vec3::ZERO;
                            for s in 0..batch_samples {
                                let sample_idx = start_sample + s;
                                let mut rng = pcg_init(px as u32, py as u32, sample_idx);
                                let (jx, jy) = r2_sample(px as u32, py as u32, sample_idx, 0);
                                let shadow_uv0 = r2_sample(px as u32, py as u32, sample_idx, 1);
                                let hemi_uv0 = r2_sample(px as u32, py as u32, sample_idx, 2);
                                let lobe_u0 = r2_sample(px as u32, py as u32, sample_idx, 3).0;
                                let (ro, rd) =
                                    camera_ray(inv_view_proj, px as f32 + jx, py as f32 + jy, w as f32, h as f32);
                                let rad = trace_path(
                                    scene,
                                    ro,
                                    rd,
                                    studio,
                                    background,
                                    bg_rgb,
                                    max_bounces,
                                    floor_y,
                                    effective_floor,
                                    lighting,
                                    shadow_uv0,
                                    hemi_uv0,
                                    lobe_u0,
                                    &mut rng,
                                );
                                // Clamp fireflies to keep progressive convergence clean.
                                sum += rad.clamp(Vec3::ZERO, Vec3::splat(16.0));
                            }
                            dst[0] += sum.x;
                            dst[1] += sum.y;
                            dst[2] += sum.z;
                        }
                    }
                });
            }
        });

        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return 0;
        }
        self.samples_done += batch_samples;
        batch_samples
    }

    /// Tonemap (exposure + ACES filmic + sRGB) the accumulated linear buffer into an RGBA8 image.
    #[must_use]
    pub fn tonemap_rgba8(&self, exposure_scale: f32) -> Vec<u8> {
        let inv_n = exposure_scale / (self.samples_done.max(1) as f32);
        let mut out = Vec::with_capacity(self.accum.len() * 4);
        for &[r, g, b] in &self.accum {
            let mapped = aces_tonemap(Vec3::new(r * inv_n, g * inv_n, b * inv_n));
            out.push((linear_to_srgb(mapped.x) * 255.0).round() as u8);
            out.push((linear_to_srgb(mapped.y) * 255.0).round() as u8);
            out.push((linear_to_srgb(mapped.z) * 255.0).round() as u8);
            out.push(255);
        }
        out
    }
}

fn camera_ray(inv_view_proj: Mat4, sx: f32, sy: f32, w: f32, h: f32) -> (Vec3, Vec3) {
    let ndc_x = (sx / w) * 2.0 - 1.0;
    let ndc_y = 1.0 - (sy / h) * 2.0;
    let near = inv_view_proj.project_point3(Vec3::new(ndc_x, ndc_y, 0.0));
    let far = inv_view_proj.project_point3(Vec3::new(ndc_x, ndc_y, 1.0));
    (near, (far - near).normalize_or_zero())
}

#[derive(Clone, Copy)]
struct Hit {
    t: f32,
    normal: Vec3,
    material: PtMaterial,
    front_face: bool,
}

#[allow(clippy::too_many_arguments)]
fn trace_path(
    scene: &PtScene,
    mut ro: Vec3,
    mut rd: Vec3,
    studio: StudioPreset,
    background: BackgroundMode,
    bg_rgb: Vec3,
    max_bounces: u32,
    floor_y: f32,
    show_floor: bool,
    lighting: PtLighting,
    shadow_uv0: (f32, f32),
    hemi_uv0: (f32, f32),
    lobe_u0: f32,
    rng: &mut u32,
) -> Vec3 {
    let mut throughput = Vec3::ONE;
    let mut radiance = Vec3::ZERO;

    for bounce in 0..=max_bounces {
        let hit = intersect_scene(scene, ro, rd, floor_y, show_floor, studio, bg_rgb);
        let Some(hit) = hit else {
            radiance += throughput * eval_studio_env(rd, studio, background, bg_rgb, lighting, bounce == 0);
            break;
        };

        let mat = hit.material;
        let albedo = Vec3::from_array(mat.albedo);
        if mat.emission > 0.0 {
            radiance += throughput * albedo * mat.emission;
        }

        let p = ro + rd * hit.t;
        let n = hit.normal;

        // Next-event estimation (direct studio key light with stratified soft shadow disk).
        if mat.transmission < 0.5 && bounce < max_bounces {
            let suv = if bounce == 0 {
                shadow_uv0
            } else {
                (rand_f32(rng), rand_f32(rng))
            };
            let (key_dir, key_col) = studio_key_light(studio, lighting, suv);
            let ndotl = n.dot(key_dir);
            if ndotl > 0.0 && !occluded(scene, p + n * RAY_EPS, key_dir, floor_y, false) {
                let half_v = (key_dir - rd).normalize_or_zero();
                let ndoth = n.dot(half_v).max(0.0);
                let spec_pow = (2.0 / (mat.roughness * mat.roughness).max(0.002) - 2.0).clamp(4.0, 256.0);
                let spec_f = schlick_fresnel((-rd).dot(n).max(0.0), if mat.metallic > 0.5 { 0.85 } else { 0.04 });
                let spec_term = spec_f * ((spec_pow + 2.0) * 0.125) * ndoth.powf(spec_pow);
                let diff_col = albedo * (1.0 - mat.metallic) * (1.0 / std::f32::consts::PI);
                let spec_col = Vec3::ONE.lerp(albedo, mat.metallic) * spec_term;
                radiance += throughput * (diff_col + spec_col) * key_col * ndotl;
            }
        }

        // Russian roulette after bounce 3.
        if bounce >= 3 {
            let p_survive = throughput.max_element().clamp(0.25, 0.95);
            if rand_f32(rng) > p_survive {
                break;
            }
            throughput /= p_survive;
        }

        // Sample BSDF direction.
        let cos_theta = (-rd).dot(n).clamp(0.0, 1.0);
        if mat.transmission > 0.5 {
            let eta = if hit.front_face { 1.0 / mat.ior } else { mat.ior };
            let f0 = ((1.0 - mat.ior) / (1.0 + mat.ior)).powi(2);
            let fresnel = schlick_fresnel(cos_theta, f0);
            let refracted = refract(rd, n, eta);
            if refracted.is_none() || rand_f32(rng) < fresnel {
                let refl = reflect(rd, n);
                rd = (refl + random_in_unit_sphere(rng) * mat.roughness).normalize_or_zero();
                ro = p + n * RAY_EPS;
            } else if let Some(refr) = refracted {
                rd = (refr + random_in_unit_sphere(rng) * (mat.roughness * 0.5)).normalize_or_zero();
                ro = p - n * RAY_EPS;
                throughput *= albedo.lerp(Vec3::ONE, 0.25);
            }
        } else if mat.metallic > 0.5 {
            let refl = reflect(rd, n);
            rd = (refl + random_in_unit_sphere(rng) * mat.roughness).normalize_or_zero();
            if rd.dot(n) <= 0.0 {
                rd = sample_cosine_hemisphere(n, rng);
            }
            ro = p + n * RAY_EPS;
            throughput *= albedo;
        } else {
            // Dielectric ABS plastic: luminance-weighted importance sampling between clearcoat
            // specular and Lambertian diffuse eliminates dark-brick specular sparkle without bias.
            let fresnel = if mat.roughness < 0.38 {
                schlick_fresnel(cos_theta, 0.045)
            } else {
                0.0
            };
            let diff_luma = (0.299 * albedo.x + 0.587 * albedo.y + 0.114 * albedo.z).max(0.02);
            let p_spec = if fresnel > 0.0 {
                (fresnel / (fresnel + (1.0 - fresnel) * diff_luma)).clamp(0.12, 0.85)
            } else {
                0.0
            };
            let lobe_u = if bounce == 0 { lobe_u0 } else { rand_f32(rng) };
            if p_spec > 0.0 && lobe_u < p_spec {
                let refl = reflect(rd, n);
                rd = (refl + random_in_unit_sphere(rng) * mat.roughness).normalize_or_zero();
                if rd.dot(n) <= 0.0 {
                    rd = sample_cosine_hemisphere(n, rng);
                }
                ro = p + n * RAY_EPS;
                throughput *= fresnel / p_spec;
            } else {
                let (u1, u2) = if bounce == 0 {
                    hemi_uv0
                } else {
                    (rand_f32(rng), rand_f32(rng))
                };
                rd = sample_cosine_hemisphere_uv(n, u1, u2);
                ro = p + n * RAY_EPS;
                throughput *= albedo * ((1.0 - fresnel) / (1.0 - p_spec).max(1e-4));
            }
        }
    }

    radiance
}

fn intersect_scene(
    scene: &PtScene,
    ro: Vec3,
    rd: Vec3,
    floor_y: f32,
    show_floor: bool,
    studio: StudioPreset,
    bg_rgb: Vec3,
) -> Option<Hit> {
    let mut best_t = f32::INFINITY;
    let mut best_normal = Vec3::Y;
    let mut best_mat: Option<PtMaterial> = None;

    // Optional studio floor plane at `y = floor_y` (LDraw: -Y is up, so floor normal is (0, -1, 0)).
    if show_floor && rd.y.abs() > 1e-6 {
        let t_floor = (floor_y - ro.y) / rd.y;
        if t_floor > RAY_EPS && t_floor < best_t {
            best_t = t_floor;
            best_normal = Vec3::NEG_Y;
            best_mat = Some(studio_floor_material(studio, bg_rgb));
        }
    }

    if !scene.tlas_nodes.is_empty() && !scene.instances.is_empty() {
        let inv_rd = safe_inv(rd);
        let mut stack = [0u32; BVH_STACK_CAP];
        let mut sp = 0usize;
        stack[sp] = 0;
        sp += 1;

        while sp > 0 {
            sp -= 1;
            let node = &scene.tlas_nodes[stack[sp] as usize];
            if ray_aabb(ro, inv_rd, node.bounds_min, node.bounds_max, best_t).is_none() {
                continue;
            }
            if node.count > 0 {
                let first = node.left_or_first as usize;
                let end = first + node.count as usize;
                for inst in &scene.instances[first..end] {
                    if let Some((t_hit, local_n)) = intersect_instance(scene, inst, ro, rd, best_t) {
                        best_t = t_hit;
                        best_normal = transform_normal(inst, local_n).normalize_or_zero();
                        best_mat = scene.materials.get(inst.material_id as usize).copied();
                    }
                }
            } else {
                let left = node.left_or_first;
                let right = left + 1;
                let dl = ray_aabb(
                    ro,
                    inv_rd,
                    scene.tlas_nodes[left as usize].bounds_min,
                    scene.tlas_nodes[left as usize].bounds_max,
                    best_t,
                );
                let dr = ray_aabb(
                    ro,
                    inv_rd,
                    scene.tlas_nodes[right as usize].bounds_min,
                    scene.tlas_nodes[right as usize].bounds_max,
                    best_t,
                );
                push_children(&mut stack, &mut sp, left, dl, right, dr);
            }
        }
    }

    let mat = best_mat?;
    let front_face = rd.dot(best_normal) < 0.0;
    let normal = if front_face { best_normal } else { -best_normal };
    Some(Hit {
        t: best_t,
        normal,
        material: mat,
        front_face,
    })
}

fn occluded(scene: &PtScene, ro: Vec3, rd: Vec3, floor_y: f32, check_floor: bool) -> bool {
    if check_floor && rd.y > 1e-6 && (floor_y - ro.y) / rd.y > RAY_EPS {
        return true;
    }
    if scene.tlas_nodes.is_empty() || scene.instances.is_empty() {
        return false;
    }
    let inv_rd = safe_inv(rd);
    let mut stack = [0u32; BVH_STACK_CAP];
    let mut sp = 0usize;
    stack[sp] = 0;
    sp += 1;

    while sp > 0 {
        sp -= 1;
        let node = &scene.tlas_nodes[stack[sp] as usize];
        if ray_aabb(ro, inv_rd, node.bounds_min, node.bounds_max, f32::INFINITY).is_none() {
            continue;
        }
        if node.count > 0 {
            let first = node.left_or_first as usize;
            let end = first + node.count as usize;
            for inst in &scene.instances[first..end] {
                if intersect_instance_any(scene, inst, ro, rd) {
                    return true;
                }
            }
        } else if sp + 2 <= BVH_STACK_CAP {
            stack[sp] = node.left_or_first;
            stack[sp + 1] = node.left_or_first + 1;
            sp += 2;
        }
    }
    false
}

fn intersect_instance(scene: &PtScene, inst: &PtInstance, ro: Vec3, rd: Vec3, max_t: f32) -> Option<(f32, Vec3)> {
    let lro = transform_point_inv(inst, ro);
    let lrd = transform_dir_inv(inst, rd);
    let inv_lrd = safe_inv(lrd);

    let mut best_t = max_t;
    let mut best_n = Vec3::ZERO;
    let mut hit = false;

    let mut stack = [0u32; BVH_STACK_CAP];
    let mut sp = 0usize;
    stack[sp] = inst.blas_root;
    sp += 1;

    while sp > 0 {
        sp -= 1;
        let node: &BvhNode = &scene.blas_nodes[stack[sp] as usize];
        if ray_aabb(lro, inv_lrd, node.bounds_min, node.bounds_max, best_t).is_none() {
            continue;
        }
        if node.count > 0 {
            let first = node.left_or_first as usize;
            let end = first + node.count as usize;
            for tri in &scene.triangles[first..end] {
                if let Some(t) = ray_triangle(lro, lrd, tri, best_t) {
                    best_t = t;
                    best_n = Vec3::new(tri.normal[0], tri.normal[1], tri.normal[2]);
                    hit = true;
                }
            }
        } else {
            let left = node.left_or_first;
            let right = left + 1;
            let dl = ray_aabb(
                lro,
                inv_lrd,
                scene.blas_nodes[left as usize].bounds_min,
                scene.blas_nodes[left as usize].bounds_max,
                best_t,
            );
            let dr = ray_aabb(
                lro,
                inv_lrd,
                scene.blas_nodes[right as usize].bounds_min,
                scene.blas_nodes[right as usize].bounds_max,
                best_t,
            );
            push_children(&mut stack, &mut sp, left, dl, right, dr);
        }
    }

    hit.then_some((best_t, best_n))
}

fn intersect_instance_any(scene: &PtScene, inst: &PtInstance, ro: Vec3, rd: Vec3) -> bool {
    let lro = transform_point_inv(inst, ro);
    let lrd = transform_dir_inv(inst, rd);
    let inv_lrd = safe_inv(lrd);

    let mut stack = [0u32; BVH_STACK_CAP];
    let mut sp = 0usize;
    stack[sp] = inst.blas_root;
    sp += 1;

    while sp > 0 {
        sp -= 1;
        let node = &scene.blas_nodes[stack[sp] as usize];
        if ray_aabb(lro, inv_lrd, node.bounds_min, node.bounds_max, f32::INFINITY).is_none() {
            continue;
        }
        if node.count > 0 {
            let first = node.left_or_first as usize;
            let end = first + node.count as usize;
            for tri in &scene.triangles[first..end] {
                if ray_triangle(lro, lrd, tri, f32::INFINITY).is_some() {
                    return true;
                }
            }
        } else if sp + 2 <= BVH_STACK_CAP {
            stack[sp] = node.left_or_first;
            stack[sp + 1] = node.left_or_first + 1;
            sp += 2;
        }
    }
    false
}

#[inline]
fn push_children(
    stack: &mut [u32; BVH_STACK_CAP],
    sp: &mut usize,
    left: u32,
    dl: Option<f32>,
    right: u32,
    dr: Option<f32>,
) {
    match (dl, dr) {
        (Some(tl), Some(tr)) if *sp + 2 <= BVH_STACK_CAP => {
            // Push farther child first so nearer child is popped first.
            if tl <= tr {
                stack[*sp] = right;
                stack[*sp + 1] = left;
            } else {
                stack[*sp] = left;
                stack[*sp + 1] = right;
            }
            *sp += 2;
        }
        (Some(_), None) if *sp < BVH_STACK_CAP => {
            stack[*sp] = left;
            *sp += 1;
        }
        (None, Some(_)) if *sp < BVH_STACK_CAP => {
            stack[*sp] = right;
            *sp += 1;
        }
        _ => {}
    }
}

#[inline]
fn safe_inv(d: Vec3) -> Vec3 {
    Vec3::new(
        if d.x.abs() > 1e-8 {
            1.0 / d.x
        } else {
            1e8_f32.copysign(d.x)
        },
        if d.y.abs() > 1e-8 {
            1.0 / d.y
        } else {
            1e8_f32.copysign(d.y)
        },
        if d.z.abs() > 1e-8 {
            1.0 / d.z
        } else {
            1e8_f32.copysign(d.z)
        },
    )
}

#[inline]
fn ray_aabb(ro: Vec3, inv_rd: Vec3, bmin: [f32; 3], bmax: [f32; 3], max_t: f32) -> Option<f32> {
    let t0 = (Vec3::from_array(bmin) - ro) * inv_rd;
    let t1 = (Vec3::from_array(bmax) - ro) * inv_rd;
    let tmin = t0.min(t1).max_element().max(RAY_EPS);
    let tmax = t0.max(t1).min_element().min(max_t);
    (tmin <= tmax).then_some(tmin)
}

#[inline]
fn ray_triangle(ro: Vec3, rd: Vec3, tri: &PtTriangle, max_t: f32) -> Option<f32> {
    let v0 = Vec3::new(tri.v0[0], tri.v0[1], tri.v0[2]);
    let e1 = Vec3::new(tri.e1[0], tri.e1[1], tri.e1[2]);
    let e2 = Vec3::new(tri.e2[0], tri.e2[1], tri.e2[2]);
    let h = rd.cross(e2);
    let a = e1.dot(h);
    if a.abs() < 1e-7 {
        return None;
    }
    let f = 1.0 / a;
    let s = ro - v0;
    let u = f * s.dot(h);
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = f * rd.dot(q);
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = f * e2.dot(q);
    (t > RAY_EPS && t < max_t).then_some(t)
}

#[inline]
fn transform_point_inv(inst: &PtInstance, p: Vec3) -> Vec3 {
    Vec3::new(
        inst.inv_row0[0] * p.x + inst.inv_row0[1] * p.y + inst.inv_row0[2] * p.z + inst.inv_row0[3],
        inst.inv_row1[0] * p.x + inst.inv_row1[1] * p.y + inst.inv_row1[2] * p.z + inst.inv_row1[3],
        inst.inv_row2[0] * p.x + inst.inv_row2[1] * p.y + inst.inv_row2[2] * p.z + inst.inv_row2[3],
    )
}

#[inline]
fn transform_dir_inv(inst: &PtInstance, d: Vec3) -> Vec3 {
    Vec3::new(
        inst.inv_row0[0] * d.x + inst.inv_row0[1] * d.y + inst.inv_row0[2] * d.z,
        inst.inv_row1[0] * d.x + inst.inv_row1[1] * d.y + inst.inv_row1[2] * d.z,
        inst.inv_row2[0] * d.x + inst.inv_row2[1] * d.y + inst.inv_row2[2] * d.z,
    )
}

#[inline]
fn transform_normal(inst: &PtInstance, n: Vec3) -> Vec3 {
    Vec3::new(
        inst.norm_row0[0] * n.x + inst.norm_row0[1] * n.y + inst.norm_row0[2] * n.z,
        inst.norm_row1[0] * n.x + inst.norm_row1[1] * n.y + inst.norm_row1[2] * n.z,
        inst.norm_row2[0] * n.x + inst.norm_row2[1] * n.y + inst.norm_row2[2] * n.z,
    )
}

fn studio_floor_material(studio: StudioPreset, bg_rgb: Vec3) -> PtMaterial {
    let roughness = if studio == StudioPreset::StudioDark { 0.28 } else { 0.46 };
    let albedo = (bg_rgb * 0.68).clamp(Vec3::splat(0.01), Vec3::splat(0.90));
    PtMaterial {
        albedo: albedo.to_array(),
        roughness,
        metallic: 0.0,
        transmission: 0.0,
        ior: 1.45,
        emission: 0.0,
    }
}

fn studio_key_light(studio: StudioPreset, lighting: PtLighting, uv: (f32, f32)) -> (Vec3, Vec3) {
    let base_dir = lighting.key_direction();
    let color = match studio {
        StudioPreset::StudioLight => Vec3::new(1.35, 1.32, 1.26),
        StudioPreset::StudioDark => Vec3::new(1.70, 1.65, 1.55),
        StudioPreset::StudioWarm => Vec3::new(1.65, 1.32, 0.95),
    };
    let radius = lighting.shadow_softness.clamp(0.0, 0.5);
    let (t, b) = build_onb(base_dir);
    let r = uv.0.clamp(0.0, 1.0).sqrt() * radius;
    let phi = uv.1 * std::f32::consts::TAU;
    let dir = (base_dir + (t * phi.cos() + b * phi.sin()) * r).normalize_or_zero();
    (dir, color * lighting.key_intensity.max(0.0))
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn eval_studio_env(
    rd: Vec3,
    studio: StudioPreset,
    background: BackgroundMode,
    bg_rgb: Vec3,
    lighting: PtLighting,
    primary_ray: bool,
) -> Vec3 {
    // LDraw up is -Y, so elevation in [-1, 1] is -rd.y.
    let elev = (-rd.y).clamp(-1.0, 1.0);
    let t = (elev * 0.5 + 0.5).clamp(0.0, 1.0);
    if primary_ray {
        return match background {
            BackgroundMode::SolidColor => bg_rgb,
            BackgroundMode::Cyclorama => (bg_rgb * 0.72).lerp(bg_rgb * 0.94, t),
        };
    }
    let (horizon, zenith, softbox_boost) = match studio {
        StudioPreset::StudioLight => (Vec3::new(0.36, 0.38, 0.41), Vec3::new(0.50, 0.53, 0.57), 0.55),
        StudioPreset::StudioDark => (Vec3::new(0.03, 0.04, 0.06), Vec3::new(0.08, 0.10, 0.14), 0.90),
        StudioPreset::StudioWarm => (Vec3::new(0.32, 0.28, 0.24), Vec3::new(0.48, 0.42, 0.36), 0.55),
    };
    let mut env = horizon.lerp(zenith, t);
    let soft = smoothstep(0.20, 0.95, elev);
    env += Vec3::splat(softbox_boost * 0.50 * soft * soft);
    let fill_dir = Vec3::new(-0.75, -0.35, -0.55).normalize();
    let fill = rd.dot(fill_dir).max(0.0).powi(4);
    env += Vec3::new(0.32, 0.39, 0.50) * (fill * 0.55);
    env * lighting.env_intensity.max(0.0)
}

#[inline]
fn schlick_fresnel(cos_theta: f32, f0: f32) -> f32 {
    f0 + (1.0 - f0) * (1.0 - cos_theta).clamp(0.0, 1.0).powi(5)
}

#[inline]
fn reflect(v: Vec3, n: Vec3) -> Vec3 {
    v - n * (2.0 * v.dot(n))
}

#[inline]
fn refract(v: Vec3, n: Vec3, eta: f32) -> Option<Vec3> {
    let cos_i = (-v).dot(n).clamp(-1.0, 1.0);
    let sin2_t = eta * eta * (1.0 - cos_i * cos_i);
    if sin2_t > 1.0 {
        return None;
    }
    let cos_t = (1.0 - sin2_t).sqrt();
    Some(v * eta + n * (eta * cos_i - cos_t))
}

#[inline]
fn aces_tonemap(x: Vec3) -> Vec3 {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    ((x * (a * x + b)) / (x * (c * x + d) + e)).clamp(Vec3::ZERO, Vec3::ONE)
}

#[inline]
fn pcg_init(x: u32, y: u32, sample: u32) -> u32 {
    let mut state = x
        .wrapping_mul(1_973)
        .wrapping_add(y.wrapping_mul(9_277))
        .wrapping_add(sample.wrapping_mul(26_699))
        | 1;
    state = pcg_next(state);
    pcg_next(state)
}

#[inline]
fn pcg_next(mut state: u32) -> u32 {
    state = state.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((state >> ((state >> 28).wrapping_add(4))) ^ state).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

#[inline]
fn rand_f32(state: &mut u32) -> f32 {
    *state = pcg_next(*state);
    (*state as f32) * (1.0 / 4_294_967_296.0)
}

fn random_in_unit_sphere(rng: &mut u32) -> Vec3 {
    let z = rand_f32(rng) * 2.0 - 1.0;
    let a = rand_f32(rng) * std::f32::consts::TAU;
    let r = (1.0 - z * z).max(0.0).sqrt();
    Vec3::new(r * a.cos(), r * a.sin(), z)
}

fn build_onb(n: Vec3) -> (Vec3, Vec3) {
    let up = if n.y.abs() > 0.9 { Vec3::X } else { Vec3::Y };
    let t = up.cross(n).normalize_or_zero();
    let b = n.cross(t);
    (t, b)
}

fn sample_cosine_hemisphere(n: Vec3, rng: &mut u32) -> Vec3 {
    sample_cosine_hemisphere_uv(n, rand_f32(rng), rand_f32(rng))
}

fn sample_cosine_hemisphere_uv(n: Vec3, u1: f32, u2: f32) -> Vec3 {
    let r = u1.clamp(0.0, 1.0).sqrt();
    let phi = u2 * std::f32::consts::TAU;
    let x = r * phi.cos();
    let y = r * phi.sin();
    let z = (1.0 - u1).max(0.0).sqrt();
    let (t, b) = build_onb(n);
    (t * x + b * y + n * z).normalize_or_zero()
}

fn r2_sample(px: u32, py: u32, sample_idx: u32, stream: u32) -> (f32, f32) {
    let mut h = pcg_init(px, py, stream.wrapping_mul(4_099).wrapping_add(17));
    let ox = rand_f32(&mut h);
    let oy = rand_f32(&mut h);
    let sf = (sample_idx + 1) as f32;
    ((ox + sf * 0.754_877_7).fract(), (oy + sf * 0.569_840_3).fract())
}
