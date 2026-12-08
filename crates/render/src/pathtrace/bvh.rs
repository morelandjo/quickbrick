//! GPU-ready (`#[repr(C)]`, `bytemuck::Pod`) flat 2-level BVH (per-part BLAS + scene TLAS) and
//! PBR material structures shared identically by the WGSL GPU compute and multi-core CPU backends.

use bytemuck::{Pod, Zeroable};
use quickbrick_core::{Affine3A, ColorFinish, ResolvedColor, Vec3};

/// Flat BVH node (32 bytes, 16-byte aligned for WGSL storage buffers).
///
/// - Internal node (`count == 0`): left child is `left_or_first`, right child is `left_or_first + 1`.
/// - Leaf node (`count > 0`): `count` primitives starting at index `left_or_first`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct BvhNode {
    pub bounds_min: [f32; 3],
    pub left_or_first: u32,
    pub bounds_max: [f32; 3],
    pub count: u32,
}

impl BvhNode {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            bounds_min: [0.0; 3],
            left_or_first: 0,
            bounds_max: [0.0; 3],
            count: 0,
        }
    }
}

/// Precomputed triangle for Möller–Trumbore intersection (64 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct PtTriangle {
    pub v0: [f32; 4],
    pub e1: [f32; 4],
    pub e2: [f32; 4],
    pub normal: [f32; 4],
}

impl PtTriangle {
    #[must_use]
    pub fn new(p0: Vec3, p1: Vec3, p2: Vec3, normal: Vec3) -> Self {
        let e1 = p1 - p0;
        let e2 = p2 - p0;
        let n = if normal.length_squared() > 1e-12 {
            normal.normalize()
        } else {
            e1.cross(e2).normalize_or_zero()
        };
        Self {
            v0: [p0.x, p0.y, p0.z, 0.0],
            e1: [e1.x, e1.y, e1.z, 0.0],
            e2: [e2.x, e2.y, e2.z, 0.0],
            normal: [n.x, n.y, n.z, 0.0],
        }
    }

    #[must_use]
    pub fn aabb(&self) -> (Vec3, Vec3) {
        let p0 = Vec3::new(self.v0[0], self.v0[1], self.v0[2]);
        let p1 = p0 + Vec3::new(self.e1[0], self.e1[1], self.e1[2]);
        let p2 = p0 + Vec3::new(self.e2[0], self.e2[1], self.e2[2]);
        (p0.min(p1).min(p2), p0.max(p1).max(p2))
    }

    #[must_use]
    pub fn centroid(&self) -> Vec3 {
        let p0 = Vec3::new(self.v0[0], self.v0[1], self.v0[2]);
        let p1 = p0 + Vec3::new(self.e1[0], self.e1[1], self.e1[2]);
        let p2 = p0 + Vec3::new(self.e2[0], self.e2[1], self.e2[2]);
        (p0 + p1 + p2) * (1.0 / 3.0)
    }
}

/// Placed part instance referencing a BLAS root and material (112 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct PtInstance {
    /// World-to-local affine rows: `local = [dot(r0, p4), dot(r1, p4), dot(r2, p4)]`.
    pub inv_row0: [f32; 4],
    pub inv_row1: [f32; 4],
    pub inv_row2: [f32; 4],
    /// Local-to-world normal transform rows (inverse-transpose of linear 3×3).
    pub norm_row0: [f32; 4],
    pub norm_row1: [f32; 4],
    pub norm_row2: [f32; 4],
    pub blas_root: u32,
    pub material_id: u32,
    pub _pad0: u32,
    pub _pad1: u32,
}

