//! Open and save `.ldr`/`.mpd` files to and from [`quickbrick_core::Model`] (issue #10).
//!
//! In the MVP (RFC 0001 / D1), files containing MPD submodels open flattened for editing
//! and save back as valid `.mpd` documents.
//!
//! Saving is lossy with respect to the original file: [`save_model_document`] writes a single
//! flat `0 FILE` block containing one type-1 line per placement (with `0 STEP` markers preserved
//! when present), plus a title, `Name:` and `Author:` header. Submodels (MPD blocks), comments,
//! and any other META commands QuickBrick does not model are dropped.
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

use crate::ast::{Document, LdrFile, Line, Meta, SubfileRef, normalise_part_key};
use crate::error::{ParseError, ParseErrorKind};
use crate::parser::parse_str_checked;
use crate::writer::try_write_document;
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
    // For single-file `.ldr` models we reject bad placement transforms immediately with their
    // exact line number. For `.mpd` files, we defer rejecting until after parsing all blocks so
    // embedded custom part blocks (e.g. LDCad-generated ropes/hoses that scale `4-4cyli.dat` by
    // >100×) are recognised as part geometry rather than model placements.
    let mut deferred_errors: Vec<(String, String, usize, ParseErrorKind)> = Vec::new();
    let doc = parse_str_checked(input, file, |block, line_no, line| match line {
        Line::SubfileRef(sub) => match validate_placement_transform(&sub.file, sub.affine()) {
            Ok(()) => Ok(()),
            Err(kind) => {
                if let Some(block_name) = block {
                    let key = normalise_key(block_name);
                    if !deferred_errors.iter().any(|(k, _, _, _)| k == &key) {
                        deferred_errors.push((key, block_name.to_owned(), line_no, kind));
                    }
                    Ok(())
                } else {
                    Err(kind)
                }
            }
        },
        _ => Ok(()),
    })?;
    let part_blocks = embedded_part_block_keys(&doc);
    for (key, block_name, line_no, kind) in deferred_errors {
        if !part_blocks.contains(&key) {
            return Err(ParseError::new(file, line_no, kind).with_block(Some(&block_name)));
        }
    }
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

    let ctx = FlattenCtx {
        doc,
        source,
        part_blocks: embedded_part_block_keys(doc),
    };
    let mut step_counter = StepCounter::default();
    flatten_file_into_model(
        &ctx,
        main,
        Affine3A::IDENTITY,
        ColorId::MAIN,
        0,
        &mut visited,
        &mut step_counter,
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
    /// Keys of embedded blocks that are custom parts (see [`embedded_part_block_keys`]): a
    /// reference to one becomes a placement instead of being expanded as a submodel.
    part_blocks: HashSet<String>,
}

impl FlattenCtx<'_> {
    fn error(&self, block: &LdrFile, kind: ParseErrorKind) -> ParseError {
        ParseError::new(self.source, 0, kind).with_block(block.name.as_deref())
    }
}

/// Tracks the global 0-based build step index across a flattened LDraw document (`0 STEP` and
/// `0 ROTSTEP`).
#[derive(Default)]
struct StepCounter {
    current: u32,
    dirty: bool,
}

impl StepCounter {
    fn on_placement(&mut self) -> u32 {
        self.dirty = true;
        self.current
    }

