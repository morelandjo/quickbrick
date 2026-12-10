// QuickBrick M11 GPU Compute Path Tracer (2-level BVH: TLAS -> BLAS -> Möller-Trumbore).
// Shares exact #[repr(C)] buffer layouts with crates/render/src/pathtrace/bvh.rs.

struct BvhNode {
    bounds_min: vec3<f32>,
    left_or_first: u32,
    bounds_max: vec3<f32>,
    count: u32,
}

struct PtTriangle {
    v0: vec4<f32>,
    e1: vec4<f32>,
    e2: vec4<f32>,
    normal: vec4<f32>,
}

struct PtInstance {
    inv_row0: vec4<f32>,
    inv_row1: vec4<f32>,
    inv_row2: vec4<f32>,
    norm_row0: vec4<f32>,
    norm_row1: vec4<f32>,
    norm_row2: vec4<f32>,
    blas_root: u32,
    material_id: u32,
    _pad0: u32,
    _pad1: u32,
}

struct PtMaterial {
    albedo: vec3<f32>,
    roughness: f32,
    metallic: f32,
    transmission: f32,
    ior: f32,
    emission: f32,
}

struct PtPointLight {
    pos_radius: vec4<f32>,
    color_intensity: vec4<f32>,
}

const MAX_POINT_LIGHTS: u32 = 32u;

struct PtUniforms {
    inv_view_proj: mat4x4<f32>,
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
    key_dir_softness: vec4<f32>,
    bg_color_mode: vec4<f32>,
    // Tile being rendered, in full-image pixels. `width`/`height` above are the FULL image size;
    // `accum` and `rgba_out` hold only this tile (row-major, `tile_w` wide). Must match the
    // Rust `PtUniforms` layout (1264 bytes, 16-byte aligned).
    tile_x: u32,
    tile_y: u32,
    tile_w: u32,
    tile_h: u32,
    env_hdri_params: vec4<f32>,
    shadow_params: vec4<f32>,
    floor_color_pad: vec4<f32>,
    floor_center: vec4<f32>,
    hdri_adjust: vec4<f32>,
    point_lights: array<PtPointLight, 32>,
}

@group(0) @binding(0) var<uniform> u: PtUniforms;
@group(0) @binding(1) var<storage, read> tlas_nodes: array<BvhNode>;
@group(0) @binding(2) var<storage, read> blas_nodes: array<BvhNode>;
@group(0) @binding(3) var<storage, read> triangles: array<PtTriangle>;
@group(0) @binding(4) var<storage, read> instances: array<PtInstance>;
@group(0) @binding(5) var<storage, read> materials: array<PtMaterial>;
@group(0) @binding(6) var<storage, read_write> accum: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read_write> rgba_out: array<u32>;
@group(0) @binding(8) var<storage, read> env_pixels: array<vec4<f32>>;
@group(0) @binding(9) var floor_tex: texture_2d<f32>;
@group(0) @binding(10) var floor_sampler: sampler;

const RAY_EPS: f32 = 0.02;
// Traversal stack slots per BVH level. Must equal `bvh::BVH_STACK_SIZE` (BVH_MAX_DEPTH + 1); a
// test in gpu.rs checks it. Built trees never exceed BVH_MAX_DEPTH, so the stack cannot overflow.
const BVH_STACK_SIZE: u32 = 32u;
const PI: f32 = 3.14159265359;
const TAU: f32 = 6.28318530718;

fn pcg_next(state_in: u32) -> u32 {
    let state = state_in * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

// Decorrelating per-pixel/per-sample seed; must match `hash_seed` in cpu.rs bit for bit.
fn hash_seed(x: u32, y: u32, n: u32) -> u32 {
    return pcg_next(x + pcg_next(y + pcg_next(n)));
}

fn rand_f32(rng: ptr<function, u32>) -> f32 {
    *rng = pcg_next(*rng);
    // Top 24 bits only, so the result is exactly representable and always < 1.0.
    return f32(*rng >> 8u) * (1.0 / 16777216.0);
}

fn random_in_unit_sphere(rng: ptr<function, u32>) -> vec3<f32> {
    let z = rand_f32(rng) * 2.0 - 1.0;
    let a = rand_f32(rng) * TAU;
    let r = sqrt(max(1.0 - z * z, 0.0));
    return vec3<f32>(r * cos(a), r * sin(a), z);
}

fn build_onb(n: vec3<f32>) -> array<vec3<f32>, 2> {
    let up = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.y) > 0.9);
    let t = normalize(cross(up, n));
    let b = cross(n, t);
    return array<vec3<f32>, 2>(t, b);
}

fn sample_cosine_hemisphere_uv(n: vec3<f32>, u1: f32, u2: f32) -> vec3<f32> {
    let r = sqrt(clamp(u1, 0.0, 1.0));
    let phi = u2 * TAU;
    let x = r * cos(phi);
    let y = r * sin(phi);
    let z = sqrt(max(1.0 - u1, 0.0));
    let basis = build_onb(n);
    return normalize(basis[0] * x + basis[1] * y + n * z);
}