impl PtInstance {
    /// Build a GPU/CPU instance from a local-to-world `transform`, BLAS root index, and material ID.
    /// Returns `None` if `transform` is singular.
    #[must_use]
    pub fn from_transform(transform: Affine3A, blas_root: u32, material_id: u32) -> Option<Self> {
        let det = transform.matrix3.determinant();
        if !det.is_finite() || det.abs() < 1e-8 {
            return None;
        }
        let inv = transform.inverse();
        let im = inv.matrix3;
        let it = inv.translation;
        // Normal matrix is transpose(inv.matrix3).
        // Row k of inv.matrix3 is (im.x_axis[k], im.y_axis[k], im.z_axis[k]).
        // Row k of transpose(inv.matrix3) is column k of inv.matrix3 = im.{x,y,z}_axis.
        let nx = Vec3::from(im.x_axis);
        let ny = Vec3::from(im.y_axis);
        let nz = Vec3::from(im.z_axis);
        Some(Self {
            inv_row0: [im.x_axis.x, im.y_axis.x, im.z_axis.x, it.x],
            inv_row1: [im.x_axis.y, im.y_axis.y, im.z_axis.y, it.y],
            inv_row2: [im.x_axis.z, im.y_axis.z, im.z_axis.z, it.z],
            norm_row0: [nx.x, nx.y, nx.z, 0.0],
            norm_row1: [ny.x, ny.y, ny.z, 0.0],
            norm_row2: [nz.x, nz.y, nz.z, 0.0],
            blas_root,
            material_id,
            _pad0: 0,
            _pad1: 0,
        })
    }
}

/// PBR material mapped from LDraw `LDConfig.ldr` colour and finish (32 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct PtMaterial {
    /// Linear-space RGB albedo in `[0, 1]`.
    pub albedo: [f32; 3],
    /// Surface microfacet roughness in `[0.02, 1.0]`.
    pub roughness: f32,
    /// Metallic factor in `[0, 1]`.
    pub metallic: f32,
    /// Glass/translucent transmission factor in `[0, 1]`.
    pub transmission: f32,
    /// Index of refraction (ABS / polycarbonate ≈ 1.50).
    pub ior: f32,
    /// Emissive radiance multiplier (`> 0` for luminous parts).
    pub emission: f32,
}

impl PtMaterial {
    /// Convert an sRGB `[0, 1]` RGBA colour and optional LDraw finish into a linear PBR material.
    #[must_use]
    pub fn from_rgba_and_finish(rgba: [f32; 4], finish: Option<&ColorFinish>, luminance: u8) -> Self {
        let albedo = [
            srgb_to_linear(rgba[0]),
            srgb_to_linear(rgba[1]),
            srgb_to_linear(rgba[2]),
        ];
        let alpha = rgba[3].clamp(0.0, 1.0);
        let emission = if luminance > 0 {
            (f32::from(luminance) / 255.0) * 4.0
        } else {
            0.0
        };

        if alpha < 0.99 {
            return Self {
                albedo,
                roughness: 0.04,
                metallic: 0.0,
                transmission: (1.0 - alpha * 0.45).clamp(0.45, 0.96),
                ior: 1.52,
                emission,
            };
        }

        match finish {
            Some(ColorFinish::Chrome) => Self {
                albedo,
                roughness: 0.05,
                metallic: 0.98,
                transmission: 0.0,
                ior: 1.5,
                emission,
            },
            Some(ColorFinish::Metal) => Self {
                albedo,
                roughness: 0.22,
                metallic: 0.88,
                transmission: 0.0,
                ior: 1.5,
                emission,
            },
            Some(ColorFinish::Pearlescent) => Self {
                albedo,
                roughness: 0.18,
                metallic: 0.45,
                transmission: 0.0,
                ior: 1.5,
                emission,
            },
            Some(ColorFinish::Rubber) => Self {
                albedo,
                roughness: 0.72,
                metallic: 0.0,
                transmission: 0.0,
                ior: 1.45,
                emission,
            },
            Some(ColorFinish::Material(_)) => Self {
                albedo,
                roughness: 0.12,
                metallic: 0.25,
                transmission: 0.0,
                ior: 1.5,
                emission,
            },
            Some(ColorFinish::MatteMetallic) => Self {
                albedo,
                roughness: 0.36,
                metallic: 0.78,
                transmission: 0.0,
                ior: 1.5,
                emission,
            },
            Some(ColorFinish::Solid) | None => Self {
                // Glossy injection-moulded ABS plastic (clearcoat specular + diffuse base).
                albedo,
                roughness: 0.11,
                metallic: 0.0,
                transmission: 0.0,
                ior: 1.50,
                emission,
            },
        }
    }

