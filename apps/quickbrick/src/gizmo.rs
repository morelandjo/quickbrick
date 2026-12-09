//! Move and rotate viewport gizmos with grid-step and 90°/45° snapping increments (issue #27).

use crate::selection::SelectionState;
use quickbrick_connect::{GridMode, Ray};
use quickbrick_core::{Affine3A, Command, CommandError, CommandStack, Mat3A, Model, PlacementId, Vec3, Vec3A};
use quickbrick_render::{EdgeVertex, MeshVertex};
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, TAU};

/// Active transform gizmo mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GizmoMode {
    #[default]
    Move,
    Rotate,
}

/// The three gizmo axes in draw/pick order.
const AXES: [GizmoAxis; 3] = [GizmoAxis::X, GizmoAxis::Y, GizmoAxis::Z];

/// Segments in each drawn rotate ring (smooth circle).
const RING_SEGMENTS: usize = 72;

/// Cross-section sides on the 3D torus ring tube.
const TUBE_SIDES: usize = 8;

/// Sides on 3D gizmo cones and shafts.
const CONE_SIDES: usize = 12;

/// Below this `|cos|` between a pick ray and a ring's axis the ring is seen nearly edge-on, so
/// the ray/plane hit is ill-conditioned and picking measures distance to the drawn ring instead.
const EDGE_ON_COS: f32 = 0.2;

/// Rotate ring radius for a gizmo of handle length `handle_len`.
pub fn ring_radius(handle_len: f32) -> f32 {
    handle_len * 0.85
}

/// Length from the gizmo centre to the drawn Move arrow tip for handle length `handle_len`.
/// Drawing and picking both use it, so a click on the arrowhead picks the axis.
fn move_arrow_len(handle_len: f32) -> f32 {
    handle_len * 1.06
}

/// Pick tolerance (LDU) for a gizmo of handle length `handle_len`.
fn pick_tolerance(handle_len: f32) -> f32 {
    (handle_len * 0.16).max(4.0)
}

/// Principal world axis for a gizmo handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GizmoAxis {
    X,
    Y,
    Z,
}

impl GizmoAxis {
    /// Unit direction vector in LDraw coordinates (`+X` right, `-Y` up, `+Z` front).
    pub const fn direction(self) -> Vec3 {
        match self {
            Self::X => Vec3::X,
            Self::Y => Vec3::NEG_Y,
            Self::Z => Vec3::Z,
        }
    }

    pub const fn color(self, active: bool) -> [f32; 4] {
        if active {
            return [1.0, 0.95, 0.25, 1.0];
        }
        match self {
            Self::X => [0.95, 0.22, 0.22, 1.0],
            Self::Y => [0.22, 0.88, 0.30, 1.0],
            Self::Z => [0.24, 0.50, 0.98, 1.0],
        }
    }
}

/// Active gizmo drag operation.
#[derive(Debug, Clone)]
pub struct GizmoDrag {
    pub mode: GizmoMode,
    pub axis: GizmoAxis,
    pub center: Vec3,
    /// Move mode: parameter along the axis line of the ray's closest point at drag start.
    pub start_param: f32,
    /// Rotate mode: `start_hit - center` on the plane perpendicular to the axis, or `None`
    /// until a ray first hits that plane (the press ray may be parallel to it).
    pub start_vec: Option<Vec3>,
    pub start_transforms: Vec<(PlacementId, Affine3A)>,
    pub applied_delta: Vec3,
    pub applied_angle_rad: f32,
}

/// Persistent gizmo state for the desktop viewport.
#[derive(Debug, Clone, Default)]
pub struct GizmoState {
    pub mode: GizmoMode,
    pub hovered_axis: Option<GizmoAxis>,
    pub drag: Option<GizmoDrag>,
}

impl GizmoState {
    /// Compute the world-space centroid of the current selection (returns `None` if empty).
    pub fn selection_center(model: &Model, selection: &SelectionState) -> Option<Vec3> {
        let mut sum = Vec3::ZERO;
        let mut count = 0usize;
        for p in model.placements() {
            if selection.contains(p.id) {
                sum += Vec3::from(p.transform.translation);
                count += 1;
            }
        }
        (count > 0).then(|| sum / (count as f32))
    }

    /// Begin dragging `axis` from `ray` on the currently selected placements.
    pub fn begin_drag(&mut self, model: &Model, selection: &SelectionState, axis: GizmoAxis, ray: &Ray) -> bool {
        let Some(center) = Self::selection_center(model, selection) else {
            return false;
        };
        let start_transforms: Vec<(PlacementId, Affine3A)> = model
            .placements()
            .iter()
            .filter(|p| selection.contains(p.id))
            .map(|p| (p.id, p.transform))
            .collect();
        if start_transforms.is_empty() {
            return false;
        }
        let start_param = ray_axis_param(ray, center, axis.direction());
        let start_vec = rotation_plane_vec(ray, center, axis);
        self.drag = Some(GizmoDrag {
            mode: self.mode,
            axis,
            center,
            start_param,
            start_vec,
            start_transforms,
            applied_delta: Vec3::ZERO,
            applied_angle_rad: 0.0,
        });
        true
    }

