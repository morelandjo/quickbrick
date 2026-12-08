//! Open and save `.ldr`/`.mpd` files to and from [`quickbrick_core::Model`] (issue #10).
//!
//! In the MVP (RFC 0001 / D1), files containing MPD submodels open flattened for editing
//! and save back as valid `.mpd` documents.
//!
//! Saving is lossy with respect to the original file: [`save_model_document`] writes a single
//! flat `0 FILE` block containing one type-1 line per placement, plus a title, `Name:` and
//! `Author:` header. Submodels (MPD blocks), steps (`0 STEP`), comments, and any META commands
//! QuickBrick does not model are dropped, because the core [`Model`] holds only placements.
//!
//! # Placement transform validation
//!
//! Opening a model rejects a type-1 placement whose 3x4 transform:
//!
//! - contains a NaN or infinite value (including values such as `1e39` that overflow `f32`);
//! - is singular or nearly so (`|det| < MIN_ABS_DETERMINANT`), because a part flattened to a
//!   plane or line cannot be collided, snapped or inverted;
//! - scales any axis by more than [`MAX_PLACEMENT_SCALE`].
//!
//! Mirrored (negative determinant) and moderately scaled or sheared matrices are accepted: the
//! LDraw format allows them and real models occasionally use them. The same checks run on the
//! composed transform of every part reached through MPD submodels, so nesting cannot build up
//! an out-of-range scale.

use crate::ast::{Document, LdrFile, Line, Meta, SubfileRef};
use crate::error::{ParseError, ParseErrorKind};
use crate::parser::parse_str_checked;
use crate::writer::write_document;
use quickbrick_core::{Affine3A, ColorId, Model, PartId, transform_to_ldraw};
use std::collections::{HashMap, HashSet};

const MAX_SUBMODEL_DEPTH: usize = 64;

/// Largest factor by which a placement transform may scale any one axis.
///
/// Real models use scaled parts rarely and by small factors; 100 leaves wide headroom while
/// keeping a single part's world bounds small enough for the collision broad phase.
pub const MAX_PLACEMENT_SCALE: f32 = 100.0;

/// Smallest accepted absolute determinant of a placement's 3x3 matrix.
pub const MIN_ABS_DETERMINANT: f32 = 1e-6;

/// Parse an `.ldr`/`.mpd` string and open it into a flattened [`Model`].
///
/// Fails with a [`ParseError`] naming the line if a placement transform is non-finite, singular,
/// or scales beyond [`MAX_PLACEMENT_SCALE`] (see the module docs).
pub fn open_model_str(input: &str, file: Option<&str>) -> Result<Model, ParseError> {
    let doc = parse_str_checked(input, file, &mut |line| match line {
        Line::SubfileRef(sub) => validate_placement_transform(&sub.file, sub.affine()),
        _ => Ok(()),
    })?;
    open_model_document_named(&doc, file)
}

/// Parse raw `.ldr`/`.mpd` bytes and open them into a flattened [`Model`].
///
/// Same validation as [`open_model_str`].
pub fn open_model_bytes(input: &[u8], file: Option<&str>) -> Result<Model, ParseError> {
    let text = String::from_utf8_lossy(input);
    open_model_str(&text, file)
}

/// Convert a parsed LDraw [`Document`] into a [`Model`].
///
/// Embedded MPD submodels referenced from the main model are recursively flattened into
/// top-level placements with composed transforms and inherited colour 16 (`ColorId::MAIN`).
///
/// Fails if any placement transform, or any composed submodel transform, is non-finite,
/// singular, or scales beyond [`MAX_PLACEMENT_SCALE`]. A parsed [`Document`] carries no line
/// numbers, so the error has line 0 and names the MPD block and referenced file instead.
pub fn open_model_document(doc: &Document) -> Result<Model, ParseError> {
    open_model_document_named(doc, None)
}