    #[must_use]
    pub fn from_resolved(resolved: &ResolvedColor) -> Self {
        let rgba = [
            f32::from(resolved.rgb[0]) / 255.0,
            f32::from(resolved.rgb[1]) / 255.0,
            f32::from(resolved.rgb[2]) / 255.0,
            f32::from(resolved.alpha) / 255.0,
        ];
        Self::from_rgba_and_finish(rgba, Some(&resolved.finish), resolved.luminance)
    }
}

#[must_use]
pub fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[must_use]
pub fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Transform a local AABB `(min, max)` by `transform` into a world-space AABB.
#[must_use]
pub fn transform_aabb(min: Vec3, max: Vec3, transform: Affine3A) -> (Vec3, Vec3) {
    let corners = [
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(min.x, max.y, max.z),
        Vec3::new(max.x, max.y, max.z),
    ];
    let mut wmin = Vec3::splat(f32::INFINITY);
    let mut wmax = Vec3::splat(f32::NEG_INFINITY);
    for c in corners {
        let p = transform.transform_point3(c);
        wmin = wmin.min(p);
        wmax = wmax.max(p);
    }
    (wmin, wmax)
}

const MAX_LEAF_PRIMS: usize = 4;
const SAH_BINS: usize = 8;

/// Deepest node level (root = 0) any TLAS or BLAS may have. The builder falls back to median
/// splits, and finally to an oversized leaf, so no tree exceeds it.
pub const BVH_MAX_DEPTH: u32 = 31;

/// Traversal stack slots for one level of the 2-level BVH (TLAS and BLAS each use their own
/// stack). Depth-first traversal that pops a node and pushes up to two children holds at most
/// `max_depth + 1` entries, so this can never overflow for a tree built here. `pathtrace.wgsl`
/// declares the same value as `BVH_STACK_SIZE`; a test in `gpu.rs` checks they match.
pub const BVH_STACK_SIZE: usize = BVH_MAX_DEPTH as usize + 1;

/// Build a BLAS over `triangles[start..start+count]` (reordering that slice in place) and append
/// its nodes to `out_nodes`. Returns `(root_node_index, local_aabb)`.
pub fn build_blas(triangles: &mut [PtTriangle], base_offset: u32, out_nodes: &mut Vec<BvhNode>) -> (u32, (Vec3, Vec3)) {
    let root = out_nodes.len() as u32;
    if triangles.is_empty() {
        out_nodes.push(BvhNode::empty());
        return (root, (Vec3::ZERO, Vec3::ZERO));
    }
    let mut prim_bounds: Vec<(Vec3, Vec3, Vec3)> = triangles
        .iter()
        .map(|t| {
            let (lo, hi) = t.aabb();
            (lo, hi, t.centroid())
        })
        .collect();
    out_nodes.push(BvhNode::empty());
    let (bmin, bmax) = build_bvh_recursive(triangles, &mut prim_bounds, base_offset, root as usize, 0, out_nodes);
    debug_assert!(bvh_depth(out_nodes, root) <= BVH_MAX_DEPTH);
    (root, (bmin, bmax))
}

/// Build a TLAS over `instances` with matching world-space `aabbs` (reordering both slices in
/// place) and append its nodes to `out_nodes` starting at index `0`.
pub fn build_tlas(instances: &mut [PtInstance], aabbs: &[(Vec3, Vec3)], out_nodes: &mut Vec<BvhNode>) -> (Vec3, Vec3) {
    out_nodes.clear();
    if instances.is_empty() {
        out_nodes.push(BvhNode::empty());
        return (Vec3::ZERO, Vec3::ZERO);
    }
    let mut prim_bounds: Vec<(Vec3, Vec3, Vec3)> = aabbs.iter().map(|&(lo, hi)| (lo, hi, (lo + hi) * 0.5)).collect();
    out_nodes.push(BvhNode::empty());
    let aabb = build_bvh_recursive(instances, &mut prim_bounds, 0, 0, 0, out_nodes);
    debug_assert!(bvh_depth(out_nodes, 0) <= BVH_MAX_DEPTH);
    aabb
}

