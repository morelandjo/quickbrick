//! Deterministic stud-to-tube snap solver with grid-mode fallback (issue #23).

use crate::connector::{Connector, ConnectorKind, Gender, PartConnectivity};
use quickbrick_core::{Affine3A, LDU_PER_BRICK, LDU_PER_PLATE, LDU_PER_STUD, PlacementId, Vec3};

/// Snap grid resolution used when no stud-to-tube connection is within range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GridMode {
    /// 1 stud horizontally (20 LDU), 1 brick vertically (24 LDU).
    Coarse,
    /// Half-stud horizontally (10 LDU), 1 plate vertically (8 LDU).
    Medium,
    /// 1 stud horizontally (20 LDU), 1 plate vertically (8 LDU).
    #[default]
    MediumPlate,
    /// 1 LDU horizontally and vertically.
    Fine,
}

impl GridMode {
    /// Return `(horizontal_step_ldu, vertical_step_ldu)` for this grid mode.
    pub const fn steps(self) -> (f32, f32) {
        match self {
            Self::Coarse => (LDU_PER_STUD as f32, LDU_PER_BRICK as f32),
            Self::Medium => ((LDU_PER_STUD as f32) * 0.5, LDU_PER_PLATE as f32),
            Self::MediumPlate => (LDU_PER_STUD as f32, LDU_PER_PLATE as f32),
            Self::Fine => (1.0, 1.0),
        }
    }

    /// Snap an LDraw-space position `(x, y, z)` to the nearest grid point.
    pub fn snap_position(self, pos: Vec3) -> Vec3 {
        let (h, v) = self.steps();
        Vec3::new(
            (pos.x / h).round() * h,
            (pos.y / v).round() * v,
            (pos.z / h).round() * h,
        )
    }

    /// Snap `pos` to the grid while aligning a reference connector (rotated offset `anchor`) to
    /// the center of a 20 LDU stud square `(20k + 10, 20m + 10)` on full-stud horizontal grids
    /// (`Coarse`, `MediumPlate`) or to half-stud steps (`10k`) on `Medium`.
    ///
    /// This ensures odd-dimension parts (1×1, 1×2, 2×3, etc.) sit cleanly inside the 20×20 LDU
    /// grid squares instead of straddling the grid lines, and keeps all parts on the same stud
    /// lattice regardless of parity. Falls back to [`Self::snap_position`] when `anchor` is
    /// `None` or in `Fine` mode.
    pub fn snap_position_with_anchor(self, pos: Vec3, anchor: Option<Vec3>) -> Vec3 {
        let Some(a) = anchor else {
            return self.snap_position(pos);
        };
        let (h, v) = self.steps();
        let y = (pos.y / v).round() * v;
        match self {
            Self::Coarse | Self::MediumPlate => {
                let half = h * 0.5;
                let x = ((pos.x + a.x - half) / h).round() * h + half - a.x;
                let z = ((pos.z + a.z - half) / h).round() * h + half - a.z;
                Vec3::new(x, y, z)
            }
            Self::Medium => {
                let x = ((pos.x + a.x) / h).round() * h - a.x;
                let z = ((pos.z + a.z) / h).round() * h - a.z;
                Vec3::new(x, y, z)
            }
            Self::Fine => self.snap_position(pos),
        }
    }
}

/// A connector transformed into world space, tagged with its owning [`PlacementId`].
#[derive(Debug, Clone, PartialEq)]
pub struct WorldConnector {
    pub placement_id: PlacementId,
    pub connector: Connector,
}

/// Transform all connectors of `connectivity` into world space using `transform`.
pub fn world_connectors(
    placement_id: PlacementId,
    connectivity: &PartConnectivity,
    transform: Affine3A,
) -> Vec<WorldConnector> {
    connectivity
        .connectors
        .iter()
        .map(|c| {
            let mut world = c.clone();
            world.position = transform.transform_point3(c.position);
            world.orientation = transform.matrix3 * c.orientation;
            WorldConnector {
                placement_id,
                connector: world,
            }
        })
        .collect()
}

/// Result of a snap query.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapResult {
    /// Snapped world transform for the incoming part.
    pub transform: Affine3A,
    /// Euclidean distance in LDU from the requested target translation.
    pub distance: f32,
    /// Owning placement snapped to, or `None` when grid-mode fallback was used.
    pub snapped_to: Option<PlacementId>,
    /// Number of aligned stud-to-tube connector pairs at the chosen transform.
    pub matched_pairs: usize,
}

/// Deterministic stud-to-tube snap solver.
pub struct SnapSolver;

