//! Open and save `.ldr`/`.mpd` files to and from [`quickbrick_core::Model`] (issue #10).
//!
//! In the MVP (RFC 0001 / D1), files containing MPD submodels open flattened for editing
//! and save back as valid `.mpd` documents.
//!
//! Saving is lossy with respect to the original file: [`save_model_document`] writes a single
//! flat `0 FILE` block containing one type-1 line per placement, plus a title, `Name:` and
//! `Author:` header. Submodels (MPD blocks), steps (`0 STEP`), comments, and any META commands
//! QuickBrick does not model are dropped, because the core [`Model`] holds only placements.

use crate::ast::{Document, LdrFile, Line, Meta, SubfileRef};
use crate::error::ParseError;
use crate::parser::{parse_bytes, parse_str};
use crate::writer::write_document;
use quickbrick_core::{Affine3A, ColorId, Model, PartId, transform_to_ldraw};
use std::collections::HashSet;

const MAX_SUBMODEL_DEPTH: usize = 64;

/// Parse an `.ldr`/`.mpd` string and open it into a flattened [`Model`].
pub fn open_model_str(input: &str, file: Option<&str>) -> Result<Model, ParseError> {
    let doc = parse_str(input, file)?;
    Ok(open_model_document(&doc))
}

/// Parse raw `.ldr`/`.mpd` bytes and open them into a flattened [`Model`].
pub fn open_model_bytes(input: &[u8], file: Option<&str>) -> Result<Model, ParseError> {
    let doc = parse_bytes(input, file)?;
    Ok(open_model_document(&doc))
}

/// Convert a parsed LDraw [`Document`] into a [`Model`].
///
/// Embedded MPD submodels referenced from the main model are recursively flattened into
/// top-level placements with composed transforms and inherited colour 16 (`ColorId::MAIN`).
pub fn open_model_document(doc: &Document) -> Model {
    let mut model = Model::new();
    let Some(main) = doc.main_file() else {
        return model;
    };

    let mut visited = HashSet::new();
    if let Some(name) = &main.name {
        visited.insert(normalise_key(name));
    }

    flatten_file_into_model(
        doc,
        main,
        Affine3A::IDENTITY,
        ColorId::MAIN,
        0,
        &mut visited,
        &mut model,
    );
    model
}

fn flatten_file_into_model(
    doc: &Document,
    file: &LdrFile,
    parent_transform: Affine3A,
    parent_color: ColorId,
    depth: usize,
    visited: &mut HashSet<String>,
    model: &mut Model,
) {
    if depth >= MAX_SUBMODEL_DEPTH {
        return;
    }

    for line in &file.lines {
        let Line::SubfileRef(sub) = line else {
            continue;
        };

        let resolved_color = if sub.color == ColorId::MAIN {
            parent_color
        } else {
            sub.color
        };
        let composed = parent_transform * sub.affine();

        if doc.is_mpd
            && let Some(embedded) = doc.find_file(&sub.file)
        {
            let key = normalise_key(&sub.file);
            if visited.insert(key.clone()) {
                flatten_file_into_model(doc, embedded, composed, resolved_color, depth + 1, visited, model);
                visited.remove(&key);
            }
            continue;
        }

        model.insert(PartId::new(sub.file.clone()), resolved_color, composed);
    }
}

fn normalise_key(name: &str) -> String {
    name.trim().replace('\\', "/").to_ascii_lowercase()
}

/// Convert a [`Model`] into a valid MPD [`Document`].
pub fn save_model_document(model: &Model, file_name: &str) -> Document {
    let mut lines = Vec::with_capacity(model.len() + 3);
    lines.push(Line::Meta(Meta::Comment(file_name.to_owned())));
    lines.push(Line::Meta(Meta::Name(file_name.to_owned())));
    lines.push(Line::Meta(Meta::Author("QuickBrick".to_owned())));

    for placement in model.placements() {
        lines.push(Line::SubfileRef(SubfileRef {
            color: placement.color,
            transform: transform_to_ldraw(placement.transform),
            file: placement.part.as_str().to_owned(),
        }));
    }

    Document {
        files: vec![LdrFile {
            name: Some(file_name.to_owned()),
            lines,
        }],
        is_mpd: true,
    }
}

/// Serialise a [`Model`] directly to a valid `.mpd` string.
pub fn save_model_mpd(model: &Model, file_name: &str) -> String {
    let doc = save_model_document(model, file_name);
    write_document(&doc)
}