/// Levels below a node of `count` primitives that halving splits need to reach leaves of at most
/// `MAX_LEAF_PRIMS`.
fn median_levels_needed(count: usize) -> u32 {
    let mut levels = 0;
    let mut n = count;
    while n > MAX_LEAF_PRIMS {
        n = n.div_ceil(2);
        levels += 1;
    }
    levels
}

fn build_bvh_recursive<T: Copy>(
    items: &mut [T],
    bounds: &mut [(Vec3, Vec3, Vec3)],
    first_index: u32,
    node_idx: usize,
    depth: u32,
    nodes: &mut Vec<BvhNode>,
) -> (Vec3, Vec3) {
    let mut bmin = Vec3::splat(f32::INFINITY);
    let mut bmax = Vec3::splat(f32::NEG_INFINITY);
    let mut cmin = Vec3::splat(f32::INFINITY);
    let mut cmax = Vec3::splat(f32::NEG_INFINITY);
    for &(lo, hi, c) in bounds.iter() {
        bmin = bmin.min(lo);
        bmax = bmax.max(hi);
        cmin = cmin.min(c);
        cmax = cmax.max(c);
    }
    // Slight epsilon padding avoids degenerate zero-thickness slabs on axis-aligned quads.
    let pad = Vec3::splat(1e-4);
    let padded_min = bmin - pad;
    let padded_max = bmax + pad;

    let count = items.len();
    // At the depth cap the node must be a leaf, however many primitives it holds.
    if count <= MAX_LEAF_PRIMS || depth >= BVH_MAX_DEPTH {
        nodes[node_idx] = BvhNode {
            bounds_min: padded_min.to_array(),
            left_or_first: first_index,
            bounds_max: padded_max.to_array(),
            count: count as u32,
        };
        return (bmin, bmax);
    }

    let c_extent = cmax - cmin;
    let mid = if depth + median_levels_needed(count) >= BVH_MAX_DEPTH {
        // Unbalanced SAH splits have used up the depth budget: exact median splits halve the
        // primitive count per level, so the subtree's leaves land at depth <= BVH_MAX_DEPTH.
        median_split(items, bounds, c_extent.max_position())
    } else {
        let (best_axis, best_split_pos) = find_best_sah_split(bounds, cmin, c_extent);
        let Some(axis) = best_axis else {
            nodes[node_idx] = BvhNode {
                bounds_min: padded_min.to_array(),
                left_or_first: first_index,
                bounds_max: padded_max.to_array(),
                count: count as u32,
            };
            return (bmin, bmax);
        };

        // Partition `items` and `bounds` in place around `best_split_pos`.
        let mid = partition_in_place(items, bounds, axis, best_split_pos);
        if mid == 0 || mid == count { count / 2 } else { mid }
    };

    let left_idx = nodes.len();
    nodes.push(BvhNode::empty());
    nodes.push(BvhNode::empty());
    nodes[node_idx] = BvhNode {
        bounds_min: padded_min.to_array(),
        left_or_first: left_idx as u32,
        bounds_max: padded_max.to_array(),
        count: 0,
    };

    let (left_items, right_items) = items.split_at_mut(mid);
    let (left_bounds, right_bounds) = bounds.split_at_mut(mid);
    build_bvh_recursive(left_items, left_bounds, first_index, left_idx, depth + 1, nodes);
    build_bvh_recursive(
        right_items,
        right_bounds,
        first_index + mid as u32,
        left_idx + 1,
        depth + 1,
        nodes,
    );

    (bmin, bmax)
}

