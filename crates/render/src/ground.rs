//! Ground grid and baseplate toggle following the model and the 20 LDU stud grid (issue #17).

use crate::lines::EdgeVertex;
use crate::pipeline::{GpuMesh, RenderInstance};
use quickbrick_core::{Affine3A, ColorId, LDU_PER_STUD, Vec3};

/// Ground plane display mode in the 3D viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GroundMode {
    Hidden,
    #[default]
    Grid,
    Baseplate,
}

/// Configuration for the ground grid / baseplate plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroundConfig {
    pub mode: GroundMode,
    /// Half-extent of the grid/baseplate in studs (default 16 -> 32x32 stud footprint).
    pub half_studs: i32,
    /// Major grid line interval in studs (default 4).
    pub major_every: i32,
    /// Vertical Y coordinate in LDU (follows the bottom of the model; default `24.0`).
    pub y_level: f32,
}

/// Default minimum half-extent of the ground grid in studs (32×32 stud footprint).
const DEFAULT_HALF_STUDS: i32 = 16;
/// Extra studs of margin drawn past the model's X/Z footprint on each side.
const OVERFLOW_STUDS: i32 = 6;
/// Upper bound on ground half-extent in studs (512×512) to keep line buffers bounded.
const MAX_HALF_STUDS: i32 = 256;

impl Default for GroundConfig {
    fn default() -> Self {
        Self {
            mode: GroundMode::Grid,
            half_studs: DEFAULT_HALF_STUDS,
            major_every: 4,
            y_level: 24.0,
        }
    }
}

impl GroundConfig {
    /// Load-time fit: set `y_level` flush under a model's axis-aligned bounding box `(min, max)`
    /// and size `half_studs` to its X/Z footprint (shrinking too). `None` restores the defaults.
    ///
    /// Call this only when a model is loaded or replaced; edits use [`Self::grow_to_fit`], so the
    /// ghost placement plane does not jump while the user builds.
    pub fn follow_model_bounds(&mut self, bounds: Option<(Vec3, Vec3)>) {
        let Some((_, max)) = bounds else {
            self.half_studs = DEFAULT_HALF_STUDS;
            self.y_level = 24.0;
            return;
        };
        self.y_level = max.y;
        self.half_studs = self.fit_half_studs(bounds);
    }

    /// Edit-time fit: grow `half_studs` to cover the model's X/Z footprint. Never shrinks the
    /// grid and never moves `y_level`.
    pub fn grow_to_fit(&mut self, bounds: Option<(Vec3, Vec3)>) {
        self.half_studs = self.half_studs.max(self.fit_half_studs(bounds));
    }

    /// Half-extent in studs covering `bounds`' X/Z footprint plus overflow margin, rounded up to
    /// a major line and clamped to `[DEFAULT_HALF_STUDS, MAX_HALF_STUDS]`.
    fn fit_half_studs(&self, bounds: Option<(Vec3, Vec3)>) -> i32 {
        let Some((min, max)) = bounds else {
            return DEFAULT_HALF_STUDS;
        };
        let step = LDU_PER_STUD as f32;
        let half_x = (((max.x - min.x).max(0.0) * 0.5) / step).ceil() as i32;
        let half_z = (((max.z - min.z).max(0.0) * 0.5) / step).ceil() as i32;
        let major = self.major_every.max(1);
        // Clamp before rounding: infinite bounds cast to `i32::MAX`, and `raw + major - 1` would
        // overflow. NaN extents cast to 0 and fall back to the default minimum.
        let raw = half_x.max(half_z).saturating_add(OVERFLOW_STUDS).min(MAX_HALF_STUDS);
        let rounded = ((raw + major - 1) / major) * major;
        rounded.clamp(DEFAULT_HALF_STUDS, MAX_HALF_STUDS)
    }
}

/// Snap an `(x, z)` center point to the 20 LDU stud grid.
pub fn snap_center_to_stud_grid(center_x: f32, center_z: f32) -> (f32, f32) {
    let step = LDU_PER_STUD as f32;
    ((center_x / step).round() * step, (center_z / step).round() * step)
}