    /// Update the live preview transforms of selected placements during a gizmo drag.
    ///
    /// - In `Move` mode, snaps movement along the active axis to `grid_mode` steps.
    /// - In `Rotate` mode, intersects `ray` with the plane through the pivot perpendicular to the
    ///   axis and uses the signed angle swept from the drag-start hit, snapped to 90° (or 45° when
    ///   `fine_45` is `true`). A ray parallel to that plane keeps the last angle.
    pub fn update_drag(&mut self, model: &mut Model, ray: &Ray, grid_mode: GridMode, fine_45: bool) -> bool {
        let Some(drag) = &mut self.drag else {
            return false;
        };

        match drag.mode {
            GizmoMode::Move => {
                let cur_param = ray_axis_param(ray, drag.center, drag.axis.direction());
                let raw_delta = cur_param - drag.start_param;
                let snapped = snap_move_delta(drag.axis, raw_delta, grid_mode);
                if (snapped - drag.applied_delta).length_squared() < 1e-6 {
                    return false;
                }
                drag.applied_delta = snapped;
                let offset = Affine3A::from_translation(snapped);
                for &(id, start_tf) in &drag.start_transforms {
                    if let Some(p) = model.get_mut(id) {
                        p.transform = offset * start_tf;
                    }
                }
                true
            }
            GizmoMode::Rotate => {
                let Some(cur_vec) = rotation_plane_vec(ray, drag.center, drag.axis) else {
                    return false;
                };
                let Some(start_vec) = drag.start_vec else {
                    drag.start_vec = Some(cur_vec);
                    return false;
                };
                let raw_angle = signed_angle_about(drag.axis.direction(), start_vec, cur_vec);
                let snapped_angle = snap_rotate_angle(raw_angle, fine_45);
                if (snapped_angle - drag.applied_angle_rad).abs() < 1e-6 {
                    return false;
                }
                drag.applied_angle_rad = snapped_angle;
                let rot = rotation_around_point(drag.center, drag.axis, snapped_angle);
                for &(id, start_tf) in &drag.start_transforms {
                    if let Some(p) = model.get_mut(id) {
                        p.transform = rot * start_tf;
                    }
                }
                true
            }
        }
    }

    /// Finish the active drag, committing a single undoable [`Command::Batch`] through `stack`.
    /// Returns `Ok(true)` if any placement actually moved or rotated.
    pub fn finish_drag(&mut self, model: &mut Model, stack: &mut CommandStack) -> Result<bool, CommandError> {
        let Some(drag) = self.drag.take() else {
            return Ok(false);
        };

        let mut cmds = Vec::new();
        for &(id, start_tf) in &drag.start_transforms {
            if let Some(p) = model.get_mut(id) {
                let end_tf = p.transform;
                // Restore original transform first so `CommandStack::execute` applies cleanly.
                p.transform = start_tf;
                if end_tf != start_tf {
                    cmds.push(Command::Transform {
                        id,
                        from: start_tf,
                        to: end_tf,
                    });
                }
            }
        }

        if cmds.is_empty() {
            return Ok(false);
        }
        let cmd = if cmds.len() == 1 {
            cmds.remove(0)
        } else {
            Command::Batch(cmds)
        };
        stack.execute(model, cmd)?;
        Ok(true)
    }

    /// Cancel an active drag and restore original transforms without touching the undo stack.
    pub fn cancel_drag(&mut self, model: &mut Model) {
        if let Some(drag) = self.drag.take() {
            for &(id, start_tf) in &drag.start_transforms {
                if let Some(p) = model.get_mut(id) {
                    p.transform = start_tf;
                }
            }
        }
    }
}

/// Quantize a scalar offset along `axis` to the active [`GridMode`] step.
pub fn snap_move_delta(axis: GizmoAxis, raw_delta: f32, grid_mode: GridMode) -> Vec3 {
    let (h, v) = grid_mode.steps();
    let step = match axis {
        GizmoAxis::X | GizmoAxis::Z => h,
        GizmoAxis::Y => v,
    };
    let snapped = (raw_delta / step).round() * step;
    axis.direction() * snapped
}

/// Quantize an angle in radians to 90° (`FRAC_PI_2`) or 45° (`FRAC_PI_4`) increments.
pub fn snap_rotate_angle(raw_rad: f32, fine_45: bool) -> f32 {
    let inc = if fine_45 { FRAC_PI_4 } else { FRAC_PI_2 };
    (raw_rad / inc).round() * inc
}

/// Build an affine rotation around `center` by `angle_rad` about `axis.direction()` (right-handed).
///
/// Sines and cosines within 1e-6 of 0 or ±1 are rounded, so 90° steps give exact matrices and
/// repeated quarter turns do not accumulate float drift.
pub fn rotation_around_point(center: Vec3, axis: GizmoAxis, angle_rad: f32) -> Affine3A {
    fn clean(x: f32) -> f32 {
        let r = x.round();
        if (x - r).abs() < 1e-6 { r } else { x }
    }
    let (s, c) = angle_rad.sin_cos();
    let (s, c) = (clean(s), clean(c));
    let a = Vec3A::from(axis.direction());
    // Rodrigues' formula applied to each basis vector.
    let rotate = |e: Vec3A| e * c + a.cross(e) * s + a * (a.dot(e) * (1.0 - c));
    let rot = Affine3A {
        matrix3: Mat3A::from_cols(rotate(Vec3A::X), rotate(Vec3A::Y), rotate(Vec3A::Z)),
        translation: Vec3A::ZERO,
    };
    Affine3A::from_translation(center) * rot * Affine3A::from_translation(-center)
}

/// Pick the gizmo axis under `ray` for `mode`: the nearest axis handle segment in `Move` mode,
/// the rotate ring hit nearest along the ray in `Rotate` mode.
pub fn pick_gizmo_axis(mode: GizmoMode, ray: &Ray, center: Vec3, handle_len: f32) -> Option<GizmoAxis> {
    match mode {
        GizmoMode::Move => pick_move_handle(ray, center, handle_len),
        GizmoMode::Rotate => pick_rotate_ring(ray, center, handle_len),
    }
}