// Laine-Karras style hash-based Owen scramble of a bit-reversed index.
fn lk_permute(x_in: u32, seed: u32) -> u32 {
    var x = x_in + seed;
    x ^= x * 0x6c50b47cu;
    x ^= x * 0xb82f1e52u;
    x ^= x * 0xc7afe638u;
    x ^= x * 0x8d22f6e6u;
    return x;
}

// 2D low-discrepancy sample: per-pixel, per-stream shuffled index into a fixed-point R2 sequence
// with a per-pixel, per-stream offset, so the sampled dimensions are decorrelated. Must match
// `ld_sample` in cpu.rs bit for bit.
fn ld_sample(px: u32, py: u32, sample_idx: u32, stream: u32) -> vec2<f32> {
    let seed = hash_seed(px, py, 0xA511E9B3u + stream);
    let ox = pcg_next(seed);
    let oy = pcg_next(ox);
    let idx = reverseBits(lk_permute(reverseBits(sample_idx), pcg_next(oy)));
    let x = ox + idx * 3242174889u;
    let y = oy + idx * 2447445414u;
    return vec2<f32>(f32(x >> 8u), f32(y >> 8u)) * (1.0 / 16777216.0);
}

// Deterministic triangular dither in (-0.5, 0.5) LSB; must match `dither_lsb` in cpu.rs.
fn dither_lsb(px: u32, py: u32) -> f32 {
    let h = hash_seed(px, py, 0xD1B54A32u);
    let a = f32(h & 0xFFFFu) * (1.0 / 65536.0);
    let b = f32(h >> 16u) * (1.0 / 65536.0);
    return (a + b - 1.0) * 0.5;
}

fn quantize_u8(c: f32, d: f32) -> u32 {
    return u32(clamp(floor(c * 255.0 + 0.5 + d), 0.0, 255.0));
}

fn safe_inv(d: vec3<f32>) -> vec3<f32> {
    let ix = select(select(-1e8, 1e8, d.x >= 0.0), 1.0 / d.x, abs(d.x) > 1e-8);
    let iy = select(select(-1e8, 1e8, d.y >= 0.0), 1.0 / d.y, abs(d.y) > 1e-8);
    let iz = select(select(-1e8, 1e8, d.z >= 0.0), 1.0 / d.z, abs(d.z) > 1e-8);
    return vec3<f32>(ix, iy, iz);
}

fn ray_aabb(ro: vec3<f32>, inv_rd: vec3<f32>, bmin: vec3<f32>, bmax: vec3<f32>, max_t: f32) -> f32 {
    let t0 = (bmin - ro) * inv_rd;
    let t1 = (bmax - ro) * inv_rd;
    let lo = min(t0, t1);
    let hi = max(t0, t1);
    let tmin = max(max(lo.x, max(lo.y, lo.z)), RAY_EPS);
    let tmax = min(min(hi.x, min(hi.y, hi.z)), max_t);
    if tmin <= tmax {
        return tmin;
    }
    return -1.0;
}

fn ray_triangle(ro: vec3<f32>, rd: vec3<f32>, tri: PtTriangle, max_t: f32) -> f32 {
    let v0 = tri.v0.xyz;
    let e1 = tri.e1.xyz;
    let e2 = tri.e2.xyz;
    let h = cross(rd, e2);
    let a = dot(e1, h);
    if abs(a) < 1e-7 {
        return -1.0;
    }
    let f = 1.0 / a;
    let s = ro - v0;
    let uu = f * dot(s, h);
    if uu < 0.0 || uu > 1.0 {
        return -1.0;
    }
    let q = cross(s, e1);
    let vv = f * dot(rd, q);
    if vv < 0.0 || uu + vv > 1.0 {
        return -1.0;
    }
    let t = f * dot(e2, q);
    if t > RAY_EPS && t < max_t {
        return t;
    }
    return -1.0;
}

fn transform_point_inv(inst: PtInstance, p: vec3<f32>) -> vec3<f32> {
    let p4 = vec4<f32>(p, 1.0);
    return vec3<f32>(dot(inst.inv_row0, p4), dot(inst.inv_row1, p4), dot(inst.inv_row2, p4));
}

fn transform_dir_inv(inst: PtInstance, d: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(inst.inv_row0.xyz, d),
        dot(inst.inv_row1.xyz, d),
        dot(inst.inv_row2.xyz, d),
    );
}

fn transform_normal(inst: PtInstance, n: vec3<f32>) -> vec3<f32> {
    return normalize(vec3<f32>(
        dot(inst.norm_row0.xyz, n),
        dot(inst.norm_row1.xyz, n),
        dot(inst.norm_row2.xyz, n),
    ));
}

struct Hit {
    hit: bool,
    t: f32,
    normal: vec3<f32>,
    material: PtMaterial,
    front_face: bool,
}

fn studio_floor_material(preset: u32) -> PtMaterial {
    let rough = select(0.46, 0.28, preset == 1u);
    let albedo = clamp(u.floor_color_pad.xyz * 0.68, vec3<f32>(0.01), vec3<f32>(0.90));
    return PtMaterial(albedo, rough, 0.0, 0.0, 1.45, 0.0);
}

