//! Golden placement corpus for snapping (#23) and OBB collision (#24) — issue #29.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_connect::{
    CollisionWorld, ConnectivitySource, Connector, DEFAULT_INWARD_TOLERANCE, GridMode, Obb, PartConnectivity,
    SnapSolver, world_connectors,
};
use quickbrick_core::{Affine3A, Mat3A, PartId, PlacementId, Vec3};
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

#[derive(Clone)]
struct PartSpec {
    id: &'static str,
    width_studs: usize,
    depth_studs: usize,
    height_ldu: f32,
    has_top_studs: bool,
    top_stud_rows_z: Option<usize>,
    /// One male stud centred on the `-Z` face, pointing outward along `-Z`.
    side_stud_neg_z: bool,
}

impl PartSpec {
    fn connectivity(&self) -> PartConnectivity {
        let mut conns = Vec::new();
        let half_x = (self.width_studs as f32) * 10.0;
        let half_z = (self.depth_studs as f32) * 10.0;

        for ix in 0..self.width_studs {
            let x = -half_x + 10.0 + (ix as f32) * 20.0;
            for iz in 0..self.depth_studs {
                let z = -half_z + 10.0 + (iz as f32) * 20.0;
                conns.push(Connector::tube(Vec3::new(x, self.height_ldu, z), Mat3A::IDENTITY));
                let emit_stud = self.has_top_studs && self.top_stud_rows_z.is_none_or(|rows| iz < rows);
                if emit_stud {
                    conns.push(Connector::stud(Vec3::new(x, 0.0, z), Mat3A::IDENTITY));
                }
            }
        }
        if self.side_stud_neg_z {
            // A stud points along `-orientation.y_axis`; rotating +90 deg about X maps the local
            // Y axis to +Z, so this stud points along -Z from the centre of the -Z face.
            conns.push(Connector::stud(
                Vec3::new(0.0, self.height_ldu * 0.5, -half_z),
                Mat3A::from_rotation_x(FRAC_PI_2),
            ));
        }
        PartConnectivity::new(PartId::from(self.id), conns, ConnectivitySource::Inferred)
    }

    fn obb(&self, transform: Affine3A) -> Obb {
        let half_x = (self.width_studs as f32) * 10.0;
        let half_z = (self.depth_studs as f32) * 10.0;
        Obb::from_local_bounds(
            Vec3::new(-half_x, 0.0, -half_z),
            Vec3::new(half_x, self.height_ldu, half_z),
            transform,
            DEFAULT_INWARD_TOLERANCE,
        )
    }
}

const BRICK_2X4: PartSpec = PartSpec {
    id: "3001.dat",
    width_studs: 4,
    depth_studs: 2,
    height_ldu: 24.0,
    has_top_studs: true,
    top_stud_rows_z: None,
    side_stud_neg_z: false,
};
const BRICK_2X2: PartSpec = PartSpec {
    id: "3003.dat",
    width_studs: 2,
    depth_studs: 2,
    height_ldu: 24.0,
    has_top_studs: true,
    top_stud_rows_z: None,
    side_stud_neg_z: false,
};
const PLATE_2X4: PartSpec = PartSpec {
    id: "3020.dat",
    width_studs: 4,
    depth_studs: 2,
    height_ldu: 8.0,
    has_top_studs: true,
    top_stud_rows_z: None,
    side_stud_neg_z: false,
};
const TILE_2X4: PartSpec = PartSpec {
    id: "87079.dat",
    width_studs: 4,
    depth_studs: 2,
    height_ldu: 8.0,
    has_top_studs: false,
    top_stud_rows_z: None,
    side_stud_neg_z: false,
};
const SLOPE_2X2: PartSpec = PartSpec {
    id: "3039.dat",
    width_studs: 2,
    depth_studs: 2,
    height_ldu: 24.0,
    has_top_studs: true,
    top_stud_rows_z: Some(1), // Only the back row has studs
    side_stud_neg_z: false,
};
const BRICK_1X1_SIDE_STUD: PartSpec = PartSpec {
    id: "87087.dat",
    width_studs: 1,
    depth_studs: 1,
    height_ldu: 24.0,
    has_top_studs: true,
    top_stud_rows_z: None,
    side_stud_neg_z: true,
};
const PLATE_1X1: PartSpec = PartSpec {
    id: "3024.dat",
    width_studs: 1,
    depth_studs: 1,
    height_ldu: 8.0,
    has_top_studs: true,
    top_stud_rows_z: None,
    side_stud_neg_z: false,
};
const BRICK_1X2: PartSpec = PartSpec {
    id: "3004.dat",
    width_studs: 2,
    depth_studs: 1,
    height_ldu: 24.0,
    has_top_studs: true,
    top_stud_rows_z: None,
    side_stud_neg_z: false,
};

