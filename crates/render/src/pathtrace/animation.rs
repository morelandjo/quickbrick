//! Video & turntable animation support for the M11 GPU/CPU path tracer.
//!
//! Supports three animation modes:
//! - **Turntable**: 360° camera orbit around the completed model (zero BVH rebuilds per frame).
//! - **Fall from Sky**: bricks rain down bottom-to-top from above the model into their final
//!   transforms, with optional simultaneous turntable orbit.
//! - **Grow into Place**: bricks scale/pop into place bottom-to-top around their own centers,
//!   with optional simultaneous turntable orbit.
//!
//! [`PtAnimatedScene`] builds all per-part BLASes once and only rebuilds the lightweight TLAS
//! for animated frames where brick transforms change.

use super::bvh::{BvhNode, PtInstance, PtMaterial, PtTriangle, build_blas, build_tlas, transform_aabb};
use super::{PtEnvMap, PtFloorTexture, PtMeshInput, PtPlacementInput, PtScene};
use crate::camera::Camera;
use quickbrick_core::{Affine3A, Vec3};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::f32::consts::TAU;
use std::sync::Arc;
use std::time::Instant;

/// How bricks animate during a video render.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoBuildAnimation {
    /// Standalone turntable: model is fully built from frame 0 and the camera orbits around it.
    #[default]
    None,
    /// Bricks drop from above the model into place layer-by-layer (bottom-to-top).
    FallFromSky,
    /// Bricks grow/pop from zero scale into place layer-by-layer (bottom-to-top).
    GrowIntoPlace,
}

impl VideoBuildAnimation {
    pub const ALL: [Self; 3] = [Self::None, Self::FallFromSky, Self::GrowIntoPlace];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "Turntable",
            Self::FallFromSky => "Fall from Sky",
            Self::GrowIntoPlace => "Grow into Place",
        }
    }
}

/// Ordering strategy for brick build animations (`FallFromSky` and `GrowIntoPlace`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoBuildOrder {
    /// Bottom-to-top plate layers for `FallFromSky`, ground-up connectivity for `GrowIntoPlace`.
    #[default]
    Auto,
    /// Follow LDraw `0 STEP` instruction-manual order from the model file (falls back to `Auto`
    /// when the model has no `0 STEP` markers).
    ManualSteps,
}

impl VideoBuildOrder {
    pub const ALL: [Self; 2] = [Self::Auto, Self::ManualSteps];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::ManualSteps => "Manual Steps",
        }
    }
}

/// Parameters controlling a video render's camera orbit and brick build animation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoAnimationConfig {
    pub build_mode: VideoBuildAnimation,
    /// Brick arrival order for `FallFromSky` and `GrowIntoPlace`.
    pub build_order: VideoBuildOrder,
    /// Orbit the camera around the model while building (always active when `build_mode == None`).
    pub turntable: bool,
    /// Number of full 360° camera revolutions over the video duration (e.g. `1.0`).
    pub revolutions: f32,
    /// Orbit direction (`true` = clockwise, `false` = counter-clockwise).
    pub clockwise: bool,
    /// Total video length in seconds.
    pub duration_secs: f32,
    /// Frames per second (e.g. `24`, `30`, `60`).
    pub fps: u32,
    /// Fraction of the video at the end (`0.0..=0.4`) that holds the completed model.
    pub hold_fraction: f32,
}

impl Default for VideoAnimationConfig {
    fn default() -> Self {
        Self {
            build_mode: VideoBuildAnimation::None,
            build_order: VideoBuildOrder::Auto,
            turntable: true,
            revolutions: 1.0,
            clockwise: true,
            duration_secs: 6.0,
            fps: 30,
            hold_fraction: 0.15,
        }
    }
}

impl VideoAnimationConfig {
    /// Total frame count for this video (`>= 1`).
    #[must_use]
    pub fn total_frames(&self) -> u32 {
        let fps = self.fps.clamp(1, 120) as f32;
        let secs = if self.duration_secs.is_finite() {
            self.duration_secs.clamp(0.1, 3600.0)
        } else {
            1.0
        };
        (secs * fps).round().max(1.0) as u32
    }

    /// True if the camera orbits during this video (always true for standalone Turntable).
    #[must_use]
    pub const fn orbits_camera(&self) -> bool {
        matches!(self.build_mode, VideoBuildAnimation::None) || self.turntable
    }

    /// Compute the camera pose for `frame` (`0..total_frames`).
    ///
    /// Divides by `total_frames` (not `total_frames - 1`) so a 1-revolution turntable loops
    /// seamlessly without a duplicate seam frame.
    #[must_use]
    pub fn camera_for_frame(&self, base_camera: Camera, frame: u32, total_frames: u32) -> Camera {
        if !self.orbits_camera() {
            return base_camera;
        }
        let t = (frame as f32) / (total_frames.max(1) as f32);
        let dir = if self.clockwise { 1.0 } else { -1.0 };
        let mut cam = base_camera;
        cam.yaw = base_camera.yaw + dir * t * self.revolutions * TAU;
        cam
    }
}