fn intersect_blas(inst: PtInstance, ro: vec3<f32>, rd: vec3<f32>, max_t: f32) -> vec4<f32> {
    let lro = transform_point_inv(inst, ro);
    let lrd = transform_dir_inv(inst, rd);
    let inv_lrd = safe_inv(lrd);

    var best_t = max_t;
    var best_n = vec3<f32>(0.0, 0.0, 0.0);
    var found = false;

    var stack: array<u32, BVH_STACK_SIZE>;
    var sp: u32 = 0u;
    stack[0] = inst.blas_root;
    sp = 1u;

    while sp > 0u {
        sp -= 1u;
        let node = blas_nodes[stack[sp]];
        if ray_aabb(lro, inv_lrd, node.bounds_min, node.bounds_max, best_t) < 0.0 {
            continue;
        }
        if node.count > 0u {
            let first = node.left_or_first;
            let end = first + node.count;
            for (var i = first; i < end; i++) {
                let tri = triangles[i];
                let t = ray_triangle(lro, lrd, tri, best_t);
                if t > 0.0 {
                    best_t = t;
                    best_n = tri.normal.xyz;
                    found = true;
                }
            }
        } else {
            let left = node.left_or_first;
            let right = left + 1u;
            let dl = ray_aabb(lro, inv_lrd, blas_nodes[left].bounds_min, blas_nodes[left].bounds_max, best_t);
            let dr = ray_aabb(lro, inv_lrd, blas_nodes[right].bounds_min, blas_nodes[right].bounds_max, best_t);
            if dl >= 0.0 && dr >= 0.0 {
                if sp + 2u <= BVH_STACK_SIZE {
                    if dl <= dr {
                        stack[sp] = right;
                        stack[sp + 1u] = left;
                    } else {
                        stack[sp] = left;
                        stack[sp + 1u] = right;
                    }
                    sp += 2u;
                }
            } else if dl >= 0.0 {
                if sp < BVH_STACK_SIZE {
                    stack[sp] = left;
                    sp += 1u;
                }
            } else if dr >= 0.0 {
                if sp < BVH_STACK_SIZE {
                    stack[sp] = right;
                    sp += 1u;
                }
            }
        }
    }

    if found {
        return vec4<f32>(best_n, best_t);
    }
    return vec4<f32>(0.0, 0.0, 0.0, -1.0);
}

fn intersect_blas_any(inst: PtInstance, ro: vec3<f32>, rd: vec3<f32>, max_t: f32) -> bool {
    let lro = transform_point_inv(inst, ro);
    let lrd = transform_dir_inv(inst, rd);
    let inv_lrd = safe_inv(lrd);

    if ray_aabb(lro, inv_lrd, blas_nodes[inst.blas_root].bounds_min, blas_nodes[inst.blas_root].bounds_max, max_t) < 0.0 {
        return false;
    }
    // Every pushed node's box was already hit, so popped nodes need no re-test.
    var stack: array<u32, BVH_STACK_SIZE>;
    var sp: u32 = 1u;
    stack[0] = inst.blas_root;

    while sp > 0u {
        sp -= 1u;
        let node = blas_nodes[stack[sp]];
        if node.count > 0u {
            let first = node.left_or_first;
            let end = first + node.count;
            for (var i = first; i < end; i++) {
                if ray_triangle(lro, lrd, triangles[i], max_t) > 0.0 {
                    return true;
                }
            }
        } else {
            for (var c = 0u; c < 2u; c++) {
                let child = node.left_or_first + c;
                if ray_aabb(lro, inv_lrd, blas_nodes[child].bounds_min, blas_nodes[child].bounds_max, max_t) >= 0.0
                    && sp < BVH_STACK_SIZE {
                    stack[sp] = child;
                    sp += 1u;
                }
            }
        }
    }
    return false;
}