fn find_best_sah_split(bounds: &[(Vec3, Vec3, Vec3)], cmin: Vec3, c_extent: Vec3) -> (Option<usize>, f32) {
    let mut best_cost = f32::INFINITY;
    let mut best_axis = None;
    let mut best_pos = 0.0_f32;

    for axis in 0..3 {
        let ext = c_extent[axis];
        if ext < 1e-5 {
            continue;
        }
        let scale = (SAH_BINS as f32) / ext;
        let origin = cmin[axis];

        let mut bin_min = [Vec3::splat(f32::INFINITY); SAH_BINS];
        let mut bin_max = [Vec3::splat(f32::NEG_INFINITY); SAH_BINS];
        let mut bin_count = [0u32; SAH_BINS];

        for &(lo, hi, c) in bounds {
            let b = (((c[axis] - origin) * scale) as usize).min(SAH_BINS - 1);
            bin_min[b] = bin_min[b].min(lo);
            bin_max[b] = bin_max[b].max(hi);
            bin_count[b] += 1;
        }

        // Prefix & suffix surface area sweeps.
        let mut left_area = [0.0_f32; SAH_BINS - 1];
        let mut left_count = [0u32; SAH_BINS - 1];
        let mut cur_min = Vec3::splat(f32::INFINITY);
        let mut cur_max = Vec3::splat(f32::NEG_INFINITY);
        let mut cur_count = 0u32;
        for i in 0..(SAH_BINS - 1) {
            if bin_count[i] > 0 {
                cur_min = cur_min.min(bin_min[i]);
                cur_max = cur_max.max(bin_max[i]);
                cur_count += bin_count[i];
            }
            left_area[i] = if cur_count > 0 {
                aabb_area(cur_min, cur_max)
            } else {
                0.0
            };
            left_count[i] = cur_count;
        }

        cur_min = Vec3::splat(f32::INFINITY);
        cur_max = Vec3::splat(f32::NEG_INFINITY);
        cur_count = 0;
        for i in (1..SAH_BINS).rev() {
            if bin_count[i] > 0 {
                cur_min = cur_min.min(bin_min[i]);
                cur_max = cur_max.max(bin_max[i]);
                cur_count += bin_count[i];
            }
            let right_area = if cur_count > 0 {
                aabb_area(cur_min, cur_max)
            } else {
                0.0
            };
            let lc = left_count[i - 1];
            if lc > 0 && cur_count > 0 {
                let cost = (lc as f32) * left_area[i - 1] + (cur_count as f32) * right_area;
                if cost < best_cost {
                    best_cost = cost;
                    best_axis = Some(axis);
                    best_pos = origin + (i as f32) * (ext / SAH_BINS as f32);
                }
            }
        }
    }

    (best_axis, best_pos)
}

fn aabb_area(min: Vec3, max: Vec3) -> f32 {
    let e = (max - min).max(Vec3::ZERO);
    2.0 * (e.x * e.y + e.y * e.z + e.z * e.x)
}

/// Reorder `items` and `bounds` so the lower half by centroid on `axis` comes first; returns the
/// split index `len / 2`.
fn median_split<T: Copy>(items: &mut [T], bounds: &mut [(Vec3, Vec3, Vec3)], axis: usize) -> usize {
    let mid = items.len() / 2;
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.select_nth_unstable_by(mid, |&a, &b| bounds[a].2[axis].total_cmp(&bounds[b].2[axis]));
    let sorted_items: Vec<T> = order.iter().map(|&i| items[i]).collect();
    let sorted_bounds: Vec<(Vec3, Vec3, Vec3)> = order.iter().map(|&i| bounds[i]).collect();
    items.copy_from_slice(&sorted_items);
    bounds.copy_from_slice(&sorted_bounds);
    mid
}

fn partition_in_place<T>(items: &mut [T], bounds: &mut [(Vec3, Vec3, Vec3)], axis: usize, split_pos: f32) -> usize {
    let mut i = 0usize;
    let mut j = items.len();
    while i < j {
        if bounds[i].2[axis] < split_pos {
            i += 1;
        } else {
            j -= 1;
            items.swap(i, j);
            bounds.swap(i, j);
        }
    }
    i
}

