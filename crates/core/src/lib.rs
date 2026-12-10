//! Document model: parts, colors, placements and the `Model` that holds them.
//!
//! Layer 0 (lowest). This crate depends on nothing else in the workspace and has no
//! I/O, rendering or UI code, so every other crate can build on it.
//!
//! Units and axes follow LDraw (see RFC 0001):
//! - 1 stud = 20 LDU horizontally (`X`, `Z`), 1 plate = 8 LDU vertically (`-Y` up), 1 brick = 24 LDU.
//! - Placement transforms are stored natively as [`glam::Affine3A`] in LDU.

use std::fmt;

pub mod color;
pub mod command;
pub mod stud;

pub use color::{ColorDef, ColorFinish, ColorTable, EdgeColorSpec, ResolvedColor};
pub use command::{Command, CommandError, CommandStack};
pub use glam::{Affine3A, Mat3A, Mat4, Vec3, Vec3A};
pub use stud::{StudPrimitive, classify_stud_primitive, is_male_system_stud, is_standard_stud};

/// LDraw units (LDU) per stud on the horizontal (`X`/`Z`) grid.
pub const LDU_PER_STUD: i32 = 20;
/// LDU height of one plate along the vertical (`Y`) axis.
pub const LDU_PER_PLATE: i32 = 8;
/// LDU height of one brick (three plates).
pub const LDU_PER_BRICK: i32 = 24;

/// A discrete position on the stud grid, aligned with LDraw axes.
///
/// `x` and `z` are in horizontal studs (20 LDU each); `y` is in vertical plates (8 LDU each,
/// with `-Y` pointing up as in LDraw).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct StudPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl StudPos {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    /// Convert to LDraw units `(x, y, z)`.
    pub const fn to_ldu(self) -> (i32, i32, i32) {
        (self.x * LDU_PER_STUD, self.y * LDU_PER_PLATE, self.z * LDU_PER_STUD)
    }

    /// Convert to an LDraw-space [`Vec3`] in LDU.
    pub const fn to_vec3(self) -> Vec3 {
        let (x, y, z) = self.to_ldu();
        Vec3::new(x as f32, y as f32, z as f32)
    }
}

/// An LDraw color code (or direct RGB color `0x02RRGGBB`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ColorId(pub u32);

impl ColorId {
    /// Main color (`16`): inherits the color of the referencing sub-file.
    pub const MAIN: Self = Self(16);
    /// Edge color (`24`): inherits the complement/edge color of the referencing sub-file.
    pub const EDGE: Self = Self(24);
    /// Mask prefix for LDraw direct RGB colors (`0x02RRGGBB`).
    const DIRECT_RGB_MASK: u32 = 0xFF00_0000;
    const DIRECT_RGB_PREFIX: u32 = 0x0200_0000;

