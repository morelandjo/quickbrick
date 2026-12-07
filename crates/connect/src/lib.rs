//! Connectivity, snapping and collision for bricks on the stud grid.
//!
//! Layer 1. Depends only on `quickbrick-core`; it must not depend on `quickbrick-ldraw`.

pub mod collision;
pub mod connector;
pub mod infer;
pub mod inherit;
pub mod overrides;
pub mod pick;
pub mod shadow;
pub mod snap;

pub use collision::{CollisionWorld, DEFAULT_INWARD_TOLERANCE, Obb, body_bounds};
pub use connector::{ConnectivitySource, Connector, ConnectorKind, Gender, PartConnectivity};
pub use infer::{infer_connectivity, is_stud_primitive};
pub use inherit::{MemorySnapResolver, SnapResolver, collect_shadow_connectivity};
pub use overrides::{ConnectivityOverrides, OverrideMode, OverrideParseError, PartOverride};
pub use pick::{PickHit, PickTarget, Ray, pick_ray, ray_intersect_obb, ray_intersect_triangle};
pub use shadow::parse_shadow_connectivity;
pub use snap::{GridMode, SnapResult, SnapSolver, WorldConnector, world_connectors};

use quickbrick_core::{Affine3A, PartId, StudPos, Vec3};
use std::collections::HashSet;

/// Resolve connectivity for a part using the D5 priority order:
/// 1. LDCad shadow metadata: the part's own shadow metas plus everything inherited through its
///    type-1 references and `SNAP_INCL`, read through `snap` (see [`collect_shadow_connectivity`])
/// 2. Geometry inference fallback (`stud*.dat` primitives + bottom footprint), when no shadow
///    data is found or no resolver is given
/// 3. Optional QuickBrick overrides (`replace` or `append`)
pub fn resolve_connectivity(
    part: PartId,
    snap: Option<&dyn SnapResolver>,
    subfile_refs: &[(PartId, Affine3A)],
    bounds: Option<(Vec3, Vec3)>,
    overrides: Option<&ConnectivityOverrides>,
) -> PartConnectivity {
    let base = snap
        .and_then(|resolver| collect_shadow_connectivity(part.clone(), resolver))
        .unwrap_or_else(|| infer_connectivity(part, subfile_refs, bounds));

    match overrides {
        Some(ov) => ov.apply(base),
        None => base,
    }
}

/// Sparse occupancy grid: which stud cells are taken by a part.
#[derive(Debug, Default)]
pub struct Occupancy {
    cells: HashSet<StudPos>,
}

impl Occupancy {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_free(&self, pos: StudPos) -> bool {
        !self.cells.contains(&pos)
    }