/// Generate [`EdgeVertex`] pairs for a stud-aligned ground grid following `(center_x, center_z)`.
pub fn build_ground_grid_vertices(config: &GroundConfig, center_x: f32, center_z: f32) -> Vec<EdgeVertex> {
    if config.mode != GroundMode::Grid {
        return Vec::new();
    }

    let (cx, cz) = snap_center_to_stud_grid(center_x, center_z);
    let step = LDU_PER_STUD as f32;
    let half = config.half_studs.max(1);
    let major = config.major_every.max(1);
    let extent = (half as f32) * step;
    let y = config.y_level;

    let minor_color = [0.35, 0.38, 0.42, 0.45];
    let major_color = [0.55, 0.58, 0.65, 0.70];
    let axis_x_color = [0.75, 0.25, 0.25, 0.85];
    let axis_z_color = [0.25, 0.45, 0.85, 0.85];

    let line_count = ((2 * half + 1) * 2) as usize;
    let mut verts = Vec::with_capacity(line_count * 2);

    // Stud index of the snapped centre, so major lines fall on world multiples of `major` studs
    // whatever the model's position.
    let cx_studs = (cx / step).round() as i32;
    let cz_studs = (cz / step).round() as i32;
    let is_major = |stud: i32| stud.rem_euclid(major) == 0;

    for i in -half..=half {
        let offset = (i as f32) * step;

        // Line parallel to Z (constant X = cx + offset)
        let col_z = if (cx + offset).abs() < 0.01 {
            axis_z_color
        } else if is_major(cx_studs + i) {
            major_color
        } else {
            minor_color
        };
        verts.push(EdgeVertex {
            position: [cx + offset, y, cz - extent],
            color: col_z,
        });
        verts.push(EdgeVertex {
            position: [cx + offset, y, cz + extent],
            color: col_z,
        });

        // Line parallel to X (constant Z = cz + offset)
        let col_x = if (cz + offset).abs() < 0.01 {
            axis_x_color
        } else if is_major(cz_studs + i) {
            major_color
        } else {
            minor_color
        };
        verts.push(EdgeVertex {
            position: [cx - extent, y, cz + offset],
            color: col_x,
        });
        verts.push(EdgeVertex {
            position: [cx + extent, y, cz + offset],
            color: col_x,
        });
    }

    verts
}

