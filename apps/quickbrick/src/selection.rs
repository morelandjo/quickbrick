//! Multi-mode selection (click, add, window, by colour, by type, by connected) and OBB highlight (issue #26).

use quickbrick_connect::{Obb, WorldConnector};
use quickbrick_core::{Model, PlacementId, Vec3};
use quickbrick_render::{Camera, EdgeVertex};
use std::collections::{BTreeSet, VecDeque};

/// Active click-selection mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionMode {
    #[default]
    Single,
    ByColour,
    ByType,
    ByConnected,
}

/// Set of currently selected placements plus selection mode.
#[derive(Debug, Clone, Default)]
pub struct SelectionState {
    selected: BTreeSet<PlacementId>,
    pub mode: SelectionMode,
}

impl SelectionState {
    pub fn clear(&mut self) {
        self.selected.clear();
    }

    /// Drop selected IDs that no longer exist in `model` (after undo/redo removed them).
    pub fn retain_existing(&mut self, model: &Model) {
        self.selected.retain(|id| model.get(*id).is_some());
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    pub fn contains(&self, id: PlacementId) -> bool {
        self.selected.contains(&id)
    }

    /// Click selection: replaces selection unless `additive` (Shift-click) toggles `id`.
    pub fn select_single(&mut self, id: PlacementId, additive: bool) {
        if additive {
            if !self.selected.remove(&id) {
                self.selected.insert(id);
            }
        } else {
            self.selected.clear();
            self.selected.insert(id);
        }
    }

    /// Select all placements sharing the same [`quickbrick_core::ColorId`] as `seed`.
    pub fn select_by_colour(&mut self, model: &Model, seed: PlacementId, additive: bool) {
        let Some(target_color) = model.get(seed).map(|p| p.color) else {
            return;
        };
        if !additive {
            self.selected.clear();
        }
        for p in model.placements() {
            if p.color == target_color {
                self.selected.insert(p.id);
            }
        }
    }

    /// Select all placements sharing the same [`quickbrick_core::PartId`] as `seed`.
    pub fn select_by_type(&mut self, model: &Model, seed: PlacementId, additive: bool) {
        let Some(target_part) = model.get(seed).map(|p| p.part.as_str().to_ascii_lowercase()) else {
            return;
        };
        if !additive {
            self.selected.clear();
        }
        for p in model.placements() {
            if p.part.as_str().eq_ignore_ascii_case(&target_part) {
                self.selected.insert(p.id);
            }
        }
    }

    /// Select all placements transitively connected to `seed` via mating stud/tube connectors (BFS).
    pub fn select_by_connected(&mut self, seed: PlacementId, world_connectors: &[WorldConnector], additive: bool) {
        if !additive {
            self.selected.clear();
        }
        let mut visited: BTreeSet<PlacementId> = BTreeSet::new();
        let mut queue = VecDeque::new();
        visited.insert(seed);
        queue.push_back(seed);

        while let Some(cur) = queue.pop_front() {
            let cur_conns: Vec<&WorldConnector> = world_connectors.iter().filter(|wc| wc.placement_id == cur).collect();
            for other in world_connectors {
                if visited.contains(&other.placement_id) {
                    continue;
                }
                let touches = cur_conns.iter().any(|c| {
                    c.connector.gender != other.connector.gender
                        && c.connector.position.distance_squared(other.connector.position) <= 1.0
                });
                if touches {
                    visited.insert(other.placement_id);
                    queue.push_back(other.placement_id);
                }
            }
        }

        self.selected.extend(visited);
    }

    /// Select all placements whose projected center falls inside the NDC rectangle
    /// `[ndc_min_x..=ndc_max_x] x [ndc_min_y..=ndc_max_y]`.
    pub fn select_window(
        &mut self,
        model: &Model,
        camera: &Camera,
        aspect: f32,
        ndc_min: (f32, f32),
        ndc_max: (f32, f32),
        additive: bool,
    ) {
        if !additive {
            self.selected.clear();
        }
        let vp = camera.view_proj(aspect);
        let (x0, x1) = (ndc_min.0.min(ndc_max.0), ndc_min.0.max(ndc_max.0));
        let (y0, y1) = (ndc_min.1.min(ndc_max.1), ndc_min.1.max(ndc_max.1));

        for p in model.placements() {
            let pos = Vec3::from(p.transform.translation);
            let ndc = vp.project_point3(pos);
            if ndc.x >= x0 && ndc.x <= x1 && ndc.y >= y0 && ndc.y <= y1 && (0.0..=1.0).contains(&ndc.z) {
                self.selected.insert(p.id);
            }
        }
    }
}

/// Emit 12 wireframe [`EdgeVertex`] line segments outlining an [`Obb`] for viewport selection highlight.
pub fn build_obb_highlight_edges(obb: &Obb, color: [f32; 4]) -> Vec<EdgeVertex> {
    let ax = Vec3::from(obb.axes.x_axis) * (obb.half_extents.x + 0.5);
    let ay = Vec3::from(obb.axes.y_axis) * (obb.half_extents.y + 0.5);
    let az = Vec3::from(obb.axes.z_axis) * (obb.half_extents.z + 0.5);
    let c = obb.center;

    let corners = [
        c - ax - ay - az, // 0
        c + ax - ay - az, // 1
        c + ax + ay - az, // 2
        c - ax + ay - az, // 3
        c - ax - ay + az, // 4
        c + ax - ay + az, // 5
        c + ax + ay + az, // 6
        c - ax + ay + az, // 7
    ];
    let pairs = [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 0),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 4),
        (0, 4),
        (1, 5),
        (2, 6),
        (3, 7),
    ];

    let mut out = Vec::with_capacity(24);
    for (a, b) in pairs {
        out.push(EdgeVertex {
            position: corners[a].to_array(),
            color,
        });
        out.push(EdgeVertex {
            position: corners[b].to_array(),
            color,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickbrick_connect::{ConnectivitySource, Connector, PartConnectivity, world_connectors};
    use quickbrick_core::{Affine3A, ColorId, Mat3A, PartId};
    use quickbrick_render::CameraPreset;

    #[test]
    fn retain_existing_drops_removed_ids() {
        let mut model = Model::new();
        let a = model.insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY);
        let b = model.insert(
            PartId::from("3001.dat"),
            ColorId(4),
            Affine3A::from_translation(Vec3::new(100.0, 0.0, 0.0)),
        );
        let mut sel = SelectionState::default();
        sel.select_single(a, false);
        sel.select_single(b, true);
        assert_eq!(sel.len(), 2);
        assert!(model.remove(b).is_some());
        sel.retain_existing(&model);
        assert_eq!(sel.len(), 1);
        assert!(sel.contains(a));
        assert!(!sel.contains(b));
    }

    #[test]
    fn all_six_selection_modes_work() {
        let mut model = Model::new();
        let id1 = model.insert(
            PartId::from("3001.dat"),
            ColorId(4),
            Affine3A::from_translation(Vec3::new(0.0, 0.0, 0.0)),
        );
        let id2 = model.insert(
            PartId::from("3001.dat"),
            ColorId(14),
            Affine3A::from_translation(Vec3::new(0.0, -24.0, 0.0)),
        );
        let id3 = model.insert(
            PartId::from("3003.dat"),
            ColorId(4),
            Affine3A::from_translation(Vec3::new(200.0, 0.0, 0.0)),
        );

        let mut sel = SelectionState::default();

        // 1. Click & 2. Additive click
        sel.select_single(id1, false);
        assert_eq!(sel.len(), 1);
        sel.select_single(id2, true);
        assert_eq!(sel.len(), 2);
        sel.select_single(id1, true); // toggle off
        assert_eq!(sel.len(), 1);
        assert!(sel.contains(id2));

        // 3. By colour (Red -> id1 and id3)
        sel.select_by_colour(&model, id1, false);
        assert_eq!(sel.len(), 2);
        assert!(sel.contains(id1) && sel.contains(id3));

        // 4. By type (3001.dat -> id1 and id2)
        sel.select_by_type(&model, id1, false);
        assert_eq!(sel.len(), 2);
        assert!(sel.contains(id1) && sel.contains(id2));

        // 5. By connected (id1 stacked with id2, id3 is far away)
        let brick = PartConnectivity::new(
            PartId::from("3001.dat"),
            vec![
                Connector::stud(Vec3::new(0.0, 0.0, 0.0), Mat3A::IDENTITY),
                Connector::tube(Vec3::new(0.0, 24.0, 0.0), Mat3A::IDENTITY),
            ],
            ConnectivitySource::Inferred,
        );
        let mut scene_conns = world_connectors(id1, &brick, model.get(id1).unwrap().transform);
        scene_conns.extend(world_connectors(id2, &brick, model.get(id2).unwrap().transform));
        scene_conns.extend(world_connectors(id3, &brick, model.get(id3).unwrap().transform));

        sel.select_by_connected(id1, &scene_conns, false);
        assert_eq!(sel.len(), 2);
        assert!(sel.contains(id1) && sel.contains(id2));
        assert!(!sel.contains(id3));

        // 6. Window selection covering the origin picks id1 & id2, not far-off id3.
        let mut cam = Camera::default();
        cam.set_preset(CameraPreset::Front);
        cam.target = Vec3::new(0.0, -12.0, 0.0);
        cam.distance = 300.0;
        sel.select_window(&model, &cam, 1.0, (-0.5, -0.5), (0.5, 0.5), false);
        assert!(sel.contains(id1) && sel.contains(id2));
        assert!(!sel.contains(id3));
    }
}
