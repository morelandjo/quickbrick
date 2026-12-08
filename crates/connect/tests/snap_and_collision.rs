//! Golden tests for stud-to-tube snapping (#23) and OBB spatial-hash collision (#24).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_connect::{
    CollisionWorld, ConnectivitySource, Connector, DEFAULT_INWARD_TOLERANCE, GridMode, Obb, PartConnectivity,
    SnapSolver, world_connectors,
};
use quickbrick_core::{Affine3A, Mat3A, PartId, PlacementId, Vec3};

fn brick_2x4_connectivity() -> PartConnectivity {
    let mut conns = Vec::new();
    for x in [-30.0, -10.0, 10.0, 30.0] {
        for z in [-10.0, 10.0] {
            conns.push(Connector::stud(Vec3::new(x, 0.0, z), Mat3A::IDENTITY));
            conns.push(Connector::tube(Vec3::new(x, 24.0, z), Mat3A::IDENTITY));
        }
    }
    PartConnectivity::new(PartId::from("3001.dat"), conns, ConnectivitySource::Inferred)
}

fn brick_2x4_obb(transform: Affine3A) -> Obb {
    // Body bounds exclude the 4 LDU top stud height so stacked bricks meet cleanly at y = 0 / y = 24.
    Obb::from_local_bounds(
        Vec3::new(-40.0, 0.0, -20.0),
        Vec3::new(40.0, 24.0, 20.0),
        transform,
        DEFAULT_INWARD_TOLERANCE,
    )
}

#[test]
fn snaps_brick_onto_brick_deterministically_and_falls_back_to_grid_modes() {
    let brick = brick_2x4_connectivity();
    let base_id = PlacementId::from_raw(1);
    let scene = world_connectors(base_id, &brick, Affine3A::IDENTITY);

    // Target slightly off above the base brick: should snap cleanly to (0, -24, 0) with 8 matched pairs.
    let target = Affine3A::from_translation(Vec3::new(3.5, -21.0, -2.5));
    let res = SnapSolver::solve(&brick, target, &scene, 24.0, GridMode::MediumPlate);
    assert_eq!(res.snapped_to, Some(base_id));
    assert_eq!(res.matched_pairs, 8);
    assert_eq!(Vec3::from(res.transform.translation), Vec3::new(0.0, -24.0, 0.0));

    // Repeating the same solve yields bit-identical results.
    let res2 = SnapSolver::solve(&brick, target, &scene, 24.0, GridMode::MediumPlate);
    assert_eq!(res, res2);

    // Offset by 1 stud (20 LDU) in X: snaps cleanly to (20, -24, 0) with 6 matched pairs!
    let offset_target = Affine3A::from_translation(Vec3::new(22.0, -25.0, 1.0));
    let offset_res = SnapSolver::solve(&brick, offset_target, &scene, 24.0, GridMode::MediumPlate);
    assert_eq!(offset_res.snapped_to, Some(base_id));
    assert_eq!(offset_res.matched_pairs, 6);
    assert_eq!(
        Vec3::from(offset_res.transform.translation),
        Vec3::new(20.0, -24.0, 0.0)
    );

    // Far away from any brick: falls back to each grid mode.
    let far = Affine3A::from_translation(Vec3::new(213.4, -19.2, -106.7));
    let coarse = SnapSolver::solve(&brick, far, &scene, 24.0, GridMode::Coarse);
    assert_eq!(coarse.snapped_to, None);
    assert_eq!(
        Vec3::from(coarse.transform.translation),
        Vec3::new(220.0, -24.0, -100.0)
    );

    let medium = SnapSolver::solve(&brick, far, &scene, 24.0, GridMode::Medium);
    assert_eq!(
        Vec3::from(medium.transform.translation),
        Vec3::new(210.0, -16.0, -110.0)
    );

    let med_plate = SnapSolver::solve(&brick, far, &scene, 24.0, GridMode::MediumPlate);
    assert_eq!(
        Vec3::from(med_plate.transform.translation),
        Vec3::new(220.0, -16.0, -100.0)
    );

    let fine = SnapSolver::solve(&brick, far, &scene, 24.0, GridMode::Fine);
    assert_eq!(Vec3::from(fine.transform.translation), Vec3::new(213.0, -19.0, -107.0));
}

