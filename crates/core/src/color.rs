//! LDraw colour definitions (`ColorTable`) and colour 16/24 resolution (issue #5).

use crate::ColorId;
use std::collections::BTreeMap;

/// How an LDraw colour's edge (line type 2 / 5) colour is specified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeColorSpec {
    /// Explicit sRGB hex triplet.
    Rgb([u8; 3]),
    /// Reference to another [`ColorId`] in the [`ColorTable`].
    Code(ColorId),
}

/// Surface finish for an LDraw colour.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ColorFinish {
    #[default]
    Solid,
    Chrome,
    Pearlescent,
    Rubber,
    MatteMetallic,
    Metal,
    Material(String),
}

/// A colour entry loaded from `LDConfig.ldr` or a model's `!COLOUR` meta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorDef {
    pub code: ColorId,
    pub name: String,
    pub rgb: [u8; 3],
    pub edge: EdgeColorSpec,
    /// Opacity (`255` = fully opaque, `< 255` = translucent).
    pub alpha: u8,
    /// Optional emissive luminance (`0..=255`).
    pub luminance: u8,
    pub finish: ColorFinish,
}

/// Fully resolved rendering attributes for an LDraw colour in context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedColor {
    pub rgb: [u8; 3],
    pub edge_rgb: [u8; 3],
    pub alpha: u8,
    pub luminance: u8,
    pub finish: ColorFinish,
}

/// Table of LDraw colour definitions, supporting colour 16 (main), 24 (edge), and direct RGB (`0x02RRGGBB`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColorTable {
    entries: BTreeMap<ColorId, ColorDef>,
}

impl ColorTable {
    pub const fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    pub fn insert(&mut self, def: ColorDef) -> Option<ColorDef> {
        self.entries.insert(def.code, def)
    }

    pub fn get(&self, code: ColorId) -> Option<&ColorDef> {
        self.entries.get(&code)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&ColorId, &ColorDef)> {
        self.entries.iter()
    }

    /// Resolve `color` in the context of a `parent` colour (used when `color` is
    /// [`ColorId::MAIN`] (16) or [`ColorId::EDGE`] (24)).
    pub fn resolve(&self, color: ColorId, parent: ColorId) -> Option<ResolvedColor> {
        if color == ColorId::MAIN {
            return self.resolve_concrete(parent);
        }
        if color == ColorId::EDGE {
            let parent_resolved = self.resolve_concrete(parent)?;
            return Some(ResolvedColor {
                rgb: parent_resolved.edge_rgb,
                edge_rgb: parent_resolved.edge_rgb,
                alpha: 255,
                luminance: 0,
                finish: ColorFinish::Solid,
            });
        }
        self.resolve_concrete(color)
    }

    fn resolve_concrete(&self, code: ColorId) -> Option<ResolvedColor> {
        if let Some((r, g, b)) = code.to_direct_rgb() {
            let edge_rgb = direct_rgb_edge([r, g, b]);
            return Some(ResolvedColor {
                rgb: [r, g, b],
                edge_rgb,
                alpha: 255,
                luminance: 0,
                finish: ColorFinish::Solid,
            });
        }

        let def = self.entries.get(&code)?;
        let edge_rgb = self
            .resolve_edge_rgb(def.edge, 4)
            .unwrap_or_else(|| direct_rgb_edge(def.rgb));
        Some(ResolvedColor {
            rgb: def.rgb,
            edge_rgb,
            alpha: def.alpha,
            luminance: def.luminance,
            finish: def.finish.clone(),
        })
    }

    fn resolve_edge_rgb(&self, edge: EdgeColorSpec, depth: u8) -> Option<[u8; 3]> {
        match edge {
            EdgeColorSpec::Rgb(rgb) => Some(rgb),
            EdgeColorSpec::Code(code) => {
                if code == ColorId::MAIN || code == ColorId::EDGE {
                    return None;
                }
                if let Some((r, g, b)) = code.to_direct_rgb() {
                    return Some([r, g, b]);
                }
                if depth == 0 {
                    return None;
                }
                self.entries.get(&code).map(|d| d.rgb)
            }
        }
    }
}