#[derive(Debug, Clone)]
struct AnimatedPlacement {
    blas_root: u32,
    local_aabb: (Vec3, Vec3),
    material_id: u32,
    base_transform: Affine3A,
    world_center: Vec3,
    /// Horizontal outward offset along the brick's local `-Y` (stud-up) axis for sideways/SNOT
    /// pieces (`Vec3::ZERO` for upright bricks). During `FallFromSky`, the brick drops clear at
    /// this offset and then pushes straight in to connect.
    snot_standoff: Vec3,
    /// World-space centre of the brick's anti-stud connection face (local `+Y` face), used as
    /// the scale anchor for `GrowIntoPlace` so bricks grow outward from their stud connection.
    grow_pivot: Vec3,
    /// Normalised `[0.0, 1.0]` position in bottom-to-top build order (`FallFromSky`).
    order_t: f32,
    /// Normalised `[0.0, 1.0]` position in ground-up connectivity order (`GrowIntoPlace`), so
    /// overhanging or drooping pieces (e.g. tree branches and hanging leaves) wait until a
    /// connected supporting piece exists before growing into place.
    grow_order_t: f32,
    /// Normalised `[0.0, 1.0]` position in LDraw `0 STEP` instruction-manual order.
    step_order_t: f32,
}

/// Pre-built BLAS + placement template that generates per-frame [`PtScene`]s for build animations
/// without rebuilding any part BLASes.
#[derive(Debug, Clone)]
pub struct PtAnimatedScene {
    blas_nodes: Vec<BvhNode>,
    triangles: Vec<PtTriangle>,
    materials: Vec<PtMaterial>,
    placements: Vec<AnimatedPlacement>,
    has_manual_steps: bool,
    bounds: Option<(Vec3, Vec3)>,
    env_map: Option<Arc<PtEnvMap>>,
    floor_texture: Option<Arc<PtFloorTexture>>,
}

