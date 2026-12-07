//! Orbit/pan/zoom camera with preset views, orthographic toggle, and fit-to-model (issue #15).
//!
//! Coordinate convention matches LDraw (RFC 0001 / D2): right-handed with `+X` right, `+Y` down
//! (so `-Y` is up) and `+Z` away from a viewer looking at the model's front. The front view
//! therefore looks from `-Z` toward `+Z`, with `+X` on screen-right and `-Y` on screen-up.

use quickbrick_core::{Mat4, Vec3};
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

const MAX_PITCH: f32 = FRAC_PI_2 - 0.005;
const MIN_DISTANCE: f32 = 1.0;
const MAX_DISTANCE: f32 = 100_000.0;

/// Camera projection mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Projection {
    Perspective { fov_y_radians: f32 },
    Orthographic { half_height: f32 },
}

/// Standard orthographic / CAD preset camera orientations in LDraw axes (`-Y` up).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraPreset {
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
    Isometric,
}

/// Orbit camera targeting a point in LDraw LDU space (`-Y` up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub target: Vec3,
    pub distance: f32,
    /// Horizontal angle in radians of the eye around `target`: `0` = front (eye on the `-Z`
    /// side), `+PI/2` = right (eye on the `+X` side), `PI` = back (eye on the `+Z` side).
    pub yaw: f32,
    /// Elevation angle in radians (`> 0` = above the target, i.e. `-Y` in LDraw).
    pub pitch: f32,
    pub projection: Projection,
    pub near: f32,
    pub far: f32,
}

impl Default for Camera {
    fn default() -> Self {
        let mut cam = Self {
            target: Vec3::ZERO,
            distance: 250.0,
            yaw: FRAC_PI_4,
            pitch: 0.615_479_7, // atan(1 / sqrt(2)) ≈ 35.264°
            projection: Projection::Perspective {
                fov_y_radians: 45.0_f32.to_radians(),
            },
            near: 1.0,
            far: 20_000.0,
        };
        cam.set_preset(CameraPreset::Isometric);
        cam
    }
}

impl Camera {
    /// World-space camera eye position in LDU.
    pub fn eye(&self) -> Vec3 {
        let cos_p = self.pitch.cos();
        let dir = Vec3::new(self.yaw.sin() * cos_p, -self.pitch.sin(), -self.yaw.cos() * cos_p);
        self.target + dir * self.distance
    }

    /// World-space forward unit vector (from eye toward target).
    pub fn forward(&self) -> Vec3 {
        (self.target - self.eye()).normalize_or_zero()
    }

    /// World-space right unit vector in the camera's image plane.
    pub fn right(&self) -> Vec3 {
        self.forward().cross(Vec3::NEG_Y).normalize_or_zero()
    }

    /// World-space up unit vector in the camera's image plane.
    pub fn camera_up(&self) -> Vec3 {
        self.right().cross(self.forward()).normalize_or_zero()
    }

    /// Right-handed view matrix in LDraw `-Y`-up space.
    pub fn view_matrix(&self) -> Mat4 {
        let eye = self.eye();
        let f = (self.target - eye).normalize_or_zero();
        let s = f.cross(Vec3::NEG_Y).normalize_or_zero();
        let u = s.cross(f);
        Mat4::from_cols_array_2d(&[
            [s.x, u.x, -f.x, 0.0],
            [s.y, u.y, -f.y, 0.0],
            [s.z, u.z, -f.z, 0.0],
            [-s.dot(eye), -u.dot(eye), f.dot(eye), 1.0],
        ])
    }

    /// Right-handed projection matrix with `wgpu` `[0, 1]` depth range.
    pub fn proj_matrix(&self, aspect: f32) -> Mat4 {
        let aspect = aspect.max(1e-4);
        match self.projection {
            Projection::Perspective { fov_y_radians } => {
                let f = 1.0 / (fov_y_radians * 0.5).tan();
                let nf = 1.0 / (self.near - self.far);
                Mat4::from_cols_array_2d(&[
                    [f / aspect, 0.0, 0.0, 0.0],
                    [0.0, f, 0.0, 0.0],
                    [0.0, 0.0, self.far * nf, -1.0],
                    [0.0, 0.0, self.far * self.near * nf, 0.0],
                ])
            }
            Projection::Orthographic { half_height } => {
                let hh = half_height.max(0.1);
                let hw = hh * aspect;
                let nf = 1.0 / (self.near - self.far);
                Mat4::from_cols_array_2d(&[
                    [1.0 / hw, 0.0, 0.0, 0.0],
                    [0.0, 1.0 / hh, 0.0, 0.0],
                    [0.0, 0.0, nf, 0.0],
                    [0.0, 0.0, self.near * nf, 1.0],
                ])
            }
        }
    }

