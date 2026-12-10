//! Ghost part placement interaction: cursor ray -> snap -> collision check -> undoable commit (issue #25).

use quickbrick_connect::{
    CollisionWorld, DEFAULT_INWARD_TOLERANCE, GridMode, Obb, PartConnectivity, PickHit, Ray, SnapSolver, WorldConnector,
};
use quickbrick_core::{
    Affine3A, ColorId, Command, CommandError, CommandStack, Model, PartId, Placement, PlacementId, Vec3,
};
use std::f32::consts::FRAC_PI_4;

/// Active ghost part preview following the cursor before the user clicks to commit.
#[derive(Debug, Clone)]
pub struct GhostPlacement {
    pub part_id: String,
    /// Rotation around the vertical Y axis in 45° steps (`2` steps = 90°).
    pub rotation_steps_45: i32,
    pub grid_mode: GridMode,
    pub transform: Affine3A,
    pub colliding: bool,
    pub snapped_to: Option<PlacementId>,
}

/// Error when attempting to commit a ghost placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementCommitError {
    Colliding,
    Command(CommandError),
}

impl GhostPlacement {
    pub fn new(part_id: String, grid_mode: GridMode) -> Self {
        Self {
            part_id,
            rotation_steps_45: 0,
            grid_mode,
            transform: Affine3A::IDENTITY,
            colliding: false,
            snapped_to: None,
        }
    }

    /// Rotate the ghost part around Y by `delta_45_steps * 45°` (e.g. `+2` for +90°).
    pub fn rotate_steps(&mut self, delta_45_steps: i32) {
        self.rotation_steps_45 = (self.rotation_steps_45 + delta_45_steps).rem_euclid(8);
    }

    pub fn rotation_matrix(&self) -> Affine3A {
        Affine3A::from_rotation_y((self.rotation_steps_45 as f32) * FRAC_PI_4)
    }

    /// Update the ghost's snapped `transform` and `colliding` flag from a cursor ray,
    /// optional raycast hit on an existing part, and ground plane `y = ground_y`.
    #[allow(clippy::too_many_arguments)]
    pub fn update_from_ray(
        &mut self,
        ray: &Ray,
        pick_hit: Option<PickHit>,
        ground_y: f32,
        incoming_conn: &PartConnectivity,
        incoming_body_bounds: (Vec3, Vec3),
        scene_connectors: &[WorldConnector],
        collision_world: &CollisionWorld,
    ) {
        let part_height = (incoming_body_bounds.1.y - incoming_body_bounds.0.y).max(0.0);

        let raw_pos = if let Some(hit) = pick_hit {
            // Place bottom of incoming brick near the hit point (lifting by part_height along -Y).
            Vec3::new(hit.point.x, hit.point.y - part_height, hit.point.z)
        } else if let Some(ground_pt) = intersect_horizontal_plane(ray, ground_y) {
            Vec3::new(ground_pt.x, ground_y - part_height, ground_pt.z)
        } else {
            Vec3::from(self.transform.translation)
        };

        let target = Affine3A::from_translation(raw_pos) * self.rotation_matrix();
        let snap = SnapSolver::solve(incoming_conn, target, scene_connectors, 24.0, self.grid_mode);

        self.transform = snap.transform;
        self.snapped_to = snap.snapped_to;

        let obb = Obb::from_local_bounds(
            incoming_body_bounds.0,
            incoming_body_bounds.1,
            self.transform,
            DEFAULT_INWARD_TOLERANCE,
        );
        self.colliding = collision_world.collides(&obb, None);
    }

    /// Commit the ghost placement to `model` via `stack` if it does not collide.
    pub fn commit(
        &self,
        model: &mut Model,
        stack: &mut CommandStack,
        color: ColorId,
    ) -> Result<PlacementId, PlacementCommitError> {
        if self.colliding {
            return Err(PlacementCommitError::Colliding);
        }
        let id = model
            .allocate_id()
            .map_err(|e| PlacementCommitError::Command(e.into()))?;
        let placement = Placement {
            id,
            part: PartId::from(self.part_id.as_str()),
            color,
            transform: self.transform,
            step: model.last_step(),
        };
        stack
            .execute(model, Command::add(placement))
            .map_err(PlacementCommitError::Command)?;
        Ok(id)
    }
}

