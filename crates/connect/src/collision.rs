//! Oriented bounding box (OBB) collision with inward tolerance over a spatial hash (issue #24, D6).

use crate::connector::PartConnectivity;
use quickbrick_core::{Affine3A, Mat3A, PlacementId, Vec3};
use std::collections::{HashMap, HashSet};

/// Default inward shrink (in LDU) applied to each half-extent so flush stacked or adjacent
/// bricks never trigger false-positive collisions.
pub const DEFAULT_INWARD_TOLERANCE: f32 = 0.25;

/// Extra reach (in LDU) beyond a stud's own length when deciding whether it forms a bounding face.
const STUD_FACE_SLACK: f32 = 0.5;

/// Shrink a part-local mesh AABB `(min, max)` to its collision *body* box by cutting off the studs.
///
/// Studs are meant to sit inside the part above them, so a box that includes them makes every
/// correctly stacked pair collide. For each male stud whose outward axis is aligned with a local
/// axis, and whose tip reaches that face of the box (within the stud length plus a small slack),
/// the face is moved back to the stud base plane. Only those faces move; every other face keeps
/// the mesh bounds. Studs that do not reach a face (recessed studs, studs on a lower step) leave
/// the box unchanged, so the result is never larger than the input.
///
/// In LDraw a stud primitive is drawn from its base at `y = 0` up to `y = -4`, so its outward
/// direction is `-orientation.y_axis`.
pub fn body_bounds(min: Vec3, max: Vec3, connectivity: &PartConnectivity) -> (Vec3, Vec3) {
    let orig_lo = min.to_array();
    let orig_hi = max.to_array();
    // New face position per axis, if any stud reaches that face.
    let mut new_lo: [Option<f32>; 3] = [None; 3];
    let mut new_hi: [Option<f32>; 3] = [None; 3];

    for stud in connectivity.studs() {
        let dir = (-Vec3::from(stud.orientation.y_axis).normalize_or_zero()).to_array();
        let base = stud.position.to_array();
        let reach = stud.length.max(0.0) + STUD_FACE_SLACK;
        for axis in 0..3 {
            if dir[axis] <= -0.99 {
                // Stud points towards the min face on this axis.
                if (0.0..=reach).contains(&(base[axis] - orig_lo[axis])) {
                    // Least shrink wins when studs on the same face sit at different heights.
                    new_lo[axis] = Some(new_lo[axis].map_or(base[axis], |v| v.min(base[axis])));
                }
            } else if dir[axis] >= 0.99 && (0.0..=reach).contains(&(orig_hi[axis] - base[axis])) {
                new_hi[axis] = Some(new_hi[axis].map_or(base[axis], |v| v.max(base[axis])));
            }
        }
    }

    let mut lo = orig_lo;
    let mut hi = orig_hi;
    for axis in 0..3 {
        let l = new_lo[axis].unwrap_or(orig_lo[axis]);
        let h = new_hi[axis].unwrap_or(orig_hi[axis]);
        if l <= h {
            lo[axis] = l;
            hi[axis] = h;
        }
    }
    (Vec3::from_array(lo), Vec3::from_array(hi))
}

/// Spatial hash cell size in LDU (2 studs).
const CELL_SIZE: f32 = 40.0;

/// Most spatial-hash cells a single box may occupy. A box whose world AABB covers more cells is
/// kept in an "oversized" list that every query tests by brute force, so a huge (for example
/// heavily scaled) part costs one list entry instead of an allocation per cell.
pub const MAX_CELLS_PER_BOX: u64 = 4096;

/// An oriented bounding box in world LDU space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Obb {
    pub center: Vec3,
    pub half_extents: Vec3,
    /// Orthonormal local axes as columns (`x_axis`, `y_axis`, `z_axis`).
    pub axes: Mat3A,
}

