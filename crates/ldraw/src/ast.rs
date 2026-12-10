//! AST types for LDraw `.ldr`, `.mpd`, and `.dat` files.

use quickbrick_core::{Affine3A, ColorId, transform_from_ldraw};

/// A parsed LDraw document (either a single `.ldr`/`.dat` file or a multi-part `.mpd`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Document {
    /// Files in document order. For an MPD, `files[0]` is the main model.
    pub files: Vec<LdrFile>,
    /// `true` if the document used MPD `0 FILE` blocks.
    pub is_mpd: bool,
}

impl Document {
    /// Return the primary file (the sole file for `.ldr`/`.dat`, or the first `0 FILE` block for `.mpd`).
    pub fn main_file(&self) -> Option<&LdrFile> {
        self.files.first()
    }

    /// Look up an embedded sub-file by name (case-insensitive, normalising `\` and `/`).
    pub fn find_file(&self, name: &str) -> Option<&LdrFile> {
        let needle = normalise_part_key(name);
        self.files
            .iter()
            .find(|f| f.name.as_deref().is_some_and(|n| normalise_part_key(n) == needle))
    }
}

/// Canonical lookup key for an LDraw file or part name: trimmed, `\` turned into `/`, and
/// ASCII-lowercased. Every map of parts keyed by name (custom-part overlays, mesh caches, MPD
/// block lookups) uses this so `s\x.dat` and `S/X.DAT` resolve to the same entry.
#[must_use]
pub fn normalise_part_key(name: &str) -> String {
    name.trim().replace('\\', "/").to_ascii_lowercase()
}

/// One LDraw file or MPD `0 FILE` block.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LdrFile {
    pub name: Option<String>,
    pub lines: Vec<Line>,
}

/// A single non-blank parsed line in an LDraw file.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// Line type 0: comment or META statement.
    Meta(Meta),
    /// Line type 1: sub-file / part reference.
    SubfileRef(SubfileRef),
    /// Line type 2: edge line segment.
    LineSegment(LineSegment),
    /// Line type 3: triangle.
    Triangle(Triangle),
    /// Line type 4: quadrilateral.
    Quad(Quad),
    /// Line type 5: optional (conditional) silhouette line.
    OptionalLine(OptionalLine),
}

/// LDraw line type 1: reference to a sub-file with color and 3x4 transform.
#[derive(Debug, Clone, PartialEq)]
pub struct SubfileRef {
    pub color: ColorId,
    /// `[x, y, z, a, b, c, d, e, f, g, h, i]` in LDraw order.
    pub transform: [f32; 12],
    pub file: String,
}

impl SubfileRef {
    /// Convert the LDraw transform into a [`quickbrick_core::Affine3A`].
    pub fn affine(&self) -> Affine3A {
        transform_from_ldraw(self.transform)
    }
}

/// LDraw line type 2: edge line segment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineSegment {
    pub color: ColorId,
    pub v1: [f32; 3],
    pub v2: [f32; 3],
}

/// LDraw line type 3: triangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Triangle {
    pub color: ColorId,
    pub v1: [f32; 3],
    pub v2: [f32; 3],
    pub v3: [f32; 3],
}

/// LDraw line type 4: quadrilateral.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quad {
    pub color: ColorId,
    pub v1: [f32; 3],
    pub v2: [f32; 3],
    pub v3: [f32; 3],
    pub v4: [f32; 3],
}

/// LDraw line type 5: optional (conditional) line with two control points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OptionalLine {
    pub color: ColorId,
    pub v1: [f32; 3],
    pub v2: [f32; 3],
    pub c1: [f32; 3],
    pub c2: [f32; 3],
}

/// Structured representation of LDraw line type 0 (META statements and comments).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Meta {
    Name(String),
    Author(String),
    LDrawOrg(String),
    License(String),
    Category(String),
    Keywords(Vec<String>),
    Bfc(BfcCommand),
    Colour(ColourMeta),
    Step,
    Write(String),
    Print(String),
    Clear,
    Pause,
    Save,
    /// Any other `0 ...` line (title, `//` comments, `!HISTORY`, `!HELP`, etc.).
    Comment(String),
}

/// Polygon winding direction for BFC (Back Face Culling).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Winding {
    Cw,
    Ccw,
}

impl Meta {
    /// `true` when this command ends a build step: `0 STEP`, or any `0 ROTSTEP ...` (including
    /// `0 ROTSTEP END`), which is a `STEP` that also turns the view. QuickBrick does not use the
    /// rotation, so a `ROTSTEP` is kept verbatim as a [`Meta::Comment`].
    pub fn is_step_boundary(&self) -> bool {
        match self {
            Self::Step => true,
            Self::Comment(text) => text.split_whitespace().next() == Some("ROTSTEP"),
            _ => false,
        }
    }
}

/// A `0 BFC ...` directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BfcCommand {
    Certify(Winding),
    NoCertify,
    Clip(Option<Winding>),
    NoClip,
    Winding(Winding),
    InvertNext,
}

/// Edge color in a `0 !COLOUR` definition: either an explicit RGB hex value or a color code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeColour {
    Rgb([u8; 3]),
    Code(ColorId),
}

/// Surface finish in a `0 !COLOUR` definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColourFinish {
    Chrome,
    Pearlescent,
    Rubber,
    MatteMetallic,
    Metal,
    /// Raw parameters following `MATERIAL` (e.g. `GLITTER ...`, `SPECKLE ...`).
    Material(String),
}

/// Parsed `0 !COLOUR` definition from `LDConfig.ldr` or a model file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColourMeta {
    pub name: String,
    pub code: ColorId,
    pub value: [u8; 3],
    pub edge: EdgeColour,
    pub alpha: Option<u8>,
    pub luminance: Option<u8>,
    pub finish: Option<ColourFinish>,
    /// Unrecognised `KEY [VALUE]` tokens, preserved in order (value is empty for a bare key).
    pub extra: Vec<(String, String)>,
}