fn intersect_scene(ro: vec3<f32>, rd: vec3<f32>) -> Hit {
    var res: Hit;
    res.hit = false;
    res.t = 1e30;
    res.normal = vec3<f32>(0.0, -1.0, 0.0);
    res.front_face = true;

    if u.show_floor != 0u && abs(rd.y) > 1e-6 {
        let t_floor = (u.floor_y - ro.y) / rd.y;
        if t_floor > RAY_EPS && t_floor < res.t {
            let fp = ro + rd * t_floor;
            var in_floor = true;
            if u.shadow_params.w > 0.0 {
                // Fixed centre of the completed model, not the (animated) TLAS root.
                let d = fp.xz - u.floor_center.xy;
                in_floor = dot(d, d) <= u.shadow_params.w * u.shadow_params.w;
            }
            if in_floor {
                res.hit = true;
                res.t = t_floor;
                res.normal = vec3<f32>(0.0, -1.0, 0.0);
                var fmat = studio_floor_material(u.studio_preset);
                if u.shadow_params.z > 0.0 {
                    let uv = vec2<f32>(fp.x, fp.z) / u.shadow_params.z;
                    // Hardware sRGB decode + bilinear filtering (Rgba8UnormSrgb). cpu.rs decodes then
                    // filters in software, so results are close but not bit-identical.
                    fmat.albedo = textureSampleLevel(floor_tex, floor_sampler, uv, 0.0).rgb;
                }
                res.material = fmat;
            }
        }
    }

    var hit_inst_idx: i32 = -1;
    var hit_local_n = vec3<f32>(0.0, -1.0, 0.0);

    if u.instance_count > 0u {
        let inv_rd = safe_inv(rd);
        var stack: array<u32, BVH_STACK_SIZE>;
        var sp: u32 = 1u;
        stack[0] = 0u;

        while sp > 0u {
            sp -= 1u;
            let node = tlas_nodes[stack[sp]];
            if ray_aabb(ro, inv_rd, node.bounds_min, node.bounds_max, res.t) < 0.0 {
                continue;
            }
            if node.count > 0u {
                let first = node.left_or_first;
                let end = first + node.count;
                for (var i = first; i < end; i++) {
                    let inst = instances[i];
                    let bh = intersect_blas(inst, ro, rd, res.t);
                    if bh.w > 0.0 {
                        res.hit = true;
                        res.t = bh.w;
                        hit_inst_idx = i32(i);
                        hit_local_n = bh.xyz;
                        res.normal = transform_normal(inst, bh.xyz);
                        res.material = materials[inst.material_id];
                    }
                }
            } else {
                let left = node.left_or_first;
                let right = left + 1u;
                let dl = ray_aabb(ro, inv_rd, tlas_nodes[left].bounds_min, tlas_nodes[left].bounds_max, res.t);
                let dr = ray_aabb(ro, inv_rd, tlas_nodes[right].bounds_min, tlas_nodes[right].bounds_max, res.t);
                if dl >= 0.0 && dr >= 0.0 {
                    if sp + 2u <= BVH_STACK_SIZE {
                        if dl <= dr {
                            stack[sp] = right;
                            stack[sp + 1u] = left;
                        } else {
                            stack[sp] = left;
                            stack[sp + 1u] = right;
                        }
                        sp += 2u;
                    }
                } else if dl >= 0.0 {
                    if sp < BVH_STACK_SIZE {
                        stack[sp] = left;
                        sp += 1u;
                    }
                } else if dr >= 0.0 {
                    if sp < BVH_STACK_SIZE {
                        stack[sp] = right;
                        sp += 1u;
                    }
                }
            }
        }
    }

    // Procedural brick micro-bevels & seam darkening at each brick's outer AABB boundary.
    let seam_strength = u.env_hdri_params.w;
    if hit_inst_idx >= 0 && seam_strength > 0.001 && res.material.transmission < 0.5 {
        let inst = instances[u32(hit_inst_idx)];
        let root_node = blas_nodes[inst.blas_root];
        let bmin = root_node.bounds_min;
        let bmax = root_node.bounds_max;
        let lp = transform_point_inv(inst, ro + rd * res.t);
        let ln = normalize(hit_local_n);
        var tilt = vec3<f32>(0.0, 0.0, 0.0);
        var max_edge = 0.0;

        if abs(ln.x) < 0.72 {
            let bw = min(0.48, 0.18 * max(bmax.x - bmin.x, 0.01));
            let d_lo = max(lp.x - bmin.x, 0.0);
            let d_hi = max(bmax.x - lp.x, 0.0);
            let et = 1.0 - smoothstep(0.0, bw, min(d_lo, d_hi));
            tilt.x = select(1.0, -1.0, d_lo < d_hi) * et;
            max_edge = max(max_edge, et);
        }
        if abs(ln.y) < 0.72 {
            let bw = min(0.48, 0.18 * max(bmax.y - bmin.y, 0.01));
            let d_lo = max(lp.y - bmin.y, 0.0);
            let d_hi = max(bmax.y - lp.y, 0.0);
            let et = 1.0 - smoothstep(0.0, bw, min(d_lo, d_hi));
            tilt.y = select(1.0, -1.0, d_lo < d_hi) * et;
            max_edge = max(max_edge, et);
        }
        if abs(ln.z) < 0.72 {
            let bw = min(0.48, 0.18 * max(bmax.z - bmin.z, 0.01));
            let d_lo = max(lp.z - bmin.z, 0.0);
            let d_hi = max(bmax.z - lp.z, 0.0);
            let et = 1.0 - smoothstep(0.0, bw, min(d_lo, d_hi));
            tilt.z = select(1.0, -1.0, d_lo < d_hi) * et;
            max_edge = max(max_edge, et);
        }

        if max_edge > 0.001 {
            let beveled = normalize(ln + tilt * (0.26 * seam_strength));
            res.normal = transform_normal(inst, beveled);
            res.material.albedo *= (1.0 - 0.44 * seam_strength * max_edge * max_edge);
        }
    }

    if res.hit {
        res.front_face = dot(rd, res.normal) < 0.0;
        if !res.front_face {
            res.normal = -res.normal;
        }
    }
    return res;
}

