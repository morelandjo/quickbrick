//! Move and rotate viewport gizmos with grid-step and 90°/45° snapping increments (issue #27).

use crate::selection::SelectionState;
use quickbrick_connect::{GridMode, Ray};
use quickbrick_core::{Affine3A, Command, CommandError, CommandStack, Model, PlacementId, Vec3};
use quickbrick_render::EdgeVertex;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, TAU};

/// Active transform gizmo mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GizmoMode {
    #[default]
    Move,
    Rotate,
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
    pub start_param: f32,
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
        self.drag = Some(GizmoDrag {
            mode: self.mode,
            axis,
            center,
            start_param,
            start_transforms,
            applied_delta: Vec3::ZERO,
            applied_angle_rad: 0.0,
        });
        true
    }

    /// Update the live preview transforms of selected placements during a gizmo drag.
    ///
    /// - In `Move` mode, snaps movement along the active axis to `grid_mode` steps.
    /// - In `Rotate` mode, snaps rotation around the active axis to 90° (or 45° when `fine_45` is `true`).
    pub fn update_drag(&mut self, model: &mut Model, ray: &Ray, grid_mode: GridMode, fine_45: bool) -> bool {
        let Some(drag) = &mut self.drag else {
            return false;
        };
        let cur_param = ray_axis_param(ray, drag.center, drag.axis.direction());
        let raw_delta = cur_param - drag.start_param;

        match drag.mode {
            GizmoMode::Move => {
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
                // Map ~40 LDU of drag along the tangent/axis to 90° before snapping.
                let raw_angle = (raw_delta / 40.0) * FRAC_PI_2;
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

/// Build an affine rotation around `center` about `axis` by `angle_rad`.
pub fn rotation_around_point(center: Vec3, axis: GizmoAxis, angle_rad: f32) -> Affine3A {
    let rot = match axis {
        GizmoAxis::X => Affine3A::from_rotation_x(angle_rad),
        GizmoAxis::Y => Affine3A::from_rotation_y(angle_rad),
        GizmoAxis::Z => Affine3A::from_rotation_z(angle_rad),
    };
    Affine3A::from_translation(center) * rot * Affine3A::from_translation(-center)
}

/// Pick the closest gizmo axis handle hit by `ray` within `pick_radius` LDU.
pub fn pick_gizmo_axis(ray: &Ray, center: Vec3, handle_len: f32) -> Option<GizmoAxis> {
    let threshold = (handle_len * 0.16).max(4.0);
    let mut best: Option<(f32, GizmoAxis)> = None;

    for axis in [GizmoAxis::X, GizmoAxis::Y, GizmoAxis::Z] {
        let end = center + axis.direction() * handle_len;
        let dist = ray_segment_distance(ray, center, end);
        if dist <= threshold && best.is_none_or(|(b, _)| dist < b) {
            best = Some((dist, axis));
        }
    }
    best.map(|(_, a)| a)
}

/// Generate viewport [`EdgeVertex`] geometry for the Move or Rotate gizmo at `center`.
pub fn build_gizmo_edges(
    mode: GizmoMode,
    center: Vec3,
    handle_len: f32,
    active_axis: Option<GizmoAxis>,
) -> Vec<EdgeVertex> {
    let mut verts = Vec::new();
    match mode {
        GizmoMode::Move => {
            for axis in [GizmoAxis::X, GizmoAxis::Y, GizmoAxis::Z] {
                let col = axis.color(active_axis == Some(axis));
                let dir = axis.direction();
                let tip = center + dir * handle_len;
                verts.push(EdgeVertex {
                    position: center.to_array(),
                    color: col,
                });
                verts.push(EdgeVertex {
                    position: tip.to_array(),
                    color: col,
                });
                // Small arrowhead barbs
                let perp = if dir.x.abs() < 0.5 { Vec3::X } else { Vec3::Z };
                let head = handle_len * 0.18;
                for sign in [-1.0_f32, 1.0] {
                    let barb = tip - dir * head + perp * (head * 0.5 * sign);
                    verts.push(EdgeVertex {
                        position: tip.to_array(),
                        color: col,
                    });
                    verts.push(EdgeVertex {
                        position: barb.to_array(),
                        color: col,
                    });
                }
            }
        }
        GizmoMode::Rotate => {
            const SEGMENTS: usize = 24;
            let radius = handle_len * 0.85;
            for axis in [GizmoAxis::X, GizmoAxis::Y, GizmoAxis::Z] {
                let col = axis.color(active_axis == Some(axis));
                let (u, v) = match axis {
                    GizmoAxis::X => (Vec3::Y, Vec3::Z),
                    GizmoAxis::Y => (Vec3::X, Vec3::Z),
                    GizmoAxis::Z => (Vec3::X, Vec3::Y),
                };
                for i in 0..SEGMENTS {
                    let a0 = (i as f32 / SEGMENTS as f32) * TAU;
                    let a1 = ((i + 1) as f32 / SEGMENTS as f32) * TAU;
                    let p0 = center + (u * a0.cos() + v * a0.sin()) * radius;
                    let p1 = center + (u * a1.cos() + v * a1.sin()) * radius;
                    verts.push(EdgeVertex {
                        position: p0.to_array(),
                        color: col,
                    });
                    verts.push(EdgeVertex {
                        position: p1.to_array(),
                        color: col,
                    });
                }
            }
        }
    }
    verts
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

/// Shortest Euclidean distance between `ray` (`t >= 0`) and segment `[seg_a, seg_b]`.
fn ray_segment_distance(ray: &Ray, seg_a: Vec3, seg_b: Vec3) -> f32 {
    let seg = seg_b - seg_a;
    let seg_len_sq = seg.length_squared();
    if seg_len_sq < 1e-6 {
        let t = (seg_a - ray.origin).dot(ray.direction).max(0.0);
        return ray.point_at(t).distance(seg_a);
    }
    let axis_dir = seg / seg_len_sq.sqrt();
    let s = ray_axis_param(ray, seg_a, axis_dir).clamp(0.0, seg_len_sq.sqrt());
    let pt_on_seg = seg_a + axis_dir * s;
    let t = (pt_on_seg - ray.origin).dot(ray.direction).max(0.0);
    ray.point_at(t).distance(pt_on_seg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickbrick_core::{ColorId, PartId};

    #[test]
    fn move_gizmo_snaps_by_grid_steps_and_undoes_as_one_batch() {
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let id1 = model.insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY);
        let id2 = model.insert(
            PartId::from("3001.dat"),
            ColorId(14),
            Affine3A::from_translation(Vec3::new(0.0, -24.0, 0.0)),
        );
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
    fn rotate_gizmo_snaps_to_90_and_45_degrees_and_picks_axes() {
        assert!((snap_rotate_angle(1.3, false) - FRAC_PI_2).abs() < 1e-5);
        assert!((snap_rotate_angle(0.7, true) - FRAC_PI_4).abs() < 1e-5);

        let ray_x = Ray::new(Vec3::new(30.0, 0.0, 200.0), Vec3::NEG_Z);
        assert_eq!(pick_gizmo_axis(&ray_x, Vec3::ZERO, 60.0), Some(GizmoAxis::X));

        let ray_y = Ray::new(Vec3::new(0.0, -30.0, 200.0), Vec3::NEG_Z);
        assert_eq!(pick_gizmo_axis(&ray_y, Vec3::ZERO, 60.0), Some(GizmoAxis::Y));
    }
}