impl PtAnimatedScene {
    /// Build all per-part BLASes once and sort placements bottom-to-top for build animations.
    #[must_use]
    pub fn build(
        meshes: &[PtMeshInput],
        materials: Vec<PtMaterial>,
        placements: &[PtPlacementInput],
        env_map: Option<Arc<PtEnvMap>>,
        floor_texture: Option<Arc<PtFloorTexture>>,
    ) -> Self {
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

        let mut anim_placements = Vec::with_capacity(placements.len());
        let mut world_aabbs: Vec<(Vec3, Vec3)> = Vec::with_capacity(placements.len());
        let mut placement_steps: Vec<u32> = Vec::with_capacity(placements.len());
        let mut scene_bounds: Option<(Vec3, Vec3)> = None;

        for p in placements {
            let Some(Some((blas_root, local_aabb))) = blas_meta.get(p.mesh_index).copied() else {
                continue;
            };
            let mat_id = (p.material_index.min(materials.len().saturating_sub(1))) as u32;
            let (wmin, wmax) = transform_aabb(local_aabb.0, local_aabb.1, p.transform);
            scene_bounds = Some(match scene_bounds {
                Some((cmin, cmax)) => (cmin.min(wmin), cmax.max(wmax)),
                None => (wmin, wmax),
            });
            let up_world = p.transform.transform_vector3(Vec3::NEG_Y).normalize_or_zero();
            let up_horiz = Vec3::new(up_world.x, 0.0, up_world.z);
            let sideways = up_horiz.length();
            let snot_standoff = if sideways > 0.25 {
                let thickness = (local_aabb.1.y - local_aabb.0.y).abs();
                let push_dist = (thickness * 1.15 + 24.0).clamp(28.0, 96.0) * sideways;
                (up_horiz / sideways) * push_dist
            } else {
                Vec3::ZERO
            };
            let local_base = Vec3::new(
                0.5 * (local_aabb.0.x + local_aabb.1.x),
                local_aabb.1.y,
                0.5 * (local_aabb.0.z + local_aabb.1.z),
            );
            let grow_pivot = p.transform.transform_point3(local_base);

            world_aabbs.push((wmin, wmax));
            placement_steps.push(p.step);
            anim_placements.push(AnimatedPlacement {
                blas_root,
                local_aabb,
                material_id: mat_id,
                base_transform: p.transform,
                world_center: (wmin + wmax) * 0.5,
                snot_standoff,
                grow_pivot,
                order_t: 0.0,
                grow_order_t: 0.0,
                step_order_t: 0.0,
            });
        }

        // Order bottom-to-top in LDraw coordinates (-Y is up, so higher Y is closer to the floor).
        // Quantise Y into 8 LDU (1-plate) layers and deterministically shuffle within each layer
        // by quantised world centre so individual bricks rain/pop in across the layer instead of
        // moving in a solid diagonal chunk, while multi-colour buckets of the same brick stay synced.
        let mut keys: Vec<(usize, i32, u64)> = anim_placements
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let layer = -(p.world_center.y / 8.0).round() as i32;
                let hash = hash_brick_center(p.world_center);
                (i, layer, hash)
            })
            .collect();
        keys.sort_by_key(|&(_, layer, hash)| (layer, hash));

        // Assign normalised [0, 1] order_t, keeping bricks with identical (layer, hash) synced.
        let total = keys.len().max(1);
        let mut rank_for_group = 0usize;
        for (rank, &(idx, layer, hash)) in keys.iter().enumerate() {
            if rank > 0 && (layer, hash) != (keys[rank - 1].1, keys[rank - 1].2) {
                rank_for_group = rank;
            }
            anim_placements[idx].order_t = if total <= 1 {
                0.0
            } else {
                rank_for_group as f32 / (total - 1) as f32
            };
        }

        // Compute ground-up connectivity order for GrowIntoPlace so overhanging/drooping parts
        // (such as tree branches and hanging leaves) wait until a connected piece exists.
        compute_connected_grow_order(&mut anim_placements, &world_aabbs, scene_bounds);

        // Compute instruction-manual `0 STEP` order (preserving multi-colour sub-mesh sync).
        let has_manual_steps = placement_steps.iter().any(|&s| s > 0);
        if has_manual_steps {
            let mut step_keys: Vec<(usize, u32, u64)> = anim_placements
                .iter()
                .enumerate()
                .map(|(i, p)| (i, placement_steps[i], hash_brick_center(p.world_center)))
                .collect();
            step_keys.sort_by_key(|&(_, step, hash)| (step, hash));
            let mut rank_for_group = 0usize;
            for (rank, &(idx, step, hash)) in step_keys.iter().enumerate() {
                if rank > 0 && (step, hash) != (step_keys[rank - 1].1, step_keys[rank - 1].2) {
                    rank_for_group = rank;
                }
                anim_placements[idx].step_order_t = if total <= 1 {
                    0.0
                } else {
                    rank_for_group as f32 / (total - 1) as f32
                };
            }
        }

        Self {
            blas_nodes,
            triangles,
            materials,
            placements: anim_placements,
            has_manual_steps,
            bounds: scene_bounds,
            env_map,
            floor_texture,
        }
    }

    /// World-space bounding box of the completed model.
    #[must_use]
    pub const fn bounds(&self) -> Option<(Vec3, Vec3)> {
        self.bounds
    }

    /// Build the completed static [`PtScene`] (used for standalone Turntable and final hold frames).
    #[must_use]
    pub fn build_full_scene(&self) -> PtScene {
        let start = Instant::now();
        let mut instances = Vec::with_capacity(self.placements.len());
        let mut world_aabbs = Vec::with_capacity(self.placements.len());
        for p in &self.placements {
            let Some(inst) = PtInstance::from_transform(p.base_transform, p.blas_root, p.material_id) else {
                continue;
            };
            let aabb = transform_aabb(p.local_aabb.0, p.local_aabb.1, p.base_transform);
            instances.push(inst);
            world_aabbs.push(aabb);
        }
        let mut tlas_nodes = Vec::new();
        build_tlas(&mut instances, &world_aabbs, &mut tlas_nodes);
        PtScene {
            tlas_nodes,
            blas_nodes: self.blas_nodes.clone(),
            triangles: self.triangles.clone(),
            instances,
            materials: self.materials.clone(),
            bounds: self.bounds,
            bvh_build_time: start.elapsed(),
            env_map: self.env_map.clone(),
            floor_texture: self.floor_texture.clone(),
        }
    }

    /// Build the animated [`PtScene`] for `frame` (`0..total_frames`).
    ///
    /// Returns `(scene, is_completed_static_model)` so callers can reuse a single [`super::PtSession`]
    /// across all hold/turntable frames once every brick has settled.
    #[must_use]
    pub fn build_frame_scene(&self, config: &VideoAnimationConfig, frame: u32, total_frames: u32) -> (PtScene, bool) {
        if config.build_mode == VideoBuildAnimation::None {
            return (self.build_full_scene(), true);
        }

        let t = if total_frames <= 1 {
            1.0
        } else {
            (frame as f32) / ((total_frames - 1) as f32)
        };
        let hold = config.hold_fraction.clamp(0.0, 0.45);
        let build_end = (1.0 - hold).max(0.1);
        if t >= build_end {
            return (self.build_full_scene(), true);
        }

        let start = Instant::now();
        let model_height = self.bounds.map_or(160.0, |(min, max)| (max.y - min.y).abs().max(80.0));
        let drop_height = model_height * 1.15 + 140.0;
        // Keep each brick's fall/grow snappy in real seconds (~0.36s fall so SNOT pieces have
        // room to drop clear and slide in, ~0.24s grow) so bricks arrive as spaced-out individual
        // pieces rather than giant chunks, and longer durations naturally spread pieces apart.
        let build_secs = (config.duration_secs.max(0.5) * build_end).max(0.2);
        let brick_dur = match config.build_mode {
            VideoBuildAnimation::FallFromSky => (0.36 / build_secs).clamp(0.015, build_end * 0.16),
            VideoBuildAnimation::GrowIntoPlace => (0.24 / build_secs).clamp(0.015, build_end * 0.12),
            VideoBuildAnimation::None => 0.0,
        };
        let stagger_span = (build_end - brick_dur).max(0.01);

        let mut instances = Vec::with_capacity(self.placements.len());
        let mut world_aabbs = Vec::with_capacity(self.placements.len());

        for p in &self.placements {
            let order_t = if config.build_order == VideoBuildOrder::ManualSteps && self.has_manual_steps {
                p.step_order_t
            } else {
                match config.build_mode {
                    VideoBuildAnimation::GrowIntoPlace => p.grow_order_t,
                    VideoBuildAnimation::FallFromSky | VideoBuildAnimation::None => p.order_t,
                }
            };
            let start_t = order_t * stagger_span;
            if t < start_t {
                continue;
            }
            let end_t = start_t + brick_dur;
            let transform = if t >= end_t {
                p.base_transform
            } else {
                let u = ((t - start_t) / brick_dur).clamp(0.0, 1.0);
                match config.build_mode {
                    VideoBuildAnimation::FallFromSky => {
                        if p.snot_standoff.length_squared() > 1e-4 {
                            // Two-stage SNOT arrival: drop clear of the side studs, then push
                            // straight inward along the stud axis to snap into place.
                            const DROP_SPLIT: f32 = 0.62;
                            let offset = if u <= DROP_SPLIT {
                                let du = (u / DROP_SPLIT).clamp(0.0, 1.0);
                                let inv = 1.0 - du;
                                let ease = 1.0 - inv * inv * inv;
                                let y_offset = -drop_height * (1.0 - ease);
                                p.snot_standoff + Vec3::new(0.0, y_offset, 0.0)
                            } else {
                                let pu = ((u - DROP_SPLIT) / (1.0 - DROP_SPLIT)).clamp(0.0, 1.0);
                                let inv = 1.0 - pu;
                                let ease = 1.0 - inv * inv * inv;
                                p.snot_standoff * (1.0 - ease)
                            };
                            Affine3A::from_translation(offset) * p.base_transform
                        } else {
                            // Upright brick: smooth ease-out-cubic drop from above (-Y is up).
                            let inv = 1.0 - u;
                            let ease = 1.0 - inv * inv * inv;
                            let y_offset = -drop_height * (1.0 - ease);
                            Affine3A::from_translation(Vec3::new(0.0, y_offset, 0.0)) * p.base_transform
                        }
                    }
                    VideoBuildAnimation::GrowIntoPlace => {
                        // Subtle ease-out-back pop anchored at the brick's anti-stud base face so
                        // upright bricks grow up from studs below and SNOT bricks grow outward.
                        let c1 = 1.15_f32;
                        let c3 = c1 + 1.0;
                        let um1 = u - 1.0;
                        let scale = (1.0 + c3 * um1 * um1 * um1 + c1 * um1 * um1).clamp(0.02, 1.12);
                        let pivot = p.grow_pivot;
                        Affine3A::from_translation(pivot)
                            * Affine3A::from_scale(Vec3::splat(scale))
                            * Affine3A::from_translation(-pivot)
                            * p.base_transform
                    }
                    VideoBuildAnimation::None => p.base_transform,
                }
            };

            let Some(inst) = PtInstance::from_transform(transform, p.blas_root, p.material_id) else {
                continue;
            };
            let aabb = transform_aabb(p.local_aabb.0, p.local_aabb.1, transform);
            instances.push(inst);
            world_aabbs.push(aabb);
        }

        let mut tlas_nodes = Vec::new();
        build_tlas(&mut instances, &world_aabbs, &mut tlas_nodes);

        (
            PtScene {
                tlas_nodes,
                blas_nodes: self.blas_nodes.clone(),
                triangles: self.triangles.clone(),
                instances,
                materials: self.materials.clone(),
                bounds: self.bounds,
                bvh_build_time: start.elapsed(),
                env_map: self.env_map.clone(),
                floor_texture: self.floor_texture.clone(),
            },
            false,
        )
    }
}