struct SnapGoldenCase {
    name: &'static str,
    base: PartSpec,
    incoming: PartSpec,
    incoming_rot: Mat3A,
    target_pos: Vec3,
    expected_pos: Vec3,
    expected_snapped: bool,
    expected_matches: usize,
    expect_collision: bool,
}

#[test]
fn golden_snap_and_collision_corpus() {
    let cases = [
        SnapGoldenCase {
            name: "brick_2x4_stacked_aligned",
            base: BRICK_2X4,
            incoming: BRICK_2X4,
            incoming_rot: Mat3A::IDENTITY,
            target_pos: Vec3::new(4.0, -20.0, -3.0),
            expected_pos: Vec3::new(0.0, -24.0, 0.0),
            expected_snapped: true,
            expected_matches: 8,
            expect_collision: false,
        },
        SnapGoldenCase {
            name: "brick_2x4_stacked_offset_2_studs",
            base: BRICK_2X4,
            incoming: BRICK_2X4,
            incoming_rot: Mat3A::IDENTITY,
            target_pos: Vec3::new(43.0, -22.0, 2.0),
            expected_pos: Vec3::new(40.0, -24.0, 0.0),
            expected_snapped: true,
            expected_matches: 4,
            expect_collision: false,
        },
        SnapGoldenCase {
            name: "brick_2x4_cross_rotated_90_on_brick_2x4",
            base: BRICK_2X4,
            incoming: BRICK_2X4,
            incoming_rot: Mat3A::from_rotation_y(FRAC_PI_2),
            target_pos: Vec3::new(2.0, -23.0, -1.0),
            expected_pos: Vec3::new(0.0, -24.0, 0.0),
            expected_snapped: true,
            expected_matches: 4,
            expect_collision: false,
        },
        SnapGoldenCase {
            name: "plate_2x4_on_brick_2x4",
            base: BRICK_2X4,
            incoming: PLATE_2X4,
            incoming_rot: Mat3A::IDENTITY,
            target_pos: Vec3::new(-2.0, -6.0, 1.5),
            expected_pos: Vec3::new(0.0, -8.0, 0.0),
            expected_snapped: true,
            expected_matches: 8,
            expect_collision: false,
        },
        SnapGoldenCase {
            name: "tile_2x4_on_brick_2x4",
            base: BRICK_2X4,
            incoming: TILE_2X4,
            incoming_rot: Mat3A::IDENTITY,
            target_pos: Vec3::new(1.0, -9.0, -1.0),
            expected_pos: Vec3::new(0.0, -8.0, 0.0),
            expected_snapped: true,
            expected_matches: 8,
            expect_collision: false,
        },
        SnapGoldenCase {
            name: "brick_above_studless_tile_falls_back_to_grid",
            base: TILE_2X4,
            incoming: BRICK_2X2,
            incoming_rot: Mat3A::IDENTITY,
            target_pos: Vec3::new(4.0, -22.0, 3.0),
            expected_pos: Vec3::new(0.0, -24.0, 0.0),
            expected_snapped: false,
            expected_matches: 0,
            expect_collision: false,
        },
        SnapGoldenCase {
            name: "brick_1x2_on_slope_2x2_back_studs",
            base: SLOPE_2X2,
            incoming: BRICK_1X2,
            incoming_rot: Mat3A::IDENTITY,
            target_pos: Vec3::new(1.0, -22.0, -12.0),
            expected_pos: Vec3::new(0.0, -24.0, -10.0),
            expected_snapped: true,
            expected_matches: 2,
            expect_collision: false,
        },
        // Upside-down 2x4 (180 deg about X) above a 2x4: every connector axis is antiparallel to
        // the base's (+Y vs -Y), so nothing mates and the grid fallback applies. MediumPlate grid
        // (20 LDU horizontal, 8 LDU vertical): x 3/20 -> 0, y -21/8 = -2.625 -> -3 -> -24,
        // z -2/20 -> 0. The flipped body spans y -48..-24, clear of the base's 0..24.
        SnapGoldenCase {
            name: "brick_2x4_upside_down_antiparallel_does_not_snap",
            base: BRICK_2X4,
            incoming: BRICK_2X4,
            incoming_rot: Mat3A::from_rotation_x(std::f32::consts::PI),
            target_pos: Vec3::new(3.0, -21.0, -2.0),
            expected_pos: Vec3::new(0.0, -24.0, 0.0),
            expected_snapped: false,
            expected_matches: 0,
            expect_collision: false,
        },
        // Plate 1x1 on the side stud of a 1x1 brick. The side stud sits at (0, 12, -10) pointing
        // -Z. Rotating the plate +90 deg about X maps local (x, y, z) to (x, -z, y), so its tube at
        // local (0, 8, 0) moves to (0, 0, 8) with axis +Z, matching the stud's axis. Placement =
        // stud - tube offset = (0, 12, -18): the plate spans z -18..-10, flush with the -Z face.
        // One pair mates (the plate's single tube).
        SnapGoldenCase {
            name: "plate_1x1_on_side_stud_of_brick_1x1",
            base: BRICK_1X1_SIDE_STUD,
            incoming: PLATE_1X1,
            incoming_rot: Mat3A::from_rotation_x(FRAC_PI_2),
            target_pos: Vec3::new(2.0, 10.0, -20.0),
            expected_pos: Vec3::new(0.0, 12.0, -18.0),
            expected_snapped: true,
            expected_matches: 1,
            expect_collision: false,
        },
        // 2x2 dropped level with a 2x4 at (8, 0, 9). Stud-to-tube candidates sit at y = -24 (on
        // top) or y = +24 (underneath) on a 20 LDU x/z lattice through 0, so the nearest is at
        // least sqrt(24^2 + 8^2 + 9^2) = 26.9 LDU away, beyond the 24 LDU snap range. Grid:
        // x 8/20 -> 0, y 0, z 9/20 -> 0, so the 2x2 lands inside the 2x4 and collides.
        SnapGoldenCase {
            name: "brick_2x2_dropped_inside_brick_2x4_collides",
            base: BRICK_2X4,
            incoming: BRICK_2X2,
            incoming_rot: Mat3A::IDENTITY,
            target_pos: Vec3::new(8.0, 0.0, 9.0),
            expected_pos: Vec3::new(0.0, 0.0, 0.0),
            expected_snapped: false,
            expected_matches: 0,
            expect_collision: true,
        },
        // 2x2 at (8, -14, 9) over a studless tile. The only candidates put the 2x2's studs in the
        // tile's tubes at y = +8, at least sqrt(22^2 + 8^2 + 9^2) = 25.4 LDU away, so no snap.
        // Grid: y -14/8 = -1.75 -> -2 -> -16, so the 24 LDU brick spans y -16..8 and passes
        // through the 8 LDU tile (y 0..8): collision.
        SnapGoldenCase {
            name: "brick_2x2_sunk_into_tile_2x4_collides",
            base: TILE_2X4,
            incoming: BRICK_2X2,
            incoming_rot: Mat3A::IDENTITY,
            target_pos: Vec3::new(8.0, -14.0, 9.0),
            expected_pos: Vec3::new(0.0, -16.0, 0.0),
            expected_snapped: false,
            expected_matches: 0,
            expect_collision: true,
        },
    ];

    for case in cases {
        let base_id = PlacementId::from_raw(1);
        let base_conn = case.base.connectivity();
        let inc_conn = case.incoming.connectivity();
        let scene = world_connectors(base_id, &base_conn, Affine3A::IDENTITY);

        let target = Affine3A::from_translation(case.target_pos) * Affine3A::from_mat3(case.incoming_rot.into());
        let res = SnapSolver::solve(&inc_conn, target, &scene, 24.0, GridMode::MediumPlate);

        assert_eq!(
            res.snapped_to.is_some(),
            case.expected_snapped,
            "case {}: snapped_to mismatch",
            case.name
        );
        assert_eq!(
            res.matched_pairs, case.expected_matches,
            "case {}: matched_pairs mismatch",
            case.name
        );
        let pos = Vec3::from(res.transform.translation);
        assert!(
            (pos - case.expected_pos).length() < 1e-3,
            "case {}: expected pos {:?}, got {:?}",
            case.name,
            case.expected_pos,
            pos
        );

        let mut world = CollisionWorld::new();
        world.insert(base_id, case.base.obb(Affine3A::IDENTITY));
        let inc_obb = case.incoming.obb(res.transform);
        assert_eq!(
            world.collides(&inc_obb, None),
            case.expect_collision,
            "case {}: collision mismatch",
            case.name
        );
    }
}

