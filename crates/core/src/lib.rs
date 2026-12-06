//! Document model: parts, colors, placements and the `Model` that holds them.
//!
//! Layer 0 (lowest). This crate depends on nothing else in the workspace and has no
//! I/O, rendering or UI code, so every other crate can build on it.
//!
//! Units follow LDraw: 1 stud = 20 LDU horizontally, 1 plate = 8 LDU, 1 brick = 24 LDU.

/// LDraw units (LDU) per stud on the horizontal grid.
pub const LDU_PER_STUD: i32 = 20;
/// LDU height of one plate.
pub const LDU_PER_PLATE: i32 = 8;
/// LDU height of one brick (three plates).
pub const LDU_PER_BRICK: i32 = 24;

/// A position on the stud grid. `x`/`y` are in studs, `z` is in plates (vertical).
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
        (self.x * LDU_PER_STUD, self.y * LDU_PER_STUD, self.z * LDU_PER_PLATE)
    }
}

/// An LDraw color code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorId(pub u32);

/// A part identifier, such as `3001.dat`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PartId(pub String);

/// One part instance in a model.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    pub part: PartId,
    pub color: ColorId,
    /// Row-major 3x4 transform as in LDraw: `[x, y, z, a, b, c, d, e, f, g, h, i]`.
    pub transform: [f32; 12],
}

/// A whole model: an ordered list of placements.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
    pub placements: Vec<Placement>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stud_pos_converts_to_ldu() {
        assert_eq!(StudPos::new(2, 3, 3).to_ldu(), (40, 60, 24));
        assert_eq!(LDU_PER_BRICK, 3 * LDU_PER_PLATE);
    }

    #[test]
    fn model_starts_empty() {
        assert!(Model::default().placements.is_empty());
    }
}