fn occluded(ro: vec3<f32>, rd: vec3<f32>, max_t: f32) -> bool {
    if u.instance_count == 0u {
        return false;
    }
    let inv_rd = safe_inv(rd);
    if ray_aabb(ro, inv_rd, tlas_nodes[0].bounds_min, tlas_nodes[0].bounds_max, max_t) < 0.0 {
        return false;
    }
    // Every pushed node's box was already hit, so popped nodes need no re-test.
    var stack: array<u32, BVH_STACK_SIZE>;
    var sp: u32 = 1u;
    stack[0] = 0u;

    while sp > 0u {
        sp -= 1u;
        let node = tlas_nodes[stack[sp]];
        if node.count > 0u {
            let first = node.left_or_first;
            let end = first + node.count;
            for (var i = first; i < end; i++) {
                if intersect_blas_any(instances[i], ro, rd, max_t) {
                    return true;
                }
            }
        } else {
            for (var c = 0u; c < 2u; c++) {
                let child = node.left_or_first + c;
                if ray_aabb(ro, inv_rd, tlas_nodes[child].bounds_min, tlas_nodes[child].bounds_max, max_t) >= 0.0
                    && sp < BVH_STACK_SIZE {
                    stack[sp] = child;
                    sp += 1u;
                }
            }
        }
    }
    return false;
}

fn schlick_fresnel(cos_theta: f32, f0: f32) -> f32 {
    let x = clamp(1.0 - cos_theta, 0.0, 1.0);
    let x2 = x * x;
    return f0 + (1.0 - f0) * (x2 * x2 * x);
}

fn sample_hdri(rd: vec3<f32>) -> vec3<f32> {
    let wf = u.env_hdri_params.x;
    let hf = u.env_hdri_params.y;
    let w = u32(wf);
    let h = u32(hf);
    let az = atan2(rd.z, rd.x) + u.env_hdri_params.z;
    let uu = fract(az / TAU);
    let theta = clamp(acos(clamp(-rd.y, -1.0, 1.0)) - u.hdri_adjust.x, 0.0, PI);
    let vv = theta / PI;
    let fx = uu * wf - 0.5;
    let fy = vv * hf - 0.5;
    let ix = i32(floor(fx));
    let iy = i32(floor(fy));
    let x0 = u32(((ix % i32(w)) + i32(w)) % i32(w));
    let x1 = (x0 + 1u) % w;
    let y0 = u32(clamp(iy, 0, i32(h) - 1));
    let y1 = min(y0 + 1u, h - 1u);
    let tx = fx - floor(fx);
    let ty = fy - floor(fy);
    let c00 = env_pixels[y0 * w + x0].xyz;
    let c10 = env_pixels[y0 * w + x1].xyz;
    let c01 = env_pixels[y1 * w + x0].xyz;
    let c11 = env_pixels[y1 * w + x1].xyz;
    return mix(mix(c00, c10, tx), mix(c01, c11, tx), ty);
}

fn eval_studio_dome(rd: vec3<f32>) -> vec3<f32> {
    // Same "map present" rule as cpu.rs: width >= 1 and height >= 1 (dims are 0 when absent).
    if u.env_hdri_params.x >= 1.0 && u.env_hdri_params.y >= 1.0 {
        return sample_hdri(rd) * u.env_intensity;
    }
    let elev = clamp(-rd.y, -1.0, 1.0);
    let t = clamp(elev * 0.5 + 0.5, 0.0, 1.0);
    var horizon = vec3<f32>(0.36, 0.38, 0.41);
    var zenith = vec3<f32>(0.50, 0.53, 0.57);
    var softbox = 0.55;
    if u.studio_preset == 1u {
        horizon = vec3<f32>(0.03, 0.04, 0.06);
        zenith = vec3<f32>(0.08, 0.10, 0.14);
        softbox = 0.90;
    } else if u.studio_preset == 2u {
        horizon = vec3<f32>(0.32, 0.28, 0.24);
        zenith = vec3<f32>(0.48, 0.42, 0.36);
        softbox = 0.55;
    } else if u.studio_preset == 3u {
        // Three-Point Rig: dark studio dome + cool fill card + warm rim backlight.
        horizon = vec3<f32>(0.09, 0.10, 0.13);
        zenith = vec3<f32>(0.18, 0.21, 0.27);
        softbox = 0.65;
    } else if u.studio_preset == 4u {
        // Outdoor Daylight: Rayleigh blue zenith + warm sunlit horizon + subtle ground bounce.
        horizon = vec3<f32>(0.68, 0.78, 0.90);
        zenith = vec3<f32>(0.18, 0.42, 0.85);
        softbox = 0.25;
    }
    var env = mix(horizon, zenith, t);
    // Smooth continuous overhead studio softbox (no hard step cliff -> low floor/diffuse variance).
    let soft = smoothstep(0.20, 0.95, elev);
    env += vec3<f32>(softbox * 0.50 * soft * soft);
    let fill_dir = normalize(vec3<f32>(-0.75, -0.35, -0.55));
    let fill = pow(max(dot(rd, fill_dir), 0.0), 4.0);
    env += vec3<f32>(0.32, 0.39, 0.50) * (fill * 0.55);
    if u.studio_preset == 3u {
        // Warm rim backlight on opposite side of the studio.
        let rim_dir = normalize(vec3<f32>(-0.45, -0.35, 0.82));
        let rim = pow(max(dot(rd, rim_dir), 0.0), 6.0);
        env += vec3<f32>(1.15, 0.78, 0.45) * (rim * 1.15);
    }
    return env * u.env_intensity;
}