#[test]
fn golden_interlocking_wall_has_zero_collisions_and_detects_intrusions() {
    let mut world = CollisionWorld::new();
    let mut scene = Vec::new();
    let conn = BRICK_2X4.connectivity();

    // Row 0: two 2x4 bricks side by side at x = -40 and x = +40.
    for (idx, x) in [-40.0, 40.0].into_iter().enumerate() {
        let id = PlacementId::from_raw((idx + 1) as u64);
        let tf = Affine3A::from_translation(Vec3::new(x, 0.0, 0.0));
        let obb = BRICK_2X4.obb(tf);
        assert!(!world.collides(&obb, None));
        world.insert(id, obb);
        scene.extend(world_connectors(id, &conn, tf));
    }

    // Row 1: bridging 2x4 brick centered at x = 0, y = -24 (snaps to 4 studs on each base brick = 8 matches!).
    let target = Affine3A::from_translation(Vec3::new(3.0, -21.0, -2.0));
    let res = SnapSolver::solve(&conn, target, &scene, 24.0, GridMode::MediumPlate);
    assert_eq!(res.matched_pairs, 8);
    assert!((Vec3::from(res.transform.translation) - Vec3::new(0.0, -24.0, 0.0)).length() < 1e-3);
    let bridge_obb = BRICK_2X4.obb(res.transform);
    assert!(!world.collides(&bridge_obb, None));

    // Intrusion: a 45-degree rotated 2x2 brick intersecting the seam MUST collide.
    let intruding =
        BRICK_2X2.obb(Affine3A::from_translation(Vec3::new(0.0, -10.0, 0.0)) * Affine3A::from_rotation_y(FRAC_PI_4));
    assert!(world.collides(&intruding, None));
}