/// Closest straight axis handle (shaft and arrowhead, up to the drawn tip) within the pick
/// tolerance of `ray`.
fn pick_move_handle(ray: &Ray, center: Vec3, handle_len: f32) -> Option<GizmoAxis> {
    let threshold = pick_tolerance(handle_len);
    let arrow_len = move_arrow_len(handle_len);
    let mut best: Option<(f32, GizmoAxis)> = None;
    for axis in AXES {
        let end = center + axis.direction() * arrow_len;
        let (dist, _) = ray_segment_closest(ray, center, end);
        if dist <= threshold && best.is_none_or(|(b, _)| dist < b) {
            best = Some((dist, axis));
        }
    }
    best.map(|(_, a)| a)
}

/// Position of the Orca-style grab handle (cube + opposing cones) on `axis`'s rotate ring.
fn rotate_handle_pos(axis: GizmoAxis, center: Vec3, radius: f32) -> (Vec3, Vec3, Vec3) {
    let (u, v) = ring_basis(axis);
    // Place all three grab handles on the horizontal equator: Red (+Z) and Blue (+X) sit at
    // exact 90° cardinal positions with vertical cones perpendicular to the Green ring.
    let angle = match axis {
        GizmoAxis::X => FRAC_PI_2,
        GizmoAxis::Y => -FRAC_PI_4,
        GizmoAxis::Z => 0.0,
    };
    let (s, c) = angle.sin_cos();
    let radial = (u * c + v * s).normalize();
    let tangent = (-u * s + v * c).normalize();
    (center + radial * radius, radial, tangent)
}

/// Rotate ring hit by `ray`: checks the Orca-style grab handle first, then the smooth ring itself.
/// Among several rings, a closer hit along the ray wins unless two candidates are at nearly the
/// same depth (within `tol`), in which case the smaller perpendicular distance to the ring wins.
fn pick_rotate_ring(ray: &Ray, center: Vec3, handle_len: f32) -> Option<GizmoAxis> {
    let radius = ring_radius(handle_len);
    let tol = pick_tolerance(handle_len);
    let handle_tol = (handle_len * 0.11).max(4.0);
    // (ray_t, dist_to_ring, is_handle, axis)
    let mut best: Option<(f32, f32, bool, GizmoAxis)> = None;
    let mut consider = |t: f32, dist: f32, is_handle: bool, axis: GizmoAxis| {
        let wins = rotate_candidate_wins(
            (t, dist, is_handle),
            best.map(|(bt, bdist, b_handle, _)| (bt, bdist, b_handle)),
            tol,
        );
        if wins {
            best = Some((t, dist, is_handle, axis));
        }
    };

    for axis in AXES {
        let (hpos, _, tangent) = rotate_handle_pos(axis, center, radius);
        let h_span = handle_len * 0.18;
        let (h_dist, h_t) = ray_segment_closest(ray, hpos - tangent * h_span, hpos + tangent * h_span);
        if h_dist <= handle_tol {
            consider(h_t, h_dist, true, axis);
        }

        let normal = axis.direction();
        let hit = if ray.direction.dot(normal).abs() >= EDGE_ON_COS {
            ray_plane_hit(ray, center, normal).and_then(|(t, hit)| {
                let dist = ((hit - center).length() - radius).abs();
                (dist <= tol).then_some((t, dist))
            })
        } else {
            let points = ring_points(axis, center, radius);
            points
                .iter()
                .zip(points.iter().cycle().skip(1))
                .map(|(&a, &b)| ray_segment_closest(ray, a, b))
                .filter(|&(dist, _)| dist <= tol)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(dist, t)| (t, dist))
        };
        if let Some((t, dist)) = hit {
            consider(t, dist, false, axis);
        }
    }
    best.map(|(_, _, _, a)| a)
}

/// Rotate-pick tie-break: whether candidate `(ray_t, dist, is_handle)` beats the current `best`.
/// Within `tol` in depth, a grab handle beats a ring hit; between two of the same kind the smaller
/// perpendicular distance wins. Otherwise a hit nearer along the ray wins.
fn rotate_candidate_wins(candidate: (f32, f32, bool), best: Option<(f32, f32, bool)>, tol: f32) -> bool {
    let (t, dist, is_handle) = candidate;
    match best {
        None => true,
        Some((bt, bdist, b_handle)) if (t - bt).abs() <= tol => {
            if is_handle != b_handle {
                is_handle
            } else {
                dist < bdist
            }
        }
        Some((bt, _, _)) => t < bt,
    }
}

/// Two orthonormal vectors spanning the plane of `axis`'s rotate ring.
fn ring_basis(axis: GizmoAxis) -> (Vec3, Vec3) {
    match axis {
        GizmoAxis::X => (Vec3::Y, Vec3::Z),
        GizmoAxis::Y => (Vec3::X, Vec3::Z),
        GizmoAxis::Z => (Vec3::X, Vec3::Y),
    }
}

/// The `RING_SEGMENTS` vertices of `axis`'s rotate ring, as drawn.
fn ring_points(axis: GizmoAxis, center: Vec3, radius: f32) -> [Vec3; RING_SEGMENTS] {
    let (u, v) = ring_basis(axis);
    std::array::from_fn(|i| {
        let a = (i as f32 / RING_SEGMENTS as f32) * TAU;
        center + (u * a.cos() + v * a.sin()) * radius
    })
}

