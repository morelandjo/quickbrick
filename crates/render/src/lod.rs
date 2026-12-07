//! Stud Level-of-Detail (LOD) selection based on projected screen-space pixel size (issue #19).

use crate::camera::{Camera, Projection};
use quickbrick_core::Vec3;

/// Standard LEGO stud outer diameter in LDraw units (12 LDU = 2 × 6 LDU radius).
pub const STUD_DIAMETER_LDU: f32 = 12.0;

/// Detail level for rendering studs on a part instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudLodLevel {
    /// Full cylinder + top cap geometry (close-up).
    Full,
    /// Low-poly simplified stand-in (mid-distance).
    Simplified,
    /// Stud geometry omitted (far away, sub-pixel).
    Omitted,
}

/// Projected-pixel thresholds controlling stud LOD transitions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StudLodConfig {
    /// Below this projected stud diameter (in pixels), swap from `Full` to `Simplified`.
    pub simplified_px: f32,
    /// Below this projected stud diameter (in pixels), omit stud geometry entirely.
    pub omit_px: f32,
}

impl Default for StudLodConfig {
    fn default() -> Self {
        Self {
            simplified_px: 8.0,
            omit_px: 2.5,
        }
    }
}

/// Estimate the screen-space diameter (in pixels) of a 12 LDU stud at `world_pos`.
pub fn projected_stud_pixels(camera: &Camera, world_pos: Vec3, viewport_height_px: f32) -> f32 {
    let vp_h = viewport_height_px.max(1.0);
    match camera.projection {
        Projection::Perspective { fov_y_radians } => {
            let dist = camera.eye().distance(world_pos).max(1.0);
            let world_height_at_dist = 2.0 * dist * (fov_y_radians * 0.5).tan();
            (STUD_DIAMETER_LDU / world_height_at_dist.max(1e-4)) * vp_h
        }
        Projection::Orthographic { half_height } => {
            let world_height = (2.0 * half_height).max(1e-4);
            (STUD_DIAMETER_LDU / world_height) * vp_h
        }
    }
}

/// Choose the [`StudLodLevel`] for a part centered at `world_pos`.
pub fn select_stud_lod(
    camera: &Camera,
    world_pos: Vec3,
    viewport_height_px: f32,
    config: &StudLodConfig,
) -> StudLodLevel {
    let px = projected_stud_pixels(camera, world_pos, viewport_height_px);
    if px < config.omit_px {
        StudLodLevel::Omitted
    } else if px < config.simplified_px {
        StudLodLevel::Simplified
    } else {
        StudLodLevel::Full
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stud_lod_transitions_with_distance_for_perspective_and_ortho() {
        let cfg = StudLodConfig::default();
        let mut cam = Camera {
            target: Vec3::ZERO,
            distance: 150.0,
            ..Camera::default()
        };

        // Close up (distance 150 LDU at 800 px height): ~77 px stud -> Full
        assert_eq!(select_stud_lod(&cam, Vec3::ZERO, 800.0, &cfg), StudLodLevel::Full);

        // Mid distance (distance 2,000 LDU): ~5.8 px stud -> Simplified
        cam.distance = 2_000.0;
        assert_eq!(select_stud_lod(&cam, Vec3::ZERO, 800.0, &cfg), StudLodLevel::Simplified);

        // Far away (distance 8,000 LDU): ~1.4 px stud -> Omitted
        cam.distance = 8_000.0;
        assert_eq!(select_stud_lod(&cam, Vec3::ZERO, 800.0, &cfg), StudLodLevel::Omitted);

        // Orthographic zoomed far out -> Omitted
        cam.projection = Projection::Orthographic { half_height: 3000.0 };
        assert_eq!(select_stud_lod(&cam, Vec3::ZERO, 800.0, &cfg), StudLodLevel::Omitted);
    }
}