/// Build a thin baseplate slab mesh + render instance positioned under `config.y_level`.
pub fn build_baseplate(
    device: &wgpu::Device,
    config: &GroundConfig,
    center_x: f32,
    center_z: f32,
    mesh_id: usize,
) -> (GpuMesh, RenderInstance) {
    let (cx, cz) = snap_center_to_stud_grid(center_x, center_z);
    let extent = (config.half_studs.max(1) as f32) * (LDU_PER_STUD as f32);
    let mesh = GpuMesh::from_box(
        device,
        "quickbrick-baseplate",
        Vec3::new(-extent, 0.0, -extent),
        Vec3::new(extent, 4.0, extent),
    );
    let instance = RenderInstance {
        mesh_id,
        color_id: ColorId(2), // Classic Green baseplate
        rgba: [0.14, 0.47, 0.25, 1.0],
        transform: Affine3A::from_translation(Vec3::new(cx, config.y_level, cz)),
    };
    (mesh, instance)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ground_grid_follows_model_bounds_and_stud_grid() {
        let mut cfg = GroundConfig {
            mode: GroundMode::Grid,
            half_studs: 4,
            major_every: 2,
            y_level: 0.0,
        };
        cfg.follow_model_bounds(Some((Vec3::new(-40.0, -24.0, -20.0), Vec3::new(40.0, 24.0, 20.0))));
        assert_eq!(cfg.y_level, 24.0);
        // Small model keeps the default 16-stud minimum half-extent.
        assert_eq!(cfg.half_studs, DEFAULT_HALF_STUDS);

        // Large 80x60 stud model expands half_studs past 40 studs with overflow.
        cfg.follow_model_bounds(Some((Vec3::new(-800.0, -240.0, -600.0), Vec3::new(800.0, 24.0, 600.0))));
        assert!(cfg.half_studs >= 40 + OVERFLOW_STUDS);
        assert_eq!(cfg.half_studs % cfg.major_every, 0);

        // Edits grow the grid but never move the placement plane, even when the model's top
        // moves (here: lowered to y = -96), and never shrink the grid.
        let grown = cfg.half_studs;
        cfg.grow_to_fit(Some((Vec3::new(-40.0, -96.0, -20.0), Vec3::new(40.0, -48.0, 20.0))));
        assert_eq!(cfg.y_level, 24.0);
        assert_eq!(cfg.half_studs, grown, "grow_to_fit never shrinks");
        cfg.grow_to_fit(Some((Vec3::new(-2000.0, -96.0, -20.0), Vec3::new(2000.0, 124.0, 20.0))));
        assert_eq!(cfg.y_level, 24.0);
        assert!(cfg.half_studs >= 100 + OVERFLOW_STUDS);

        // Non-finite bounds neither overflow nor move the height on an edit.
        let mut odd = GroundConfig::default();
        odd.grow_to_fit(Some((Vec3::splat(f32::NEG_INFINITY), Vec3::splat(f32::INFINITY))));
        assert_eq!(odd.half_studs, MAX_HALF_STUDS);
        assert_eq!(odd.y_level, 24.0);
        let mut odd = GroundConfig::default();
        odd.follow_model_bounds(Some((Vec3::splat(f32::NEG_INFINITY), Vec3::splat(f32::INFINITY))));
        assert_eq!(odd.half_studs, MAX_HALF_STUDS);
        let mut odd = GroundConfig::default();
        odd.grow_to_fit(Some((Vec3::splat(f32::NAN), Vec3::splat(f32::NAN))));
        assert_eq!(odd.half_studs, DEFAULT_HALF_STUDS);
        odd.follow_model_bounds(Some((Vec3::new(f32::NAN, 0.0, 0.0), Vec3::new(10.0, 24.0, f32::NAN))));
        assert_eq!(odd.half_studs, DEFAULT_HALF_STUDS);

        // Explicit small half_studs for exact vertex-count verification.
        cfg.half_studs = 4;

        // Center (13, -27) snaps to (20, -20) on the 20 LDU stud grid.
        let verts = build_ground_grid_vertices(&cfg, 13.0, -27.0);
        // 9 lines along X + 9 lines along Z = 18 lines = 36 vertices.
        assert_eq!(verts.len(), 36);
        assert!(verts.iter().all(|v| v.position[1] == 24.0));
        // All X and Z coordinates must be exact multiples of 20 LDU.
        assert!(
            verts
                .iter()
                .all(|v| (v.position[0] % 20.0).abs() < 1e-4 && (v.position[2] % 20.0).abs() < 1e-4)
        );

        // Major lines sit on world multiples of `major_every` studs (40 LDU here), not on lines
        // counted from the snapped model centre (20, -20).
        let major_color = [0.55, 0.58, 0.65, 0.70];
        for v in verts.chunks(2) {
            let (a, b) = (v[0].position, v[1].position);
            // Lines parallel to Z have constant X; lines parallel to X have constant Z.
            let coord = if a[0] == b[0] { a[0] } else { a[2] };
            if coord.abs() < 0.01 {
                continue; // axis line
            }
            let on_major = (coord / 40.0).fract().abs() < 1e-4;
            assert_eq!(v[0].color == major_color, on_major, "line at {coord}");
        }

        // Hidden mode emits 0 vertices.
        cfg.mode = GroundMode::Hidden;
        assert!(build_ground_grid_vertices(&cfg, 0.0, 0.0).is_empty());
    }
}