/// Pick a contrasting edge colour for a direct RGB colour (`0x02RRGGBB`).
fn direct_rgb_edge([r, g, b]: [u8; 3]) -> [u8; 3] {
    // Simple perceived luminance threshold: dark colours get a light grey edge, others dark grey.
    let luma = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) / 1000;
    if luma < 64 {
        [0x80, 0x80, 0x80]
    } else {
        [0x33, 0x33, 0x33]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_table() -> ColorTable {
        let mut t = ColorTable::new();
        t.insert(ColorDef {
            code: ColorId(0),
            name: "Black".to_owned(),
            rgb: [0x1B, 0x2A, 0x34],
            edge: EdgeColorSpec::Rgb([0x80, 0x80, 0x80]),
            alpha: 255,
            luminance: 0,
            finish: ColorFinish::Solid,
        });
        t.insert(ColorDef {
            code: ColorId(4),
            name: "Red".to_owned(),
            rgb: [0xC9, 0x1A, 0x09],
            edge: EdgeColorSpec::Rgb([0x33, 0x33, 0x33]),
            alpha: 255,
            luminance: 0,
            finish: ColorFinish::Solid,
        });
        t.insert(ColorDef {
            code: ColorId(47),
            name: "Trans_Clear".to_owned(),
            rgb: [0xFC, 0xFC, 0xFC],
            edge: EdgeColorSpec::Rgb([0xBD, 0xBD, 0xBD]),
            alpha: 128,
            luminance: 0,
            finish: ColorFinish::Solid,
        });
        t.insert(ColorDef {
            code: ColorId(99),
            name: "RefEdge".to_owned(),
            rgb: [0xAA, 0xBB, 0xCC],
            edge: EdgeColorSpec::Code(ColorId(0)),
            alpha: 255,
            luminance: 0,
            finish: ColorFinish::Metal,
        });
        t
    }

    #[test]
    fn resolves_main_edge_alpha_and_direct_rgb() {
        let table = sample_table();

        // Colour 16 inherits parent (Red)
        let main = table.resolve(ColorId::MAIN, ColorId(4)).unwrap();
        assert_eq!(main.rgb, [0xC9, 0x1A, 0x09]);
        assert_eq!(main.edge_rgb, [0x33, 0x33, 0x33]);
        assert_eq!(main.alpha, 255);

        // Colour 24 resolves to parent's edge colour
        let edge = table.resolve(ColorId::EDGE, ColorId(0)).unwrap();
        assert_eq!(edge.rgb, [0x80, 0x80, 0x80]);

        // Translucent colour preserves alpha
        let trans = table.resolve(ColorId(47), ColorId(4)).unwrap();
        assert_eq!(trans.alpha, 128);

        // Edge referencing another colour code resolves to that colour's RGB
        let ref_edge = table.resolve(ColorId(99), ColorId(4)).unwrap();
        assert_eq!(ref_edge.edge_rgb, [0x1B, 0x2A, 0x34]);
        assert_eq!(ref_edge.finish, ColorFinish::Metal);

        // Direct RGB colour works without being in the table
        let direct = ColorId::from_direct_rgb(0xFF, 0x88, 0x00);
        let resolved_direct = table.resolve(direct, ColorId(4)).unwrap();
        assert_eq!(resolved_direct.rgb, [0xFF, 0x88, 0x00]);
        assert_eq!(resolved_direct.edge_rgb, [0x33, 0x33, 0x33]);
    }

    #[test]
    fn edge_code_24_or_unknown_uses_contrasting_edge_for_dark_and_light_colors() {
        let mut table = ColorTable::new();
        table.insert(ColorDef {
            code: ColorId(200),
            name: "DarkWithEdge24".to_owned(),
            rgb: [0x10, 0x10, 0x10],
            edge: EdgeColorSpec::Code(ColorId::EDGE),
            alpha: 255,
            luminance: 0,
            finish: ColorFinish::Solid,
        });
        table.insert(ColorDef {
            code: ColorId(201),
            name: "DarkWithUnknownEdge".to_owned(),
            rgb: [0x08, 0x08, 0x08],
            edge: EdgeColorSpec::Code(ColorId(9999)),
            alpha: 255,
            luminance: 0,
            finish: ColorFinish::Solid,
        });
        table.insert(ColorDef {
            code: ColorId(202),
            name: "LightWithUnknownEdge".to_owned(),
            rgb: [0xF0, 0xF0, 0xF0],
            edge: EdgeColorSpec::Code(ColorId(9999)),
            alpha: 255,
            luminance: 0,
            finish: ColorFinish::Solid,
        });

        // Dark colours must get a light contrasting edge rather than hardcoded #333333.
        assert_eq!(
            table.resolve(ColorId(200), ColorId(200)).unwrap().edge_rgb,
            [0x80, 0x80, 0x80]
        );
        assert_eq!(
            table.resolve(ColorId(201), ColorId(201)).unwrap().edge_rgb,
            [0x80, 0x80, 0x80]
        );
        assert_eq!(
            table.resolve(ColorId(202), ColorId(202)).unwrap().edge_rgb,
            [0x33, 0x33, 0x33]
        );
    }
}