fn eval_studio_env(rd: vec3<f32>, primary_ray: bool) -> vec3<f32> {
    if primary_ray {
        let bg_mode = u.bg_color_mode.w;
        if bg_mode > 1.5 {
            // Visible Environment / HDRI backdrop (with optional HDRI background brightness).
            let dome = eval_studio_dome(rd);
            if u.env_hdri_params.x >= 1.0 && u.env_hdri_params.y >= 1.0 {
                return dome * u.hdri_adjust.y;
            }
            return dome;
        }
        if bg_mode > 0.5 {
            // Solid static background (pre-inverted for ACES + exposure so output matches #RRGGBB).
            return u.bg_color_mode.xyz;
        }
        // Cyclorama backdrop tinted by the chosen background colour.
        let elev = clamp(-rd.y, -1.0, 1.0);
        let t = clamp(elev * 0.5 + 0.5, 0.0, 1.0);
        let horizon = u.bg_color_mode.xyz * 0.72;
        let zenith = u.bg_color_mode.xyz * 0.94;
        return mix(horizon, zenith, t);
    }
    let dome = eval_studio_dome(rd);
    // Clamp extreme indirect HDRI spikes (pinpoint stars/sun) on bounce rays to prevent fireflies
    // while keeping primary background sky rays unclamped and crisp.
    return min(dome, vec3<f32>(4.0));
}

fn studio_key_light(uv: vec2<f32>) -> array<vec3<f32>, 2> {
    var col = vec3<f32>(2.40, 2.34, 2.24);
    if u.studio_preset == 1u {
        col = vec3<f32>(2.85, 2.75, 2.60);
    } else if u.studio_preset == 2u {
        col = vec3<f32>(2.85, 2.28, 1.65);
    } else if u.studio_preset == 3u {
        col = vec3<f32>(2.70, 2.62, 2.50);
    } else if u.studio_preset == 4u {
        col = vec3<f32>(3.20, 2.98, 2.55);
    }
    let base_dir = u.key_dir_softness.xyz;
    let radius = u.key_dir_softness.w;
    let basis = build_onb(base_dir);
    let r = sqrt(clamp(uv.x, 0.0, 1.0)) * radius;
    let phi = uv.y * TAU;
    let dir = normalize(base_dir + (basis[0] * cos(phi) + basis[1] * sin(phi)) * r);
    return array<vec3<f32>, 2>(dir, col * u.key_intensity);
}

// Diffuse / specular weights shared by NEE and the sampled bounce. Mirrors `brdf_weights` in cpu.rs.
struct BrdfWeights {
    diffuse: vec3<f32>,
    specular: vec3<f32>,
}

fn brdf_weights(albedo: vec3<f32>, metallic: f32, cos_view: f32) -> BrdfWeights {
    let m = clamp(metallic, 0.0, 1.0);
    let f0 = mix(vec3<f32>(0.04), albedo, m);
    let x = clamp(1.0 - cos_view, 0.0, 1.0);
    let x2 = x * x;
    let specular = f0 + (vec3<f32>(1.0) - f0) * (x2 * x2 * x);
    return BrdfWeights(albedo * (1.0 - m), specular);
}

// Key-light BRDF without n.l. Mirrors `nee_brdf` in cpu.rs.
fn nee_brdf(mat: PtMaterial, n: vec3<f32>, rd: vec3<f32>, key_dir: vec3<f32>) -> vec3<f32> {
    let w = brdf_weights(mat.albedo, mat.metallic, max(dot(-rd, n), 0.0));
    let half_v = normalize(key_dir - rd);
    let ndoth = max(dot(n, half_v), 0.0);
    let spec_pow = clamp(2.0 / max(mat.roughness * mat.roughness, 0.002) - 2.0, 4.0, 256.0);
    let spec_lobe = ((spec_pow + 2.0) * 0.125) * pow(ndoth, spec_pow);
    return w.diffuse * (1.0 / PI) + w.specular * spec_lobe;
}

struct BounceLobes {
    p_spec: f32,
    spec_throughput: vec3<f32>,
    diffuse_throughput: vec3<f32>,
}

// Mirrors `bounce_lobes` in cpu.rs.
fn bounce_lobes(w: BrdfWeights, roughness: f32, metallic: f32) -> BounceLobes {
    let luma_w = vec3<f32>(0.299, 0.587, 0.114);
    let m = clamp(metallic, 0.0, 1.0);
    var p_spec = 0.0;
    if roughness < 0.38 {
        let s = dot(w.specular, luma_w);
        let d = max(dot(w.diffuse, luma_w), 0.02 * (1.0 - m));
        p_spec = clamp(s / max(s + d, 1e-6), 0.12, 0.85 + 0.13 * m);
    }
    var spec_tp = vec3<f32>(0.0);
    if p_spec > 0.0 {
        spec_tp = w.specular / p_spec;
    }
    return BounceLobes(p_spec, spec_tp, w.diffuse / (1.0 - p_spec));
}