/// Compute a ground-up connectivity build order (`grow_order_t`) for [`VideoBuildAnimation::GrowIntoPlace`].
///
/// Builds a lightweight spatial-hash AABB contact graph (expanded by 4.5 LDU so 4 LDU studs,
/// clips, hinges, and SNOT joints register as connected), then runs a Dijkstra flood-fill seeded
/// from floor-touching bricks. Each hop adds a base cost plus a small droop penalty when moving
/// downward (higher `+Y` in LDraw `-Y`-up space) and deterministic per-brick jitter, so trunks and
/// supporting branches grow first and hanging/drooping sub-assemblies wait for their parent.
fn compute_connected_grow_order(
    placements: &mut [AnimatedPlacement],
    world_aabbs: &[(Vec3, Vec3)],
    scene_bounds: Option<(Vec3, Vec3)>,
) {
    let n = placements.len();
    if n == 0 {
        return;
    }
    if n == 1 {
        placements[0].grow_order_t = 0.0;
        return;
    }
    let Some((_, scene_max)) = scene_bounds else {
        return;
    };

    // Expand each world AABB by 2.5 LDU (5.0 LDU total gap tolerance) so touching faces, 4 LDU
    // studs, clips, and SNOT joints register as connected without bridging an 8 LDU empty plate gap.
    const CONTACT_MARGIN: f32 = 2.5;
    const CELL_SIZE: f32 = 48.0;
    const MAX_CELLS_PER_BRICK: usize = 64;

    let expanded: Vec<(Vec3, Vec3)> = world_aabbs
        .iter()
        .map(|&(lo, hi)| (lo - Vec3::splat(CONTACT_MARGIN), hi + Vec3::splat(CONTACT_MARGIN)))
        .collect();

    let mut grid: HashMap<(i32, i32, i32), Vec<usize>> = HashMap::new();
    let mut oversized: Vec<usize> = Vec::new();

    for (i, &(lo, hi)) in expanded.iter().enumerate() {
        let min_c = (lo / CELL_SIZE).floor();
        let max_c = (hi / CELL_SIZE).floor();
        let dx = (max_c.x - min_c.x) as i64 + 1;
        let dy = (max_c.y - min_c.y) as i64 + 1;
        let dz = (max_c.z - min_c.z) as i64 + 1;
        let cell_count = dx.saturating_mul(dy).saturating_mul(dz);
        if cell_count <= 0 || (cell_count as usize) > MAX_CELLS_PER_BRICK {
            oversized.push(i);
            continue;
        }
        for cx in (min_c.x as i32)..=(max_c.x as i32) {
            for cy in (min_c.y as i32)..=(max_c.y as i32) {
                for cz in (min_c.z as i32)..=(max_c.z as i32) {
                    grid.entry((cx, cy, cz)).or_default().push(i);
                }
            }
        }
    }

    // Build undirected adjacency list via the spatial hash + oversized baseplates.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for bucket in grid.values() {
        for a_idx in 0..bucket.len() {
            let u = bucket[a_idx];
            let aabb_u = world_aabbs[u];
            for &v in &bucket[(a_idx + 1)..] {
                if aabb_connected(aabb_u, world_aabbs[v]) {
                    adj[u].push(v);
                    adj[v].push(u);
                }
            }
        }
    }
    for &u in &oversized {
        let aabb_u = world_aabbs[u];
        for (v, &aabb_v) in world_aabbs.iter().enumerate() {
            if u != v && aabb_connected(aabb_u, aabb_v) {
                adj[u].push(v);
                adj[v].push(u);
            }
        }
    }
    for neighbors in &mut adj {
        neighbors.sort_unstable();
        neighbors.dedup();
    }

    // Precompute deterministic hashes so multi-colour sub-meshes stay synced and tie-breaking is organic.
    let hashes: Vec<u64> = placements.iter().map(|p| hash_brick_center(p.world_center)).collect();

    // Dijkstra flood-fill from floor-touching bricks (LDraw -Y is up, so max Y is the floor).
    let floor_y = scene_max.y;
    let mut dist: Vec<u32> = vec![u32::MAX; n];
    let mut heap: BinaryHeap<Reverse<(u32, usize)>> = BinaryHeap::new();

    for (i, &(_, hi)) in world_aabbs.iter().enumerate() {
        if hi.y >= floor_y - 8.5 {
            let jitter = (hashes[i] % 200) as u32;
            let height_bias = ((floor_y - hi.y).max(0.0) * 10.0) as u32;
            let seed_cost = height_bias.saturating_add(jitter);
            dist[i] = seed_cost;
            heap.push(Reverse((seed_cost, i)));
        }
    }

    let run_dijkstra = |dist: &mut [u32], heap: &mut BinaryHeap<Reverse<(u32, usize)>>| {
        while let Some(Reverse((d, u))) = heap.pop() {
            if d > dist[u] {
                continue;
            }
            let uy = placements[u].world_center.y;
            for &v in &adj[u] {
                let vy = placements[v].world_center.y;
                // Prefer building upward/horizontally before drooping downward (+Y in LDraw).
                let droop_penalty: u32 = if vy > uy + 4.0 { 350 } else { 0 };
                let jitter = (hashes[v] % 250) as u32;
                let step = 1000_u32.saturating_add(droop_penalty).saturating_add(jitter);
                let nd = d.saturating_add(step);
                if nd < dist[v] {
                    dist[v] = nd;
                    heap.push(Reverse((nd, v)));
                }
            }
        }
    };

    run_dijkstra(&mut dist, &mut heap);

    // Handle any disconnected islands by seeding from their lowest brick after the main wave.
    loop {
        let mut best_unreached: Option<(usize, f32)> = None;
        let mut max_reached: u32 = 0;
        for (i, &d) in dist.iter().enumerate() {
            if d == u32::MAX {
                let hi_y = world_aabbs[i].1.y;
                if best_unreached.is_none_or(|(_, best_y)| hi_y > best_y) {
                    best_unreached = Some((i, hi_y));
                }
            } else if d > max_reached {
                max_reached = d;
            }
        }
        let Some((seed, _)) = best_unreached else {
            break;
        };
        let seed_cost = max_reached.saturating_add(1000);
        dist[seed] = seed_cost;
        heap.push(Reverse((seed_cost, seed)));
        run_dijkstra(&mut dist, &mut heap);
    }

    // Keep multi-colour sub-meshes of the same brick synced by using the minimum distance per hash.
    let mut min_by_hash: HashMap<u64, u32> = HashMap::with_capacity(n);
    for (i, &h) in hashes.iter().enumerate() {
        min_by_hash
            .entry(h)
            .and_modify(|cur| *cur = (*cur).min(dist[i]))
            .or_insert(dist[i]);
    }

    let mut keys: Vec<(usize, u32, u64)> = (0..n)
        .map(|i| {
            let h = hashes[i];
            let synced_d = min_by_hash.get(&h).copied().unwrap_or(dist[i]);
            (i, synced_d, h)
        })
        .collect();
    keys.sort_by_key(|&(_, d, h)| (d, h));

    let mut rank_for_group = 0usize;
    for (rank, &(idx, d, h)) in keys.iter().enumerate() {
        if rank > 0 && (d, h) != (keys[rank - 1].1, keys[rank - 1].2) {
            rank_for_group = rank;
        }
        placements[idx].grow_order_t = rank_for_group as f32 / (n - 1) as f32;
    }
}