fn open_model_document_named(doc: &Document, source: Option<&str>) -> Result<Model, ParseError> {
    let mut model = Model::new();
    let Some(main) = doc.main_file() else {
        return Ok(model);
    };

    let mut visited = HashSet::new();
    if let Some(name) = &main.name {
        visited.insert(normalise_key(name));
    }

    let ctx = FlattenCtx { doc, source };
    flatten_file_into_model(
        &ctx,
        main,
        Affine3A::IDENTITY,
        ColorId::MAIN,
        0,
        &mut visited,
        &mut model,
    )?;
    Ok(model)
}

/// Check one placement transform against the rules in the module docs.
pub(crate) fn validate_placement_transform(file: &str, transform: Affine3A) -> Result<(), ParseErrorKind> {
    let m = transform.matrix3;
    let finite =
        m.x_axis.is_finite() && m.y_axis.is_finite() && m.z_axis.is_finite() && transform.translation.is_finite();
    if !finite {
        return Err(ParseErrorKind::NonFiniteTransform { file: file.to_owned() });
    }
    let max_scale = m.x_axis.length().max(m.y_axis.length()).max(m.z_axis.length());
    if !max_scale.is_finite() || max_scale > MAX_PLACEMENT_SCALE {
        return Err(ParseErrorKind::TransformScaleTooLarge {
            file: file.to_owned(),
            // Saturating float-to-int cast; only used in the message.
            scale: max_scale.ceil() as u32,
        });
    }
    let det = m.determinant();
    if !det.is_finite() || det.abs() < MIN_ABS_DETERMINANT {
        return Err(ParseErrorKind::SingularTransform { file: file.to_owned() });
    }
    Ok(())
}

struct FlattenCtx<'a> {
    doc: &'a Document,
    source: Option<&'a str>,
}

impl FlattenCtx<'_> {
    fn error(&self, block: &LdrFile, kind: ParseErrorKind) -> ParseError {
        ParseError::new(self.source, 0, kind).with_block(block.name.as_deref())
    }
}

fn flatten_file_into_model(
    ctx: &FlattenCtx<'_>,
    file: &LdrFile,
    parent_transform: Affine3A,
    parent_color: ColorId,
    depth: usize,
    visited: &mut HashSet<String>,
    model: &mut Model,
) -> Result<(), ParseError> {
    let doc = ctx.doc;
    if depth >= MAX_SUBMODEL_DEPTH {
        return Ok(());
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
        let local = sub.affine();
        validate_placement_transform(&sub.file, local).map_err(|kind| ctx.error(file, kind))?;
        let composed = parent_transform * local;
        validate_placement_transform(&sub.file, composed).map_err(|kind| ctx.error(file, kind))?;

        if doc.is_mpd
            && let Some(embedded) = doc.find_file(&sub.file)
            && !is_geometry_part_block(embedded)
        {
            let key = normalise_key(&sub.file);
            if visited.insert(key.clone()) {
                let result =
                    flatten_file_into_model(ctx, embedded, composed, resolved_color, depth + 1, visited, model);
                visited.remove(&key);
                result?;
            }
            continue;
        }

        model.insert(PartId::new(sub.file.clone()), resolved_color, composed);
    }
    Ok(())
}

/// Returns `true` when an embedded MPD block defines raw geometry (triangles, quads, edges, or
/// optional lines) — i.e., an embedded custom part rather than a pure submodel assembly.
fn is_geometry_part_block(block: &LdrFile) -> bool {
    block.lines.iter().any(|l| {
        matches!(
            l,
            Line::Triangle(_) | Line::Quad(_) | Line::LineSegment(_) | Line::OptionalLine(_)
        )
    })
}

