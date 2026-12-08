//! Geometry-inference fallback for parts without LDCad shadow metadata (issue #22, D5).
//!
//! - Top/side studs are inferred from references to official LDraw `stud*.dat` primitives.
//! - Bottom tube/stud receptors are inferred from the part's bottom bounding footprint on the
//!   20 LDU stud grid.

use crate::connector::{ConnectivitySource, Connector, PartConnectivity};
use quickbrick_core::{Affine3A, LDU_PER_PLATE, LDU_PER_STUD, Mat3A, PartId, Vec3};
use std::collections::HashSet;

/// Infer system stud and bottom tube-receptor connectivity from a part's sub-file references
/// and axis-aligned bounding box `(min, max)` in part-local LDU coordinates.
pub fn infer_connectivity(
    part: PartId,
    subfile_refs: &[(PartId, Affine3A)],
    bounds: Option<(Vec3, Vec3)>,
) -> PartConnectivity {
    let mut connectors = Vec::new();

    // 1. Infer male studs from `stud*.dat` primitive references. The references are collected
    // recursively, so a stud primitive nested in another (`stud.dat` inside the Scala
    // `stud5.dat`, `studh.dat` inside `studhl.dat`) appears after its parent at the same origin.
    // Count each stud position once, at the first (outermost) reference.
    let mut seen = HashSet::new();
    for (sub_part, transform) in subfile_refs {
        if is_stud_primitive(sub_part.as_str()) {
            let pos = transform.transform_point3(Vec3::ZERO);
            if seen.insert(position_key(pos)) {
                connectors.push(Connector::stud(pos, transform.matrix3));
            }
        }
    }

    // 2. Infer female bottom tube/stud receptors on the 20 LDU stud grid from the bottom footprint.
    if let Some((min, max)) = bounds {
        let width_x = max.x - min.x;
        let depth_z = max.z - min.z;
        let height_y = max.y - min.y;

        let stud_step = LDU_PER_STUD as f32;
        let min_plate_height = (LDU_PER_PLATE as f32) - 0.5;

        let count_x = (width_x / stud_step).round() as i32;
        let count_z = (depth_z / stud_step).round() as i32;

        if count_x >= 1
            && count_z >= 1
            && height_y >= min_plate_height
            && (width_x - (count_x as f32 * stud_step)).abs() <= 2.5
            && (depth_z - (count_z as f32 * stud_step)).abs() <= 2.5
        {
            let bottom_y = max.y;
            for iz in 0..count_z {
                for ix in 0..count_x {
                    let x = min.x + (stud_step * 0.5) + (ix as f32) * stud_step;
                    let z = min.z + (stud_step * 0.5) + (iz as f32) * stud_step;
                    connectors.push(Connector::tube(Vec3::new(x, bottom_y, z), Mat3A::IDENTITY));
                }
            }
        }
    }

    PartConnectivity::new(part, connectors, ConnectivitySource::Inferred)
}

/// Returns `true` if `part_name` refers to an LDraw primitive that marks one male system stud
/// (`stud.dat`, `stud2.dat`, truncated and Scala studs, ...). Underside posts and tubes
/// (`stud3*`, `stud4*`, ...) and Duplo/Quatro studs are excluded. The name table lives in
/// [`quickbrick_core::stud`], shared with stud LOD in `quickbrick-ldraw`.
pub fn is_stud_primitive(part_name: &str) -> bool {
    quickbrick_core::is_male_system_stud(part_name)
}

/// Key for "same stud position": part-local LDU rounded to 1/4 LDU.
fn position_key(p: Vec3) -> [i32; 3] {
    let q = |v: f32| (v * 4.0).round() as i32;
    [q(p.x), q(p.y), q(p.z)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(name: &str, x: f32, z: f32) -> (PartId, Affine3A) {
        (PartId::from(name), Affine3A::from_translation(Vec3::new(x, 0.0, z)))
    }

    #[test]
    fn counts_male_stud_references_and_skips_underside_tubes() {
        let refs = [
            at("stud.dat", -10.0, 0.0),
            at("stud.dat", 10.0, 0.0),
            at("stud5.dat", 30.0, 0.0),
            at("stud13.dat", 50.0, 0.0),
            at("stud4.dat", 0.0, 0.0),
            at("stud3.dat", 20.0, 0.0),
            at("4-4cyli.dat", 40.0, 0.0),
        ];
        let conn = infer_connectivity(PartId::from("x.dat"), &refs, None);
        assert_eq!(conn.studs().count(), 4);
        assert_eq!(conn.tubes().count(), 0);
    }

    #[test]
    fn nested_stud_primitive_is_counted_once() {
        // Flattening lists `stud5.dat` and then the `stud.dat` it references, at the same spot;
        // likewise `studhl.dat` -> `studh.dat` (mirrored).
        let mirror =
            Affine3A::from_translation(Vec3::new(20.0, 0.0, 0.0)) * Affine3A::from_scale(Vec3::new(-1.0, 1.0, 1.0));
        let refs = [
            at("stud5.dat", 0.0, 0.0),
            at("stud.dat", 0.0, 0.0),
            at("studhl.dat", 20.0, 0.0),
            (PartId::from("studh.dat"), mirror),
            at("stud.dat", 40.0, 0.0),
        ];
        let conn = infer_connectivity(PartId::from("x.dat"), &refs, None);
        let xs: Vec<f32> = conn.studs().map(|c| c.position.x).collect();
        assert_eq!(xs, vec![0.0, 20.0, 40.0]);
    }

    #[test]
    fn synthetic_2x2_brick_yields_four_studs_and_one_tube_grid() {
        let refs = [
            at("stud.dat", -10.0, -10.0),
            at("stud.dat", 10.0, -10.0),
            at("stud.dat", -10.0, 10.0),
            at("stud.dat", 10.0, 10.0),
            at("stud4.dat", 0.0, 0.0),
        ];
        let bounds = Some((Vec3::new(-20.0, -4.0, -20.0), Vec3::new(20.0, 24.0, 20.0)));
        let conn = infer_connectivity(PartId::from("3003.dat"), &refs, bounds);
        assert_eq!(conn.studs().count(), 4);
        assert_eq!(conn.tubes().count(), 4);
    }
}