    /// Combined `projection * view` matrix.
    pub fn view_proj(&self, aspect: f32) -> Mat4 {
        self.proj_matrix(aspect) * self.view_matrix()
    }

    /// Unproject a normalised screen point `(ndc_x, ndc_y)` in `[-1, 1]` (`+Y` up in NDC)
    /// into a world-space ray `(origin, unit_direction)` in LDU.
    pub fn screen_ray(&self, ndc_x: f32, ndc_y: f32, aspect: f32) -> (Vec3, Vec3) {
        let inv = self.view_proj(aspect).inverse();
        let near = inv.project_point3(Vec3::new(ndc_x, ndc_y, 0.0));
        let far = inv.project_point3(Vec3::new(ndc_x, ndc_y, 1.0));
        let dir = (far - near).normalize_or_zero();
        (near, dir)
    }

    /// Orbit around `target` by `(delta_yaw, delta_pitch)` radians. Non-finite input is ignored.
    pub fn orbit(&mut self, delta_yaw: f32, delta_pitch: f32) {
        if !delta_yaw.is_finite() || !delta_pitch.is_finite() {
            return;
        }
        self.yaw = (self.yaw + delta_yaw).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + delta_pitch).clamp(-MAX_PITCH, MAX_PITCH);
    }

    /// Pan `target` along the camera's right and up axes (in LDU). Non-finite input is ignored.
    pub fn pan(&mut self, delta_right: f32, delta_up: f32) {
        if !delta_right.is_finite() || !delta_up.is_finite() {
            return;
        }
        let r = self.right();
        let u = self.camera_up();
        self.target += r * delta_right + u * delta_up;
    }

    /// Zoom by multiplying `distance` (and orthographic `half_height`) by `factor` (`< 1` zooms in).
    /// A non-finite or non-positive `factor` is ignored.
    pub fn zoom(&mut self, factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let f = factor.clamp(0.05, 20.0);
        self.distance = (self.distance * f).clamp(MIN_DISTANCE, MAX_DISTANCE);
        if let Projection::Orthographic { half_height } = &mut self.projection {
            *half_height = (*half_height * f).clamp(0.5, MAX_DISTANCE);
        }
    }

    /// Switch to a standard preset view while keeping `target` and `distance`.
    pub fn set_preset(&mut self, preset: CameraPreset) {
        match preset {
            CameraPreset::Front => {
                self.yaw = 0.0;
                self.pitch = 0.0;
            }
            CameraPreset::Back => {
                self.yaw = std::f32::consts::PI;
                self.pitch = 0.0;
            }
            CameraPreset::Right => {
                self.yaw = FRAC_PI_2;
                self.pitch = 0.0;
            }
            CameraPreset::Left => {
                self.yaw = -FRAC_PI_2;
                self.pitch = 0.0;
            }
            CameraPreset::Top => {
                self.yaw = 0.0;
                self.pitch = MAX_PITCH;
            }
            CameraPreset::Bottom => {
                self.yaw = 0.0;
                self.pitch = -MAX_PITCH;
            }
            CameraPreset::Isometric => {
                self.yaw = FRAC_PI_4;
                self.pitch = (1.0_f32 / 2.0_f32.sqrt()).atan();
            }
        }
    }

    /// Toggle between perspective and orthographic projection, preserving apparent framing at `target`.
    pub fn toggle_orthographic(&mut self) {
        const DEFAULT_FOV: f32 = std::f32::consts::FRAC_PI_4;
        self.projection = match self.projection {
            Projection::Perspective { fov_y_radians } => Projection::Orthographic {
                half_height: self.distance * (fov_y_radians * 0.5).tan(),
            },
            Projection::Orthographic { half_height } => {
                self.distance = (half_height / (DEFAULT_FOV * 0.5).tan()).clamp(MIN_DISTANCE, MAX_DISTANCE);
                Projection::Perspective {
                    fov_y_radians: DEFAULT_FOV,
                }
            }
        };
    }

    /// Frame an axis-aligned bounding box `(min, max)` with a comfortable margin.
    ///
    /// Leaves the camera unchanged if the box is empty (`min > max` on any axis) or any input is
    /// NaN or infinite.
    pub fn fit_to_bounds(&mut self, min: Vec3, max: Vec3, aspect: f32) {
        if !min.is_finite() || !max.is_finite() || !aspect.is_finite() || min.cmpgt(max).any() {
            return;
        }
        let center = (min + max) * 0.5;
        let radius = ((max - min) * 0.5).length().max(10.0);
        let aspect = aspect.max(1e-4);

        self.target = center;
        let margin = 1.25;
        match &mut self.projection {
            Projection::Perspective { fov_y_radians } => {
                let half_v = *fov_y_radians * 0.5;
                let half_h = (half_v.tan() * aspect).atan();
                let limiting = half_v.min(half_h).max(0.05);
                self.distance = ((radius * margin) / limiting.sin()).clamp(MIN_DISTANCE, MAX_DISTANCE);
            }
            Projection::Orthographic { half_height } => {
                let required_h = radius * margin;
                let required_w = (radius * margin) / aspect;
                *half_height = required_h.max(required_w);
                self.distance = (radius * 4.0).clamp(MIN_DISTANCE, MAX_DISTANCE);
            }
        }
        self.near = (self.distance * 0.01).clamp(0.1, 10.0);
        self.far = (self.distance + radius * 10.0).max(5_000.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_match_ldraw_axis_conventions() {
        let mut cam = Camera {
            target: Vec3::ZERO,
            distance: 100.0,
            ..Camera::default()
        };

        // Front looks from -Z toward +Z; Back from +Z.
        cam.set_preset(CameraPreset::Front);
        assert!((cam.eye() - Vec3::new(0.0, 0.0, -100.0)).length() < 1e-3);

        cam.set_preset(CameraPreset::Back);
        assert!((cam.eye() - Vec3::new(0.0, 0.0, 100.0)).length() < 1e-3);

        cam.set_preset(CameraPreset::Right);
        assert!((cam.eye() - Vec3::new(100.0, 0.0, 0.0)).length() < 1e-3);

        cam.set_preset(CameraPreset::Left);
        assert!((cam.eye() - Vec3::new(-100.0, 0.0, 0.0)).length() < 1e-3);

        // Top is -Y (up in LDraw); Bottom is +Y.
        cam.set_preset(CameraPreset::Top);
        assert!(cam.eye().y < -99.0);

        cam.set_preset(CameraPreset::Bottom);
        assert!(cam.eye().y > 99.0);

        // Isometric is front (-Z), right (+X), above (-Y).
        cam.set_preset(CameraPreset::Isometric);
        let iso = cam.eye();
        assert!(iso.x > 0.0 && iso.y < 0.0 && iso.z < 0.0);
    }

    /// Project a world point with `preset` in both projections and return the clip-space x, y.
    fn project(preset: CameraPreset, p: Vec3) -> [(f32, f32); 2] {
        let mut out = [(0.0, 0.0); 2];
        for (i, ortho) in [false, true].into_iter().enumerate() {
            let mut cam = Camera {
                target: Vec3::ZERO,
                distance: 200.0,
                ..Camera::default()
            };
            if ortho {
                cam.toggle_orthographic();
            }
            cam.set_preset(preset);
            let clip = cam.view_proj(1.0).project_point3(p);
            out[i] = (clip.x, clip.y);
        }
        out
    }

    #[test]
    fn front_view_puts_plus_x_right_and_minus_y_up() {
        for (x, _) in project(CameraPreset::Front, Vec3::new(40.0, 0.0, 0.0)) {
            assert!(x > 0.0, "+X should be screen-right in Front, got clip.x = {x}");
        }
        for (_, y) in project(CameraPreset::Front, Vec3::new(0.0, -40.0, 0.0)) {
            assert!(y > 0.0, "-Y should be screen-up in Front, got clip.y = {y}");
        }
    }

    #[test]
    fn back_view_mirrors_front_horizontally() {
        for (x, _) in project(CameraPreset::Back, Vec3::new(40.0, 0.0, 0.0)) {
            assert!(x < 0.0, "+X should be screen-left in Back, got clip.x = {x}");
        }
        for (_, y) in project(CameraPreset::Back, Vec3::new(0.0, -40.0, 0.0)) {
            assert!(y > 0.0);
        }
    }

    #[test]
    fn right_view_puts_back_right_and_minus_y_up() {
        // Standing on the +X side, the front (-Z) is on the left and the back (+Z) on the right.
        for (x, _) in project(CameraPreset::Right, Vec3::new(0.0, 0.0, 40.0)) {
            assert!(x > 0.0, "+Z should be screen-right in Right, got clip.x = {x}");
        }
        for (_, y) in project(CameraPreset::Right, Vec3::new(0.0, -40.0, 0.0)) {
            assert!(y > 0.0, "-Y should be screen-up in Right, got clip.y = {y}");
        }
        for (x, _) in project(CameraPreset::Left, Vec3::new(0.0, 0.0, 40.0)) {
            assert!(x < 0.0, "+Z should be screen-left in Left, got clip.x = {x}");
        }
    }

    #[test]
    fn top_view_puts_plus_x_right_and_back_up() {
        // Looking down from -Y with the front at the bottom of the screen.
        for (x, _) in project(CameraPreset::Top, Vec3::new(40.0, 0.0, 0.0)) {
            assert!(x > 0.0, "+X should be screen-right in Top, got clip.x = {x}");
        }
        for (_, y) in project(CameraPreset::Top, Vec3::new(0.0, 0.0, 40.0)) {
            assert!(y > 0.0, "+Z (back) should be screen-up in Top, got clip.y = {y}");
        }
        // Bottom keeps +X right and puts the front (-Z) at the top.
        for (x, y) in project(CameraPreset::Bottom, Vec3::new(40.0, 0.0, -40.0)) {
            assert!(x > 0.0 && y > 0.0, "Bottom: got ({x}, {y})");
        }
    }

    #[test]
    fn orbit_pan_zoom_and_ortho_toggle_behave_consistently() {
        let mut cam = Camera::default();
        let d0 = cam.distance;
        cam.zoom(0.5);
        assert!((cam.distance - d0 * 0.5).abs() < 1e-4);

        let t0 = cam.target;
        cam.pan(20.0, -10.0);
        assert!((cam.target - t0).length() > 15.0);

        cam.orbit(0.5, 10.0);
        assert!(cam.pitch <= MAX_PITCH);

        cam.toggle_orthographic();
        assert!(matches!(cam.projection, Projection::Orthographic { .. }));
        cam.toggle_orthographic();
        assert!(matches!(cam.projection, Projection::Perspective { .. }));
    }

    #[test]
    fn non_finite_or_empty_input_keeps_the_previous_state() {
        let mut cam = Camera::default();
        let before = cam;
        cam.zoom(f32::NAN);
        cam.zoom(f32::INFINITY);
        cam.zoom(0.0);
        cam.zoom(-2.0);
        cam.orbit(f32::NAN, 0.1);
        cam.orbit(0.1, f32::INFINITY);
        cam.pan(f32::NAN, 0.0);
        cam.fit_to_bounds(Vec3::splat(f32::NAN), Vec3::ONE, 1.0);
        cam.fit_to_bounds(Vec3::ZERO, Vec3::splat(f32::INFINITY), 1.0);
        cam.fit_to_bounds(Vec3::ZERO, Vec3::ONE, f32::NAN);
        // Empty box: min > max.
        cam.fit_to_bounds(Vec3::splat(10.0), Vec3::splat(-10.0), 1.0);
        assert_eq!(cam, before);

        // A degenerate (single-point) box is still valid.
        cam.fit_to_bounds(Vec3::ONE, Vec3::ONE, 1.0);
        assert_eq!(cam.target, Vec3::ONE);
        assert!(cam.eye().is_finite());
    }

    #[test]
    fn fit_to_bounds_places_all_aabb_corners_inside_ndc() {
        let min = Vec3::new(-40.0, -24.0, -20.0);
        let max = Vec3::new(40.0, 24.0, 20.0);
        let aspect = 16.0 / 9.0;

        let mut cam = Camera::default();
        cam.fit_to_bounds(min, max, aspect);
        let vp = cam.view_proj(aspect);

        for x in [min.x, max.x] {
            for y in [min.y, max.y] {
                for z in [min.z, max.z] {
                    let clip = vp.project_point3(Vec3::new(x, y, z));
                    assert!(
                        clip.x.abs() <= 1.0 && clip.y.abs() <= 1.0 && (0.0..=1.0).contains(&clip.z),
                        "corner ({x}, {y}, {z}) projected outside NDC: {clip}"
                    );
                }
            }
        }
    }
}