#[test]
fn stacked_and_adjacent_bricks_do_not_collide_while_overlapping_and_rotated_ones_do() {
    let mut world = CollisionWorld::new();
    let base_id = PlacementId::from_raw(1);
    world.insert(base_id, brick_2x4_obb(Affine3A::IDENTITY));

    // Stacked directly on top (y = -24): flush, must NOT collide.
    let stacked = brick_2x4_obb(Affine3A::from_translation(Vec3::new(0.0, -24.0, 0.0)));
    assert!(!world.collides(&stacked, None));

    // Side-by-side adjacent in X (x = 80) and Z (z = 40): flush, must NOT collide.
    let adj_x = brick_2x4_obb(Affine3A::from_translation(Vec3::new(80.0, 0.0, 0.0)));
    let adj_z = brick_2x4_obb(Affine3A::from_translation(Vec3::new(0.0, 0.0, 40.0)));
    assert!(!world.collides(&adj_x, None));
    assert!(!world.collides(&adj_z, None));

    // Ignoring self does not report collision.
    assert!(!world.collides(&brick_2x4_obb(Affine3A::IDENTITY), Some(base_id)));

    // Overlapping halfway vertically (y = -12): MUST collide.
    let overlap_y = brick_2x4_obb(Affine3A::from_translation(Vec3::new(0.0, -12.0, 0.0)));
    assert_eq!(world.query_colliding(&overlap_y, None), vec![base_id]);

    // Overlapping 1 stud horizontally (x = 60): MUST collide.
    let overlap_x = brick_2x4_obb(Affine3A::from_translation(Vec3::new(60.0, 0.0, 0.0)));
    assert_eq!(world.query_colliding(&overlap_x, None), vec![base_id]);

    // 45-degree rotated brick intersecting the corner: MUST collide; moved clear: must NOT collide.
    let rot45 = Affine3A::from_rotation_y(std::f32::consts::FRAC_PI_4);
    let rot_hit = brick_2x4_obb(Affine3A::from_translation(Vec3::new(45.0, 0.0, 25.0)) * rot45);
    assert_eq!(world.query_colliding(&rot_hit, None), vec![base_id]);

    let rot_clear = brick_2x4_obb(Affine3A::from_translation(Vec3::new(100.0, 0.0, 60.0)) * rot45);
    assert!(!world.collides(&rot_clear, None));

    // Removing the base brick clears the collision.
    world.remove(base_id);
    assert!(!world.collides(&overlap_y, None));
}

#[test]
fn upside_down_brick_does_not_snap_into_base() {
    let brick = brick_2x4_connectivity();
    let base_id = PlacementId::from_raw(1);
    let scene = world_connectors(base_id, &brick, Affine3A::IDENTITY);

    // 180 degrees about X: local +Y (into the brick) becomes world -Y, so every incoming
    // connector axis is antiparallel to the base brick's.
    let flipped = Mat3A::from_rotation_x(std::f32::consts::PI);
    let target = Affine3A {
        matrix3: flipped,
        translation: Vec3::new(1.0, 20.0, -1.0).into(),
    };
    let res = SnapSolver::solve(&brick, target, &scene, 24.0, GridMode::MediumPlate);
    assert_eq!(res.snapped_to, None, "snapped to {:?}", res.transform.translation);
    assert_eq!(res.matched_pairs, 0);
    // Before the fix the inverted studs and tubes mated with the base's tubes and studs
    // (antiparallel axes were accepted) and reported a stud-to-tube connection.
}