    /// Construct a direct RGB LDraw color (`0x02RRGGBB`).
    pub const fn from_direct_rgb(r: u8, g: u8, b: u8) -> Self {
        Self(Self::DIRECT_RGB_PREFIX | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
    }

    /// If this is a direct RGB color (`0x02RRGGBB`), return `(r, g, b)`.
    pub const fn to_direct_rgb(self) -> Option<(u8, u8, u8)> {
        if (self.0 & Self::DIRECT_RGB_MASK) == Self::DIRECT_RGB_PREFIX {
            let r = ((self.0 >> 16) & 0xFF) as u8;
            let g = ((self.0 >> 8) & 0xFF) as u8;
            let b = (self.0 & 0xFF) as u8;
            Some((r, g, b))
        } else {
            None
        }
    }
}

/// A part identifier, such as `3001.dat`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PartId(pub String);

impl PartId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for PartId {
    fn from(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl From<String> for PartId {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// Stable, session-scoped identifier for a [`Placement`] in a [`Model`].
///
/// Allocated monotonically by [`Model::insert`]; not persisted to `.ldr`/`.mpd` files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlacementId(u64);

impl PlacementId {
    /// Construct a `PlacementId` from a raw `u64` (useful for tests and deserialization).
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Return the underlying `u64` value.
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for PlacementId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Convert an LDraw line-type-1 transform `[x, y, z, a, b, c, d, e, f, g, h, i]`
/// into a [`glam::Affine3A`].
///
/// In LDraw, a point `(px, py, pz)` transforms as:
/// - `x' = a*px + b*py + c*pz + x`
/// - `y' = d*px + e*py + f*pz + y`
/// - `z' = g*px + h*py + i*pz + z`
pub fn transform_from_ldraw(m: [f32; 12]) -> Affine3A {
    let [x, y, z, a, b, c, d, e, f, g, h, i] = m;
    Affine3A {
        matrix3: Mat3A::from_cols(Vec3A::new(a, d, g), Vec3A::new(b, e, h), Vec3A::new(c, f, i)),
        translation: Vec3A::new(x, y, z),
    }
}

/// Convert a [`glam::Affine3A`] into LDraw line-type-1 order
/// `[x, y, z, a, b, c, d, e, f, g, h, i]`.
pub fn transform_to_ldraw(t: Affine3A) -> [f32; 12] {
    let c0 = t.matrix3.x_axis;
    let c1 = t.matrix3.y_axis;
    let c2 = t.matrix3.z_axis;
    let tr = t.translation;
    [
        tr.x, tr.y, tr.z, // translation
        c0.x, c1.x, c2.x, // row 0: a, b, c
        c0.y, c1.y, c2.y, // row 1: d, e, f
        c0.z, c1.z, c2.z, // row 2: g, h, i
    ]
}

/// One part instance in a [`Model`].
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    pub id: PlacementId,
    pub part: PartId,
    pub color: ColorId,
    /// LDraw-native affine transform in LDU (`-Y` up).
    pub transform: Affine3A,
    /// Zero-based build step index from LDraw `0 STEP` directives (`0` when no steps are present).
    pub step: u32,
}

/// Error returned when [`Model`]'s monotonic [`PlacementId`] counter has reached `u64::MAX`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdOverflowError;

impl fmt::Display for IdOverflowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "placement ID counter exhausted (u64::MAX)")
    }
}

impl std::error::Error for IdOverflowError {}

/// A whole model: an ordered collection of placements with stable [`PlacementId`]s.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    placements: Vec<Placement>,
    /// Next ID to allocate, or `None` once `u64::MAX` has been allocated.
    next_id: Option<u64>,
}

impl Default for Model {
    fn default() -> Self {
        Self::new()
    }
}

impl Model {
    /// Create an empty model.
    pub const fn new() -> Self {
        Self {
            placements: Vec::new(),
            next_id: Some(1),
        }
    }

    /// Number of placements in the model.
    pub fn len(&self) -> usize {
        self.placements.len()
    }

    /// Returns `true` if the model has no placements.
    pub fn is_empty(&self) -> bool {
        self.placements.is_empty()
    }

    /// Slice of all placements in insertion order.
    pub fn placements(&self) -> &[Placement] {
        &self.placements
    }