/// Generate subtle guide [`EdgeVertex`] lines for the active gizmo (such as radial spokes).
pub fn build_gizmo_edges(
    mode: GizmoMode,
    center: Vec3,
    handle_len: f32,
    active_axis: Option<GizmoAxis>,
) -> Vec<EdgeVertex> {
    let mut verts = Vec::new();
    if mode == GizmoMode::Rotate {
        let radius = ring_radius(handle_len);
        let spoke_col = [0.78, 0.82, 0.88, 0.55];
        for axis in AXES {
            let (hpos, _, _) = rotate_handle_pos(axis, center, radius);
            let col = if active_axis == Some(axis) {
                axis.color(true)
            } else {
                spoke_col
            };
            verts.push(EdgeVertex {
                position: center.to_array(),
                color: col,
            });
            verts.push(EdgeVertex {
                position: hpos.to_array(),
                color: col,
            });
        }
    }
    verts
}

/// Generate solid 3D shaded gizmo meshes (Orca Slicer-style thick smooth rings + double-cone
/// cube grab handles for Rotate; 3D shafts + arrowheads for Move).
pub fn build_gizmo_meshes(
    mode: GizmoMode,
    center: Vec3,
    handle_len: f32,
    active_axis: Option<GizmoAxis>,
) -> Vec<(Vec<MeshVertex>, [f32; 4])> {
    let mut out = Vec::with_capacity(3);
    match mode {
        GizmoMode::Move => {
            for axis in AXES {
                let active = active_axis == Some(axis);
                let col = axis.color(active);
                let dir = axis.direction();
                let (u, v) = ring_basis(axis);
                let shaft_r = handle_len * if active { 0.032 } else { 0.024 };
                let shaft_end = center + dir * (handle_len * 0.82);
                let head_r = handle_len * if active { 0.088 } else { 0.072 };
                let head_tip = center + dir * move_arrow_len(handle_len);

                let mut verts = Vec::new();
                push_cylinder(&mut verts, center, shaft_end, u, v, shaft_r, CONE_SIDES);
                push_cone(&mut verts, shaft_end, head_tip, u, v, head_r, CONE_SIDES);
                out.push((verts, col));
            }
        }
        GizmoMode::Rotate => {
            let radius = ring_radius(handle_len);
            for axis in AXES {
                let active = active_axis == Some(axis);
                let col = axis.color(active);
                let normal = axis.direction();
                let (u, v) = ring_basis(axis);
                let tube_r = handle_len * if active { 0.026 } else { 0.019 };

                let mut verts = Vec::new();
                // 1. Smooth thick 3D torus ring (72 segments)
                push_torus(&mut verts, center, u, v, normal, radius, tube_r);

                // 2. Orca Slicer-style grab handle: center cube + two opposing tangent cones
                let (hpos, radial, tangent) = rotate_handle_pos(axis, center, radius);
                let cube_half = handle_len * if active { 0.072 } else { 0.060 };
                let cone_r = handle_len * if active { 0.074 } else { 0.062 };
                let cone_gap = cube_half * 1.35;
                let cone_len = handle_len * if active { 0.16 } else { 0.135 };

                push_oriented_box(&mut verts, hpos, radial, tangent, normal, cube_half);
                for sign in [-1.0_f32, 1.0] {
                    let base = hpos + tangent * (cone_gap * sign);
                    let tip = base + tangent * (cone_len * sign);
                    push_cone(&mut verts, base, tip, radial, normal, cone_r, CONE_SIDES);
                }

                out.push((verts, col));
            }
        }
    }
    out
}

fn push_tri(verts: &mut Vec<MeshVertex>, a: Vec3, b: Vec3, c: Vec3) {
    let n = (b - a).cross(c - a).normalize_or_zero().to_array();
    verts.push(MeshVertex {
        position: a.to_array(),
        normal: n,
    });
    verts.push(MeshVertex {
        position: b.to_array(),
        normal: n,
    });
    verts.push(MeshVertex {
        position: c.to_array(),
        normal: n,
    });
}

fn push_torus(verts: &mut Vec<MeshVertex>, center: Vec3, u: Vec3, v: Vec3, normal: Vec3, radius: f32, tube_r: f32) {
    let pt = |i: usize, j: usize| -> Vec3 {
        let theta = (i % RING_SEGMENTS) as f32 / RING_SEGMENTS as f32 * TAU;
        let phi = (j % TUBE_SIDES) as f32 / TUBE_SIDES as f32 * TAU;
        let (st, ct) = theta.sin_cos();
        let (sp, cp) = phi.sin_cos();
        let radial = u * ct + v * st;
        center + radial * (radius + tube_r * cp) + normal * (tube_r * sp)
    };
    for i in 0..RING_SEGMENTS {
        for j in 0..TUBE_SIDES {
            let p00 = pt(i, j);
            let p10 = pt(i + 1, j);
            let p11 = pt(i + 1, j + 1);
            let p01 = pt(i, j + 1);
            push_tri(verts, p00, p10, p11);
            push_tri(verts, p00, p11, p01);
        }
    }
}

fn push_cylinder(verts: &mut Vec<MeshVertex>, a: Vec3, b: Vec3, u: Vec3, v: Vec3, r: f32, sides: usize) {
    for i in 0..sides {
        let a0 = (i as f32 / sides as f32) * TAU;
        let a1 = (((i + 1) % sides) as f32 / sides as f32) * TAU;
        let o0 = (u * a0.cos() + v * a0.sin()) * r;
        let o1 = (u * a1.cos() + v * a1.sin()) * r;
        push_tri(verts, a + o0, a + o1, b + o1);
        push_tri(verts, a + o0, b + o1, b + o0);
    }
}

