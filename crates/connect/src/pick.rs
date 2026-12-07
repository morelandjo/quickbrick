//! Headless CPU raycast picking: OBB broad-phase followed by Möller–Trumbore triangle narrow-phase (issue #18, D7).

use crate::collision::Obb;
use quickbrick_core::{Affine3A, PlacementId, Vec3};

/// A ray in world LDU space (`direction` must be unit-length).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ray {
    pub origin: Vec3,
    pub direction: Vec3,
}

impl Ray {
    pub fn new(origin: Vec3, direction: Vec3) -> Self {
        Self {
            origin,
            direction: direction.normalize_or_zero(),
        }
    }

    pub fn point_at(&self, t: f32) -> Vec3 {
        self.origin + self.direction * t
    }
}

/// Closest raycast hit on a placed part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickHit {
    pub placement_id: PlacementId,
    /// Ray parameter `t >= 0` (distance in LDU from `ray.origin` along `ray.direction`).
    pub distance: f32,
    /// World-space intersection point in LDU.
    pub point: Vec3,
}

/// One pickable placement in a scene.
#[derive(Debug, Clone, Copy)]
pub struct PickTarget<'a> {
    pub placement_id: PlacementId,
    pub transform: Affine3A,
    pub obb: Obb,
    /// Optional part-local triangles for exact narrow-phase testing after OBB hit.
    /// If `None`, the OBB entry hit is used directly.
    pub local_triangles: Option<&'a [[Vec3; 3]]>,
}

/// Intersect `ray` against an oriented bounding box, returning entry distance `t >= 0` if hit.
pub fn ray_intersect_obb(ray: &Ray, obb: &Obb) -> Option<f32> {
    let delta = obb.center - ray.origin;
    let axes = [
        Vec3::from(obb.axes.x_axis),
        Vec3::from(obb.axes.y_axis),
        Vec3::from(obb.axes.z_axis),
    ];
    let extents = obb.half_extents.to_array();

    let mut t_min = 0.0_f32;
    let mut t_max = f32::INFINITY;

    for i in 0..3 {
        let axis = axes[i];
        let e = axis.dot(delta);
        let f = ray.direction.dot(axis);
        let h = extents[i];

        if f.abs() > 1e-6 {
            let inv_f = 1.0 / f;
            let mut t1 = (e - h) * inv_f;
            let mut t2 = (e + h) * inv_f;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            t_min = t_min.max(t1);
            t_max = t_max.min(t2);
            if t_min > t_max {
                return None;
            }
        } else if -e - h > 0.0 || -e + h < 0.0 {
            return None;
        }
    }

    if t_max < 0.0 { None } else { Some(t_min) }
}

/// Double-sided Möller–Trumbore ray-triangle intersection, returning `t >= 0` if hit.
pub fn ray_intersect_triangle(ray: &Ray, tri: [Vec3; 3]) -> Option<f32> {
    const EPS: f32 = 1e-6;
    let e1 = tri[1] - tri[0];
    let e2 = tri[2] - tri[0];
    let h = ray.direction.cross(e2);
    let a = e1.dot(h);
    if a.abs() < EPS {
        return None;
    }
    let f = 1.0 / a;
    let s = ray.origin - tri[0];
    let u = f * s.dot(h);
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = f * ray.direction.dot(q);
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = f * e2.dot(q);
    if t >= 0.0 { Some(t) } else { None }
}