impl Obb {
    /// Construct a world-space [`Obb`] from a part-local AABB `(min, max)`, a world `transform`,
    /// and an inward tolerance shrink (in LDU).
    pub fn from_local_bounds(min: Vec3, max: Vec3, transform: Affine3A, inward_tolerance: f32) -> Self {
        let local_center = (min + max) * 0.5;
        let local_half = (max - min) * 0.5;

        let cx = Vec3::from(transform.matrix3.x_axis);
        let cy = Vec3::from(transform.matrix3.y_axis);
        let cz = Vec3::from(transform.matrix3.z_axis);

        let sx = cx.length();
        let sy = cy.length();
        let sz = cz.length();

        let ax = if sx > 1e-6 { cx / sx } else { Vec3::X };
        let ay = if sy > 1e-6 { cy / sy } else { Vec3::Y };
        let az = if sz > 1e-6 { cz / sz } else { Vec3::Z };

        let tol = inward_tolerance.max(0.0);
        let half_extents = Vec3::new(
            (local_half.x * sx - tol).max(0.0),
            (local_half.y * sy - tol).max(0.0),
            (local_half.z * sz - tol).max(0.0),
        );

        Self {
            center: transform.transform_point3(local_center),
            half_extents,
            axes: Mat3A::from_cols(ax.into(), ay.into(), az.into()),
        }
    }

    /// `true` if every component (centre, half-extents and axes) is finite.
    ///
    /// A non-finite box makes every SAT comparison false, so [`Obb::intersects`] would report it
    /// as overlapping everything; [`CollisionWorld`] ignores such boxes instead.
    pub fn is_finite(&self) -> bool {
        self.center.is_finite()
            && self.half_extents.is_finite()
            && self.axes.x_axis.is_finite()
            && self.axes.y_axis.is_finite()
            && self.axes.z_axis.is_finite()
    }

    /// World-space AABB `(min, max)` enclosing this OBB (for spatial-hash broad-phase).
    pub fn world_aabb(&self) -> (Vec3, Vec3) {
        let ax = Vec3::from(self.axes.x_axis).abs();
        let ay = Vec3::from(self.axes.y_axis).abs();
        let az = Vec3::from(self.axes.z_axis).abs();
        let ext = ax * self.half_extents.x + ay * self.half_extents.y + az * self.half_extents.z;
        (self.center - ext, self.center + ext)
    }

    /// Exact Separating Axis Theorem (SAT) overlap test between two OBBs.
    pub fn intersects(&self, other: &Self) -> bool {
        let a_axes = [
            Vec3::from(self.axes.x_axis),
            Vec3::from(self.axes.y_axis),
            Vec3::from(self.axes.z_axis),
        ];
        let b_axes = [
            Vec3::from(other.axes.x_axis),
            Vec3::from(other.axes.y_axis),
            Vec3::from(other.axes.z_axis),
        ];
        let ea = self.half_extents.to_array();
        let eb = other.half_extents.to_array();

        let t_world = other.center - self.center;
        let t = [t_world.dot(a_axes[0]), t_world.dot(a_axes[1]), t_world.dot(a_axes[2])];

        let mut r = [[0.0f32; 3]; 3];
        let mut abs_r = [[0.0f32; 3]; 3];
        const EPS: f32 = 1e-5;

        for i in 0..3 {
            for j in 0..3 {
                r[i][j] = a_axes[i].dot(b_axes[j]);
                abs_r[i][j] = r[i][j].abs() + EPS;
            }
        }

        // Test axes L = A0, A1, A2
        for i in 0..3 {
            let ra = ea[i];
            let rb = eb[0] * abs_r[i][0] + eb[1] * abs_r[i][1] + eb[2] * abs_r[i][2];
            if t[i].abs() > ra + rb {
                return false;
            }
        }

        // Test axes L = B0, B1, B2
        for j in 0..3 {
            let ra = ea[0] * abs_r[0][j] + ea[1] * abs_r[1][j] + ea[2] * abs_r[2][j];
            let rb = eb[j];
            let proj = (t[0] * r[0][j] + t[1] * r[1][j] + t[2] * r[2][j]).abs();
            if proj > ra + rb {
                return false;
            }
        }

        // Test the 9 cross-product axes Ai x Bj
        for i in 0..3 {
            let i1 = (i + 1) % 3;
            let i2 = (i + 2) % 3;
            for j in 0..3 {
                let j1 = (j + 1) % 3;
                let j2 = (j + 2) % 3;
                let ra = ea[i1] * abs_r[i2][j] + ea[i2] * abs_r[i1][j];
                let rb = eb[j1] * abs_r[i][j2] + eb[j2] * abs_r[i][j1];
                let proj = (t[i2] * r[i1][j] - t[i1] * r[i2][j]).abs();
                if proj > ra + rb {
                    return false;
                }
            }
        }

        true
    }
}