impl SnapSolver {
    /// Find the best stud-to-tube alignment near `target` within `max_snap_distance` LDU,
    /// falling back to `grid_mode` when no valid stud-to-tube snap is in range.
    pub fn solve(
        incoming: &PartConnectivity,
        target: Affine3A,
        scene: &[WorldConnector],
        max_snap_distance: f32,
        grid_mode: GridMode,
    ) -> SnapResult {
        let target_pos = Vec3::from(target.translation);
        let rot = target.matrix3;

        // Pre-transform incoming studs and tubes with the target's rotation (before translation).
        let incoming_local: Vec<(&Connector, Vec3, Vec3)> = incoming
            .connectors
            .iter()
            .filter(|c| matches!(c.kind, ConnectorKind::Stud | ConnectorKind::Tube))
            .map(|c| {
                let offset = rot.mul_vec3(c.position);
                let axis = (rot * c.orientation).y_axis.normalize_or_zero();
                (c, offset, Vec3::from(axis))
            })
            .collect();

        let mut best: Option<SnapResult> = None;

        for (inc_conn, inc_offset, inc_axis) in &incoming_local {
            for scene_wc in scene {
                if !is_compatible_pair(inc_conn, &scene_wc.connector) {
                    continue;
                }
                let scene_axis = Vec3::from(scene_wc.connector.orientation.y_axis.normalize_or_zero());
                // Axes must point the same way: a stud mates a tube only when both connector
                // axes agree. Antiparallel axes mean the incoming part is upside down relative to
                // the scene part, and snapping there would push it into the scene part's body.
                if !axes_aligned(*inc_axis, scene_axis) {
                    continue;
                }

                // Required translation so `candidate_pos + inc_offset == scene_wc.connector.position`.
                let candidate_pos = scene_wc.connector.position - *inc_offset;
                let dist = candidate_pos.distance(target_pos);
                if dist > max_snap_distance {
                    continue;
                }

                // Count how many stud<->tube pairs mate at `candidate_pos`.
                let matched_pairs = count_matched_pairs(&incoming_local, candidate_pos, scene);
                let candidate = SnapResult {
                    transform: Affine3A {
                        matrix3: rot,
                        translation: candidate_pos.into(),
                    },
                    distance: dist,
                    snapped_to: Some(scene_wc.placement_id),
                    matched_pairs,
                };

                if is_better_candidate(&candidate, best.as_ref()) {
                    best = Some(candidate);
                }
            }
        }

        if let Some(found) = best {
            return found;
        }

        // Grid-mode fallback: anchor a vertical bottom tube (or top stud if there are no bottom
        // tubes, e.g. baseplates) to the center of a 20×20 LDU grid square so parts sit inside
        // grid squares rather than on grid lines.
        let grid_anchor = incoming_local
            .iter()
            .filter(|(_, _, axis)| axis.y.abs() > 0.9)
            .find(|(c, _, _)| c.kind == ConnectorKind::Tube)
            .or_else(|| {
                incoming_local
                    .iter()
                    .filter(|(_, _, axis)| axis.y.abs() > 0.9)
                    .find(|(c, _, _)| c.kind == ConnectorKind::Stud)
            })
            .map(|(_, offset, _)| *offset);
        let snapped_pos = grid_mode.snap_position_with_anchor(target_pos, grid_anchor);
        SnapResult {
            transform: Affine3A {
                matrix3: rot,
                translation: snapped_pos.into(),
            },
            distance: snapped_pos.distance(target_pos),
            snapped_to: None,
            matched_pairs: 0,
        }
    }
}

fn is_compatible_pair(a: &Connector, b: &Connector) -> bool {
    matches!(
        (&a.kind, a.gender, &b.kind, b.gender),
        (ConnectorKind::Stud, Gender::Male, ConnectorKind::Tube, Gender::Female)
            | (ConnectorKind::Tube, Gender::Female, ConnectorKind::Stud, Gender::Male)
    )
}

/// Minimum dot product between two connector axes for them to count as the same direction.
const AXIS_ALIGN_MIN_DOT: f32 = 0.99;

fn axes_aligned(a: Vec3, b: Vec3) -> bool {
    a.dot(b) > AXIS_ALIGN_MIN_DOT
}

fn count_matched_pairs(
    incoming_local: &[(&Connector, Vec3, Vec3)],
    candidate_pos: Vec3,
    scene: &[WorldConnector],
) -> usize {
    let mut matches = 0usize;
    for (inc_conn, inc_offset, inc_axis) in incoming_local {
        let world_pos = candidate_pos + *inc_offset;
        if scene.iter().any(|s| {
            is_compatible_pair(inc_conn, &s.connector)
                && world_pos.distance_squared(s.connector.position) <= 0.25
                && axes_aligned(
                    *inc_axis,
                    Vec3::from(s.connector.orientation.y_axis.normalize_or_zero()),
                )
        }) {
            matches += 1;
        }
    }
    matches
}

/// Strict total-order tie-breaker for deterministic snapping.
fn is_better_candidate(cand: &SnapResult, current: Option<&SnapResult>) -> bool {
    let Some(cur) = current else {
        return true;
    };
    const DIST_EPS: f32 = 0.01;
    if (cand.distance - cur.distance).abs() > DIST_EPS {
        return cand.distance < cur.distance;
    }
    if cand.matched_pairs != cur.matched_pairs {
        return cand.matched_pairs > cur.matched_pairs;
    }
    if cand.snapped_to != cur.snapped_to {
        return cand.snapped_to < cur.snapped_to;
    }
    let cp = Vec3::from(cand.transform.translation);
    let bp = Vec3::from(cur.transform.translation);
    (cp.x.to_bits(), cp.y.to_bits(), cp.z.to_bits()) < (bp.x.to_bits(), bp.y.to_bits(), bp.z.to_bits())
}