fn push_cone(verts: &mut Vec<MeshVertex>, base: Vec3, tip: Vec3, u: Vec3, v: Vec3, r: f32, sides: usize) {
    for i in 0..sides {
        let a0 = (i as f32 / sides as f32) * TAU;
        let a1 = (((i + 1) % sides) as f32 / sides as f32) * TAU;
        let p0 = base + (u * a0.cos() + v * a0.sin()) * r;
        let p1 = base + (u * a1.cos() + v * a1.sin()) * r;
        push_tri(verts, p0, p1, tip);
        push_tri(verts, base, p1, p0);
    }
}

fn push_oriented_box(verts: &mut Vec<MeshVertex>, center: Vec3, x: Vec3, y: Vec3, z: Vec3, h: f32) {
    let corners = |sx: f32, sy: f32, sz: f32| center + x * (sx * h) + y * (sy * h) + z * (sz * h);
    let faces = [
        (
            corners(1., -1., -1.),
            corners(1., 1., -1.),
            corners(1., 1., 1.),
            corners(1., -1., 1.),
        ),
        (
            corners(-1., -1., 1.),
            corners(-1., 1., 1.),
            corners(-1., 1., -1.),
            corners(-1., -1., -1.),
        ),
        (
            corners(-1., 1., -1.),
            corners(-1., 1., 1.),
            corners(1., 1., 1.),
            corners(1., 1., -1.),
        ),
        (
            corners(-1., -1., 1.),
            corners(-1., -1., -1.),
            corners(1., -1., -1.),
            corners(1., -1., 1.),
        ),
        (
            corners(-1., -1., 1.),
            corners(1., -1., 1.),
            corners(1., 1., 1.),
            corners(-1., 1., 1.),
        ),
        (
            corners(1., -1., -1.),
            corners(-1., -1., -1.),
            corners(-1., 1., -1.),
            corners(1., 1., -1.),
        ),
    ];
    for (p0, p1, p2, p3) in faces {
        push_tri(verts, p0, p1, p2);
        push_tri(verts, p0, p2, p3);
    }
}

/// Parameter `s` of the closest point on the line `origin + s * axis_dir` to `ray`.
fn ray_axis_param(ray: &Ray, line_origin: Vec3, axis_dir: Vec3) -> f32 {
    let w0 = line_origin - ray.origin;
    let a = axis_dir.dot(axis_dir);
    let b = axis_dir.dot(ray.direction);
    let c = ray.direction.dot(ray.direction);
    let d = axis_dir.dot(w0);
    let e = ray.direction.dot(w0);
    let denom = a * c - b * b;
    if denom.abs() < 1e-6 {
        return 0.0;
    }
    (b * e - c * d) / denom
}

/// Shortest distance between `ray` (`t >= 0`) and segment `[seg_a, seg_b]`, with the ray
/// parameter `t` of the closest ray point.
fn ray_segment_closest(ray: &Ray, seg_a: Vec3, seg_b: Vec3) -> (f32, f32) {
    let seg = seg_b - seg_a;
    let seg_len_sq = seg.length_squared();
    if seg_len_sq < 1e-6 {
        let t = (seg_a - ray.origin).dot(ray.direction).max(0.0);
        return (ray.point_at(t).distance(seg_a), t);
    }
    let axis_dir = seg / seg_len_sq.sqrt();
    let s = ray_axis_param(ray, seg_a, axis_dir).clamp(0.0, seg_len_sq.sqrt());
    let pt_on_seg = seg_a + axis_dir * s;
    let t = (pt_on_seg - ray.origin).dot(ray.direction).max(0.0);
    (ray.point_at(t).distance(pt_on_seg), t)
}

/// Ray parameter and point where `ray` (`t >= 0`) meets the plane through `point` with
/// `normal`; `None` if the ray is parallel to the plane or points away from it.
fn ray_plane_hit(ray: &Ray, point: Vec3, normal: Vec3) -> Option<(f32, Vec3)> {
    let denom = ray.direction.dot(normal);
    if denom.abs() < 1e-4 {
        return None;
    }
    let t = (point - ray.origin).dot(normal) / denom;
    (t >= 0.0).then(|| (t, ray.point_at(t)))
}

/// `hit - center` where `ray` meets the rotation plane of `axis` through `center`; `None` when
/// the ray misses the plane or hits (almost) exactly at the pivot, where no angle is defined.
fn rotation_plane_vec(ray: &Ray, center: Vec3, axis: GizmoAxis) -> Option<Vec3> {
    let (_, hit) = ray_plane_hit(ray, center, axis.direction())?;
    let v = hit - center;
    (v.length_squared() > 1e-6).then_some(v)
}