/// Spatial-hash broad-phase + OBB narrow-phase collision world.
///
/// Boxes that are not finite are never stored and a non-finite query box collides with nothing.
/// Boxes covering more than [`MAX_CELLS_PER_BOX`] cells live in an oversized list that every
/// query checks directly.
#[derive(Debug, Default, Clone)]
pub struct CollisionWorld {
    boxes: HashMap<PlacementId, Obb>,
    cells: HashMap<(i32, i32, i32), Vec<PlacementId>>,
    oversized: Vec<PlacementId>,
}

impl CollisionWorld {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.boxes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }

    /// Insert or replace the OBB for `id`.
    ///
    /// Returns `false` (and stores nothing, after removing any previous box for `id`) if `obb`
    /// is not finite.
    pub fn insert(&mut self, id: PlacementId, obb: Obb) -> bool {
        if self.boxes.contains_key(&id) {
            self.remove(id);
        }
        if !obb.is_finite() {
            return false;
        }
        match CellRange::of(&obb) {
            Some(range) => {
                for cell in range.cells() {
                    self.cells.entry(cell).or_default().push(id);
                }
            }
            None => self.oversized.push(id),
        }
        self.boxes.insert(id, obb);
        true
    }

    /// Number of stored boxes that are too large for the spatial hash.
    pub fn oversized_len(&self) -> usize {
        self.oversized.len()
    }

    /// Total number of (cell, box) entries in the spatial hash.
    pub fn cell_entries(&self) -> usize {
        self.cells.values().map(Vec::len).sum()
    }

    /// Remove `id` from the collision world.
    pub fn remove(&mut self, id: PlacementId) -> Option<Obb> {
        let old = self.boxes.remove(&id)?;
        let Some(range) = CellRange::of(&old) else {
            self.oversized.retain(|&entry| entry != id);
            return Some(old);
        };
        for cell in range.cells() {
            if let Some(bucket) = self.cells.get_mut(&cell) {
                bucket.retain(|&entry| entry != id);
                if bucket.is_empty() {
                    self.cells.remove(&cell);
                }
            }
        }
        Some(old)
    }

    /// Return all [`PlacementId`]s colliding with `candidate`, sorted ascending for determinism.
    pub fn query_colliding(&self, candidate: &Obb, ignore: Option<PlacementId>) -> Vec<PlacementId> {
        let mut hits = Vec::new();
        if !candidate.is_finite() {
            return hits;
        }
        let test = |id: PlacementId, hits: &mut Vec<PlacementId>| {
            if Some(id) == ignore {
                return;
            }
            if let Some(other) = self.boxes.get(&id)
                && candidate.intersects(other)
            {
                hits.push(id);
            }
        };

        match CellRange::of(candidate) {
            Some(range) => {
                let mut seen = HashSet::new();
                for cell in range.cells() {
                    let Some(bucket) = self.cells.get(&cell) else {
                        continue;
                    };
                    for &id in bucket {
                        if seen.insert(id) {
                            test(id, &mut hits);
                        }
                    }
                }
            }
            // The candidate itself is too large to walk its cells: test every stored box.
            None => {
                for &id in self.boxes.keys() {
                    test(id, &mut hits);
                }
                hits.sort_unstable();
                return hits;
            }
        }

        for &id in &self.oversized {
            test(id, &mut hits);
        }

        hits.sort_unstable();
        hits
    }

    /// Returns `true` if `candidate` collides with any placement in the world (other than `ignore`).
    pub fn collides(&self, candidate: &Obb, ignore: Option<PlacementId>) -> bool {
        !self.query_colliding(candidate, ignore).is_empty()
    }
}