#[test]
fn odd_dimension_parts_snap_inside_grid_squares_not_on_grid_lines() {
    // 1x1 brick: stud & tube at (0, _, 0), walls at [-10, +10].
    let brick_1x1 = PartConnectivity::new(
        PartId::from("3005.dat"),
        vec![
            Connector::stud(Vec3::new(0.0, 0.0, 0.0), Mat3A::IDENTITY),
            Connector::tube(Vec3::new(0.0, 24.0, 0.0), Mat3A::IDENTITY),
        ],
        ConnectivitySource::Inferred,
    );
    let pos_1x1 = SnapSolver::solve(
        &brick_1x1,
        Affine3A::from_translation(Vec3::new(3.0, 0.0, -3.0)),
        &[],
        24.0,
        GridMode::MediumPlate,
    );
    // Origin lands at (+10, 0, -10) -> walls sit on [0, 20] x [-20, 0] (inside a grid square).
    assert_eq!(Vec3::from(pos_1x1.transform.translation), Vec3::new(10.0, 0.0, -10.0));

    // 1x2 brick: studs/tubes at (x = +/-10, z = 0), walls at [-20, 20] x [-10, 10].
    let brick_1x2 = PartConnectivity::new(
        PartId::from("3004.dat"),
        vec![
            Connector::stud(Vec3::new(-10.0, 0.0, 0.0), Mat3A::IDENTITY),
            Connector::stud(Vec3::new(10.0, 0.0, 0.0), Mat3A::IDENTITY),
            Connector::tube(Vec3::new(-10.0, 24.0, 0.0), Mat3A::IDENTITY),
            Connector::tube(Vec3::new(10.0, 24.0, 0.0), Mat3A::IDENTITY),
        ],
        ConnectivitySource::Inferred,
    );
    // At 0° rotation: even in X (tx = 0), odd in Z (tz = +10) -> [ -20..20 ] x [ 0..20 ].
    let pos_1x2_0 = SnapSolver::solve(
        &brick_1x2,
        Affine3A::from_translation(Vec3::new(3.0, 0.0, 3.0)),
        &[],
        24.0,
        GridMode::MediumPlate,
    );
    assert_eq!(Vec3::from(pos_1x2_0.transform.translation), Vec3::new(0.0, 0.0, 10.0));

    // At 90° rotation around Y: odd in X (tx = +10), even in Z (tz = 0) -> [ 0..20 ] x [ -20..20 ].
    let rot90 = Affine3A::from_rotation_y(std::f32::consts::FRAC_PI_2);
    let pos_1x2_90 = SnapSolver::solve(
        &brick_1x2,
        Affine3A::from_translation(Vec3::new(3.0, 0.0, 3.0)) * rot90,
        &[],
        24.0,
        GridMode::MediumPlate,
    );
    let t90 = Vec3::from(pos_1x2_90.transform.translation);
    assert!((t90.x - 10.0).abs() < 1e-4, "expected x=10, got {t90:?}");
    assert!(t90.z.abs() < 1e-4, "expected z=0, got {t90:?}");

    // 1x2 jumper plate: top stud at (0, 0, 0) (half-stud offset), bottom tubes at (+/-10, 8, 0).
    // Must anchor via bottom tubes so its 2x1 body sits in grid squares, not half-offset.
    let jumper_1x2 = PartConnectivity::new(
        PartId::from("3794.dat"),
        vec![
            Connector::stud(Vec3::new(0.0, 0.0, 0.0), Mat3A::IDENTITY),
            Connector::tube(Vec3::new(-10.0, 8.0, 0.0), Mat3A::IDENTITY),
            Connector::tube(Vec3::new(10.0, 8.0, 0.0), Mat3A::IDENTITY),
        ],
        ConnectivitySource::Inferred,
    );
    let pos_jumper = SnapSolver::solve(
        &jumper_1x2,
        Affine3A::from_translation(Vec3::new(3.0, 0.0, 3.0)),
        &[],
        24.0,
        GridMode::MediumPlate,
    );
    assert_eq!(Vec3::from(pos_jumper.transform.translation), Vec3::new(0.0, 0.0, 10.0));

    // 1x1 SNOT brick with side stud listed first: must ignore horizontal side stud and anchor via
    // vertical bottom tube.
    let snot_1x1 = PartConnectivity::new(
        PartId::from("87087.dat"),
        vec![
            Connector::stud(
                Vec3::new(0.0, 12.0, -10.0),
                Mat3A::from_rotation_x(std::f32::consts::FRAC_PI_2),
            ),
            Connector::tube(Vec3::new(0.0, 24.0, 0.0), Mat3A::IDENTITY),
        ],
        ConnectivitySource::Inferred,
    );
    let pos_snot = SnapSolver::solve(
        &snot_1x1,
        Affine3A::from_translation(Vec3::new(3.0, 0.0, 3.0)),
        &[],
        24.0,
        GridMode::MediumPlate,
    );
    assert_eq!(Vec3::from(pos_snot.transform.translation), Vec3::new(10.0, 0.0, 10.0));
}
