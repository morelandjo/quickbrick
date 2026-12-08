//! Custom-part geometry carried alongside an opened model.
//!
//! A Stud.io `.io` stores geometry for parts the LDraw library lacks in `model2.ldr`, and a saved
//! `.mpd` embeds the same geometry as `0 FILE` blocks. Every open path (the app, the CLI, the
//! MCP session) goes through [`open_any_model_with_custom_parts`] so the extracted parts end up in
//! one overlay map keyed by [`normalise_part_key`], to be resolved with
//! [`crate::OverlayResolver`] and written back with [`crate::save_model_mpd_with_custom_parts`].

use crate::ast::{Document, normalise_part_key};
use crate::import::{ImportError, ModelFormat, extract_studio_io_custom_parts_with_report, open_any_model_bytes};
use crate::model_io::extract_mpd_custom_parts;
use quickbrick_core::Model;
use std::collections::HashMap;

/// Custom-part overlay keyed by [`normalise_part_key`].
pub type CustomParts = HashMap<String, Document>;

/// Extract the custom-part overlay for `model`, which was opened from `bytes` in `format`.
///
/// - `.io`: geometry from `model2.ldr` for every placed part that `is_library_part` rejects (it is
///   called with a [`normalise_part_key`] key), plus nested custom sub-files they reference.
/// - `.ldr` / `.mpd`: every embedded block that is a custom part rather than a submodel.
/// - Other formats carry no geometry, so the overlay is empty.
pub fn collect_custom_parts(
    bytes: &[u8],
    format: ModelFormat,
    model: &Model,
    is_library_part: impl Fn(&str) -> bool,
) -> CustomParts {
    collect_custom_parts_with_report(bytes, format, model, is_library_part).0
}

/// [`collect_custom_parts`], also returning import warnings (for example `.io` custom parts whose
/// `model2.ldr` colour codes may not match LDraw numbering).
pub fn collect_custom_parts_with_report(
    bytes: &[u8],
    format: ModelFormat,
    model: &Model,
    is_library_part: impl Fn(&str) -> bool,
) -> (CustomParts, Vec<String>) {
    match format {
        ModelFormat::StudioIo => {
            let mut missing: Vec<String> = Vec::new();
            for p in model.placements() {
                let key = normalise_part_key(p.part.as_str());
                if !is_library_part(&key) && !missing.contains(&key) {
                    missing.push(key);
                }
            }
            if missing.is_empty() {
                (CustomParts::new(), Vec::new())
            } else {
                extract_studio_io_custom_parts_with_report(bytes, &missing)
            }
        }
        ModelFormat::Mpd | ModelFormat::Ldr => (extract_mpd_custom_parts(bytes), Vec::new()),
        ModelFormat::Lxf | ModelFormat::Lxfml => (CustomParts::new(), Vec::new()),
    }
}

/// [`open_any_model_bytes`] followed by [`collect_custom_parts`].
pub fn open_any_model_with_custom_parts(
    bytes: &[u8],
    path_or_name: Option<&str>,
    is_library_part: impl Fn(&str) -> bool,
) -> Result<(Model, ModelFormat, CustomParts), ImportError> {
    let (model, format) = open_any_model_bytes(bytes, path_or_name)?;
    let custom = collect_custom_parts(bytes, format, &model, is_library_part);
    Ok((model, format, custom))
}
