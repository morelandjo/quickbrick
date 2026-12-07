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

/// Fractional margin a pixel size must cross a threshold by before the LOD tier changes.
pub const STUD_LOD_HYSTERESIS: f32 = 0.10;

/// Like [`select_stud_lod`], but sticky around the thresholds. `previous` is the level chosen
/// last frame; a tier change requires the projected size to cross the threshold by
/// [`STUD_LOD_HYSTERESIS`] (10%) so studs do not flicker at a boundary.
pub fn select_stud_lod_with_hysteresis(
    camera: &Camera,
    world_pos: Vec3,
    viewport_height_px: f32,
    config: &StudLodConfig,
    previous: StudLodLevel,
) -> StudLodLevel {
    let px = projected_stud_pixels(camera, world_pos, viewport_height_px);
    stud_lod_for_pixels_with_hysteresis(px, config, previous)
}

/// Pixel-size core of [`select_stud_lod_with_hysteresis`].
pub fn stud_lod_for_pixels_with_hysteresis(px: f32, config: &StudLodConfig, previous: StudLodLevel) -> StudLodLevel {
    let lo = 1.0 - STUD_LOD_HYSTERESIS;
    let hi = 1.0 + STUD_LOD_HYSTERESIS;
    // Effective thresholds depend on which side we were on.
    let omit = match previous {
        StudLodLevel::Omitted => config.omit_px * hi,
        _ => config.omit_px * lo,
    };
    let simplified = match previous {
        StudLodLevel::Full => config.simplified_px * lo,
        _ => config.simplified_px * hi,
    };
    if px < omit {
        StudLodLevel::Omitted
    } else if px < simplified {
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

    #[test]
    fn hysteresis_holds_tier_inside_margin_and_switches_past_it() {
        use StudLodLevel::*;
        let cfg = StudLodConfig::default(); // 8.0 / 2.5
        let f = stud_lod_for_pixels_with_hysteresis;
        // Full -> Simplified only below 7.2 px.
        assert_eq!(f(7.9, &cfg, Full), Full);
        assert_eq!(f(7.3, &cfg, Full), Full);
        assert_eq!(f(7.1, &cfg, Full), Simplified);
        // Simplified -> Full only above 8.8 px.
        assert_eq!(f(8.3, &cfg, Simplified), Simplified);
        assert_eq!(f(8.7, &cfg, Simplified), Simplified);
        assert_eq!(f(8.9, &cfg, Simplified), Full);
        // Simplified -> Omitted only below 2.25 px.
        assert_eq!(f(2.4, &cfg, Simplified), Simplified);
        assert_eq!(f(2.2, &cfg, Simplified), Omitted);
        // Omitted -> Simplified only above 2.75 px.
        assert_eq!(f(2.6, &cfg, Omitted), Omitted);
        assert_eq!(f(2.8, &cfg, Omitted), Simplified);
        // Far from any threshold, previous level is irrelevant.
        assert_eq!(f(100.0, &cfg, Omitted), Full);
        assert_eq!(f(0.5, &cfg, Full), Omitted);
    }

    #[test]
    fn hysteresis_wrapper_matches_pixel_core() {
        let cfg = StudLodConfig::default();
        let cam = Camera {
            target: Vec3::ZERO,
            distance: 150.0,
            ..Camera::default()
        };
        assert_eq!(
            select_stud_lod_with_hysteresis(&cam, Vec3::ZERO, 800.0, &cfg, StudLodLevel::Omitted),
            StudLodLevel::Full
        );
    }
}