/// Cell index of a world coordinate. `as` saturates, so huge finite values clamp to the `i32` range.
fn cell_coord(v: f32) -> i32 {
    (v / CELL_SIZE).floor() as i32
}

/// Inclusive range of spatial-hash cells covered by a finite box's world AABB.
#[derive(Debug, Clone, Copy)]
struct CellRange {
    lo: (i32, i32, i32),
    hi: (i32, i32, i32),
}

impl CellRange {
    /// The cells covered by `obb`, or `None` if it is not finite or covers more than
    /// [`MAX_CELLS_PER_BOX`] cells.
    fn of(obb: &Obb) -> Option<Self> {
        if !obb.is_finite() {
            return None;
        }
        let (min, max) = obb.world_aabb();
        if !min.is_finite() || !max.is_finite() {
            return None;
        }
        let lo = (cell_coord(min.x), cell_coord(min.y), cell_coord(min.z));
        let hi = (cell_coord(max.x), cell_coord(max.y), cell_coord(max.z));
        let span = |a: i32, b: i32| (i64::from(b) - i64::from(a) + 1).max(0) as u64;
        // Each span is at most 2^32, so check the running product against the cap before it
        // can overflow.
        let mut count: u64 = 1;
        for s in [span(lo.0, hi.0), span(lo.1, hi.1), span(lo.2, hi.2)] {
            if s > MAX_CELLS_PER_BOX {
                return None;
            }
            count *= s;
            if count > MAX_CELLS_PER_BOX {
                return None;
            }
        }
        Some(Self { lo, hi })
    }