    /// Mark a cell as occupied. Returns `false` if it already was.
    pub fn occupy(&mut self, pos: StudPos) -> bool {
        self.cells.insert(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occupy_blocks_cell() {
        let mut grid = Occupancy::new();
        let p = StudPos::new(1, 2, 0);
        assert!(grid.is_free(p));
        assert!(grid.occupy(p));
        assert!(!grid.is_free(p));
        assert!(!grid.occupy(p));
    }

    #[test]
    fn parses_ldcad_shadow_meta_with_grids_and_technic() {
        let shadow = "\
0 Brick 2 x 4 Shadow
0 !LDCAD SNAP_CYL [gender=M] [caps=one] [secs=R 6 4] [pos=0 0 0] [grid=C 4 C 2 20 20] [id=top_studs]
0 !LDCAD SNAP_CYL [gender=F] [caps=one] [secs=R 6 4] [pos=0 24 0] [grid=C 4 C 2 20 20] [id=bottom_tubes]
0 !LDCAD SNAP_CYL [gender=F] [secs=A 6 20] [pos=0 12 0] [id=axle_hole]
0 !LDCAD SNAP_CLP [gender=F] [pos=20 12 0] [radius=4] [length=8]
";
        let conn = parse_shadow_connectivity(PartId::from("3001.dat"), shadow).unwrap();
        assert_eq!(conn.source, ConnectivitySource::Shadow);
        assert_eq!(conn.studs().count(), 8);
        assert_eq!(conn.tubes().count(), 8);
        assert!(conn.connectors.iter().any(|c| c.kind == ConnectorKind::AxleHole));
        assert!(conn.connectors.iter().any(|c| c.kind == ConnectorKind::Clip));

        // Verify centered 4x2 grid spans X: -30, -10, 10, 30 and Z: -10, 10.
        let stud_xs: Vec<f32> = conn.studs().map(|s| s.position.x).collect();
        assert!(stud_xs.contains(&-30.0));
        assert!(stud_xs.contains(&30.0));
    }

    #[test]
    fn infers_studs_and_tubes_for_brick_plate_tile_and_slope() {
        // 1. 2x4 Brick: 8 studs on top, 8 tube receptors on bottom (y = 24).
        let brick_studs: Vec<(PartId, Affine3A)> = [-30.0, -10.0, 10.0, 30.0]
            .into_iter()
            .flat_map(|x| {
                [-10.0, 10.0].into_iter().map(move |z| {
                    (
                        PartId::from("stud.dat"),
                        Affine3A::from_translation(Vec3::new(x, 0.0, z)),
                    )
                })
            })
            .collect();
        let brick = infer_connectivity(
            PartId::from("3001.dat"),
            &brick_studs,
            Some((Vec3::new(-40.0, -4.0, -20.0), Vec3::new(40.0, 24.0, 20.0))),
        );
        assert_eq!(brick.source, ConnectivitySource::Inferred);
        assert_eq!(brick.studs().count(), 8);
        assert_eq!(brick.tubes().count(), 8);
        assert!(brick.tubes().all(|t| t.position.y == 24.0));

        // 2. 2x2 Plate: 4 studs on top, 4 tube receptors on bottom (y = 8).
        let plate_studs: Vec<(PartId, Affine3A)> = [-10.0, 10.0]
            .into_iter()
            .flat_map(|x| {
                [-10.0, 10.0].into_iter().map(move |z| {
                    (
                        PartId::from("stud.dat"),
                        Affine3A::from_translation(Vec3::new(x, 0.0, z)),
                    )
                })
            })
            .collect();
        let plate = infer_connectivity(
            PartId::from("3022.dat"),
            &plate_studs,
            Some((Vec3::new(-20.0, -4.0, -20.0), Vec3::new(20.0, 8.0, 20.0))),
        );
        assert_eq!(plate.studs().count(), 4);
        assert_eq!(plate.tubes().count(), 4);
        assert!(plate.tubes().all(|t| t.position.y == 8.0));

        // 3. 1x4 Tile: 0 studs on top, 4 tube receptors on bottom (y = 8).
        let tile = infer_connectivity(
            PartId::from("2431.dat"),
            &[],
            Some((Vec3::new(-40.0, 0.0, -10.0), Vec3::new(40.0, 8.0, 10.0))),
        );
        assert_eq!(tile.studs().count(), 0);
        assert_eq!(tile.tubes().count(), 4);

        // 4. 2x2 45-degree Slope: 2 studs on back row, 4 tube receptors on bottom (y = 24).
        let slope_studs = vec![
            (
                PartId::from("stud.dat"),
                Affine3A::from_translation(Vec3::new(-10.0, 0.0, -10.0)),
            ),
            (
                PartId::from("stud.dat"),
                Affine3A::from_translation(Vec3::new(10.0, 0.0, -10.0)),
            ),
        ];
        let slope = infer_connectivity(
            PartId::from("3039.dat"),
            &slope_studs,
            Some((Vec3::new(-20.0, -4.0, -20.0), Vec3::new(20.0, 24.0, 20.0))),
        );
        assert_eq!(slope.studs().count(), 2);
        assert_eq!(slope.tubes().count(), 4);
    }

    #[test]
    fn resolve_prefers_inherited_shadow_and_falls_back_to_inference() {
        let resolver = MemorySnapResolver::new()
            .with_ldraw("9998.dat", "1 16 0 0 0 1 0 0 0 1 0 0 0 1 stud.dat\n")
            .with_shadow("stud.dat", "0 !LDCAD SNAP_CYL [gender=M] [secs=R 6 4]\n");
        let bounds = Some((Vec3::new(-10.0, -4.0, -10.0), Vec3::new(10.0, 8.0, 10.0)));
        let refs = [(PartId::from("stud.dat"), Affine3A::IDENTITY)];

        let shadow = resolve_connectivity(PartId::from("9998.dat"), Some(&resolver), &refs, bounds, None);
        assert_eq!(shadow.source, ConnectivitySource::Shadow);
        assert_eq!(shadow.studs().count(), 1);

        let inferred = resolve_connectivity(PartId::from("other.dat"), Some(&resolver), &refs, bounds, None);
        assert_eq!(inferred.source, ConnectivitySource::Inferred);
        assert_eq!(inferred.tubes().count(), 1);
    }

    #[test]
    fn overrides_replace_or_append_connectivity() {
        let ov_text = "\
# Custom overrides
part 3001.dat replace
  stud 0 0 0
  tube 0 24 0

part 2431.dat append
  stud 0 0 0
";
        let overrides = ConnectivityOverrides::parse(ov_text).unwrap();

        let replaced = resolve_connectivity(
            PartId::from("3001.dat"),
            None,
            &[],
            Some((Vec3::new(-40.0, -4.0, -20.0), Vec3::new(40.0, 24.0, 20.0))),
            Some(&overrides),
        );
        assert_eq!(replaced.source, ConnectivitySource::Override);
        assert_eq!(replaced.studs().count(), 1);
        assert_eq!(replaced.tubes().count(), 1);

        let appended = resolve_connectivity(
            PartId::from("2431.dat"),
            None,
            &[],
            Some((Vec3::new(-40.0, 0.0, -10.0), Vec3::new(40.0, 8.0, 10.0))),
            Some(&overrides),
        );
        assert_eq!(appended.source, ConnectivitySource::Override);
        assert_eq!(appended.studs().count(), 1);
        assert_eq!(appended.tubes().count(), 4);
    }
}
