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
};
const BRICK_2X2: PartSpec = PartSpec {
    id: "3003.dat",
    width_studs: 2,
    depth_studs: 2,
    height_ldu: 24.0,
    has_top_studs: true,
    top_stud_rows_z: None,
};
const PLATE_2X4: PartSpec = PartSpec {
    id: "3020.dat",
    width_studs: 4,
    depth_studs: 2,
    height_ldu: 8.0,
    has_top_studs: true,
    top_stud_rows_z: None,
};
const TILE_2X4: PartSpec = PartSpec {
    id: "87079.dat",
    width_studs: 4,
    depth_studs: 2,
    height_ldu: 8.0,
    has_top_studs: false,
    top_stud_rows_z: None,
};
const SLOPE_2X2: PartSpec = PartSpec {
    id: "3039.dat",
    width_studs: 2,
    depth_studs: 2,
    height_ldu: 24.0,
    has_top_studs: true,
    top_stud_rows_z: Some(1), // Only the back row has studs
};
const BRICK_1X2: PartSpec = PartSpec {
    id: "3004.dat",
    width_studs: 2,
    depth_studs: 1,
    height_ldu: 24.0,
    has_top_studs: true,
    top_stud_rows_z: None,
};

struct SnapGoldenCase {
    name: &'static str,
    base: PartSpec,
    incoming: PartSpec,
    incoming_rot: f32,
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
            incoming_rot: 0.0,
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
            incoming_rot: 0.0,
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
            incoming_rot: FRAC_PI_2,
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
            incoming_rot: 0.0,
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
            incoming_rot: 0.0,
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
            incoming_rot: 0.0,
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
            incoming_rot: 0.0,
            target_pos: Vec3::new(1.0, -22.0, -12.0),
            expected_pos: Vec3::new(0.0, -24.0, -10.0),
            expected_snapped: true,
            expected_matches: 2,
            expect_collision: false,
        },
    ];

    for case in cases {
        let base_id = PlacementId::from_raw(1);
        let base_conn = case.base.connectivity();
        let inc_conn = case.incoming.connectivity();
        let scene = world_connectors(base_id, &base_conn, Affine3A::IDENTITY);

        let target = Affine3A::from_translation(case.target_pos) * Affine3A::from_rotation_y(case.incoming_rot);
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