    /// Iterate over all placements in insertion order.
    pub fn iter(&self) -> std::slice::Iter<'_, Placement> {
        self.placements.iter()
    }

    /// Look up a placement by its [`PlacementId`].
    pub fn get(&self, id: PlacementId) -> Option<&Placement> {
        self.placements.iter().find(|p| p.id == id)
    }

    /// Look up a mutable placement by its [`PlacementId`].
    pub fn get_mut(&mut self, id: PlacementId) -> Option<&mut Placement> {
        self.placements.iter_mut().find(|p| p.id == id)
    }

    /// Allocate a fresh monotonic [`PlacementId`] without inserting a placement yet, returning
    /// [`IdOverflowError`] if the `u64` ID space has been exhausted (the model is left unchanged).
    pub fn allocate_id(&mut self) -> Result<PlacementId, IdOverflowError> {
        let raw = self.next_id.ok_or(IdOverflowError)?;
        self.next_id = raw.checked_add(1);
        Ok(PlacementId(raw))
    }

    /// Peek at the next raw ID that would be allocated (useful for tests/diagnostics).
    pub const fn peek_next_id(&self) -> u64 {
        match self.next_id {
            Some(id) => id,
            None => u64::MAX,
        }
    }

    /// Number of build steps represented in this model (`0` if empty, `1` if no `0 STEP` markers
    /// exist, or `max_step + 1` when multiple steps are present).
    pub fn manual_step_count(&self) -> usize {
        self.placements
            .iter()
            .map(|p| p.step)
            .max()
            .map_or(0, |max_step| max_step as usize + 1)
    }

    /// Build step of the last placement in the list (`0` when the model is empty). New and pasted
    /// placements take this step, so steps never decrease along the list; a saved file only
    /// records where the step changes, so a decrease would reload as a new, later step.
    pub fn last_step(&self) -> u32 {
        self.placements.last().map_or(0, |p| p.step)
    }

    /// Insert a new placement (at step `0`) and return its newly allocated [`PlacementId`], or
    /// [`IdOverflowError`] if the ID counter is exhausted (the model is left unchanged).
    pub fn insert(
        &mut self,
        part: PartId,
        color: ColorId,
        transform: Affine3A,
    ) -> Result<PlacementId, IdOverflowError> {
        self.insert_at_step(part, color, transform, 0)
    }

    /// Insert a new placement at build `step` (0-based) and return its newly allocated
    /// [`PlacementId`], or [`IdOverflowError`] if the ID counter is exhausted.
    pub fn insert_at_step(
        &mut self,
        part: PartId,
        color: ColorId,
        transform: Affine3A,
        step: u32,
    ) -> Result<PlacementId, IdOverflowError> {
        let id = self.allocate_id()?;
        self.placements.push(Placement {
            id,
            part,
            color,
            transform,
            step,
        });
        Ok(id)
    }

    /// Insert a placement with a predetermined [`PlacementId`] (for example when undoing a removal).
    ///
    /// Returns `false` without modifying the model if a placement with the same ID already exists.
    /// Advances the internal ID allocator past `placement.id` so future [`Self::insert`] calls never collide.
    pub fn insert_with_id(&mut self, placement: Placement) -> bool {
        self.insert_at_with_id(self.placements.len(), placement)
    }

    /// Insert a placement with a predetermined [`PlacementId`] at a specific position (clamped to `len`).
    pub fn insert_at_with_id(&mut self, index: usize, placement: Placement) -> bool {
        if self.get(placement.id).is_some() {
            return false;
        }
        match placement.id.0.checked_add(1) {
            Some(next_needed) => {
                if self.next_id.is_some_and(|cur| next_needed > cur) {
                    self.next_id = Some(next_needed);
                }
            }
            None => {
                self.next_id = None;
            }
        }
        let pos = index.min(self.placements.len());
        self.placements.insert(pos, placement);
        true
    }

    /// Remove and return the placement with the given [`PlacementId`], preserving the order of
    /// remaining placements.
    pub fn remove(&mut self, id: PlacementId) -> Option<Placement> {
        self.remove_with_index(id).map(|(_, p)| p)
    }

    /// Remove and return `(original_index, placement)` for the given [`PlacementId`].
    pub fn remove_with_index(&mut self, id: PlacementId) -> Option<(usize, Placement)> {
        let idx = self.placements.iter().position(|p| p.id == id)?;
        Some((idx, self.placements.remove(idx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stud_pos_converts_to_ldu_in_ldraw_axes() {
        assert_eq!(StudPos::new(2, -3, 4).to_ldu(), (40, -24, 80));
        assert_eq!(StudPos::new(2, -3, 4).to_vec3(), Vec3::new(40.0, -24.0, 80.0));
        assert_eq!(LDU_PER_BRICK, 3 * LDU_PER_PLATE);
    }

    #[test]
    fn color_id_direct_rgb_round_trip() {
        let direct = ColorId::from_direct_rgb(0x12, 0x34, 0xAB);
        assert_eq!(direct.0, 0x0212_34AB);
        assert_eq!(direct.to_direct_rgb(), Some((0x12, 0x34, 0xAB)));
        assert_eq!(ColorId::MAIN.to_direct_rgb(), None);
        assert_eq!(ColorId(4).to_direct_rgb(), None);
    }

    #[test]
    fn ldraw_transform_round_trip_and_point_math() {
        // Non-symmetric matrix so row/column transposition bugs are immediately caught.
        let raw = [10.0, -24.0, 30.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
        let affine = transform_from_ldraw(raw);
        assert_eq!(transform_to_ldraw(affine), raw);

        let p = Vec3::new(2.0, 3.0, 5.0);
        let out = affine.transform_point3(p);
        // x' = 1*2 + 2*3 + 3*5 + 10 = 33
        // y' = 4*2 + 5*3 + 6*5 - 24 = 29
        // z' = 7*2 + 8*3 + 9*5 + 30 = 113
        assert_eq!(out, Vec3::new(33.0, 29.0, 113.0));
    }

    #[test]
    fn model_crud_and_monotonic_ids() {
        let mut model = Model::new();
        assert!(model.is_empty());

        let id1 = model
            .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        let id2 = model
            .insert(PartId::from("3002.dat"), ColorId(1), Affine3A::IDENTITY)
            .unwrap();
        assert_eq!(id1.raw(), 1);
        assert_eq!(id2.raw(), 2);
        assert_eq!(model.len(), 2);

        // Mutate via get_mut
        model.get_mut(id1).unwrap().color = ColorId(14);
        assert_eq!(model.get(id1).unwrap().color, ColorId(14));

        // Remove preserves order and returns the placement
        let removed = model.remove(id1).unwrap();
        assert_eq!(removed.id, id1);
        assert_eq!(model.len(), 1);
        assert!(model.get(id1).is_none());

        // Next insert never reuses id1
        let id3 = model
            .insert(PartId::from("3003.dat"), ColorId(2), Affine3A::IDENTITY)
            .unwrap();
        assert_eq!(id3.raw(), 3);

        // insert_with_id restores removed placement and rejects duplicates
        assert!(model.insert_with_id(removed.clone()));
        assert!(!model.insert_with_id(removed));
        assert_eq!(model.len(), 3);

        // insert_with_id with a higher ID advances the allocator
        let high = Placement {
            id: PlacementId::from_raw(10),
            part: PartId::from("3004.dat"),
            color: ColorId(15),
            transform: Affine3A::IDENTITY,
            step: 0,
        };
        assert!(model.insert_with_id(high));
        let id_after = model
            .insert(PartId::from("3005.dat"), ColorId(0), Affine3A::IDENTITY)
            .unwrap();
        assert_eq!(id_after.raw(), 11);
    }

    #[test]
    fn id_allocator_returns_overflow_error_after_u64_max() {
        let mut model = Model::new();
        assert!(model.insert_with_id(Placement {
            id: PlacementId::from_raw(u64::MAX - 1),
            part: PartId::from("3001.dat"),
            color: ColorId(4),
            transform: Affine3A::IDENTITY,
            step: 0,
        }));
        assert_eq!(model.allocate_id(), Ok(PlacementId::from_raw(u64::MAX)));
        assert_eq!(model.allocate_id(), Err(IdOverflowError));
        let before = model.clone();
        assert_eq!(
            model.insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY),
            Err(IdOverflowError)
        );
        assert_eq!(model, before, "failed insert must leave the model unchanged");
    }
}