/// Signed angle (radians, right-handed about `axis`) that turns `from` onto `to`.
fn signed_angle_about(axis: Vec3, from: Vec3, to: Vec3) -> f32 {
    axis.dot(from.cross(to)).atan2(from.dot(to))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickbrick_core::{ColorId, PartId};

    #[test]
    fn move_gizmo_snaps_by_grid_steps_and_undoes_as_one_batch() {
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let id1 = model
            .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        let id2 = model
            .insert(
                PartId::from("3001.dat"),
                ColorId(14),
                Affine3A::from_translation(Vec3::new(0.0, -24.0, 0.0)),
            )
            .unwrap();
        let mut sel = SelectionState::default();
        sel.select_single(id1, false);
        sel.select_single(id2, true);

        let mut gizmo = GizmoState {
            mode: GizmoMode::Move,
            ..GizmoState::default()
        };

        // Drag ~37 LDU along +X in MediumPlate (20 LDU horizontal step) -> snaps to +40 LDU!
        let r_start = Ray::new(Vec3::new(0.0, -12.0, 200.0), Vec3::NEG_Z);
        let r_end = Ray::new(Vec3::new(37.0, -12.0, 200.0), Vec3::NEG_Z);
        assert!(gizmo.begin_drag(&model, &sel, GizmoAxis::X, &r_start));
        assert!(gizmo.update_drag(&mut model, &r_end, GridMode::MediumPlate, false));
        assert!(gizmo.finish_drag(&mut model, &mut stack).unwrap());

        assert_eq!(
            Vec3::from(model.get(id1).unwrap().transform.translation),
            Vec3::new(40.0, 0.0, 0.0)
        );
        assert_eq!(
            Vec3::from(model.get(id2).unwrap().transform.translation),
            Vec3::new(40.0, -24.0, 0.0)
        );

        // Single undo restores both bricks!
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(Vec3::from(model.get(id1).unwrap().transform.translation), Vec3::ZERO);
        assert_eq!(
            Vec3::from(model.get(id2).unwrap().transform.translation),
            Vec3::new(0.0, -24.0, 0.0)
        );
    }

    #[test]
    fn rotate_gizmo_snaps_to_90_and_45_degrees_and_move_picks_handles() {
        assert!((snap_rotate_angle(1.3, false) - FRAC_PI_2).abs() < 1e-5);
        assert!((snap_rotate_angle(0.7, true) - FRAC_PI_4).abs() < 1e-5);

        let ray_x = Ray::new(Vec3::new(30.0, 0.0, 200.0), Vec3::NEG_Z);
        assert_eq!(
            pick_gizmo_axis(GizmoMode::Move, &ray_x, Vec3::ZERO, 60.0),
            Some(GizmoAxis::X)
        );

        let ray_y = Ray::new(Vec3::new(0.0, -30.0, 200.0), Vec3::NEG_Z);
        assert_eq!(
            pick_gizmo_axis(GizmoMode::Move, &ray_y, Vec3::ZERO, 60.0),
            Some(GizmoAxis::Y)
        );
    }

    #[test]
    fn rotate_mode_picks_the_ring_not_the_straight_handle() {
        let handle_len = 60.0;
        let radius = ring_radius(handle_len);
        // A point on the X ring (YZ plane) near its top (-Y), within the pick tolerance of the
        // straight Y handle, seen from an oblique camera.
        let a = 8.0_f32.to_radians();
        let on_x_ring = Vec3::new(0.0, -radius * a.cos(), radius * a.sin());
        let dir = Vec3::new(-1.0, 0.3, -0.1).normalize();
        let ray = Ray::new(on_x_ring - dir * 400.0, dir);

        assert_eq!(
            pick_gizmo_axis(GizmoMode::Rotate, &ray, Vec3::ZERO, handle_len),
            Some(GizmoAxis::X)
        );
        // The same ray picks the straight Y handle in Move mode (the old Rotate behaviour).
        assert_eq!(
            pick_gizmo_axis(GizmoMode::Move, &ray, Vec3::ZERO, handle_len),
            Some(GizmoAxis::Y)
        );

        // Looking straight down, the Y ring is picked on its rim (away from where the X and Z
        // rings cross it) but not inside it. (Straight down the centre would hit the X and Z
        // rings at their tops, which lie on that ray.)
        let down = |x: f32, z: f32| Ray::new(Vec3::new(x, -500.0, z), Vec3::Y);
        let rim = radius * std::f32::consts::FRAC_1_SQRT_2;
        assert_eq!(
            pick_gizmo_axis(GizmoMode::Rotate, &down(rim, rim), Vec3::ZERO, handle_len),
            Some(GizmoAxis::Y)
        );
        assert_eq!(
            pick_gizmo_axis(
                GizmoMode::Rotate,
                &down(radius * 0.4, radius * 0.4),
                Vec3::ZERO,
                handle_len
            ),
            None
        );
    }

    /// Ray looking straight down (+Y in LDraw, camera above) through `(x, z)`.
    fn down_ray(x: f32, z: f32) -> Ray {
        Ray::new(Vec3::new(x, -500.0, z), Vec3::Y)
    }

    fn assert_vec_eq(a: Vec3, b: Vec3) {
        assert!((a - b).length() < 1e-4, "{a} != {b}");
    }

    #[test]
    fn rotate_drag_uses_the_angle_swept_on_the_rotation_plane() {
        let mut model = Model::new();
        let id1 = model
            .insert(
                PartId::from("3001.dat"),
                ColorId(4),
                Affine3A::from_translation(Vec3::new(20.0, 0.0, 0.0)),
            )
            .unwrap();
        let id2 = model
            .insert(
                PartId::from("3001.dat"),
                ColorId(4),
                Affine3A::from_translation(Vec3::new(-20.0, 0.0, 0.0)),
            )
            .unwrap();
        let start = [model.get(id1).unwrap().transform, model.get(id2).unwrap().transform];
        let mut sel = SelectionState::default();
        sel.select_single(id1, false);
        sel.select_single(id2, true);
        let mut gizmo = GizmoState {
            mode: GizmoMode::Rotate,
            ..GizmoState::default()
        };

        // Looking straight down the axis: the old axis projection gave zero here.
        assert!(gizmo.begin_drag(&model, &sel, GizmoAxis::Y, &down_ray(50.0, 0.0)));
        // Shift held at 45 degrees: one 45 degree step.
        assert!(gizmo.update_drag(&mut model, &down_ray(35.0, 35.0), GridMode::MediumPlate, true));
        let applied = gizmo.drag.as_ref().unwrap().applied_angle_rad;
        assert!((applied - FRAC_PI_4).abs() < 1e-5);

        // A quarter circle from +X to +Z: 90 degrees about the Y gizmo axis.
        assert!(gizmo.update_drag(&mut model, &down_ray(0.0, 50.0), GridMode::MediumPlate, false));
        let applied = gizmo.drag.as_ref().unwrap().applied_angle_rad;
        assert!((applied - FRAC_PI_2).abs() < 1e-5);

        // Both parts orbit the selection centroid (the origin) and turn with the mouse.
        let t1 = model.get(id1).unwrap().transform;
        let t2 = model.get(id2).unwrap().transform;
        assert_vec_eq(Vec3::from(t1.translation), Vec3::new(0.0, 0.0, 20.0));
        assert_vec_eq(Vec3::from(t2.translation), Vec3::new(0.0, 0.0, -20.0));
        assert_vec_eq(t1.transform_vector3(Vec3::X), Vec3::Z);
        assert_eq!(t1.transform_vector3(Vec3::X), Vec3::Z, "90 degree steps are exact");

        // A ray parallel to the rotation plane keeps the last angle.
        let parallel = Ray::new(Vec3::new(0.0, -100.0, 300.0), Vec3::NEG_Z);
        assert!(!gizmo.update_drag(&mut model, &parallel, GridMode::MediumPlate, false));
        assert!((gizmo.drag.as_ref().unwrap().applied_angle_rad - FRAC_PI_2).abs() < 1e-5);
        assert_eq!(model.get(id1).unwrap().transform, t1);

        // Cancel restores the start transforms.
        gizmo.cancel_drag(&mut model);
        assert!(gizmo.drag.is_none());
        assert_eq!(model.get(id1).unwrap().transform, start[0]);
        assert_eq!(model.get(id2).unwrap().transform, start[1]);
    }

    /// Farthest extent of the drawn Move arrow for `axis` along that axis.
    fn drawn_arrow_extent(axis: GizmoAxis, handle_len: f32) -> f32 {
        let meshes = build_gizmo_meshes(GizmoMode::Move, Vec3::ZERO, handle_len, None);
        let idx = AXES.iter().position(|&a| a == axis).unwrap();
        meshes[idx]
            .0
            .iter()
            .map(|v| Vec3::from_array(v.position).dot(axis.direction()))
            .fold(f32::MIN, f32::max)
    }

    #[test]
    fn move_pick_length_matches_the_drawn_arrow_tip() {
        let handle_len = 60.0;
        let tol = pick_tolerance(handle_len);
        for axis in AXES {
            let tip = drawn_arrow_extent(axis, handle_len);
            assert!((tip - move_arrow_len(handle_len)).abs() < 1e-3, "{axis:?} tip {tip}");
            // Camera looking along a direction perpendicular to the axis.
            let view = if axis == GizmoAxis::Z { Vec3::NEG_X } else { Vec3::NEG_Z };
            let ray_at = |along: f32| {
                let p = axis.direction() * along;
                Ray::new(p - view * 400.0, view)
            };
            // On the drawn tip, and just beyond it within the pick tolerance.
            assert_eq!(
                pick_gizmo_axis(GizmoMode::Move, &ray_at(tip), Vec3::ZERO, handle_len),
                Some(axis)
            );
            // 0.9 * tol past the tip is more than tol past `handle_len`, so the old pick length
            // (`handle_len`) missed this click.
            let near = tip + 0.9 * tol;
            assert!(near - handle_len > tol);
            assert_eq!(
                pick_gizmo_axis(GizmoMode::Move, &ray_at(near), Vec3::ZERO, handle_len),
                Some(axis)
            );
            // Beyond the tolerance past the drawn tip: no pick.
            assert_eq!(
                pick_gizmo_axis(GizmoMode::Move, &ray_at(tip + 1.1 * tol), Vec3::ZERO, handle_len),
                None
            );
        }
    }

    /// Ray through `point + axis * offset` that crosses `axis`'s ring plane obliquely (`|cos|` to
    /// the ring normal of 0.25, above `EDGE_ON_COS`), so its plane hit lands outside the ring's
    /// pick band without grazing the equatorial ring from behind.
    fn oblique_ray_past(point: Vec3, axis: GizmoAxis, radial: Vec3, tangent: Vec3, offset: f32) -> Ray {
        let n = axis.direction();
        let dir = (-n * 0.25 + radial * 0.88 + tangent * 0.40).normalize();
        let through = point + n * offset;
        Ray::new(through - dir * 400.0, dir)
    }

    #[test]
    fn rotate_grab_handle_is_pickable_where_the_ring_alone_misses() {
        let handle_len = 60.0;
        let radius = ring_radius(handle_len);
        for axis in AXES {
            let (hpos, radial, tangent) = rotate_handle_pos(axis, Vec3::ZERO, radius);
            // 5 LDU off the ring plane at the handle: within the handle tolerance (6.6 LDU here),
            // while the oblique ray's plane hit is well outside the ring's pick band.
            let ray = oblique_ray_past(hpos, axis, radial, tangent, 5.0);
            assert_eq!(
                pick_gizmo_axis(GizmoMode::Rotate, &ray, Vec3::ZERO, handle_len),
                Some(axis),
                "{axis:?} handle"
            );
            // The same construction at the ring's 135 degree point, where there is no handle:
            // the ray must pick nothing, so the handle, not the ring, made the pick above. The
            // exact mirror of the handle is unusable for X and Z: it lies on the Y (equator) ring,
            // which would legitimately be picked. 135 degrees in the ring basis is 45 degrees off
            // every ring intersection (the axis points) and off every handle, so no other ring or
            // handle is near either.
            let (u, v) = ring_basis(axis);
            let (sin, cos) = (3.0 * FRAC_PI_4).sin_cos();
            let far_radial = u * cos + v * sin;
            let far_tangent = -u * sin + v * cos;
            let far = oblique_ray_past(far_radial * radius, axis, far_radial, far_tangent, 5.0);
            assert_eq!(
                pick_gizmo_axis(GizmoMode::Rotate, &far, Vec3::ZERO, handle_len),
                None,
                "{axis:?} no handle"
            );
        }
    }

    #[test]
    fn rotate_y_ring_near_a_x_or_z_handle_picks_that_handle() {
        // Intended by design: the X and Z handles sit on the equator, which is also the Y ring.
        // A face-on click on the Y ring within the handle radius at +X picks the Z handle (and at
        // +Z the X handle) rather than the Y ring.
        let handle_len = 60.0;
        let radius = ring_radius(handle_len);
        // Slightly oblique from above so the handle's segment is not parallel to the ray.
        let dir = (Vec3::NEG_Y + Vec3::new(0.3, 0.0, 0.3)).normalize();
        for (point, expected) in [(Vec3::X * radius, GizmoAxis::Z), (Vec3::Z * radius, GizmoAxis::X)] {
            let (hpos, _, _) = rotate_handle_pos(expected, Vec3::ZERO, radius);
            assert!((hpos - point).length() < 1e-3);
            let ray = Ray::new(point - dir * 400.0, dir);
            assert_eq!(
                pick_gizmo_axis(GizmoMode::Rotate, &ray, Vec3::ZERO, handle_len),
                Some(expected)
            );
        }
    }

    #[test]
    fn rotate_handle_click_on_its_centre_picks_its_axis() {
        let handle_len = 60.0;
        let radius = ring_radius(handle_len);
        for axis in AXES {
            let (hpos, _, _) = rotate_handle_pos(axis, Vec3::ZERO, radius);
            // Look at the handle along its ring's normal (face-on to that ring).
            let dir = -axis.direction();
            let ray = Ray::new(hpos - dir * 400.0, dir);
            assert_eq!(
                pick_gizmo_axis(GizmoMode::Rotate, &ray, Vec3::ZERO, handle_len),
                Some(axis)
            );
        }
    }

    #[test]
    fn rotate_pick_tie_break_prefers_nearer_then_closer_to_ring() {
        let tol = 9.6;
        // First candidate always wins.
        assert!(rotate_candidate_wins((100.0, 5.0, false), None, tol));
        // Clearly nearer along the ray wins even when farther from its ring.
        assert!(rotate_candidate_wins(
            (80.0, 8.0, false),
            Some((100.0, 1.0, false)),
            tol
        ));
        assert!(!rotate_candidate_wins(
            (120.0, 1.0, false),
            Some((100.0, 8.0, false)),
            tol
        ));
        // Within `tol` in depth: the smaller perpendicular distance wins, either way round.
        assert!(rotate_candidate_wins(
            (105.0, 2.0, false),
            Some((100.0, 6.0, false)),
            tol
        ));
        assert!(!rotate_candidate_wins(
            (95.0, 6.0, false),
            Some((100.0, 2.0, false)),
            tol
        ));
        // Depth difference exactly at `tol` still counts as a tie.
        assert!(rotate_candidate_wins(
            (100.0 + tol, 2.0, false),
            Some((100.0, 6.0, false)),
            tol
        ));
        // Equal distance at the same depth keeps the existing best.
        assert!(!rotate_candidate_wins(
            (100.0, 3.0, false),
            Some((100.0, 3.0, false)),
            tol
        ));
    }

    #[test]
    fn rotate_pick_tie_break_handle_beats_ring_within_tol() {
        let tol = 9.6;
        // A handle beats a ring within `tol` in depth even when farther from its own centreline
        // and slightly deeper along the ray.
        assert!(rotate_candidate_wins(
            (105.0, 6.0, true),
            Some((100.0, 1.0, false)),
            tol
        ));
        // Exactly at `tol` is still a tie.
        assert!(rotate_candidate_wins(
            (100.0 + tol, 6.0, true),
            Some((100.0, 1.0, false)),
            tol
        ));
        // A ring never displaces a handle within `tol`, even when closer to its centreline.
        assert!(!rotate_candidate_wins(
            (95.0, 0.0, false),
            Some((100.0, 6.0, true)),
            tol
        ));
        // Outside `tol` a nearer ring beats a handle ...
        assert!(rotate_candidate_wins((80.0, 8.0, false), Some((100.0, 1.0, true)), tol));
        // ... and a nearer handle beats a ring.
        assert!(rotate_candidate_wins((80.0, 8.0, true), Some((100.0, 1.0, false)), tol));
        // A farther handle outside `tol` loses to the nearer ring.
        assert!(!rotate_candidate_wins(
            (120.0, 1.0, true),
            Some((100.0, 8.0, false)),
            tol
        ));
        // Handle vs handle falls back to depth, then perpendicular distance.
        assert!(rotate_candidate_wins((80.0, 5.0, true), Some((100.0, 1.0, true)), tol));
        assert!(rotate_candidate_wins((105.0, 2.0, true), Some((100.0, 6.0, true)), tol));
        assert!(!rotate_candidate_wins((95.0, 6.0, true), Some((100.0, 2.0, true)), tol));
    }
}