/// Collision tolerance edge. Each box is shrunk by `DEFAULT_INWARD_TOLERANCE` (0.25 LDU) per face,
/// so two boxes only collide once they overlap by more than 2 x 0.25 = 0.5 LDU.
#[test]
fn golden_collision_tolerance_edge() {
    assert_eq!(DEFAULT_INWARD_TOLERANCE, 0.25);
    let mut world = CollisionWorld::new();
    world.insert(PlacementId::from_raw(1), BRICK_2X4.obb(Affine3A::IDENTITY));

    // Side by side along X: flush is at x = 80 (half-widths 40 + 40).
    for (overlap, collides) in [(0.0, false), (0.4, false), (0.6, true), (2.0, true)] {
        let obb = BRICK_2X4.obb(Affine3A::from_translation(Vec3::new(80.0 - overlap, 0.0, 0.0)));
        assert_eq!(world.collides(&obb, None), collides, "x overlap {overlap} LDU");
    }

    // Stacked: flush is at y = -24 (a brick is 24 LDU tall).
    for (overlap, collides) in [(0.0, false), (0.4, false), (0.6, true), (4.0, true)] {
        let obb = BRICK_2X4.obb(Affine3A::from_translation(Vec3::new(0.0, -24.0 + overlap, 0.0)));
        assert_eq!(world.collides(&obb, None), collides, "y overlap {overlap} LDU");
    }
}