/// True if two unexpanded world AABBs share a face-level connection (within 5 LDU along the
/// contact normal and overlapping by at least 1.5 LDU on the other two axes, rejecting diagonal
/// corner/edge touches).
#[inline]
fn aabb_connected(a: (Vec3, Vec3), b: (Vec3, Vec3)) -> bool {
    const MAX_GAP: f32 = 5.0;
    const MIN_FACE_OVERLAP: f32 = 1.5;

    let ox = a.1.x.min(b.1.x) - a.0.x.max(b.0.x);
    let oy = a.1.y.min(b.1.y) - a.0.y.max(b.0.y);
    let oz = a.1.z.min(b.1.z) - a.0.z.max(b.0.z);

    if ox < -MAX_GAP || oy < -MAX_GAP || oz < -MAX_GAP {
        return false;
    }
    let face_axes =
        usize::from(ox >= MIN_FACE_OVERLAP) + usize::from(oy >= MIN_FACE_OVERLAP) + usize::from(oz >= MIN_FACE_OVERLAP);
    face_axes >= 2
}

/// Deterministic spatial hash of a brick's quantised world centre, used to shuffle brick arrival
/// order within each horizontal plate layer while keeping multi-colour sub-meshes of the same
/// brick synced.
fn hash_brick_center(center: Vec3) -> u64 {
    let qx = (center.x.round() as i64) as u64;
    let qy = (center.y.round() as i64) as u64;
    let qz = (center.z.round() as i64) as u64;
    let mut h = qx.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ qy.wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ qz.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^ (h >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickbrick_core::ColorFinish;

    fn unit_cube_mesh() -> PtMeshInput {
        let mut tris = Vec::new();
        let corners = [
            Vec3::new(-10.0, 0.0, -10.0),
            Vec3::new(10.0, 0.0, -10.0),
            Vec3::new(10.0, 0.0, 10.0),
            Vec3::new(-10.0, 0.0, 10.0),
            Vec3::new(-10.0, 24.0, -10.0),
            Vec3::new(10.0, 24.0, -10.0),
            Vec3::new(10.0, 24.0, 10.0),
            Vec3::new(-10.0, 24.0, 10.0),
        ];
        let faces = [
            ([0, 1, 2, 3], Vec3::NEG_Y),
            ([4, 7, 6, 5], Vec3::Y),
            ([0, 4, 5, 1], Vec3::NEG_Z),
            ([2, 6, 7, 3], Vec3::Z),
        ];
        for (idx, n) in faces {
            tris.push(([corners[idx[0]], corners[idx[1]], corners[idx[2]]], n));
            tris.push(([corners[idx[0]], corners[idx[2]], corners[idx[3]]], n));
        }
        PtMeshInput { triangles: tris }
    }

    #[test]
    fn turntable_camera_orbits_smoothly_and_loops() {
        let base = Camera::default();
        let cfg = VideoAnimationConfig {
            build_mode: VideoBuildAnimation::None,
            build_order: VideoBuildOrder::Auto,
            turntable: false, // standalone turntable always orbits
            revolutions: 1.0,
            clockwise: true,
            duration_secs: 4.0,
            fps: 30,
            hold_fraction: 0.15,
        };
        assert!(cfg.orbits_camera());
        let total = cfg.total_frames();
        assert_eq!(total, 120);
        let c0 = cfg.camera_for_frame(base, 0, total);
        let c_half = cfg.camera_for_frame(base, total / 2, total);
        assert!((c0.yaw - base.yaw).abs() < 1e-5);
        assert!((c_half.yaw - (base.yaw + std::f32::consts::PI)).abs() < 1e-4);

        // Build animation with turntable=false keeps the camera stationary.
        let static_build = VideoAnimationConfig {
            build_mode: VideoBuildAnimation::FallFromSky,
            turntable: false,
            ..cfg
        };
        assert!(!static_build.orbits_camera());
        assert_eq!(static_build.camera_for_frame(base, 60, total).yaw, base.yaw);
    }

    #[test]
    fn fall_and_grow_animations_build_bottom_to_top_and_settle_on_hold_frames() {
        let meshes = [unit_cube_mesh()];
        let mats = vec![PtMaterial::from_rgba_and_finish(
            [0.8, 0.1, 0.1, 1.0],
            Some(&ColorFinish::Solid),
            0,
        )];
        // 3 stacked bricks: bottom (y=0), middle (y=-24), top (y=-48) in LDraw -Y up.
        let placements = [
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(0.0, -48.0, 0.0)),
                step: 0,
            },
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(0.0, 0.0, 0.0)),
                step: 0,
            },
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(0.0, -24.0, 0.0)),
                step: 0,
            },
        ];
        let anim = PtAnimatedScene::build(&meshes, mats, &placements, None, None);

        for mode in [VideoBuildAnimation::FallFromSky, VideoBuildAnimation::GrowIntoPlace] {
            let cfg = VideoAnimationConfig {
                build_mode: mode,
                turntable: true,
                duration_secs: 2.0,
                fps: 30,
                hold_fraction: 0.2,
                ..VideoAnimationConfig::default()
            };
            let total = cfg.total_frames();
            let (first_scene, first_static) = anim.build_frame_scene(&cfg, 0, total);
            assert!(!first_static);
            assert!(first_scene.instances.len() < placements.len());

            let (mid_scene, _) = anim.build_frame_scene(&cfg, total / 2, total);
            assert!(!mid_scene.instances.is_empty());

            let (last_scene, last_static) = anim.build_frame_scene(&cfg, total - 1, total);
            assert!(last_static);
            assert_eq!(last_scene.instances.len(), placements.len());
        }
    }

    #[test]
    fn snot_pieces_drop_clear_then_push_in_and_grow_from_base_face() {
        let meshes = [unit_cube_mesh()];
        let mats = vec![PtMaterial::from_rgba_and_finish(
            [0.6, 0.4, 0.2, 1.0],
            Some(&ColorFinish::Solid),
            0,
        )];
        // SNOT brick mounted on the +X side of a trunk at X=80: local -Y points in +X (outward),
        // local +Y (anti-stud base at y=24) points in -X (into the trunk at X=56).
        let snot_xform = Affine3A::from_cols(
            Vec3::new(0.0, 1.0, 0.0).into(),
            Vec3::new(-1.0, 0.0, 0.0).into(),
            Vec3::new(0.0, 0.0, 1.0).into(),
            Vec3::new(80.0, -100.0, 0.0).into(),
        );
        let placements = [PtPlacementInput {
            mesh_index: 0,
            material_index: 0,
            transform: snot_xform,
            step: 0,
        }];
        let anim = PtAnimatedScene::build(&meshes, mats, &placements, None, None);

        // Standoff must point strictly outward in +X, and grow_pivot must lie on the anti-stud
        // back face (X = 80 - 24 = 56).
        let p = &anim.placements[0];
        assert!(
            p.snot_standoff.x > 25.0,
            "standoff should be outward +X: {:?}",
            p.snot_standoff
        );
        assert!(p.snot_standoff.y.abs() < 1e-4);
        assert!(p.snot_standoff.z.abs() < 1e-4);
        assert!((p.grow_pivot.x - 56.0).abs() < 1e-3, "grow_pivot={:?}", p.grow_pivot);

        // FallFromSky: during Stage 1 (drop), brick is both above target Y and offset in +X;
        // during Stage 2 (push-in), brick has reached target Y while still sliding inward in +X.
        let fall_cfg = VideoAnimationConfig {
            build_mode: VideoBuildAnimation::FallFromSky,
            turntable: false,
            duration_secs: 2.0,
            fps: 100,
            hold_fraction: 0.0,
            ..VideoAnimationConfig::default()
        };
        let total = fall_cfg.total_frames();
        let (stage1, _) = anim.build_frame_scene(&fall_cfg, 5, total);
        let s1_min = stage1.tlas_nodes[0].bounds_min;
        let s1_max = stage1.tlas_nodes[0].bounds_max;
        assert!(
            s1_max[1] < -100.0,
            "stage 1 should still be falling from above: {s1_max:?}"
        );
        assert!(
            s1_min[0] > 56.0 + 20.0,
            "stage 1 should be held clear in +X: {s1_min:?}"
        );

        let (stage2, _) = anim.build_frame_scene(&fall_cfg, 24, total);
        let s2_min = stage2.tlas_nodes[0].bounds_min;
        let s2_max = stage2.tlas_nodes[0].bounds_max;
        assert!((s2_min[1] - (-110.0)).abs() < 1e-2 && (s2_max[1] - (-90.0)).abs() < 1e-2);
        assert!(s2_min[0] > 56.0 && s2_min[0] < 56.0 + p.snot_standoff.x);

        // GrowIntoPlace: anti-stud back face stays pinned at X = 56 while growing outward in +X.
        let grow_cfg = VideoAnimationConfig {
            build_mode: VideoBuildAnimation::GrowIntoPlace,
            ..fall_cfg
        };
        let (grow_mid, _) = anim.build_frame_scene(&grow_cfg, 8, total);
        let g_min = grow_mid.tlas_nodes[0].bounds_min;
        let g_max = grow_mid.tlas_nodes[0].bounds_max;
        assert!(
            (g_min[0] - 56.0).abs() < 1e-2,
            "back face should stay anchored at X=56: {g_min:?}"
        );
        assert!(g_max[0] > 56.0, "brick should grow outward in +X: {g_max:?}");
    }

    #[test]
    fn grow_into_place_waits_for_connected_support_on_drooping_branch() {
        let meshes = [unit_cube_mesh()];
        let mats = vec![PtMaterial::from_rgba_and_finish(
            [0.3, 0.5, 0.2, 1.0],
            Some(&ColorFinish::Solid),
            0,
        )];
        // Inverted-L tree branch (LDraw -Y is up):
        //   0: trunk base   at (0, 0, 0)    — touches floor
        //   1: trunk mid    at (0, -24, 0)  — on top of base
        //   2: trunk top    at (0, -48, 0)  — on top of mid
        //   3: branch arm 1 at (20, -48, 0) — extends +X from trunk top
        //   4: branch arm 2 at (40, -48, 0) — extends further +X
        //   5: drooping leaf at (40, -24, 0) — hangs BELOW arm 2 (same Y as trunk mid,
        //                                      20 LDU clear of trunk, no support underneath!)
        let placements = [
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(0.0, 0.0, 0.0)),
                step: 0,
            },
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(0.0, -24.0, 0.0)),
                step: 0,
            },
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(0.0, -48.0, 0.0)),
                step: 0,
            },
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(20.0, -48.0, 0.0)),
                step: 0,
            },
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(40.0, -48.0, 0.0)),
                step: 0,
            },
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(40.0, -24.0, 0.0)),
                step: 0,
            },
        ];
        let anim = PtAnimatedScene::build(&meshes, mats, &placements, None, None);

        let t_base = anim.placements[0].grow_order_t;
        let t_mid = anim.placements[1].grow_order_t;
        let t_top = anim.placements[2].grow_order_t;
        let t_arm1 = anim.placements[3].grow_order_t;
        let t_arm2 = anim.placements[4].grow_order_t;
        let t_leaf = anim.placements[5].grow_order_t;

        assert!(t_base < t_mid, "base ({t_base}) must grow before mid ({t_mid})");
        assert!(t_mid < t_top, "mid ({t_mid}) must grow before top ({t_top})");
        assert!(t_top < t_arm1, "top ({t_top}) must grow before arm 1 ({t_arm1})");
        assert!(t_arm1 < t_arm2, "arm 1 ({t_arm1}) must grow before arm 2 ({t_arm2})");
        assert!(
            t_arm2 < t_leaf,
            "drooping leaf ({t_leaf}) must wait until branch arm 2 ({t_arm2}) connects it"
        );
    }

    #[test]
    fn manual_steps_order_follows_ldraw_step_numbers() {
        let meshes = [unit_cube_mesh()];
        let mats = vec![PtMaterial::from_rgba_and_finish(
            [0.8, 0.2, 0.2, 1.0],
            Some(&ColorFinish::Solid),
            0,
        )];
        // Intentionally assign higher brick to step 0 and lower brick to step 2 so manual order
        // differs from bottom-to-top Auto order.
        let placements = [
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(0.0, -48.0, 0.0)),
                step: 0,
            },
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(0.0, -24.0, 0.0)),
                step: 1,
            },
            PtPlacementInput {
                mesh_index: 0,
                material_index: 0,
                transform: Affine3A::from_translation(Vec3::new(0.0, 0.0, 0.0)),
                step: 2,
            },
        ];
        let anim = PtAnimatedScene::build(&meshes, mats, &placements, None, None);
        assert!(anim.has_manual_steps);
        assert!(anim.placements[0].step_order_t < anim.placements[1].step_order_t);
        assert!(anim.placements[1].step_order_t < anim.placements[2].step_order_t);
        // Meanwhile Auto order is still bottom-to-top (lowest brick first).
        assert!(anim.placements[2].order_t < anim.placements[0].order_t);

        let cfg = VideoAnimationConfig {
            build_mode: VideoBuildAnimation::GrowIntoPlace,
            build_order: VideoBuildOrder::ManualSteps,
            turntable: false,
            duration_secs: 2.0,
            fps: 30,
            hold_fraction: 0.0,
            ..VideoAnimationConfig::default()
        };
        let (first, _) = anim.build_frame_scene(&cfg, 0, cfg.total_frames());
        assert_eq!(first.instances.len(), 1);
    }
}