/// Intersect `ray` with the horizontal plane `y = plane_y` (returns `None` if parallel or behind).
pub fn intersect_horizontal_plane(ray: &Ray, plane_y: f32) -> Option<Vec3> {
    if ray.direction.y.abs() < 1e-5 {
        return None;
    }
    let t = (plane_y - ray.origin.y) / ray.direction.y;
    if t >= 0.0 { Some(ray.point_at(t)) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickbrick_connect::{ConnectivitySource, Connector, world_connectors};
    use quickbrick_core::Mat3A;

    fn brick_2x4() -> (PartConnectivity, (Vec3, Vec3)) {
        let mut conns = Vec::new();
        for x in [-30.0, -10.0, 10.0, 30.0] {
            for z in [-10.0, 10.0] {
                conns.push(Connector::stud(Vec3::new(x, 0.0, z), Mat3A::IDENTITY));
                conns.push(Connector::tube(Vec3::new(x, 24.0, z), Mat3A::IDENTITY));
            }
        }
        (
            PartConnectivity::new(PartId::from("3001.dat"), conns, ConnectivitySource::Inferred),
            (Vec3::new(-40.0, 0.0, -20.0), Vec3::new(40.0, 24.0, 20.0)),
        )
    }

    #[test]
    fn ghost_snaps_onto_brick_commits_undoably_and_refuses_collisions() {
        let (conn, bounds) = brick_2x4();
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let base_id = model
            .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();

        let scene_conns = world_connectors(base_id, &conn, Affine3A::IDENTITY);
        let mut world = CollisionWorld::new();
        world.insert(
            base_id,
            Obb::from_local_bounds(bounds.0, bounds.1, Affine3A::IDENTITY, DEFAULT_INWARD_TOLERANCE),
        );

        let mut ghost = GhostPlacement::new("3001.dat".to_owned(), GridMode::MediumPlate);

        // Ray hitting the top face of base brick at (2, 0, -1) -> snaps to (0, -24, 0), no collision!
        let ray = Ray::new(Vec3::new(2.0, -100.0, -1.0), Vec3::Y);
        let hit = PickHit {
            placement_id: base_id,
            distance: 100.0,
            point: Vec3::new(2.0, 0.0, -1.0),
        };
        ghost.update_from_ray(&ray, Some(hit), 24.0, &conn, bounds, &scene_conns, &world);
        assert_eq!(ghost.snapped_to, Some(base_id));
        assert!(!ghost.colliding);
        assert_eq!(Vec3::from(ghost.transform.translation), Vec3::new(0.0, -24.0, 0.0));

        // Commit places the brick via CommandStack and is undoable.
        let placed_id = ghost.commit(&mut model, &mut stack, ColorId(14)).unwrap();
        assert_eq!(model.len(), 2);
        assert_eq!(model.get(placed_id).unwrap().color, ColorId(14));
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(model.len(), 1);

        // Rotate key increments 90° (2 steps of 45°).
        ghost.rotate_steps(2);
        assert_eq!(ghost.rotation_steps_45, 2);

        // If a placement collides, `commit` refuses it with `PlacementCommitError::Colliding`.
        ghost.colliding = true;
        assert_eq!(
            ghost.commit(&mut model, &mut stack, ColorId(1)),
            Err(PlacementCommitError::Colliding)
        );
    }

    #[test]
    fn update_from_ray_detects_collisions_on_the_committed_transform() {
        let (conn, bounds) = brick_2x4();
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let base_id = model
            .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        let mut world = CollisionWorld::new();
        world.insert(
            base_id,
            Obb::from_local_bounds(bounds.0, bounds.1, Affine3A::IDENTITY, DEFAULT_INWARD_TOLERANCE),
        );
        // No scene connectors, so the ghost falls back to the grid on the ground plane y = 24,
        // which puts its body at y 0..24 (the same space as the base brick).
        let no_conns: Vec<WorldConnector> = Vec::new();
        let mut ghost = GhostPlacement::new("3001.dat".to_owned(), GridMode::MediumPlate);

        let down_onto_base = Ray::new(Vec3::new(0.0, -200.0, 0.0), Vec3::Y);
        ghost.update_from_ray(&down_onto_base, None, 24.0, &conn, bounds, &no_conns, &world);
        assert_eq!(ghost.snapped_to, None);
        assert!(
            ghost.colliding,
            "grid-fallback transform overlapping the base must collide"
        );
        let expected = Obb::from_local_bounds(bounds.0, bounds.1, ghost.transform, DEFAULT_INWARD_TOLERANCE);
        assert!(world.collides(&expected, None));

        assert_eq!(
            ghost.commit(&mut model, &mut stack, ColorId(4)),
            Err(PlacementCommitError::Colliding)
        );

        let down_on_clear_ground = Ray::new(Vec3::new(200.0, -200.0, 0.0), Vec3::Y);
        ghost.update_from_ray(&down_on_clear_ground, None, 24.0, &conn, bounds, &no_conns, &world);
        assert!(!ghost.colliding, "transform clear of the base must not collide");
        let id = ghost.commit(&mut model, &mut stack, ColorId(4)).unwrap();
        assert_eq!(model.get(id).unwrap().transform, ghost.transform);
    }

    #[test]
    fn a_brick_added_to_a_stepped_model_joins_the_last_step() {
        use quickbrick_ldraw::{open_model_str, save_model_mpd};

        let stepped = "1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n0 STEP\n\
                       1 4 0 -24 0 1 0 0 0 1 0 0 0 1 3001.dat\n0 STEP\n\
                       1 4 0 -48 0 1 0 0 0 1 0 0 0 1 3001.dat\n";
        let steps = |m: &Model| m.placements().iter().map(|p| p.step).collect::<Vec<_>>();
        let mut model = open_model_str(stepped, Some("stepped.ldr")).unwrap();
        let mut stack = CommandStack::new();
        let ghost = GhostPlacement::new("3002.dat".to_owned(), GridMode::MediumPlate);
        ghost.commit(&mut model, &mut stack, ColorId(1)).unwrap();
        assert_eq!(steps(&model), [0, 1, 2, 2]);

        let saved = save_model_mpd(&model, "stepped.mpd").unwrap();
        let reloaded = open_model_str(&saved, Some("stepped.mpd")).unwrap();
        assert_eq!(steps(&reloaded), [0, 1, 2, 2]);

        // Undoing a delete restores the removed brick's own step, at its own place in the list.
        let first = model.placements()[0].id;
        stack.execute(&mut model, Command::Remove(first)).unwrap();
        assert_eq!(steps(&model), [1, 2, 2]);
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(steps(&model), [0, 1, 2, 2]);

        // The first brick of an empty model is in step 0.
        let mut empty = Model::new();
        ghost.commit(&mut empty, &mut CommandStack::new(), ColorId(1)).unwrap();
        assert_eq!(steps(&empty), [0]);
    }
}