    fn on_step(&mut self) {
        if self.dirty {
            self.current = self.current.saturating_add(1);
            self.dirty = false;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn flatten_file_into_model(
    ctx: &FlattenCtx<'_>,
    file: &LdrFile,
    parent_transform: Affine3A,
    parent_color: ColorId,
    depth: usize,
    visited: &mut HashSet<String>,
    steps: &mut StepCounter,
    model: &mut Model,
) -> Result<(), ParseError> {
    let doc = ctx.doc;
    if depth >= MAX_SUBMODEL_DEPTH {
        return Ok(());
    }

    for line in &file.lines {
        if let Line::Meta(meta) = line {
            if meta.is_step_boundary() {
                steps.on_step();
            }
            continue;
        }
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
            && !ctx.part_blocks.contains(&normalise_key(&sub.file))
            && let Some(embedded) = doc.find_file(&sub.file)
        {
            let key = normalise_key(&sub.file);
            if visited.insert(key.clone()) {
                let result = flatten_file_into_model(
                    ctx,
                    embedded,
                    composed,
                    resolved_color,
                    depth + 1,
                    visited,
                    steps,
                    model,
                );
                visited.remove(&key);
                result?;
            }
            continue;
        }

        let step = steps.on_placement();
        model
            .insert_at_step(PartId::new(sub.file.clone()), resolved_color, composed, step)
            .map_err(|_| ctx.error(file, ParseErrorKind::PlacementIdsExhausted))?;
    }
    Ok(())
}

/// `true` when `block` itself carries raw geometry (triangles, quads, edges, or optional lines).
fn has_geometry(block: &LdrFile) -> bool {
    block.lines.iter().any(|l| {
        matches!(
            l,
            Line::Triangle(_) | Line::Quad(_) | Line::LineSegment(_) | Line::OptionalLine(_)
        )
    })
}

/// `true` when `name` has a model extension (`.ldr` / `.mpd`), which LDraw reserves for
/// submodels; parts and subparts use `.dat`.
fn has_model_extension(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.ends_with(".ldr") || lower.ends_with(".mpd")
}

/// `true` when `kind`, the first word after `0 !LDRAW_ORG`, is one of the official part file
/// types, with or without the `Unofficial_` prefix. Anything else (`Model`, `Unofficial Model`,
/// `Submodel`, ...) says nothing about the block being a part.
fn is_ldraw_org_part_type(kind: &str) -> bool {
    const PREFIX: &str = "unofficial_";
    let lower = kind.to_ascii_lowercase();
    matches!(
        lower.strip_prefix(PREFIX).unwrap_or(&lower),
        "part" | "subpart" | "primitive" | "8_primitive" | "48_primitive" | "shortcut"
    )
}

/// `true` when `name` follows the naming of a file that is only ever a piece of a part: a
/// subpart (`s/`), or a primitive of the LDraw primitives reference (the `8/` and `48/` folders,
/// `N-F...` fractions such as `4-4cyli.dat`, `tNNx...` tori, and the well-known name stems).
///
/// Official part names start with a digit or with one letter and digits, and have no dash after
/// one or two leading digits, so they never match.
fn is_primitive_or_subpart_name(name: &str) -> bool {
    const STEMS: [&str; 24] = [
        "arm", "axl", "bump", "box", "chrd", "clip", "confric", "conn", "cyli", "disc", "empty", "filstud", "joint",
        "logo", "ndis", "npeg", "peghole", "rect", "ring", "stug", "stud", "tooth", "tri", "wpin",
    ];
    let key = normalise_key(name);
    if ["s/", "p/", "8/", "48/"].iter().any(|dir| key.starts_with(dir)) {
        return true;
    }
    let Some(stem) = key.strip_suffix(".dat") else {
        return false;
    };
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    let lead = digits(stem);
    if (1..=2).contains(&lead)
        && let Some(rest) = stem[lead..].strip_prefix('-')
    {
        let den = digits(rest);
        return den > 0 && rest[den..].starts_with(|c: char| c.is_ascii_alphabetic());
    }
    if let Some(torus) = stem.strip_prefix('t')
        && digits(torus) == 2
        && torus[2..].starts_with(['i', 'o', 'q', 'r', 's'])
    {
        return true;
    }
    STEMS.iter().any(|s| stem.starts_with(s))
}

/// `true` when `transform` scales or shears (beyond rounding), which builders do to primitives
/// and not to real bricks. Rotations and mirrored rotations are neither.
fn scales_or_shears(transform: Affine3A) -> bool {
    const TOLERANCE: f32 = 0.01;
    let m = transform.matrix3;
    let rigid = [m.x_axis, m.y_axis, m.z_axis]
        .iter()
        .all(|axis| (axis.length() - 1.0).abs() <= TOLERANCE)
        && [m.x_axis.dot(m.y_axis), m.y_axis.dot(m.z_axis), m.z_axis.dot(m.x_axis)]
            .iter()
            .all(|dot| dot.abs() <= TOLERANCE);
    !rigid
}

/// `true` when `block`, marked `0 !LDCAD GENERATED`, is generated geometry (a hose, a rope)
/// rather than a generated arrangement of real bricks (a chain, a tread).
///
/// The library is not available here, so a primitive is told from a part by its name
/// ([`is_primitive_or_subpart_name`]) or by being scaled ([`scales_or_shears`]).
fn is_generated_geometry(block: &LdrFile) -> bool {
    has_geometry(block)
        || block.lines.iter().any(|l| match l {
            Line::SubfileRef(sub) => is_primitive_or_subpart_name(&sub.file) || scales_or_shears(sub.affine()),
            _ => false,
        })
}

/// `true` when `block` explicitly declares itself as an LDraw part, subpart, primitive,
/// shortcut, or LDCad-generated flexible part rather than a submodel.
fn has_part_declaration(block: &LdrFile) -> bool {
    block.lines.iter().any(|l| match l {
        Line::Meta(Meta::LDrawOrg(org)) => org.split_whitespace().next().is_some_and(is_ldraw_org_part_type),
        Line::Meta(Meta::Comment(text)) => {
            let trimmed = text.trim();
            trimmed.eq_ignore_ascii_case("unofficial part")
                || (trimmed
                    .get(..16)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("!ldcad generated"))
                    && is_generated_geometry(block))
        }
        _ => false,
    })
}

/// Keys (see [`normalise_part_key`]) of the non-main blocks of an MPD `doc` that are embedded
/// custom parts rather than submodels.
///
/// A block is a submodel when any of these holds, and a custom part otherwise:
/// - it is the main (first) block;
/// - it does not declare itself a part (`0 !LDRAW_ORG <part-type>`, `0 UNOFFICIAL PART`, or
///   `0 !LDCAD GENERATED` on a block of generated geometry) AND either its name has a `.ldr` / `.mpd` extension or it has no
///   geometry lines of its own;
/// - it references (type 1) another embedded block that is itself a submodel.
///
/// The last rule is applied until nothing changes, so a submodel with a stray edge line that
/// still places other submodels keeps expanding into placements instead of becoming one rigid part.
fn embedded_part_block_keys(doc: &Document) -> HashSet<String> {
    if !doc.is_mpd {
        return HashSet::new();
    }
    let mut blocks: HashMap<String, &LdrFile> = HashMap::new();
    let mut submodels: HashSet<String> = HashSet::new();
    for (i, block) in doc.files.iter().enumerate() {
        let Some(name) = block.name.as_deref() else {
            continue;
        };
        let key = normalise_key(name);
        if i == 0 || (!has_part_declaration(block) && (has_model_extension(name) || !has_geometry(block))) {
            submodels.insert(key.clone());
        }
        blocks.entry(key).or_insert(block);
    }
    loop {
        let mut changed = false;
        for (key, block) in &blocks {
            if submodels.contains(key) {
                continue;
            }
            let refs_submodel = block.lines.iter().any(|l| match l {
                Line::SubfileRef(sub) => submodels.contains(&normalise_key(&sub.file)),
                _ => false,
            });
            if refs_submodel {
                submodels.insert(key.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    blocks.into_keys().filter(|k| !submodels.contains(k)).collect()
}

/// Extract embedded custom part blocks from an `.mpd` byte slice, keyed by
/// [`normalise_part_key`]. Which blocks count as custom parts is decided by the rules on
/// [`embedded_part_block_keys`]; nested custom sub-files are included because they are blocks
/// in the same file.
#[must_use]
pub fn extract_mpd_custom_parts(bytes: &[u8]) -> HashMap<String, Document> {
    let text = String::from_utf8_lossy(bytes);
    let Ok(doc) = crate::parser::parse_str(&text, None) else {
        return HashMap::new();
    };
    let part_keys = embedded_part_block_keys(&doc);
    let mut out = HashMap::new();
    for block in doc.files.iter().skip(1) {
        let Some(name) = block.name.as_deref() else {
            continue;
        };
        let key = normalise_key(name);
        if !part_keys.contains(&key) || out.contains_key(&key) {
            continue;
        }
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

/// Keys of every entry of `custom_parts` reachable from `roots`: the roots that are in the map,
/// plus the transitive closure of type-1 references from those entries that also resolve inside
/// the map (nested custom sub-files such as `s/bl_x_s01.dat`). Sorted and deduplicated.
#[must_use]
pub fn custom_part_closure<'a>(
    roots: impl IntoIterator<Item = &'a str>,
    custom_parts: &HashMap<String, Document>,
) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = roots
        .into_iter()
        .map(normalise_key)
        .filter(|k| custom_parts.contains_key(k))
        .collect();
    while let Some(key) = queue.pop() {
        if !seen.insert(key.clone()) {
            continue;
        }
        let Some(doc) = custom_parts.get(&key) else {
            continue;
        };
        for file in &doc.files {
            for line in &file.lines {
                if let Line::SubfileRef(sub) = line {
                    let child = normalise_key(&sub.file);
                    if custom_parts.contains_key(&child) && !seen.contains(&child) {
                        queue.push(child);
                    }
                }
            }
        }
    }
    let mut out: Vec<String> = seen.into_iter().collect();
    out.sort();
    out
}

fn normalise_key(name: &str) -> String {
    normalise_part_key(name)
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

    let mut prev_step: Option<u32> = None;
    for placement in model.placements() {
        if let Some(prev) = prev_step
            && placement.step != prev
        {
            lines.push(Line::Meta(Meta::Step));
        }
        prev_step = Some(placement.step);
        let part_str = placement.part.as_str();
        lines.push(Line::SubfileRef(SubfileRef {
            color: placement.color,
            transform: transform_to_ldraw(placement.transform),
            file: part_str.to_owned(),
        }));
    }
    // Directly placed custom parts plus any custom sub-files they reference.
    let referenced_custom = custom_part_closure(model.placements().iter().map(|p| p.part.as_str()), custom_parts);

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

/// Error returned when a model cannot be serialised because it contains a non-finite
/// (`NaN` / `±inf`) transform. Nothing is written in that case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveModelError;

impl std::fmt::Display for SaveModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "model contains a non-finite (NaN or infinite) transform and cannot be saved"
        )
    }
}

impl std::error::Error for SaveModelError {}

/// Serialise a [`Model`] directly to a valid `.mpd` string.
///
/// # Errors
/// Returns [`SaveModelError`] if any placement transform is non-finite (`NaN` / `±inf`).
pub fn save_model_mpd(model: &Model, file_name: &str) -> Result<String, SaveModelError> {
    let doc = save_model_document(model, file_name);
    try_write_document(&doc).map_err(|_| SaveModelError)
}

/// Serialise a [`Model`] and any referenced embedded custom parts into a self-contained `.mpd` string.
///
/// # Errors
/// Returns [`SaveModelError`] if any transform is non-finite (`NaN` / `±inf`).
pub fn save_model_mpd_with_custom_parts(
    model: &Model,
    file_name: &str,
    custom_parts: &HashMap<String, Document>,
) -> Result<String, SaveModelError> {
    let doc = save_model_document_with_custom_parts(model, file_name, custom_parts);
    try_write_document(&doc).map_err(|_| SaveModelError)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_rejects_non_finite_transform() {
        let mut model = Model::new();
        model
            .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        model
            .insert(
                PartId::from("3001.dat"),
                ColorId(4),
                Affine3A::from_translation(quickbrick_core::Vec3::new(f32::NAN, 0.0, 0.0)),
            )
            .unwrap();
        assert_eq!(save_model_mpd(&model, "bad.mpd"), Err(SaveModelError));
        assert_eq!(
            save_model_mpd_with_custom_parts(&model, "bad.mpd", &HashMap::new()),
            Err(SaveModelError)
        );
        let mut finite = Model::new();
        finite
            .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        assert!(save_model_mpd(&finite, "ok.mpd").is_ok());
    }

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
        model
            .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        model
            .insert(PartId::from("bl_5850.dat"), ColorId(72), Affine3A::IDENTITY)
            .unwrap();

        let custom_doc =
            crate::parser::parse_str("0 Custom Arch\n3 16 0 0 0 10 0 0 0 10 0\n", Some("bl_5850.dat")).unwrap();
        let mut custom_parts = HashMap::new();
        custom_parts.insert("bl_5850.dat".to_owned(), custom_doc);

        let saved = save_model_mpd_with_custom_parts(&model, "test.mpd", &custom_parts).unwrap();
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

    #[test]
    fn mpd_save_and_load_keep_nested_custom_subparts() {
        let mut model = Model::new();
        model
            .insert(PartId::from("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        model
            .insert(PartId::from("bl_5850.dat"), ColorId(72), Affine3A::IDENTITY)
            .unwrap();

        let mut custom_parts = HashMap::new();
        custom_parts.insert(
            "bl_5850.dat".to_owned(),
            crate::parser::parse_str(
                "3 16 0 0 0 10 0 0 0 10 0\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 S\\bl_5850s01.dat\n",
                Some("bl_5850.dat"),
            )
            .unwrap(),
        );
        custom_parts.insert(
            "s/bl_5850s01.dat".to_owned(),
            crate::parser::parse_str("3 16 0 0 0 5 0 0 0 5 0\n", Some("s/bl_5850s01.dat")).unwrap(),
        );
        custom_parts.insert(
            "unused.dat".to_owned(),
            crate::parser::parse_str("3 16 0 0 0 1 0 0 0 1 0\n", Some("unused.dat")).unwrap(),
        );

        let saved = save_model_mpd_with_custom_parts(&model, "test.mpd", &custom_parts).unwrap();
        assert!(saved.contains("0 FILE bl_5850.dat"), "{saved}");
        assert!(saved.contains("0 FILE s/bl_5850s01.dat"), "{saved}");
        assert!(
            !saved.contains("unused.dat"),
            "unreferenced parts are not embedded: {saved}"
        );

        let reloaded = open_model_str(&saved, Some("test.mpd")).unwrap();
        assert_eq!(reloaded.len(), 2);
        assert_eq!(reloaded.placements()[1].part.as_str(), "bl_5850.dat");

        let extracted = extract_mpd_custom_parts(saved.as_bytes());
        assert_eq!(extracted.len(), 2);
        let mesh = crate::flatten_part(
            "bl_5850.dat",
            ColorId(72),
            &crate::OverlayResolver {
                overlay: &extracted,
                base: &crate::MemoryResolver::default(),
            },
        )
        .unwrap();
        assert_eq!(mesh.triangles.len(), 2, "the nested sub-file's triangle resolves too");
    }

    #[test]
    fn ldr_named_block_with_geometry_is_a_submodel() {
        let text = "0 FILE main.ldr\n\
                    1 4 0 0 0 1 0 0 0 1 0 0 0 1 wing.ldr\n\
                    0 FILE wing.ldr\n\
                    3 16 0 0 0 1 0 0 0 0 1\n\
                    1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n";
        let model = open_model_str(text, Some("main.ldr")).unwrap();
        assert_eq!(model.len(), 1);
        assert_eq!(model.placements()[0].part.as_str(), "3001.dat");
        assert!(extract_mpd_custom_parts(text.as_bytes()).is_empty());
    }

    #[test]
    fn geometry_block_that_places_a_submodel_is_a_submodel() {
        // `arm.dat` has a stray triangle but places the submodel `hand.dat` (no geometry), so it
        // is expanded; `pin.dat` has geometry and references only parts, so it stays a part.
        let text = "0 FILE main.ldr\n\
                    1 4 0 0 0 1 0 0 0 1 0 0 0 1 arm.dat\n\
                    1 4 0 0 0 1 0 0 0 1 0 0 0 1 pin.dat\n\
                    0 FILE arm.dat\n\
                    3 16 0 0 0 1 0 0 0 0 1\n\
                    1 4 0 0 0 1 0 0 0 1 0 0 0 1 hand.dat\n\
                    0 FILE hand.dat\n\
                    1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n\
                    0 FILE pin.dat\n\
                    3 16 0 0 0 1 0 0 0 0 1\n\
                    1 16 0 0 0 1 0 0 0 1 0 0 0 1 stud.dat\n";
        let model = open_model_str(text, Some("main.ldr")).unwrap();
        let parts: Vec<&str> = model.placements().iter().map(|p| p.part.as_str()).collect();
        assert_eq!(parts, ["3001.dat", "pin.dat"]);
        let extracted = extract_mpd_custom_parts(text.as_bytes());
        assert_eq!(extracted.keys().collect::<Vec<_>>(), ["pin.dat"]);
    }

    #[test]
    fn composite_unofficial_part_without_direct_geometry_stays_a_custom_part() {
        // An embedded `Unofficial_Part` composed only of subparts and primitives (like
        // `21318 - 39262.dat` referencing `s\...s01.dat` and scaled `4-4edge.dat`) must NOT be
        // exploded into top-level placements.
        let text = "0 FILE main.ldr\n\
                    1 15 0 0 0 1 0 0 0 1 0 0 0 1 custom_egg.dat\n\
                    0 FILE custom_egg.dat\n\
                    0 !LDRAW_ORG Unofficial_Part\n\
                    1 16 0 0 0 1 0 0 0 1 0 0 0 1 s\\custom_eggs01.dat\n\
                    1 16 0 0 0 6 0 0 0 1 0 0 0 6 4-4edge.dat\n\
                    0 FILE s\\custom_eggs01.dat\n\
                    0 !LDRAW_ORG Unofficial_Subpart\n\
                    3 16 0 0 0 5 0 0 0 5 0\n";
        let model = open_model_str(text, Some("main.mpd")).unwrap();
        assert_eq!(model.len(), 1);
        assert_eq!(model.placements()[0].part.as_str(), "custom_egg.dat");

        let extracted = extract_mpd_custom_parts(text.as_bytes());
        assert!(extracted.contains_key("custom_egg.dat"));
        assert!(extracted.contains_key("s/custom_eggs01.dat"));
    }

    #[test]
    fn ldcad_generated_ldr_flexible_part_stays_a_custom_part() {
        let text = "0 FILE main.ldr\n\
                    1 0 0 0 0 1 0 0 0 1 0 0 0 1 flex-coil.ldr\n\
                    0 FILE flex-coil.ldr\n\
                    0 !LDRAW_ORG Model\n\
                    0 !LDCAD GENERATED [generator=LDCad 1.6d]\n\
                    0 UNOFFICIAL PART\n\
                    3 16 0 0 0 1 0 0 0 1 0\n";
        let model = open_model_str(text, Some("main.mpd")).unwrap();
        assert_eq!(model.len(), 1);
        assert_eq!(model.placements()[0].part.as_str(), "flex-coil.ldr");

        let extracted = extract_mpd_custom_parts(text.as_bytes());
        assert!(extracted.contains_key("flex-coil.ldr"));
    }

    #[test]
    fn ldcad_generated_rope_with_heavily_scaled_cylinder_primitives_opens() {
        // Real LDCad-generated ropes/hoses (e.g. 10294 Titanic rigging) scale unit `4-4cyli.dat`
        // primitives by 100–500× along the rope axis inside an embedded custom part block.
        let text = "0 FILE main.ldr\n\
                    1 0 0 0 0 1 0 0 0 1 0 0 0 1 rope_subPart1.ldr\n\
                    0 FILE rope_subPart1.ldr\n\
                    0 !LDRAW_ORG Unofficial_Model\n\
                    0 !LDCAD GENERATED [generator=LDCad 1.6d]\n\
                    0 UNOFFICIAL PART\n\
                    1 16 0 0 0 0 -366.1 0 0 -292.3 1.2 -1.5 0 0 4-4cyli.dat\n";
        let model = open_model_str(text, Some("titanic.mpd")).unwrap();
        assert_eq!(model.len(), 1);
        assert_eq!(model.placements()[0].part.as_str(), "rope_subPart1.ldr");

        let extracted = extract_mpd_custom_parts(text.as_bytes());
        assert!(extracted.contains_key("rope_subpart1.ldr"));
    }

    #[test]
    fn preserves_and_round_trips_ldraw_steps_across_submodels() {
        let text = "0 FILE main.ldr\n\
                    0 STEP\n\
                    1 4 0 0 0 1 0 0 0 1 0 0 0 1 sub.ldr\n\
                    0 STEP\n\
                    1 1 20 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n\
                    0 STEP\n\
                    0 FILE sub.ldr\n\
                    1 2 0 0 0 1 0 0 0 1 0 0 0 1 3002.dat\n\
                    0 STEP\n\
                    1 14 0 -24 0 1 0 0 0 1 0 0 0 1 3003.dat\n";
        let model = open_model_str(text, Some("steps.mpd")).unwrap();
        let steps: Vec<u32> = model.placements().iter().map(|p| p.step).collect();
        assert_eq!(steps, [0, 1, 2]);
        assert_eq!(model.manual_step_count(), 3);

        // Saving to MPD (and therefore .qbk) preserves the step boundaries.
        let saved = save_model_mpd(&model, "steps.mpd").unwrap();
        assert!(saved.contains("0 STEP"), "{saved}");
        let reloaded = open_model_str(&saved, Some("steps.mpd")).unwrap();
        let reloaded_steps: Vec<u32> = reloaded.placements().iter().map(|p| p.step).collect();
        assert_eq!(reloaded_steps, [0, 1, 2]);
    }

    #[test]
    fn only_real_part_types_declare_a_block_a_part() {
        let open = |org: &str| {
            let text = format!(
                "0 FILE main.ldr\n\
                 1 16 0 0 0 1 0 0 0 1 0 0 0 1 sub.ldr\n\
                 0 FILE sub.ldr\n\
                 0 !LDRAW_ORG {org}\n\
                 1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n\
                 1 4 40 0 0 1 0 0 0 1 0 0 0 1 3002.dat\n"
            );
            open_model_str(&text, Some("main.mpd")).unwrap().len()
        };
        for org in [
            "Unofficial Model",
            "Official Model",
            "Submodel",
            "Model",
            "Unofficial_Model",
            "Unofficial Submodel",
            "",
        ] {
            assert_eq!(open(org), 2, "{org:?} is a submodel");
        }
        for org in [
            "Part UPDATE 2020-01",
            "Unofficial_Part",
            "UNOFFICIAL_SUBPART",
            "Primitive",
            "8_Primitive",
            "Unofficial_48_Primitive",
            "unofficial_shortcut",
        ] {
            assert_eq!(open(org), 1, "{org:?} is a part");
        }
    }

    #[test]
    fn ldcad_generated_chain_of_library_parts_stays_individual_bricks() {
        // Links are rotated, mirrored and carry rounded matrix values, but none is scaled.
        let text = "0 FILE main.ldr\n\
                    1 0 0 0 0 1 0 0 0 1 0 0 0 1 chain.ldr\n\
                    0 FILE chain.ldr\n\
                    0 !LDCAD GENERATED [generator=LDCad 1.6d]\n\
                    1 16 0 0 0 1 0 0 0 1 0 0 0 1 3711.dat\n\
                    1 16 0 0 16 1 0 0 0 0.7071 -0.7071 0 0.7071 0.7071 3711.dat\n\
                    1 16 0 0 32 -1 0 0 0 1 0 0 0 1 3711.dat\n";
        let model = open_model_str(text, Some("main.mpd")).unwrap();
        assert_eq!(model.len(), 3);
        assert!(model.placements().iter().all(|p| p.part.as_str() == "3711.dat"));
        assert!(extract_mpd_custom_parts(text.as_bytes()).is_empty());
    }

    #[test]
    fn ldcad_generated_block_with_geometry_or_primitives_is_a_part() {
        for body in [
            "3 16 0 0 0 1 0 0 0 1 0",
            "2 24 0 0 0 1 0 0",
            "1 16 0 0 0 1 0 0 0 1 0 0 0 1 4-4cyli.dat",
            "1 16 0 0 0 1 0 0 0 1 0 0 0 1 48\\1-4edge.dat",
            "1 16 0 0 0 1 0 0 0 1 0 0 0 1 stud4.dat",
            "1 16 0 0 0 1 0 0 0 1 0 0 0 1 t04o2000.dat",
            "1 16 0 0 0 1 0 0 0 250 0 0 0 1 u9999.dat",
        ] {
            let text = format!(
                "0 FILE main.ldr\n\
                 1 0 0 0 0 1 0 0 0 1 0 0 0 1 hose.ldr\n\
                 0 FILE hose.ldr\n\
                 0 !LDCAD GENERATED [generator=LDCad 1.6d]\n\
                 {body}\n"
            );
            let model = open_model_str(&text, Some("main.mpd")).unwrap();
            assert_eq!(model.len(), 1, "{body}");
            assert_eq!(model.placements()[0].part.as_str(), "hose.ldr", "{body}");
        }
    }

    #[test]
    fn rotstep_is_a_step_boundary_and_survives_a_round_trip() {
        let text = "1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n\
                    0 ROTSTEP 30 45 0 ABS\n\
                    1 4 0 0 0 1 0 0 0 1 0 0 0 1 3002.dat\n\
                    0 ROTSTEP END\n\
                    0 STEP\n\
                    1 4 0 0 0 1 0 0 0 1 0 0 0 1 3003.dat\n\
                    0 ROTSTEPS are not a command\n\
                    1 4 0 0 0 1 0 0 0 1 0 0 0 1 3004.dat\n";
        let model = open_model_str(text, Some("rot.ldr")).unwrap();
        let steps: Vec<u32> = model.placements().iter().map(|p| p.step).collect();
        assert_eq!(steps, [0, 1, 2, 2]);

        let doc = crate::parser::parse_str(text, Some("rot.ldr")).unwrap();
        let written = try_write_document(&doc).unwrap();
        assert!(written.contains("0 ROTSTEP 30 45 0 ABS\n"), "{written}");
        assert!(written.contains("0 ROTSTEP END\n"), "{written}");
    }
}