fn trace_path(
    ro_in: vec3<f32>,
    rd_in: vec3<f32>,
    shadow_uv0: vec2<f32>,
    hemi_uv0: vec2<f32>,
    lobe_u0: f32,
    rng: ptr<function, u32>,
) -> vec3<f32> {
    var ro = ro_in;
    var rd = rd_in;
    var throughput = vec3<f32>(1.0, 1.0, 1.0);
    var radiance = vec3<f32>(0.0, 0.0, 0.0);

    for (var bounce: u32 = 0u; bounce <= u.max_bounces; bounce++) {
        let hit = intersect_scene(ro, rd);
        if !hit.hit {
            radiance += throughput * eval_studio_env(rd, bounce == 0u);
            break;
        }

        let mat = hit.material;
        let albedo = mat.albedo;
        if mat.emission > 0.0 {
            radiance += throughput * albedo * mat.emission;
        }

        let p = ro + rd * hit.t;
        let n = hit.normal;

        var key_occluded = false;
        if mat.transmission < 0.5 && bounce < u.max_bounces {
            let suv = select(vec2<f32>(rand_f32(rng), rand_f32(rng)), shadow_uv0, bounce == 0u);
            let key = studio_key_light(suv);
            let key_dir = key[0];
            let key_col = key[1];
            let ndotl = dot(n, key_dir);
            if ndotl > 0.0 {
                if occluded(p + n * RAY_EPS, key_dir, 1e30) {
                    key_occluded = true;
                } else {
                    radiance += throughput * nee_brdf(mat, n, rd, key_dir) * key_col * ndotl;
                }
            }

            // Local point lights (torches, windows, lanterns) with spherical soft shadows.
            let num_pl = min(u32(u.shadow_params.y + 0.5), MAX_POINT_LIGHTS);
            for (var li: u32 = 0u; li < num_pl; li++) {
                let pl = u.point_lights[li];
                let pl_intensity = pl.color_intensity.w;
                if pl_intensity <= 0.0 {
                    continue;
                }
                let pl_radius = max(pl.pos_radius.w, 0.5);
                let sample_pos = pl.pos_radius.xyz + random_in_unit_sphere(rng) * pl_radius;
                // The studio floor is an opaque infinite plane and `occluded` does not test it, so a
                // light sample below it (LDraw +Y is down) would shine through onto the model.
                // Treat such samples as occluded. Mirrors cpu.rs.
                if u.show_floor != 0u && sample_pos.y > u.floor_y {
                    continue;
                }
                let to_light = sample_pos - p;
                let dist2 = dot(to_light, to_light);
                if dist2 <= 1e-4 {
                    continue;
                }
                let dist = sqrt(dist2);
                let l_dir = to_light / dist;
                let pl_ndotl = dot(n, l_dir);
                if pl_ndotl > 0.0 {
                    let max_t = max(dist - pl_radius * 0.25, RAY_EPS);
                    if !occluded(p + n * RAY_EPS, l_dir, max_t) {
                        // Reference distance 100 LDU (5 studs) with bulb-radius softening.
                        let atten = min(10000.0 / (dist2 + pl_radius * pl_radius), 25.0);
                        let pl_col = pl.color_intensity.xyz * (pl_intensity * atten);
                        radiance += throughput * nee_brdf(mat, n, rd, l_dir) * pl_col * pl_ndotl;
                    }
                }
            }
        }

        // Artistic shadow contrast: suppress ambient/indirect fill inside occluded key-light shadows.
        let shadow_contrast = clamp(u.shadow_params.x, 0.0, 1.0);
        if bounce == 0u && key_occluded && shadow_contrast > 0.0 {
            throughput *= 1.0 - 0.85 * shadow_contrast;
        }

        if bounce >= 3u {
            let p_survive = clamp(max(throughput.x, max(throughput.y, throughput.z)), 0.25, 0.95);
            if rand_f32(rng) > p_survive {
                break;
            }
            throughput /= p_survive;
        }

        let cos_theta = clamp(dot(-rd, n), 0.0, 1.0);
        if mat.transmission > 0.5 {
            let eta = select(mat.ior, 1.0 / mat.ior, hit.front_face);
            let f0_r = (1.0 - mat.ior) / (1.0 + mat.ior);
            let fresnel = schlick_fresnel(cos_theta, f0_r * f0_r);
            let sin2_t = eta * eta * (1.0 - cos_theta * cos_theta);
            if sin2_t > 1.0 || rand_f32(rng) < fresnel {
                let refl = reflect(rd, n);
                rd = normalize(refl + random_in_unit_sphere(rng) * mat.roughness);
                ro = p + n * RAY_EPS;
            } else {
                let cos_t = sqrt(max(1.0 - sin2_t, 0.0));
                let refr = rd * eta + n * (eta * cos_theta - cos_t);
                rd = normalize(refr + random_in_unit_sphere(rng) * (mat.roughness * 0.5));
                ro = p - n * RAY_EPS;
                throughput *= mix(albedo, vec3<f32>(1.0), 0.25);
            }
        } else {
            // Opaque surfaces: lobe choice divides the same brdf_weights NEE uses by the
            // selection probability. Not unbiased; see the matching comment in cpu.rs (perturbed
            // mirror vs Blinn-Phong lobe, unweighted fold-back of below-horizon directions, no
            // specular bounce for roughness >= 0.38, radiance clamp at 16).
            let lobes = bounce_lobes(brdf_weights(albedo, mat.metallic, cos_theta), mat.roughness, mat.metallic);
            let lobe_u = select(rand_f32(rng), lobe_u0, bounce == 0u);
            if lobes.p_spec > 0.0 && lobe_u < lobes.p_spec {
                let refl = reflect(rd, n);
                var pert = random_in_unit_sphere(rng) * mat.roughness;
                // Keep grazing-angle perturbed reflections in the upper hemisphere near `refl`
                // instead of falling back to the zenith (which caused bright speckled horizons on
                // glossy dark floors).
                if dot(refl + pert, n) <= 0.01 {
                    pert -= n * (2.0 * dot(pert, n));
                }
                var next_d = normalize(refl + pert);
                if dot(next_d, n) <= 0.001 {
                    next_d = normalize(refl + n * 0.02);
                }
                rd = next_d;
                ro = p + n * RAY_EPS;
                throughput *= lobes.spec_throughput;
            } else {
                let huv = select(vec2<f32>(rand_f32(rng), rand_f32(rng)), hemi_uv0, bounce == 0u);
                rd = sample_cosine_hemisphere_uv(n, huv.x, huv.y);
                ro = p + n * RAY_EPS;
                throughput *= lobes.diffuse_throughput;
            }
        }
    }

    return radiance;
}