/// Extract embedded custom part blocks (non-main `0 FILE` blocks containing raw geometry lines)
/// from an `.mpd` byte slice, keyed by normalised lowercase part name.
#[must_use]
pub fn extract_mpd_custom_parts(bytes: &[u8]) -> HashMap<String, Document> {
    let text = String::from_utf8_lossy(bytes);
    let Ok(doc) = crate::parser::parse_str(&text, None) else {
        return HashMap::new();
    };
    if !doc.is_mpd {
        return HashMap::new();
    }
    let mut out = HashMap::new();
    for block in doc.files.iter().skip(1) {
        if !is_geometry_part_block(block) {
            continue;
        }
        let Some(name) = block.name.as_deref() else {
            continue;
        };
        let key = normalise_key(name);
        out.insert(
            key,
            Document {
                files: vec![block.clone()],
                is_mpd: false,
            },
        );
    }
    out
}

fn normalise_key(name: &str) -> String {
    name.trim().replace('\\', "/").to_ascii_lowercase()
}

/// Convert a [`Model`] into a valid MPD [`Document`].
pub fn save_model_document(model: &Model, file_name: &str) -> Document {
    save_model_document_with_custom_parts(model, file_name, &HashMap::new())
}

/// Convert a [`Model`] into a valid MPD [`Document`], embedding any referenced custom parts from
/// `custom_parts` as trailing `0 FILE <part>` blocks so the saved `.mpd` is self-contained.
pub fn save_model_document_with_custom_parts(
    model: &Model,
    file_name: &str,
    custom_parts: &HashMap<String, Document>,
) -> Document {
    let mut lines = Vec::with_capacity(model.len() + 3);
    lines.push(Line::Meta(Meta::Comment(file_name.to_owned())));
    lines.push(Line::Meta(Meta::Name(file_name.to_owned())));
    lines.push(Line::Meta(Meta::Author("QuickBrick".to_owned())));

    let mut referenced_custom: Vec<String> = Vec::new();
    for placement in model.placements() {
        let part_str = placement.part.as_str();
        let key = normalise_key(part_str);
        if custom_parts.contains_key(&key) && !referenced_custom.contains(&key) {
            referenced_custom.push(key);
        }
        lines.push(Line::SubfileRef(SubfileRef {
            color: placement.color,
            transform: transform_to_ldraw(placement.transform),
            file: part_str.to_owned(),
        }));
    }
    referenced_custom.sort();

    let mut files = Vec::with_capacity(1 + referenced_custom.len());
    files.push(LdrFile {
        name: Some(file_name.to_owned()),
        lines,
    });
    for key in referenced_custom {
        if let Some(doc) = custom_parts.get(&key)
            && let Some(main) = doc.main_file()
        {
            files.push(LdrFile {
                name: Some(key),
                lines: main.lines.clone(),
            });
        }
    }

    Document { files, is_mpd: true }
}

/// Serialise a [`Model`] directly to a valid `.mpd` string.
pub fn save_model_mpd(model: &Model, file_name: &str) -> String {
    let doc = save_model_document(model, file_name);
    write_document(&doc)
}

