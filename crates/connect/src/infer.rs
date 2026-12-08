//! Geometry-inference fallback for parts without LDCad shadow metadata (issue #22, D5).
//!
//! - Top/side studs are inferred from references to official LDraw `stud*.dat` primitives.
//! - Bottom tube/stud receptors are inferred from the part's bottom bounding footprint on the
//!   20 LDU stud grid.

use crate::connector::{ConnectivitySource, Connector, PartConnectivity};
use quickbrick_core::{Affine3A, LDU_PER_PLATE, LDU_PER_STUD, Mat3A, PartId, Vec3};

/// Infer system stud and bottom tube-receptor connectivity from a part's sub-file references
/// and axis-aligned bounding box `(min, max)` in part-local LDU coordinates.
pub fn infer_connectivity(
    part: PartId,
    subfile_refs: &[(PartId, Affine3A)],
    bounds: Option<(Vec3, Vec3)>,
) -> PartConnectivity {
    let mut connectors = Vec::new();

    // 1. Infer male studs from `stud*.dat` primitive references.
    for (sub_part, transform) in subfile_refs {
        if is_stud_primitive(sub_part.as_str()) {
            let pos = transform.transform_point3(Vec3::ZERO);
            connectors.push(Connector::stud(pos, transform.matrix3));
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

/// Returns `true` if `part_name` refers to a standard male system LDraw stud primitive
/// (`stud.dat`, `stud2.dat`, `stud6.dat`, etc.), excluding underside tubes/posts (`stud3*`,
/// `stud4*`, `stud2s*`, `stud16*`, `stud18*`, `stud21*`, `stud22*`, `stud23*`) and non-system
/// Duplo/Quatro/Scala primitives.
pub fn is_stud_primitive(part_name: &str) -> bool {
    let norm = part_name.trim().replace('\\', "/").to_ascii_lowercase();
    let base = norm.rsplit('/').next().unwrap_or(&norm);
    let Some(stem) = base.strip_suffix(".dat") else {
        return false;
    };
    matches!(
        stem,
        "stud"
            | "studa"
            | "stud-logo"
            | "stud-logo2"
            | "stud-logo3"
            | "stud-logo4"
            | "stud-logo5"
            | "stud2"
            | "stud2a"
            | "stud2-logo"
            | "stud2-logo2"
            | "stud2-logo3"
            | "stud2-logo4"
            | "stud2-logo5"
            | "stud6"
            | "stud6a"
            | "stud9"
            | "stud10"
            | "stud13"
            | "stud15"
            | "stud17"
            | "stud17a"
            | "stud26"
            | "studel"
            | "studh"
            | "studhl"
            | "studhr"
            | "studp01"
            | "studx"
            | "studxa"
    )
}