/// Maximum depth (root = 0) of any node in the BLAS rooted at `root` within `nodes`.
#[must_use]
pub fn bvh_depth(nodes: &[BvhNode], root: u32) -> u32 {
    let mut max_depth = 0u32;
    let mut work = vec![(root, 0u32)];
    while let Some((idx, depth)) = work.pop() {
        max_depth = max_depth.max(depth);
        let Some(node) = nodes.get(idx as usize) else {
            continue;
        };
        if node.count == 0 && node.left_or_first != 0 {
            work.push((node.left_or_first, depth + 1));
            work.push((node.left_or_first + 1, depth + 1));
        }
    }
    max_depth
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Collinear thin triangles at geometrically growing positions along X. Binned SAH peels a
    /// few primitives off the far end per split, so the old unbounded build reached depth 35 on
    /// this input (measured), above `BVH_MAX_DEPTH`.
    fn collinear_geometric_triangles(n: usize) -> Vec<PtTriangle> {
        (0..n)
            .map(|i| {
                let x = 1.5_f32.powi(i as i32);
                let p0 = Vec3::new(x, 0.0, 0.0);
                PtTriangle::new(
                    p0,
                    p0 + Vec3::new(0.01, 0.0, 0.0),
                    p0 + Vec3::new(0.0, 0.01, 0.0),
                    Vec3::Z,
                )
            })
            .collect()
    }

    fn assert_leaves_cover(nodes: &[BvhNode], root: u32, n: usize) {
        let mut covered = vec![false; n];
        let mut work = vec![root];
        while let Some(idx) = work.pop() {
            let node = nodes[idx as usize];
            if node.count > 0 {
                for i in node.left_or_first..node.left_or_first + node.count {
                    assert!(!covered[i as usize], "primitive {i} in two leaves");
                    covered[i as usize] = true;
                }
            } else {
                work.push(node.left_or_first);
                work.push(node.left_or_first + 1);
            }
        }
        assert!(covered.iter().all(|&c| c), "some primitives are in no leaf");
    }

    #[test]
    fn pathtrace_bvh_depth_is_bounded_for_degenerate_input() {
        let mut tris = collinear_geometric_triangles(200);
        let mut nodes = vec![BvhNode::empty(); 3];
        let (root, _) = build_blas(&mut tris, 0, &mut nodes);
        let depth = bvh_depth(&nodes, root);
        assert!(depth <= BVH_MAX_DEPTH, "depth {depth} > {BVH_MAX_DEPTH}");
        assert!(
            depth >= BVH_MAX_DEPTH - 2,
            "input no longer exercises the cap (depth {depth})"
        );
        assert_leaves_cover(&nodes, root, tris.len());

        // Many coincident triangles: centroids cannot be split, depth stays trivially bounded.
        let p = Vec3::ONE;
        let mut same = vec![PtTriangle::new(p, p + Vec3::X, p + Vec3::Y, Vec3::Z); 500];
        let mut nodes = Vec::new();
        let (root, _) = build_blas(&mut same, 0, &mut nodes);
        assert!(bvh_depth(&nodes, root) <= BVH_MAX_DEPTH);
        assert_leaves_cover(&nodes, root, same.len());
    }

    #[test]
    fn pathtrace_bvh_median_fallback_respects_cap_for_large_inputs() {
        // A geometric prefix that drives SAH deep, followed by a dense cluster that then has to
        // be split by medians inside the remaining depth budget.
        let mut tris = collinear_geometric_triangles(200);
        tris.extend((0..20_000).map(|i| {
            let p0 = Vec3::new(1.0 + (i as f32) * 1e-4, (i % 7) as f32 * 1e-3, 0.0);
            PtTriangle::new(p0, p0 + Vec3::splat(1e-4), p0 + Vec3::new(0.0, 1e-4, 1e-4), Vec3::Z)
        }));
        let mut nodes = Vec::new();
        let (root, _) = build_blas(&mut tris, 0, &mut nodes);
        assert!(bvh_depth(&nodes, root) <= BVH_MAX_DEPTH);
        assert_leaves_cover(&nodes, root, tris.len());
    }
}