/// Serialise a [`Model`] and any referenced embedded custom parts into a self-contained `.mpd` string.
pub fn save_model_mpd_with_custom_parts(
    model: &Model,
    file_name: &str,
    custom_parts: &HashMap<String, Document>,
) -> String {
    let doc = save_model_document_with_custom_parts(model, file_name, custom_parts);
    write_document(&doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_infinite_transform_value_naming_the_line() {
        let src = "0 Title\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n1 16 0 0 0 1e39 0 0 0 1 0 0 0 1 3001.dat\n";
        let err = open_model_str(src, Some("inf.ldr")).unwrap_err();
        assert_eq!(err.line, 3);
        // `1e39` overflows f32; the number parser already rejects it with the field named.
        assert!(matches!(err.kind, ParseErrorKind::BadNumber { field: 5, .. }), "{err}");
        assert!(err.to_string().starts_with("inf.ldr:3:"), "{err}");
    }

    #[test]
    fn rejects_nan_translation() {
        let src = "1 16 NaN 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n";
        let err = open_model_str(src, None).unwrap_err();
        assert_eq!(err.line, 1);
        assert!(matches!(err.kind, ParseErrorKind::BadNumber { .. }));
    }

    #[test]
    fn rejects_translation_that_overflows_once_submodels_are_composed() {
        let src = "0 FILE main.ldr\n1 16 3e38 0 0 1 0 0 0 1 0 0 0 1 sub.ldr\n\
                   0 FILE sub.ldr\n1 16 3e38 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n";
        let err = open_model_str(src, Some("overflow.mpd")).unwrap_err();
        assert!(matches!(err.kind, ParseErrorKind::NonFiniteTransform { .. }), "{err}");
        assert_eq!(err.block.as_deref(), Some("sub.ldr"));
    }

    #[test]
    fn rejects_scale_1000_placement_quickly() {
        let src = "1 16 0 0 0 1000 0 0 0 1000 0 0 0 1000 3001.dat\n";
        let err = open_model_str(src, Some("big.ldr")).unwrap_err();
        assert_eq!(err.line, 1);
        assert!(matches!(err.kind, ParseErrorKind::TransformScaleTooLarge { .. }));
    }

    #[test]
    fn rejects_singular_matrix() {
        let src = "1 16 0 0 0 1 0 0 0 0 0 0 0 1 3001.dat\n";
        let err = open_model_str(src, None).unwrap_err();
        assert!(matches!(err.kind, ParseErrorKind::SingularTransform { .. }));
    }

    #[test]
    fn accepts_mirrored_and_moderately_scaled_placements() {
        let src = "1 16 0 0 0 -1 0 0 0 1 0 0 0 1 3001.dat\n1 16 0 0 0 2 0 0 0 0.5 0 0 0 3 3001.dat\n";
        let model = open_model_str(src, None).unwrap();
        assert_eq!(model.len(), 2);
    }

    #[test]
    fn rejects_scale_that_only_grows_out_of_range_through_submodels() {
        // Each reference scales by 50 (allowed); composed through two levels it is 2500.
        let src = "0 FILE main.ldr\n1 16 0 0 0 50 0 0 0 50 0 0 0 50 sub.ldr\n\
                   0 FILE sub.ldr\n1 16 0 0 0 50 0 0 0 50 0 0 0 50 3001.dat\n";
        let err = open_model_str(src, Some("nested.mpd")).unwrap_err();
        assert_eq!(err.line, 0);
        assert_eq!(err.block.as_deref(), Some("sub.ldr"));
        assert!(matches!(err.kind, ParseErrorKind::TransformScaleTooLarge { .. }));
    }

    #[test]
    fn mpd_round_trips_embedded_custom_parts() {
        let mut model = Model::new();
        model.insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY);
        model.insert(PartId::from("bl_5850.dat"), ColorId(72), Affine3A::IDENTITY);

        let custom_doc =
            crate::parser::parse_str("0 Custom Arch\n3 16 0 0 0 10 0 0 0 10 0\n", Some("bl_5850.dat")).unwrap();
        let mut custom_parts = HashMap::new();
        custom_parts.insert("bl_5850.dat".to_owned(), custom_doc);

        let saved = save_model_mpd_with_custom_parts(&model, "test.mpd", &custom_parts);
        let reloaded = open_model_str(&saved, Some("test.mpd")).unwrap();
        assert_eq!(reloaded.len(), 2);
        assert_eq!(reloaded.placements()[1].part.as_str(), "bl_5850.dat");

        let extracted = extract_mpd_custom_parts(saved.as_bytes());
        assert!(extracted.contains_key("bl_5850.dat"));
        let mesh = crate::flatten_document(
            extracted.get("bl_5850.dat").unwrap(),
            ColorId(72),
            &crate::MemoryResolver::default(),
        )
        .unwrap();
        assert_eq!(mesh.triangles.len(), 1);
    }
}
