//! Load an LDraw `LDConfig.ldr` file into a [`quickbrick_core::ColorTable`].

use crate::ast::{ColourFinish, ColourMeta, Document, EdgeColour, Line, Meta};
use crate::error::ParseError;
use crate::parser::{parse_bytes, parse_str};
use quickbrick_core::{ColorDef, ColorFinish, ColorTable, EdgeColorSpec};

/// Extract all `0 !COLOUR` definitions from a parsed LDraw [`Document`] into a [`ColorTable`].
pub fn color_table_from_document(doc: &Document) -> ColorTable {
    let mut table = ColorTable::new();
    for file in &doc.files {
        for line in &file.lines {
            if let Line::Meta(Meta::Colour(meta)) = line {
                table.insert(colour_meta_to_def(meta));
            }
        }
    }
    table
}

/// Parse an `LDConfig.ldr` string directly into a [`ColorTable`].
pub fn parse_ldconfig_str(input: &str) -> Result<ColorTable, ParseError> {
    let doc = parse_str(input, Some("LDConfig.ldr"))?;
    Ok(color_table_from_document(&doc))
}

/// Parse raw `LDConfig.ldr` bytes directly into a [`ColorTable`].
pub fn parse_ldconfig_bytes(input: &[u8]) -> Result<ColorTable, ParseError> {
    let doc = parse_bytes(input, Some("LDConfig.ldr"))?;
    Ok(color_table_from_document(&doc))
}

fn colour_meta_to_def(meta: &ColourMeta) -> ColorDef {
    let edge = match meta.edge {
        EdgeColour::Rgb(rgb) => EdgeColorSpec::Rgb(rgb),
        EdgeColour::Code(code) => EdgeColorSpec::Code(code),
    };
    let finish = match &meta.finish {
        None => ColorFinish::Solid,
        Some(ColourFinish::Chrome) => ColorFinish::Chrome,
        Some(ColourFinish::Pearlescent) => ColorFinish::Pearlescent,
        Some(ColourFinish::Rubber) => ColorFinish::Rubber,
        Some(ColourFinish::MatteMetallic) => ColorFinish::MatteMetallic,
        Some(ColourFinish::Metal) => ColorFinish::Metal,
        Some(ColourFinish::Material(s)) => ColorFinish::Material(s.clone()),
    };
    ColorDef {
        code: meta.code,
        name: meta.name.clone(),
        rgb: meta.value,
        edge,
        alpha: meta.alpha.unwrap_or(255),
        luminance: meta.luminance.unwrap_or(0),
        finish,
    }
}