    fn cells(self) -> impl Iterator<Item = (i32, i32, i32)> {
        let Self { lo, hi } = self;
        (lo.0..=hi.0).flat_map(move |x| (lo.1..=hi.1).flat_map(move |y| (lo.2..=hi.2).map(move |z| (x, y, z))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connector::{ConnectivitySource, Connector};
    use quickbrick_core::PartId;

    fn brick_2x4_with_top_studs() -> PartConnectivity {
        let mut connectors = Vec::new();
        for x in [-30.0, -10.0, 10.0, 30.0] {
            for z in [-10.0, 10.0] {
                connectors.push(Connector::stud(Vec3::new(x, 0.0, z), Mat3A::IDENTITY));
                connectors.push(Connector::tube(Vec3::new(x, 24.0, z), Mat3A::IDENTITY));
            }
        }
        PartConnectivity::new(PartId::from("3001.dat"), connectors, ConnectivitySource::Inferred)
    }

    #[test]
    fn body_bounds_cuts_top_studs_only() {
        let conn = brick_2x4_with_top_studs();
        let (min, max) = body_bounds(Vec3::new(-40.0, -4.0, -20.0), Vec3::new(40.0, 24.0, 20.0), &conn);
        assert_eq!(min, Vec3::new(-40.0, 0.0, -20.0));
        assert_eq!(max, Vec3::new(40.0, 24.0, 20.0));
    }

    #[test]
    fn body_bounds_without_studs_is_unchanged() {
        let conn = PartConnectivity::new(PartId::from("tile.dat"), Vec::new(), ConnectivitySource::Inferred);
        let (min, max) = body_bounds(Vec3::new(-40.0, 0.0, -10.0), Vec3::new(40.0, 8.0, 10.0), &conn);
        assert_eq!(min, Vec3::new(-40.0, 0.0, -10.0));
        assert_eq!(max, Vec3::new(40.0, 8.0, 10.0));
    }

    #[test]
    fn body_bounds_ignores_recessed_studs() {
        // Stud base 12 LDU below the top face: it does not form the face, so nothing moves.
        let conn = PartConnectivity::new(
            PartId::from("step.dat"),
            vec![Connector::stud(Vec3::new(0.0, 0.0, 0.0), Mat3A::IDENTITY)],
            ConnectivitySource::Inferred,
        );
        let (min, _) = body_bounds(Vec3::new(-20.0, -12.0, -20.0), Vec3::new(20.0, 24.0, 20.0), &conn);
        assert_eq!(min.y, -12.0);
    }

    fn brick_box(transform: Affine3A) -> Obb {
        Obb::from_local_bounds(
            Vec3::new(-40.0, 0.0, -20.0),
            Vec3::new(40.0, 24.0, 20.0),
            transform,
            DEFAULT_INWARD_TOLERANCE,
        )
    }

    #[test]
    fn scaled_1000_box_is_stored_as_oversized_without_cell_entries() {
        // About 1.4e9 cells if walked; must be stored in O(1) and still collide by brute force.
        let huge = brick_box(Affine3A::from_scale(Vec3::splat(1000.0)));
        let mut world = CollisionWorld::new();
        assert!(world.insert(PlacementId::from_raw(1), huge));
        assert_eq!(world.oversized_len(), 1);
        assert_eq!(world.cell_entries(), 0);

        let small = brick_box(Affine3A::from_translation(Vec3::new(0.0, 100.0, 0.0)));
        assert_eq!(world.query_colliding(&small, None), vec![PlacementId::from_raw(1)]);
        let far = brick_box(Affine3A::from_translation(Vec3::new(1.0e6, 0.0, 0.0)));
        assert!(!world.collides(&far, None));

        // A huge candidate is tested against every stored box.
        world.insert(PlacementId::from_raw(2), small);
        assert_eq!(
            world.query_colliding(&huge, Some(PlacementId::from_raw(1))),
            vec![PlacementId::from_raw(2)]
        );

        assert!(world.remove(PlacementId::from_raw(1)).is_some());
        assert_eq!(world.oversized_len(), 0);
    }

    #[test]
    fn huge_finite_scale_does_not_loop_over_saturated_cells() {
        // Cell coordinates saturate at the i32 limits; the range must not be walked.
        let huge = brick_box(Affine3A::from_scale(Vec3::splat(1.0e15)));
        let mut world = CollisionWorld::new();
        assert!(world.insert(PlacementId::from_raw(1), huge));
        assert_eq!(world.cell_entries(), 0);
        assert_eq!(world.oversized_len(), 1);

        // At 1e30 the axis length overflows f32, so the box is non-finite and dropped.
        let overflow = brick_box(Affine3A::from_scale(Vec3::splat(1.0e30)));
        assert!(!world.insert(PlacementId::from_raw(2), overflow));
    }

    #[test]
    fn non_finite_boxes_are_rejected_and_collide_with_nothing() {
        let inf = brick_box(Affine3A::from_scale(Vec3::new(f32::INFINITY, 1.0, 1.0)));
        assert!(!inf.is_finite());
        let nan = brick_box(Affine3A::from_translation(Vec3::new(f32::NAN, 0.0, 0.0)));
        assert!(!nan.is_finite());

        let mut world = CollisionWorld::new();
        world.insert(PlacementId::from_raw(1), brick_box(Affine3A::IDENTITY));
        assert!(!world.insert(PlacementId::from_raw(2), inf));
        assert!(!world.insert(PlacementId::from_raw(3), nan));
        assert_eq!(world.len(), 1);
        assert!(!world.collides(&inf, None));
        assert!(!world.collides(&nan, None));
    }

    #[test]
    fn stacked_body_boxes_do_not_collide_but_overlapping_ones_do() {
        let conn = brick_2x4_with_top_studs();
        let (min, max) = body_bounds(Vec3::new(-40.0, -4.0, -20.0), Vec3::new(40.0, 24.0, 20.0), &conn);
        let lower = Obb::from_local_bounds(min, max, Affine3A::IDENTITY, DEFAULT_INWARD_TOLERANCE);
        let upper = Obb::from_local_bounds(
            min,
            max,
            Affine3A::from_translation(Vec3::new(0.0, -24.0, 0.0)),
            DEFAULT_INWARD_TOLERANCE,
        );
        assert!(!lower.intersects(&upper));
        assert!(lower.intersects(&lower));
    }
}