/// Cast `ray` against `targets` (OBB broad-phase, then exact part-local triangles when supplied)
/// and return the closest [`PickHit`].
pub fn pick_ray(ray: &Ray, targets: &[PickTarget<'_>]) -> Option<PickHit> {
    if ray.direction.length_squared() < 1e-6 {
        return None;
    }

    // 1. Broad-phase OBB filter, sorted nearest-first so we can early-out once `obb_t > best_t`.
    let mut candidates: Vec<(f32, &PickTarget<'_>)> = targets
        .iter()
        .filter_map(|t| ray_intersect_obb(ray, &t.obb).map(|dist| (dist, t)))
        .collect();
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut best: Option<PickHit> = None;

    for (obb_dist, target) in candidates {
        if let Some(cur) = best
            && obb_dist > cur.distance + 1e-3
        {
            break;
        }

        let hit_dist = match target.local_triangles {
            Some(tris) if !tris.is_empty() => {
                // Transform the ray once into part-local coordinates.
                let inv = target.transform.inverse();
                let local_origin = inv.transform_point3(ray.origin);
                let local_dir = inv.transform_vector3(ray.direction);
                let local_dir_len = local_dir.length();
                if local_dir_len < 1e-6 {
                    continue;
                }
                let local_ray = Ray {
                    origin: local_origin,
                    direction: local_dir / local_dir_len,
                };

                let mut closest_local: Option<f32> = None;
                for &tri in tris {
                    if let Some(t_local) = ray_intersect_triangle(&local_ray, tri) {
                        let t_world = t_local / local_dir_len;
                        if closest_local.is_none_or(|best_l| t_world < best_l) {
                            closest_local = Some(t_world);
                        }
                    }
                }
                closest_local
            }
            _ => Some(obb_dist),
        };

        if let Some(distance) = hit_dist
            && best.is_none_or(|cur| distance < cur.distance)
        {
            best = Some(PickHit {
                placement_id: target.placement_id,
                distance,
                point: ray.point_at(distance),
            });
        }
    }

    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collision::DEFAULT_INWARD_TOLERANCE;

    fn box_obb(min: Vec3, max: Vec3, tf: Affine3A) -> Obb {
        Obb::from_local_bounds(min, max, tf, DEFAULT_INWARD_TOLERANCE)
    }

    #[test]
    fn ray_near_rim_hits_unshrunk_box() {
        let min = Vec3::new(-20.0, 0.0, -20.0);
        let max = Vec3::new(20.0, 24.0, 20.0);
        let obb = Obb::from_local_bounds(min, max, Affine3A::IDENTITY, 0.0);
        let target = PickTarget {
            placement_id: PlacementId::from_raw(1),
            transform: Affine3A::IDENTITY,
            obb,
            local_triangles: None,
        };
        let ray = Ray::new(Vec3::new(19.9, 12.0, 200.0), Vec3::new(0.0, 0.0, -1.0));
        assert!(pick_ray(&ray, &[target]).is_some());
    }

    #[test]
    fn picks_closest_part_along_fixed_ray_and_respects_triangle_narrow_phase() {
        // Two bricks along the Z axis: id 1 at z=0 (closer to z=+200), id 2 at z=-60 (behind).
        let min = Vec3::new(-20.0, 0.0, -20.0);
        let max = Vec3::new(20.0, 24.0, 20.0);

        // Front brick only has a single diagonal triangle covering the bottom-left half (x + y <= 4)
        // so a ray hitting the upper-right of its OBB misses its triangle and hits the back brick!
        let slope_tris = [[
            Vec3::new(-20.0, 24.0, 20.0),
            Vec3::new(20.0, 24.0, 20.0),
            Vec3::new(-20.0, 0.0, 20.0),
        ]];
        let back_tris = [
            [
                Vec3::new(-20.0, 0.0, 20.0),
                Vec3::new(20.0, 0.0, 20.0),
                Vec3::new(20.0, 24.0, 20.0),
            ],
            [
                Vec3::new(-20.0, 0.0, 20.0),
                Vec3::new(20.0, 24.0, 20.0),
                Vec3::new(-20.0, 24.0, 20.0),
            ],
        ];

        let tf_front = Affine3A::IDENTITY;
        let tf_back = Affine3A::from_translation(Vec3::new(0.0, 0.0, -60.0));
        let targets = [
            PickTarget {
                placement_id: PlacementId::from_raw(1),
                transform: tf_front,
                obb: box_obb(min, max, tf_front),
                local_triangles: Some(&slope_tris),
            },
            PickTarget {
                placement_id: PlacementId::from_raw(2),
                transform: tf_back,
                obb: box_obb(min, max, tf_back),
                local_triangles: Some(&back_tris),
            },
        ];

        // Ray 1 hits lower-left (-10, 20): hits front brick's triangle (PlacementId 1).
        let ray_front = Ray::new(Vec3::new(-10.0, 20.0, 200.0), Vec3::NEG_Z);
        let hit1 = pick_ray(&ray_front, &targets).unwrap();
        assert_eq!(hit1.placement_id, PlacementId::from_raw(1));
        assert!((hit1.distance - 180.0).abs() < 1e-3);

        // Ray 2 hits upper-right (+10, 4): passes through front OBB, misses front triangle, hits back brick (PlacementId 2)!
        let ray_through = Ray::new(Vec3::new(10.0, 4.0, 200.0), Vec3::NEG_Z);
        let hit2 = pick_ray(&ray_through, &targets).unwrap();
        assert_eq!(hit2.placement_id, PlacementId::from_raw(2));
        assert!((hit2.distance - 240.0).abs() < 1e-3);

        // Ray 3 misses everything.
        let ray_miss = Ray::new(Vec3::new(100.0, 100.0, 200.0), Vec3::NEG_Z);
        assert!(pick_ray(&ray_miss, &targets).is_none());
    }
}