fn aces_tonemap(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn linear_to_srgb_ch(c_in: f32) -> f32 {
    let c = clamp(c_in, 0.0, 1.0);
    if c <= 0.0031308 {
        return c * 12.92;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if gid.x >= u.tile_w || gid.y >= u.tile_h {
        return;
    }
    // Global pixel coordinates: camera rays, `hash_seed`, `ld_sample` and `dither_lsb` all use
    // them so a tiled image is bit-identical to an untiled one. Output tracks cpu.rs closely but
    // is not bit-identical to it (GPU float math, and hardware sRGB + bilinear floor-texture
    // sampling versus the software sampler in cpu.rs).
    let px = u.tile_x + gid.x;
    let py = u.tile_y + gid.y;
    if px >= u.width || py >= u.height {
        return;
    }
    let idx = gid.y * u.tile_w + gid.x;
    var sum = vec3<f32>(0.0, 0.0, 0.0);
    let wf = f32(u.width);
    let hf = f32(u.height);

    for (var s: u32 = 0u; s < u.batch_samples; s++) {
        let sample_idx = u.start_sample + s;
        var rng = hash_seed(px, py, sample_idx);
        let pix_uv = ld_sample(px, py, sample_idx, 0u);
        let shadow_uv0 = ld_sample(px, py, sample_idx, 1u);
        let hemi_uv0 = ld_sample(px, py, sample_idx, 2u);
        let lobe_u0 = ld_sample(px, py, sample_idx, 3u).x;
        let ndc_x = ((f32(px) + pix_uv.x) / wf) * 2.0 - 1.0;
        let ndc_y = 1.0 - ((f32(py) + pix_uv.y) / hf) * 2.0;
        let near4 = u.inv_view_proj * vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
        let far4 = u.inv_view_proj * vec4<f32>(ndc_x, ndc_y, 1.0, 1.0);
        let ro = near4.xyz / near4.w;
        let rd = normalize((far4.xyz / far4.w) - ro);
        let rad = trace_path(ro, rd, shadow_uv0, hemi_uv0, lobe_u0, &rng);
        // Firefly clamp; biased (removes energy from bright paths). Mirrors cpu.rs.
        sum += clamp(rad, vec3<f32>(0.0), vec3<f32>(16.0));
    }

    var prev = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    if u.start_sample > 0u {
        prev = accum[idx];
    }
    let total = prev.xyz + sum;
    let total_samples = prev.w + f32(u.batch_samples);
    accum[idx] = vec4<f32>(total, total_samples);

    let mapped = aces_tonemap((total / max(total_samples, 1.0)) * u.exposure_scale);
    let d = dither_lsb(px, py);
    let r = quantize_u8(linear_to_srgb_ch(mapped.x), d);
    let g = quantize_u8(linear_to_srgb_ch(mapped.y), d);
    let b = quantize_u8(linear_to_srgb_ch(mapped.z), d);
    rgba_out[idx] = r | (g << 8u) | (b << 16u) | (255u << 24u);
}
