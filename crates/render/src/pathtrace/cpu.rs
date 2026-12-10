//! Multi-core CPU path tracer sharing the exact flat 2-level BVH, materials, studio lighting,
//! and ACES tonemapping of the WGSL GPU compute backend.

use super::bvh::{BVH_STACK_SIZE, BvhNode, PtInstance, PtMaterial, PtTriangle, linear_to_srgb, srgb_to_linear};
use super::{BackgroundMode, MAX_PT_POINT_LIGHTS, PtLighting, PtPointLight, PtScene, StudioPreset, inv_aces_linear};
use quickbrick_core::{Mat4, Vec3};
use std::sync::atomic::{AtomicBool, Ordering};

const RAY_EPS: f32 = 0.02; // 0.02 LDU (~0.008 mm) avoids self-intersection on adjacent brick faces.

/// Progressive CPU path-tracing accumulator (linear RGB + sample count per pixel).
pub struct CpuPathTracer {
    width: u32,
    height: u32,
    accum: Vec<[f32; 3]>,
    samples_done: u32,
    /// Extra seed salt for independent sample sequences; always 0 outside tests so CPU output
    /// matches the GPU backend.
    seed_salt: u32,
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
            seed_salt: 0,
        }
    }

    /// Test-only: decorrelate this tracer's random sequences from the default (salt 0) ones.
    #[cfg(test)]
    pub(crate) const fn with_seed_salt(mut self, salt: u32) -> Self {
        self.seed_salt = salt;
        self
    }

    #[must_use]
    pub const fn samples_done(&self) -> u32 {
        self.samples_done
    }

    /// Clear accumulated linear pixels so the CPU buffer can immediately trace a new view/config.
    pub fn reset_samples(&mut self) {
        self.accum.fill([0.0; 3]);
        self.samples_done = 0;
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
        floor_color: [u8; 3],
        max_bounces: u32,
        floor_y: f32,
        show_floor: bool,
        lighting: PtLighting,
        point_lights: &[PtPointLight],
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
            BackgroundMode::Cyclorama | BackgroundMode::Environment => bg_linear,
            BackgroundMode::SolidColor => {
                let inv = inv_aces_linear(bg_linear.to_array());
                let inv_exp = 1.0 / lighting.exposure_scale().max(1e-4);
                Vec3::from_array(inv) * inv_exp
            }
        };
        let floor_rgb = Vec3::new(
            srgb_to_linear(f32::from(floor_color[0]) / 255.0),
            srgb_to_linear(f32::from(floor_color[1]) / 255.0),
            srgb_to_linear(f32::from(floor_color[2]) / 255.0),
        );
        let effective_floor = show_floor && background != BackgroundMode::SolidColor;
        let active_lights: Vec<(Vec3, f32, Vec3, f32)> = point_lights
            .iter()
            .take(MAX_PT_POINT_LIGHTS)
            .filter(|l| l.intensity > 0.0)
            .map(|l| {
                (
                    Vec3::from_array(l.position),
                    l.radius.clamp(0.5, 100.0),
                    Vec3::new(
                        srgb_to_linear(f32::from(l.color[0]) / 255.0),
                        srgb_to_linear(f32::from(l.color[1]) / 255.0),
                        srgb_to_linear(f32::from(l.color[2]) / 255.0),
                    ),
                    l.intensity.max(0.0),
                )
            })
            .collect();
        let active_lights_ref = active_lights.as_slice();
        let start_sample = self.samples_done;
        let salt = self.seed_salt;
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
                                let (x, y) = (px as u32, py as u32);
                                let mut rng = hash_seed(x, y, salted(sample_idx, salt));
                                let (jx, jy) = ld_sample_salted(x, y, sample_idx, 0, salt);
                                let shadow_uv0 = ld_sample_salted(x, y, sample_idx, 1, salt);
                                let hemi_uv0 = ld_sample_salted(x, y, sample_idx, 2, salt);
                                let lobe_u0 = ld_sample_salted(x, y, sample_idx, 3, salt).0;
                                let (ro, rd) =
                                    camera_ray(inv_view_proj, px as f32 + jx, py as f32 + jy, w as f32, h as f32);
                                let rad = trace_path(
                                    scene,
                                    ro,
                                    rd,
                                    studio,
                                    background,
                                    bg_rgb,
                                    floor_rgb,
                                    max_bounces,
                                    floor_y,
                                    effective_floor,
                                    lighting,
                                    active_lights_ref,
                                    shadow_uv0,
                                    hemi_uv0,
                                    lobe_u0,
                                    &mut rng,
                                );
                                // Clamp fireflies to keep progressive convergence clean. This is
                                // biased: it removes energy from bright paths.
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
        let w = self.width.max(1) as usize;
        let mut out = Vec::with_capacity(self.accum.len() * 4);
        for (i, &[r, g, b]) in self.accum.iter().enumerate() {
            let mapped = aces_tonemap(Vec3::new(r * inv_n, g * inv_n, b * inv_n));
            let d = dither_lsb((i % w) as u32, (i / w) as u32);
            out.push(quantize_u8(linear_to_srgb(mapped.x), d));
            out.push(quantize_u8(linear_to_srgb(mapped.y), d));
            out.push(quantize_u8(linear_to_srgb(mapped.z), d));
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
    floor_rgb: Vec3,
    max_bounces: u32,
    floor_y: f32,
    show_floor: bool,
    lighting: PtLighting,
    point_lights: &[(Vec3, f32, Vec3, f32)],
    shadow_uv0: (f32, f32),
    hemi_uv0: (f32, f32),
    lobe_u0: f32,
    rng: &mut u32,
) -> Vec3 {
    let mut throughput = Vec3::ONE;
    let mut radiance = Vec3::ZERO;

    for bounce in 0..=max_bounces {
        let hit = intersect_scene(
            scene,
            ro,
            rd,
            floor_y,
            show_floor,
            studio,
            floor_rgb,
            lighting.brick_seams.clamp(0.0, 1.0),
            lighting.floor_tile_ldu.clamp(20.0, 2000.0),
            if lighting.floor_distance_ldu.is_finite() {
                lighting.floor_distance_ldu.max(0.0)
            } else {
                0.0
            },
        );
        let Some(hit) = hit else {
            radiance += throughput * eval_studio_env(scene, rd, studio, background, bg_rgb, lighting, bounce == 0);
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
        let mut key_occluded = false;
        if mat.transmission < 0.5 && bounce < max_bounces {
            let suv = if bounce == 0 {
                shadow_uv0
            } else {
                (rand_f32(rng), rand_f32(rng))
            };
            let (key_dir, key_col) = studio_key_light(studio, lighting, suv);
            let ndotl = n.dot(key_dir);
            if ndotl > 0.0 {
                if occluded(scene, p + n * RAY_EPS, key_dir, f32::INFINITY, floor_y, false) {
                    key_occluded = true;
                } else {
                    radiance += throughput * nee_brdf(&mat, n, rd, key_dir) * key_col * ndotl;
                }
            }

            // Local point lights (torches, windows, lanterns) with spherical soft shadows.
            for &(pl_pos, pl_radius, pl_rgb, pl_intensity) in point_lights {
                let sample_pos = pl_pos + random_in_unit_sphere(rng) * pl_radius;
                // The studio floor is an opaque infinite plane and shadow rays do not test it, so a
                // light sample below it (LDraw +Y is down) would shine through onto the model.
                // Treat such samples as occluded. Mirrors pathtrace.wgsl.
                if show_floor && sample_pos.y > floor_y {
                    continue;
                }
                let to_light = sample_pos - p;
                let dist2 = to_light.length_squared();
                if dist2 <= 1e-4 {
                    continue;
                }
                let dist = dist2.sqrt();
                let l_dir = to_light / dist;
                let pl_ndotl = n.dot(l_dir);
                if pl_ndotl > 0.0 {
                    let max_t = (dist - pl_radius * 0.25).max(RAY_EPS);
                    if !occluded(scene, p + n * RAY_EPS, l_dir, max_t, floor_y, false) {
                        let atten = (10_000.0 / (dist2 + pl_radius * pl_radius)).min(25.0);
                        let pl_col = pl_rgb * (pl_intensity * atten);
                        radiance += throughput * nee_brdf(&mat, n, rd, l_dir) * pl_col * pl_ndotl;
                    }
                }
            }
        }

        // Artistic shadow contrast: suppress ambient/indirect fill inside occluded key-light shadows.
        let shadow_contrast = lighting.shadow_contrast.clamp(0.0, 1.0);
        if bounce == 0 && key_occluded && shadow_contrast > 0.0 {
            throughput *= 1.0 - 0.85 * shadow_contrast;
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
        } else {
            // Opaque surfaces (plastic, pearl, metal): pick the specular or diffuse lobe with
            // probability from `bounce_lobes`, which divides the same `brdf_weights` that NEE
            // uses by that probability. This is NOT unbiased: the perturbed-mirror direction is
            // not the Blinn-Phong lobe NEE evaluates, a perturbed direction at or below the
            // horizon is mirrored back above it (and nudged off the surface if still grazing)
            // without reweighting, rough materials
            // (roughness >= 0.38) skip the specular bounce, and `step_samples` clamps each
            // sample's radiance at 16.
            let lobes = bounce_lobes(
                brdf_weights(albedo, mat.metallic, cos_theta),
                mat.roughness,
                mat.metallic,
            );
            let lobe_u = if bounce == 0 { lobe_u0 } else { rand_f32(rng) };
            if lobes.p_spec > 0.0 && lobe_u < lobes.p_spec {
                let refl = reflect(rd, n);
                let mut pert = random_in_unit_sphere(rng) * mat.roughness;
                // Keep grazing-angle perturbed reflections in the upper hemisphere near `refl`
                // instead of falling back to the zenith (which caused bright speckled horizons on
                // glossy dark floors).
                if (refl + pert).dot(n) <= 0.01 {
                    pert -= n * (2.0 * pert.dot(n));
                }
                let mut next_d = (refl + pert).normalize_or_zero();
                if next_d.dot(n) <= 0.001 {
                    next_d = (refl + n * 0.02).normalize_or_zero();
                }
                rd = next_d;
                ro = p + n * RAY_EPS;
                throughput *= lobes.spec_throughput;
            } else {
                let (u1, u2) = if bounce == 0 {
                    hemi_uv0
                } else {
                    (rand_f32(rng), rand_f32(rng))
                };
                rd = sample_cosine_hemisphere_uv(n, u1, u2);
                ro = p + n * RAY_EPS;
                throughput *= lobes.diffuse_throughput;
            }
        }
    }

    radiance
}

/// Diffuse and specular reflectance weights of an opaque material, shared by next-event
/// estimation and the sampled bounce (and mirrored in `pathtrace.wgsl`) so both see the same
/// BRDF for every metallic value.
#[derive(Debug, Clone, Copy)]
struct BrdfWeights {
    /// `(1 - metallic) * albedo`: Lambertian weight (NEE divides by pi). Not reduced by
    /// `1 - F`, so `diffuse + specular` can exceed 1 at grazing angles (a small energy gain):
    /// with `1 - F`, rough surfaces whose specular bounce is skipped (the studio floor) lost that
    /// energy instead and rendered visibly darker.
    diffuse: Vec3,
    /// Schlick Fresnel `F` with `F0 = lerp(0.04, albedo, metallic)`.
    specular: Vec3,
}

fn brdf_weights(albedo: Vec3, metallic: f32, cos_view: f32) -> BrdfWeights {
    let m = metallic.clamp(0.0, 1.0);
    let f0 = Vec3::splat(0.04).lerp(albedo, m);
    let k = (1.0 - cos_view).clamp(0.0, 1.0).powi(5);
    let specular = f0 + (Vec3::ONE - f0) * k;
    BrdfWeights {
        diffuse: albedo * (1.0 - m),
        specular,
    }
}

/// BRDF for the key light (without the `n . l` factor): Lambertian diffuse plus a normalised
/// Blinn-Phong specular lobe, both weighted by `brdf_weights`.
fn nee_brdf(mat: &PtMaterial, n: Vec3, rd: Vec3, key_dir: Vec3) -> Vec3 {
    let w = brdf_weights(Vec3::from_array(mat.albedo), mat.metallic, (-rd).dot(n).max(0.0));
    let half_v = (key_dir - rd).normalize_or_zero();
    let ndoth = n.dot(half_v).max(0.0);
    let spec_pow = (2.0 / (mat.roughness * mat.roughness).max(0.002) - 2.0).clamp(4.0, 256.0);
    let spec_lobe = ((spec_pow + 2.0) * 0.125) * ndoth.powf(spec_pow);
    w.diffuse * (1.0 / std::f32::consts::PI) + w.specular * spec_lobe
}

/// Lobe choice for the sampled bounce: probability of the specular lobe and the throughput
/// factor of each lobe (its `brdf_weights` term divided by its selection probability).
#[derive(Debug, Clone, Copy)]
struct BounceLobes {
    p_spec: f32,
    spec_throughput: Vec3,
    diffuse_throughput: Vec3,
}

fn bounce_lobes(w: BrdfWeights, roughness: f32, metallic: f32) -> BounceLobes {
    let luma = |c: Vec3| 0.299 * c.x + 0.587 * c.y + 0.114 * c.z;
    let p_spec = if roughness < 0.38 {
        let s = luma(w.specular);
        let d = luma(w.diffuse).max(0.02 * (1.0 - metallic.clamp(0.0, 1.0)));
        (s / (s + d).max(1e-6)).clamp(0.12, 0.85 + 0.13 * metallic.clamp(0.0, 1.0))
    } else {
        0.0
    };
    BounceLobes {
        p_spec,
        spec_throughput: if p_spec > 0.0 { w.specular / p_spec } else { Vec3::ZERO },
        diffuse_throughput: w.diffuse / (1.0 - p_spec),
    }
}

#[allow(clippy::too_many_arguments)]
fn intersect_scene(
    scene: &PtScene,
    ro: Vec3,
    rd: Vec3,
    floor_y: f32,
    show_floor: bool,
    studio: StudioPreset,
    floor_rgb: Vec3,
    seam_strength: f32,
    floor_tile_ldu: f32,
    floor_distance_ldu: f32,
) -> Option<Hit> {
    let mut best_t = f32::INFINITY;
    let mut best_normal = Vec3::Y;
    let mut best_mat: Option<PtMaterial> = None;
    let mut hit_inst: Option<(usize, Vec3)> = None;

    // Optional studio floor plane at `y = floor_y` (LDraw: -Y is up, so floor normal is (0, -1, 0)).
    if show_floor && rd.y.abs() > 1e-6 {
        let t_floor = (floor_y - ro.y) / rd.y;
        if t_floor > RAY_EPS && t_floor < best_t {
            let fp = ro + rd * t_floor;
            let in_floor = if floor_distance_ldu > 0.0 {
                let (cx, cz) = scene.floor_center_xz();
                let dx = fp.x - cx;
                let dz = fp.z - cz;
                dx * dx + dz * dz <= floor_distance_ldu * floor_distance_ldu
            } else {
                true
            };
            if in_floor {
                best_t = t_floor;
                best_normal = Vec3::NEG_Y;
                let mut fmat = studio_floor_material(studio, floor_rgb);
                if let Some(ftex) = scene.floor_texture.as_deref()
                    && floor_tile_ldu > 0.0
                {
                    fmat.albedo = ftex
                        .sample_linear(fp.x / floor_tile_ldu, fp.z / floor_tile_ldu)
                        .to_array();
                }
                best_mat = Some(fmat);
            }
        }
    }

    if !scene.tlas_nodes.is_empty() && !scene.instances.is_empty() {
        let inv_rd = safe_inv(rd);
        let mut stack = [0u32; BVH_STACK_SIZE];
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
                for (offset, inst) in scene.instances[first..end].iter().enumerate() {
                    if let Some((t_hit, local_n)) = intersect_instance(scene, inst, ro, rd, best_t) {
                        best_t = t_hit;
                        best_normal = transform_normal(inst, local_n).normalize_or_zero();
                        best_mat = scene.materials.get(inst.material_id as usize).copied();
                        hit_inst = Some((first + offset, local_n));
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

    let mut mat = best_mat?;
    // Procedural brick micro-bevels & seam darkening at each brick's outer AABB boundary.
    if let Some((inst_idx, local_n)) = hit_inst
        && seam_strength > 0.001
        && mat.transmission < 0.5
        && let Some(inst) = scene.instances.get(inst_idx)
        && let Some(root) = scene.blas_nodes.get(inst.blas_root as usize)
    {
        let lp = transform_point_inv(inst, ro + rd * best_t);
        let ln = local_n.normalize_or_zero();
        let bmin = Vec3::from_array(root.bounds_min);
        let bmax = Vec3::from_array(root.bounds_max);
        let mut tilt = Vec3::ZERO;
        let mut max_edge = 0.0f32;

        if ln.x.abs() < 0.72 {
            let bw = (0.18 * (bmax.x - bmin.x).max(0.01)).min(0.48);
            let d_lo = (lp.x - bmin.x).max(0.0);
            let d_hi = (bmax.x - lp.x).max(0.0);
            let et = 1.0 - smoothstep(0.0, bw, d_lo.min(d_hi));
            tilt.x = if d_lo < d_hi { -et } else { et };
            max_edge = max_edge.max(et);
        }
        if ln.y.abs() < 0.72 {
            let bw = (0.18 * (bmax.y - bmin.y).max(0.01)).min(0.48);
            let d_lo = (lp.y - bmin.y).max(0.0);
            let d_hi = (bmax.y - lp.y).max(0.0);
            let et = 1.0 - smoothstep(0.0, bw, d_lo.min(d_hi));
            tilt.y = if d_lo < d_hi { -et } else { et };
            max_edge = max_edge.max(et);
        }
        if ln.z.abs() < 0.72 {
            let bw = (0.18 * (bmax.z - bmin.z).max(0.01)).min(0.48);
            let d_lo = (lp.z - bmin.z).max(0.0);
            let d_hi = (bmax.z - lp.z).max(0.0);
            let et = 1.0 - smoothstep(0.0, bw, d_lo.min(d_hi));
            tilt.z = if d_lo < d_hi { -et } else { et };
            max_edge = max_edge.max(et);
        }

        if max_edge > 0.001 {
            let beveled = (ln + tilt * (0.26 * seam_strength)).normalize_or_zero();
            best_normal = transform_normal(inst, beveled).normalize_or_zero();
            let shade = 1.0 - 0.44 * seam_strength * max_edge * max_edge;
            mat.albedo[0] *= shade;
            mat.albedo[1] *= shade;
            mat.albedo[2] *= shade;
        }
    }

    let front_face = rd.dot(best_normal) < 0.0;
    let normal = if front_face { best_normal } else { -best_normal };
    Some(Hit {
        t: best_t,
        normal,
        material: mat,
        front_face,
    })
}

fn occluded(scene: &PtScene, ro: Vec3, rd: Vec3, max_t: f32, floor_y: f32, check_floor: bool) -> bool {
    if check_floor && rd.y > 1e-6 {
        let t = (floor_y - ro.y) / rd.y;
        if t > RAY_EPS && t < max_t {
            return true;
        }
    }
    if scene.tlas_nodes.is_empty() || scene.instances.is_empty() {
        return false;
    }
    let inv_rd = safe_inv(rd);
    let root = &scene.tlas_nodes[0];
    if ray_aabb(ro, inv_rd, root.bounds_min, root.bounds_max, max_t).is_none() {
        return false;
    }
    // Every pushed node's box was already hit, so popped nodes need no re-test.
    let mut stack = [0u32; BVH_STACK_SIZE];
    let mut sp = 1usize;

    while sp > 0 {
        sp -= 1;
        let node = &scene.tlas_nodes[stack[sp] as usize];
        if node.count > 0 {
            let first = node.left_or_first as usize;
            let end = first + node.count as usize;
            for inst in &scene.instances[first..end] {
                if intersect_instance_any(scene, inst, ro, rd, max_t) {
                    return true;
                }
            }
        } else {
            push_hit_children_any(
                &mut stack,
                &mut sp,
                &scene.tlas_nodes,
                node.left_or_first,
                ro,
                inv_rd,
                max_t,
            );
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

    let mut stack = [0u32; BVH_STACK_SIZE];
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

fn intersect_instance_any(scene: &PtScene, inst: &PtInstance, ro: Vec3, rd: Vec3, max_t: f32) -> bool {
    let lro = transform_point_inv(inst, ro);
    let lrd = transform_dir_inv(inst, rd);
    let inv_lrd = safe_inv(lrd);

    let root = &scene.blas_nodes[inst.blas_root as usize];
    if ray_aabb(lro, inv_lrd, root.bounds_min, root.bounds_max, max_t).is_none() {
        return false;
    }
    let mut stack = [0u32; BVH_STACK_SIZE];
    stack[0] = inst.blas_root;
    let mut sp = 1usize;

    while sp > 0 {
        sp -= 1;
        let node = &scene.blas_nodes[stack[sp] as usize];
        if node.count > 0 {
            let first = node.left_or_first as usize;
            let end = first + node.count as usize;
            for tri in &scene.triangles[first..end] {
                if ray_triangle(lro, lrd, tri, max_t).is_some() {
                    return true;
                }
            }
        } else {
            push_hit_children_any(
                &mut stack,
                &mut sp,
                &scene.blas_nodes,
                node.left_or_first,
                lro,
                inv_lrd,
                max_t,
            );
        }
    }
    false
}

/// Any-hit traversal: push only the children of `left` / `left + 1` whose boxes the ray hits.
#[inline]
fn push_hit_children_any(
    stack: &mut [u32; BVH_STACK_SIZE],
    sp: &mut usize,
    nodes: &[BvhNode],
    left: u32,
    ro: Vec3,
    inv_rd: Vec3,
    max_t: f32,
) {
    for child in [left, left + 1] {
        let c = &nodes[child as usize];
        if ray_aabb(ro, inv_rd, c.bounds_min, c.bounds_max, max_t).is_some() {
            debug_assert!(*sp < BVH_STACK_SIZE, "BVH deeper than BVH_MAX_DEPTH");
            if *sp < BVH_STACK_SIZE {
                stack[*sp] = child;
                *sp += 1;
            }
        }
    }
}

#[inline]
fn push_children(
    stack: &mut [u32; BVH_STACK_SIZE],
    sp: &mut usize,
    left: u32,
    dl: Option<f32>,
    right: u32,
    dr: Option<f32>,
) {
    // Cannot fire for trees from `bvh::build_*` (depth <= BVH_MAX_DEPTH); the guards below only
    // keep a malformed tree from panicking in release builds.
    debug_assert!(
        *sp + usize::from(dl.is_some()) + usize::from(dr.is_some()) <= BVH_STACK_SIZE,
        "BVH deeper than BVH_MAX_DEPTH"
    );
    match (dl, dr) {
        (Some(tl), Some(tr)) if *sp + 2 <= BVH_STACK_SIZE => {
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
        (Some(_), None) if *sp < BVH_STACK_SIZE => {
            stack[*sp] = left;
            *sp += 1;
        }
        (None, Some(_)) if *sp < BVH_STACK_SIZE => {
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
        StudioPreset::StudioLight => Vec3::new(2.40, 2.34, 2.24),
        StudioPreset::StudioDark => Vec3::new(2.85, 2.75, 2.60),
        StudioPreset::StudioWarm => Vec3::new(2.85, 2.28, 1.65),
        StudioPreset::ThreePoint => Vec3::new(2.70, 2.62, 2.50),
        StudioPreset::OutdoorDaylight => Vec3::new(3.20, 2.98, 2.55),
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

fn eval_studio_dome(scene: &PtScene, rd: Vec3, studio: StudioPreset, lighting: PtLighting) -> Vec3 {
    // Same "map present" rule as pathtrace.wgsl: width >= 1 and height >= 1.
    if let Some(env_map) = &scene.env_map
        && env_map.width > 0
        && env_map.height > 0
    {
        let tilt_rad = if lighting.hdri_horizon_tilt_deg.is_finite() {
            lighting.hdri_horizon_tilt_deg.clamp(-45.0, 45.0).to_radians()
        } else {
            0.0
        };
        let rgb = env_map.sample_tilted(rd.to_array(), lighting.hdri_rotation_deg.to_radians(), tilt_rad);
        return Vec3::from_array(rgb) * lighting.env_intensity.max(0.0);
    }
    let elev = (-rd.y).clamp(-1.0, 1.0);
    let t = (elev * 0.5 + 0.5).clamp(0.0, 1.0);
    let (horizon, zenith, softbox_boost) = match studio {
        StudioPreset::StudioLight => (Vec3::new(0.36, 0.38, 0.41), Vec3::new(0.50, 0.53, 0.57), 0.55),
        StudioPreset::StudioDark => (Vec3::new(0.03, 0.04, 0.06), Vec3::new(0.08, 0.10, 0.14), 0.90),
        StudioPreset::StudioWarm => (Vec3::new(0.32, 0.28, 0.24), Vec3::new(0.48, 0.42, 0.36), 0.55),
        StudioPreset::ThreePoint => (Vec3::new(0.09, 0.10, 0.13), Vec3::new(0.18, 0.21, 0.27), 0.65),
        StudioPreset::OutdoorDaylight => (Vec3::new(0.68, 0.78, 0.90), Vec3::new(0.18, 0.42, 0.85), 0.25),
    };
    let mut env = horizon.lerp(zenith, t);
    let soft = smoothstep(0.20, 0.95, elev);
    env += Vec3::splat(softbox_boost * 0.50 * soft * soft);
    let fill_dir = Vec3::new(-0.75, -0.35, -0.55).normalize();
    let fill = rd.dot(fill_dir).max(0.0).powi(4);
    env += Vec3::new(0.32, 0.39, 0.50) * (fill * 0.55);
    if studio == StudioPreset::ThreePoint {
        let rim_dir = Vec3::new(-0.45, -0.35, 0.82).normalize();
        let rim = rd.dot(rim_dir).max(0.0).powi(6);
        env += Vec3::new(1.15, 0.78, 0.45) * (rim * 1.15);
    }
    env * lighting.env_intensity.max(0.0)
}

fn eval_studio_env(
    scene: &PtScene,
    rd: Vec3,
    studio: StudioPreset,
    background: BackgroundMode,
    bg_rgb: Vec3,
    lighting: PtLighting,
    primary_ray: bool,
) -> Vec3 {
    if primary_ray {
        return match background {
            BackgroundMode::SolidColor => bg_rgb,
            BackgroundMode::Environment => {
                let dome = eval_studio_dome(scene, rd, studio, lighting);
                if scene.env_map.as_ref().is_some_and(|e| e.width > 0 && e.height > 0) {
                    let bg_scale = if lighting.hdri_bg_brightness.is_finite() {
                        lighting.hdri_bg_brightness.clamp(0.05, 4.0)
                    } else {
                        1.0
                    };
                    dome * bg_scale
                } else {
                    dome
                }
            }
            BackgroundMode::Cyclorama => {
                let elev = (-rd.y).clamp(-1.0, 1.0);
                let t = (elev * 0.5 + 0.5).clamp(0.0, 1.0);
                (bg_rgb * 0.72).lerp(bg_rgb * 0.94, t)
            }
        };
    }
    eval_studio_dome(scene, rd, studio, lighting).min(Vec3::splat(4.0))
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

/// Decorrelating per-pixel/per-sample seed: nested PCG hashes (`pcg(x + pcg(y + pcg(n)))`).
/// Must match `hash_seed` in `pathtrace.wgsl` bit for bit.
#[inline]
fn hash_seed(x: u32, y: u32, n: u32) -> u32 {
    pcg_next(x.wrapping_add(pcg_next(y.wrapping_add(pcg_next(n)))))
}

/// Fold the test-only seed salt into a hash input (identity for salt 0, the production value).
#[inline]
const fn salted(n: u32, salt: u32) -> u32 {
    n.wrapping_add(salt.wrapping_mul(0x9E37_79B9))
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
    // Top 24 bits only, so the result is exactly representable and always < 1.0.
    ((*state >> 8) as f32) * (1.0 / 16_777_216.0)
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

fn sample_cosine_hemisphere_uv(n: Vec3, u1: f32, u2: f32) -> Vec3 {
    let r = u1.clamp(0.0, 1.0).sqrt();
    let phi = u2 * std::f32::consts::TAU;
    let x = r * phi.cos();
    let y = r * phi.sin();
    let z = (1.0 - u1).max(0.0).sqrt();
    let (t, b) = build_onb(n);
    (t * x + b * y + n * z).normalize_or_zero()
}

/// Laine-Karras style hash-based Owen scramble of a bit-reversed index.
#[inline]
const fn lk_permute(mut x: u32, seed: u32) -> u32 {
    x = x.wrapping_add(seed);
    x ^= x.wrapping_mul(0x6c50_b47c);
    x ^= x.wrapping_mul(0xb82f_1e52);
    x ^= x.wrapping_mul(0xc7af_e638);
    x ^= x.wrapping_mul(0x8d22_f6e6);
    x
}

/// 2D low-discrepancy sample `sample_idx` of decorrelated stream `stream` for pixel `(px, py)`:
/// a per-pixel, per-stream shuffled index into a fixed-point R2 sequence with a per-pixel,
/// per-stream offset. Each stream gets its own index permutation, so the dimensions (pixel
/// jitter, shadow, hemisphere, lobe choice) are no longer correlated with each other. The
/// shuffle stratifies best at power-of-two sample counts. Must match `ld_sample` in
/// `pathtrace.wgsl` bit for bit.
#[cfg(test)]
fn ld_sample(px: u32, py: u32, sample_idx: u32, stream: u32) -> (f32, f32) {
    ld_sample_salted(px, py, sample_idx, stream, 0)
}

fn ld_sample_salted(px: u32, py: u32, sample_idx: u32, stream: u32, salt: u32) -> (f32, f32) {
    let seed = hash_seed(px, py, salted(0xA511_E9B3_u32.wrapping_add(stream), salt));
    let ox = pcg_next(seed);
    let oy = pcg_next(ox);
    let idx = lk_permute(sample_idx.reverse_bits(), pcg_next(oy)).reverse_bits();
    let x = ox.wrapping_add(idx.wrapping_mul(3_242_174_889));
    let y = oy.wrapping_add(idx.wrapping_mul(2_447_445_414));
    (
        ((x >> 8) as f32) * (1.0 / 16_777_216.0),
        ((y >> 8) as f32) * (1.0 / 16_777_216.0),
    )
}

/// Deterministic triangular dither in `(-0.5, 0.5)` LSB from the pixel coordinates, applied before
/// 8-bit quantisation to break up banding. Must match `dither_lsb` in `pathtrace.wgsl`.
fn dither_lsb(px: u32, py: u32) -> f32 {
    let h = hash_seed(px, py, 0xD1B5_4A32);
    let a = (h & 0xFFFF) as f32 * (1.0 / 65_536.0);
    let b = (h >> 16) as f32 * (1.0 / 65_536.0);
    (a + b - 1.0) * 0.5
}

/// Quantise an sRGB `[0, 1]` value to 8 bits with dither offset `d` (in LSB).
fn quantize_u8(c: f32, d: f32) -> u8 {
    (c * 255.0 + 0.5 + d).floor().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lobe-choice and hemisphere streams must be independent. The old R2 sampler advanced
    /// every stream by the same step, so `u1 - lobe` was a per-pixel constant and conditioning on
    /// the specular-skipping lobe band (`lobe >= 0.85`) pinned `u1` to a ~0.15-wide band.
    /// NEE and the sampled bounce must weight the diffuse and specular lobes identically for
    /// every metallic value. The old code scaled NEE diffuse by `1 - metallic` but gave the
    /// indirect diffuse lobe the full `albedo * (1 - F)`, so at metallic 0.45 (pearl) direct
    /// diffuse was 0.55x what the bounce used (and the bounce also had a `1 - F` factor NEE
    /// lacked).
    #[test]
    fn pathtrace_direct_and_indirect_use_same_brdf_weights() {
        let albedo = Vec3::new(0.8, 0.5, 0.2);
        let n = Vec3::Y;
        // Light nearly tangent to the surface so the Blinn-Phong highlight is negligible and
        // NEE returns its diffuse term only.
        let key_dir = Vec3::new(1.0, 0.05, 0.0).normalize();
        let mut ratio_at_zero = None;
        for metallic in [0.0_f32, 0.25, 0.45, 0.78, 0.98] {
            for view_cos in [1.0_f32, 0.6, 0.15] {
                let rd = -Vec3::new((1.0 - view_cos * view_cos).sqrt(), view_cos, 0.0);
                let mat = PtMaterial {
                    albedo: albedo.to_array(),
                    roughness: 0.18,
                    metallic,
                    transmission: 0.0,
                    ior: 1.5,
                    emission: 0.0,
                };
                let direct_diffuse = nee_brdf(&mat, n, rd, key_dir) * std::f32::consts::PI;
                let w = brdf_weights(albedo, metallic, (-rd).dot(n));
                let lobes = bounce_lobes(w, mat.roughness, metallic);
                // Expected contribution of each lobe per bounce = throughput * probability.
                let indirect_diffuse = lobes.diffuse_throughput * (1.0 - lobes.p_spec);
                let indirect_spec = lobes.spec_throughput * lobes.p_spec;
                assert!(
                    (direct_diffuse - indirect_diffuse).abs().max_element() < 1e-4,
                    "m={metallic} cos={view_cos}: direct {direct_diffuse} vs indirect {indirect_diffuse}"
                );
                assert!((indirect_spec - w.specular).abs().max_element() < 1e-5);
                assert!((w.diffuse - albedo * (1.0 - metallic)).abs().max_element() < 1e-6);
                if view_cos == 1.0 {
                    let ratio = direct_diffuse.x / indirect_diffuse.x;
                    let r0 = *ratio_at_zero.get_or_insert(ratio);
                    assert!((ratio - r0).abs() < 1e-4, "m={metallic}: ratio {ratio} vs {r0}");
                }
            }
        }
    }

    #[test]
    fn ld_sample_streams_are_decorrelated() {
        for (px, py) in [(0, 0), (17, 5), (63, 63)] {
            let mut bins = [false; 20];
            let mut count = 0;
            for i in 0..1024 {
                let lobe = ld_sample(px, py, i, 3).0;
                if lobe >= 0.85 {
                    let u1 = ld_sample(px, py, i, 2).0;
                    bins[((u1 * 20.0) as usize).min(19)] = true;
                    count += 1;
                }
            }
            let covered = bins.iter().filter(|&&b| b).count() as f32 / 20.0;
            assert!(count > 100, "pixel ({px},{py}): only {count} draws in lobe band");
            assert!(
                covered > 0.9,
                "pixel ({px},{py}): hemisphere u1 covers only {covered} of [0,1]"
            );
        }
    }

    #[test]
    fn rand_f32_never_reaches_one_and_dither_is_bounded() {
        // Check the conversion of the largest state directly, plus a sweep.
        assert!((((u32::MAX) >> 8) as f32) * (1.0 / 16_777_216.0) < 1.0);
        let mut s = 1_u32;
        for _ in 0..100_000 {
            let v = rand_f32(&mut s);
            assert!((0.0..1.0).contains(&v));
        }
        for y in 0..32 {
            for x in 0..32 {
                let d = dither_lsb(x, y);
                assert!((-0.5..0.5).contains(&d));
            }
        }
        assert_eq!(quantize_u8(1.0, 0.49), 255);
        assert_eq!(quantize_u8(0.0, -0.49), 0);
    }

    fn render_accum(scene: &PtScene, inv_view_proj: Mat4, spp: u32, salt: u32) -> CpuPathTracer {
        let mut pt = CpuPathTracer::new(64, 64).with_seed_salt(salt);
        let mut done = 0;
        while done < spp {
            let step = (spp - done).min(64);
            pt.step_samples(
                scene,
                inv_view_proj,
                StudioPreset::StudioLight,
                BackgroundMode::Cyclorama,
                StudioPreset::StudioLight.default_background_color(),
                StudioPreset::StudioLight.default_background_color(),
                4,
                24.0,
                true,
                PtLighting::default(),
                &[],
                step,
                None,
            );
            done += step;
        }
        pt
    }

    /// Tonemapped, unquantised sRGB values in 8-bit units, so quantisation does not mask the
    /// comparison.
    fn tonemapped(pt: &CpuPathTracer) -> Vec<[f32; 3]> {
        let inv_n = PtLighting::default().exposure_scale() / pt.samples_done() as f32;
        pt.accum
            .iter()
            .map(|&[r, g, b]| {
                let m = aces_tonemap(Vec3::new(r, g, b) * inv_n);
                [
                    linear_to_srgb(m.x) * 255.0,
                    linear_to_srgb(m.y) * 255.0,
                    linear_to_srgb(m.z) * 255.0,
                ]
            })
            .collect()
    }

    fn rmse(a: &[[f32; 3]], b: &[[f32; 3]], mask: &[bool]) -> f32 {
        let (mut sum, mut n) = (0.0_f64, 0_u32);
        for ((pa, pb), &m) in a.iter().zip(b).zip(mask) {
            if m {
                for c in 0..3 {
                    sum += f64::from(pa[c] - pb[c]).powi(2);
                    n += 1;
                }
            }
        }
        (sum / f64::from(n.max(1))).sqrt() as f32
    }

    /// Error against an independent reference must keep falling with more samples. A sampler with
    /// correlated dimensions converges each pixel to a wrong, seed-dependent value, so a 16x
    /// longer render is barely closer to an independently seeded reference than a short one.
    #[test]
    fn more_samples_converge_toward_independent_reference() {
        use crate::camera::{Camera, CameraPreset};
        use crate::pathtrace::{PtPlacementInput, tests::unit_cube_mesh};
        use quickbrick_core::Affine3A;

        // Dark glossy ABS (the case that showed persistent grain).
        let material = PtMaterial {
            albedo: [0.05; 3],
            roughness: 0.11,
            metallic: 0.0,
            transmission: 0.0,
            ior: 1.5,
            emission: 0.0,
        };
        let scene = PtScene::build(
            &[unit_cube_mesh()],
            vec![material],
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
        camera.fit_to_bounds(Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 24.0, 20.0), 1.0);
        let inv_view_proj = camera.view_proj(1.0).inverse();

        // Cube pixels: the pixel-centre primary ray hits the brick (floor excluded).
        let mask: Vec<bool> = (0..64 * 64)
            .map(|i| {
                let (ro, rd) = camera_ray(inv_view_proj, (i % 64) as f32 + 0.5, (i / 64) as f32 + 0.5, 64.0, 64.0);
                intersect_scene(
                    &scene,
                    ro,
                    rd,
                    24.0,
                    false,
                    StudioPreset::StudioLight,
                    Vec3::ONE,
                    0.0,
                    240.0,
                    0.0,
                )
                .is_some()
            })
            .collect();
        let cube_pixels = mask.iter().filter(|&&m| m).count();
        assert!(cube_pixels > 200, "only {cube_pixels} cube pixels");

        let (low, high) = (LOW_SPP, LOW_SPP * 16);
        let a = tonemapped(&render_accum(&scene, inv_view_proj, low, 0));
        let b = tonemapped(&render_accum(&scene, inv_view_proj, high, 0));
        let r = tonemapped(&render_accum(&scene, inv_view_proj, high, 1));
        let err_low = rmse(&a, &r, &mask);
        let err_high = rmse(&b, &r, &mask);
        let ratio = err_high / err_low.max(1e-6);
        eprintln!("rmse {low} spp = {err_low:.3}, {high} spp = {err_high:.3}, ratio {ratio:.3}");
        assert!(ratio < 0.5, "error barely falls with 16x samples: ratio {ratio:.3}");
    }

    // 64 / 1024 spp keeps the 16x ratio and the test near 10 s in a debug build.
    const LOW_SPP: u32 = 64;

    #[test]
    fn floor_distance_clips_studio_floor_to_disc_around_model() {
        let scene = PtScene::build(&[], Vec::new(), &[]);
        // Ray pointing straight down at X = 50 (inside radius 100) hits the floor.
        let hit_inside = intersect_scene(
            &scene,
            Vec3::new(50.0, -50.0, 0.0),
            Vec3::Y,
            0.0,
            true,
            StudioPreset::StudioLight,
            Vec3::ONE,
            0.0,
            240.0,
            100.0,
        );
        assert!(hit_inside.is_some());

        // Ray pointing straight down at X = 150 (outside radius 100) misses and reveals background.
        let hit_outside = intersect_scene(
            &scene,
            Vec3::new(150.0, -50.0, 0.0),
            Vec3::Y,
            0.0,
            true,
            StudioPreset::StudioLight,
            Vec3::ONE,
            0.0,
            240.0,
            100.0,
        );
        assert!(hit_outside.is_none());

        // With `floor_distance_ldu == 0.0` (infinite), the distant ray still hits the floor.
        let hit_infinite = intersect_scene(
            &scene,
            Vec3::new(150.0, -50.0, 0.0),
            Vec3::Y,
            0.0,
            true,
            StudioPreset::StudioLight,
            Vec3::ONE,
            0.0,
            240.0,
            0.0,
        );
        assert!(hit_infinite.is_some());
    }

    /// A partly built animation frame (TLAS smaller than the model) must clip the floor around
    /// the completed model's centre, not around the bricks placed so far.
    #[test]
    fn floor_disc_is_centred_on_the_completed_model() {
        use crate::pathtrace::{PtPlacementInput, tests::unit_cube_mesh};
        use quickbrick_core::Affine3A;

        let place = |x: f32, source| PtPlacementInput {
            mesh_index: 0,
            material_index: 0,
            transform: Affine3A::from_translation(Vec3::new(x, 0.0, 0.0)),
            step: 0,
            source,
        };
        let material = PtMaterial::from_rgba_and_finish([0.8, 0.1, 0.1, 1.0], None, 0);
        let full = PtScene::build(&[unit_cube_mesh()], vec![material], &[place(0.0, 0), place(400.0, 1)]);
        let mut partial = PtScene::build(&[unit_cube_mesh()], vec![material], &[place(0.0, 0)]);
        partial.bounds = full.bounds;

        // Floor below the cubes; the full model is centred at x = 200, so with radius 100 the
        // floor spans x = 100..300.
        for scene in [&full, &partial] {
            for (x, expected) in [
                (-60.0, false),
                (90.0, false),
                (110.0, true),
                (290.0, true),
                (310.0, false),
            ] {
                let hit = intersect_scene(
                    scene,
                    Vec3::new(x, 100.0, 0.0),
                    Vec3::Y,
                    200.0,
                    true,
                    StudioPreset::StudioLight,
                    Vec3::ONE,
                    0.0,
                    240.0,
                    100.0,
                );
                assert_eq!(hit.is_some(), expected, "x = {x}");
            }
        }
    }
}
