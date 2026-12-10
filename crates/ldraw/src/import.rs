//! Read-only importers for Stud.io (`.io`) and LDD (`.lxf`, `.lxfml`) model files.
//!
//! Specifications: `docs/formats/studio-io.md` and `docs/formats/lxf.md`.

use crate::ast::{Document, Line, normalise_part_key};
use crate::error::{ParseError, ParseErrorKind};
use crate::model_io::{custom_part_closure, extract_mpd_custom_parts, open_model_bytes, validate_placement_transform};
use crate::parser::parse_str;
use quickbrick_core::{Affine3A, ColorId, Mat3A, Model, PartId, Vec3};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io::{Cursor, Read};
use std::path::Path;
use thiserror::Error;
use zip::ZipArchive;
use zip::result::ZipError;

/// Maximum uncompressed size read from a `.io` or `.lxf` archive entry (128 MiB).
const MAX_ARCHIVE_MODEL_BYTES: u64 = 128 * 1024 * 1024;

/// LDraw units per centimetre: 1 stud = 0.8 cm = 20 LDU.
const LDU_PER_CM: f32 = 25.0;

/// Recognised model file formats for opening/importing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFormat {
    Ldr,
    Mpd,
    StudioIo,
    Lxf,
    Lxfml,
}

impl ModelFormat {
    /// Detect format from a file extension (without leading dot, case-insensitive).
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "ldr" => Some(Self::Ldr),
            "mpd" => Some(Self::Mpd),
            "io" => Some(Self::StudioIo),
            "lxf" => Some(Self::Lxf),
            "lxfml" => Some(Self::Lxfml),
            _ => None,
        }
    }

    /// Detect format from a file path's extension.
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension().and_then(|e| e.to_str()).and_then(Self::from_extension)
    }

    /// Returns `true` for competitor formats that are opened read-only and should prompt
    /// `Save As` (`.mpd`) rather than overwriting the original file.
    #[must_use]
    pub const fn is_imported_read_only(self) -> bool {
        matches!(self, Self::StudioIo | Self::Lxf | Self::Lxfml)
    }
}

/// Errors produced when importing `.io`, `.lxf`, `.lxfml`, or `.ldr`/`.mpd` files.
#[derive(Debug, Error)]
pub enum ImportError {
    #[error("invalid archive: {0}")]
    Archive(String),
    #[error("missing expected entry in archive: {0}")]
    MissingEntry(String),
    #[error("archive entry {0} is password-protected; encrypted archives are not supported")]
    PasswordProtected(String),
    #[error("archive entry exceeds {0} MiB limit")]
    EntryTooLarge(u64),
    #[error("invalid LXFML: {0}")]
    InvalidLxfml(String),
    #[error(transparent)]
    Ldraw(#[from] ParseError),
}

/// Open any supported model file (`.mpd`, `.ldr`, `.io`, `.lxf`, `.lxfml`) from raw bytes.
///
/// Format is detected from `path_or_name`'s extension when available, otherwise sniffed from
/// leading bytes (ZIP header or XML `<LXFML` tag).
pub fn open_any_model_bytes(bytes: &[u8], path_or_name: Option<&str>) -> Result<(Model, ModelFormat), ImportError> {
    open_any_model_bytes_with(bytes, path_or_name, &ImportOptions::default()).map(|(model, format, _)| (model, format))
}

/// Detect the format of a model file: from `path_or_name`'s extension when it has a known one,
/// otherwise sniffed from the leading bytes (ZIP header or XML `<LXFML` tag).
#[must_use]
pub fn detect_model_format(bytes: &[u8], path_or_name: Option<&str>) -> ModelFormat {
    path_or_name
        .and_then(|name| ModelFormat::from_path(Path::new(name)))
        .unwrap_or_else(|| sniff_format(bytes))
}

/// Optional context for [`open_any_model_bytes_with`].
#[derive(Default, Clone, Copy)]
pub struct ImportOptions<'a> {
    /// LDD material → LDraw colour map built from the library's `LDConfig.ldr`
    /// ([`LddColorMap::from_ldconfig_bytes`]). Without it, LDD import uses a small built-in table of
    /// common colours.
    pub ldd_colors: Option<&'a LddColorMap>,
    /// Returns `true` when a part ID (for example `3001.dat`) is in the parts library. When given,
    /// LDD import reports how many of its part IDs did not resolve.
    pub part_exists: Option<&'a dyn Fn(&str) -> bool>,
}

/// Non-fatal findings from an import, for showing to the user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Human-readable warnings, one sentence each.
    pub warnings: Vec<String>,
    /// LDD material IDs that had no LDraw colour and were imported as colour 16, ascending.
    pub unmapped_ldd_materials: Vec<u32>,
    /// Distinct LDD part IDs not found in the library (only counted when
    /// [`ImportOptions::part_exists`] is given).
    pub unresolved_parts: usize,
}

impl ImportReport {
    /// All warnings joined into one line, or an empty string when there are none.
    #[must_use]
    pub fn summary(&self) -> String {
        self.warnings.join(" ")
    }
}

/// Like [`open_any_model_bytes`], but takes extra context and also returns an [`ImportReport`].
pub fn open_any_model_bytes_with(
    bytes: &[u8],
    path_or_name: Option<&str>,
    options: &ImportOptions<'_>,
) -> Result<(Model, ModelFormat, ImportReport), ImportError> {
    let format = detect_model_format(bytes, path_or_name);
    let mut report = ImportReport::default();
    let model = match format {
        ModelFormat::Ldr | ModelFormat::Mpd => open_model_bytes(bytes, path_or_name)?,
        ModelFormat::StudioIo => open_studio_io_bytes(bytes, path_or_name)?,
        ModelFormat::Lxf | ModelFormat::Lxfml => {
            let lxfml = if format == ModelFormat::Lxf {
                Cow::Owned(read_lxf_entry(bytes)?)
            } else {
                Cow::Borrowed(bytes)
            };
            let colors = LddColorResolver::new(options.ldd_colors);
            let (model, unmapped) = parse_lxfml(&lxfml, &colors)?;
            report.warnings.push(
                "LDD import is experimental: design IDs map straight to <id>.dat and no per-part origin \
                 offsets are applied, so some parts may be missing or misplaced."
                    .to_owned(),
            );
            if let Some(part_exists) = options.part_exists {
                let distinct: BTreeSet<&str> = model.placements().iter().map(|p| p.part.as_str()).collect();
                report.unresolved_parts = distinct.iter().filter(|id| !part_exists(id)).count();
                if report.unresolved_parts > 0 {
                    report.warnings.push(format!(
                        "{} of {} distinct LDD part(s) are not in the parts library.",
                        report.unresolved_parts,
                        distinct.len()
                    ));
                }
            }
            if options.ldd_colors.is_some_and(LddColorMap::is_empty) {
                report
                    .warnings
                    .push("LDConfig.ldr has no LEGOID comments, so LDD colours use a small built-in table.".to_owned());
            }
            if !unmapped.is_empty() {
                let list = unmapped.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
                report.warnings.push(format!(
                    "{} LDD material(s) have no LDraw colour and were imported as colour 16: {list}.",
                    unmapped.len()
                ));
            }
            report.unmapped_ldd_materials = unmapped.into_iter().collect();
            model
        }
    };
    Ok((model, format, report))
}

/// Open a Stud.io `.io` archive (ZIP containing standard LDraw MPD `model.ldr`).
pub fn open_studio_io_bytes(bytes: &[u8], file: Option<&str>) -> Result<Model, ImportError> {
    let ldr_bytes = read_zip_entry(bytes, |name| {
        let norm = name.trim_start_matches("./");
        norm.eq_ignore_ascii_case("model.ldr")
    })
    .and_then(|opt| opt.ok_or_else(|| ImportError::MissingEntry("model.ldr".to_owned())))?;
    let label = file.unwrap_or("model.ldr");
    Ok(open_model_bytes(&ldr_bytes, Some(label))?)
}

/// Extract embedded custom/unlisted part geometry for `wanted_part_ids` from a Stud.io `.io`
/// archive's `model2.ldr` entry.
///
/// Matches each requested part ID (lowercased) against `0 FILE <name>` blocks in `model2.ldr`,
/// checking both the exact name and the ID with any leading `bl_` prefix stripped (Studio prefixes
/// BrickLink-only part references with `bl_` in `model.ldr` while storing their geometry under the
/// bare `<id>.dat` name in `model2.ldr`). Normalises Studio's `-1` inherited colour code to LDraw
/// colour `16` (or `24` for edge/conditional lines).
///
/// Type-1 references inside an extracted block that name another `model2.ldr` block (nested
/// custom sub-files such as `s/<id>s01.dat`) are extracted too, transitively, under the name the
/// reference uses. All keys are [`normalise_part_key`] forms.
#[must_use]
pub fn extract_studio_io_custom_parts(bytes: &[u8], wanted_part_ids: &[String]) -> HashMap<String, Document> {
    let mut result = HashMap::new();
    if wanted_part_ids.is_empty() {
        return result;
    }

    let Ok(Some(m2_bytes)) = read_zip_entry(bytes, |name| {
        let norm = name.trim_start_matches("./");
        norm.eq_ignore_ascii_case("model2.ldr")
    }) else {
        return result;
    };

    let text = String::from_utf8_lossy(&m2_bytes);
    let body = text.strip_prefix('\u{FEFF}').unwrap_or(&text);

    // Every `0 FILE` block of `model2.ldr`, normalised to standard LDraw, keyed by block name.
    let mut blocks: HashMap<String, String> = HashMap::new();
    let mut current: Option<(String, String)> = None;
    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if let Some(rest) = strip_file_header(trimmed) {
            if let Some((key, buf)) = current.take() {
                blocks.entry(key).or_insert(buf);
            }
            current = Some((normalise_part_key(rest), String::new()));
            continue;
        }
        if trimmed.eq_ignore_ascii_case("0 NOFILE") {
            if let Some((key, buf)) = current.take() {
                blocks.entry(key).or_insert(buf);
            }
            continue;
        }
        if let Some((_, buf)) = current.as_mut() {
            normalise_model2_line(trimmed, buf);
            buf.push('\n');
        }
    }
    if let Some((key, buf)) = current.take() {
        blocks.entry(key).or_insert(buf);
    }

    // (requested key, model2 block name) pairs still to extract.
    let mut queue: Vec<(String, String)> = Vec::new();
    for raw_id in wanted_part_ids {
        let norm = normalise_part_key(raw_id);
        if norm.is_empty() {
            continue;
        }
        if blocks.contains_key(&norm) {
            queue.push((norm.clone(), norm.clone()));
        }
        if let Some(stripped) = norm.strip_prefix("bl_")
            && blocks.contains_key(stripped)
        {
            queue.push((norm.clone(), stripped.to_owned()));
        }
    }
    // Pop from the back, so push in reverse to give the exact-name match priority over `bl_`.
    queue.reverse();

    while let Some((key, block_name)) = queue.pop() {
        if result.contains_key(&key) {
            continue;
        }
        let Some(buf) = blocks.get(&block_name).filter(|b| !b.is_empty()) else {
            continue;
        };
        let Ok(doc) = parse_str(buf, Some(&key)) else {
            continue;
        };
        for file in &doc.files {
            for line in &file.lines {
                if let Line::SubfileRef(sub) = line {
                    let child = normalise_part_key(&sub.file);
                    if child != block_name && !result.contains_key(&child) && blocks.contains_key(&child) {
                        queue.push((child.clone(), child));
                    }
                }
            }
        }
        result.insert(key, doc);
    }

    result
}

/// Like [`extract_studio_io_custom_parts`], but prefers part blocks embedded in `model.ldr` and
/// returns warnings for the import report.
///
/// `model.ldr` uses standard LDraw colour codes, so a geometry `0 FILE` block found there for a
/// wanted part is used as is, together with the embedded blocks it references. Other parts come from `model2.ldr`, whose explicit (non-negative)
/// colour codes follow Stud.io's own numbering; they are kept unchanged, and each part that uses
/// any is named in a warning because its colours may be wrong.
#[must_use]
pub fn extract_studio_io_custom_parts_with_report(
    bytes: &[u8],
    wanted_part_ids: &[String],
) -> (HashMap<String, Document>, Vec<String>) {
    let mut result = HashMap::new();
    let mut warnings = Vec::new();
    if wanted_part_ids.is_empty() {
        return (result, warnings);
    }

    let model_ldr_parts = read_zip_entry(bytes, |name| {
        name.trim_start_matches("./").eq_ignore_ascii_case("model.ldr")
    })
    .ok()
    .flatten()
    .map(|ldr| extract_mpd_custom_parts(&ldr))
    .unwrap_or_default();

    let mut remaining = Vec::new();
    for raw_id in wanted_part_ids {
        let norm = raw_id.trim().replace('\\', "/").to_ascii_lowercase();
        if norm.is_empty() {
            continue;
        }
        let embedded = model_ldr_parts.get_key_value(&norm).or_else(|| {
            norm.strip_prefix("bl_")
                .and_then(|bare| model_ldr_parts.get_key_value(bare))
        });
        match embedded {
            Some((block, doc)) => {
                // The nested blocks it references come along under their own names.
                for key in custom_part_closure([block.as_str()], &model_ldr_parts) {
                    if key != *block
                        && let Some(nested) = model_ldr_parts.get(&key)
                    {
                        result.entry(key).or_insert_with(|| nested.clone());
                    }
                }
                result.insert(norm, doc.clone());
            }
            None => remaining.push(raw_id.clone()),
        }
    }

    let mut renumbered: Vec<String> = Vec::new();
    for (key, doc) in extract_studio_io_custom_parts(bytes, &remaining) {
        if let std::collections::hash_map::Entry::Vacant(slot) = result.entry(key) {
            if uses_explicit_colours(&doc) {
                renumbered.push(slot.key().clone());
            }
            slot.insert(doc);
        }
    }
    if !renumbered.is_empty() {
        renumbered.sort_unstable();
        warnings.push(format!(
            "{} custom part(s) from model2.ldr use Stud.io colour numbers, so their colours may be wrong: {}.",
            renumbered.len(),
            renumbered.join(", ")
        ));
    }
    (result, warnings)
}

/// `true` when any line in `doc` has an explicit colour (anything but `16` main or `24` edge).
fn uses_explicit_colours(doc: &Document) -> bool {
    doc.files.iter().flat_map(|f| &f.lines).any(|line| {
        let color = match line {
            Line::SubfileRef(l) => l.color,
            Line::LineSegment(l) => l.color,
            Line::Triangle(l) => l.color,
            Line::Quad(l) => l.color,
            Line::OptionalLine(l) => l.color,
            Line::Meta(_) => return false,
        };
        color != ColorId::MAIN && color != ColorId::EDGE
    })
}

/// If `line` is a `0 FILE <name>` header (keyword matched case-insensitively), return `<name>`.
fn strip_file_header(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('0')?;
    let rest = rest.strip_prefix(|c: char| c.is_ascii_whitespace())?.trim_start();
    let (keyword, name) = rest.split_at_checked(4)?;
    (keyword.eq_ignore_ascii_case("FILE") && name.starts_with(|c: char| c.is_ascii_whitespace()))
        .then(|| name.trim_start())
}

/// Rewrite Studio `model2.ldr` geometry lines into standard LDraw:
/// - negative colour codes (`-1` main, `-2` edge) -> `16` / `24`
/// - trailing UV coordinates on type-3/type-4 faces (Studio appends 6 or 8 UV floats) -> trimmed
///   to standard 11-token triangles / 14-token quads.
///
/// Non-negative colour codes are copied unchanged even though `model2.ldr` numbers colours its own
/// way; [`extract_studio_io_custom_parts_with_report`] warns about parts that use them.
fn normalise_model2_line(trimmed: &str, out: &mut String) {
    let mut tokens = trimmed.split_ascii_whitespace();
    let Some(line_type) = tokens.next() else {
        return;
    };
    if !matches!(line_type, "1" | "2" | "3" | "4" | "5") {
        out.push_str(trimmed);
        return;
    }
    let Some(color_tok) = tokens.next() else {
        out.push_str(trimmed);
        return;
    };
    let color = if color_tok.starts_with('-') {
        match (line_type, color_tok) {
            (_, "-2") => "24",
            ("1" | "3" | "4", _) => "16",
            ("2" | "5", _) => "24",
            _ => color_tok,
        }
    } else {
        color_tok
    };

    // For type-1 lines the trailing filename may contain spaces, so preserve the remainder verbatim.
    if line_type == "1" {
        let mut parts = trimmed.splitn(3, |c: char| c.is_ascii_whitespace());
        let _ = parts.next();
        let _ = parts.next();
        let rest = parts.next().unwrap_or("");
        out.push_str("1 ");
        out.push_str(color);
        out.push(' ');
        out.push_str(rest);
        return;
    }

    let max_coord_tokens = match line_type {
        "2" => 6,
        "3" => 9,
        "4" | "5" => 12,
        _ => usize::MAX,
    };
    out.push_str(line_type);
    out.push(' ');
    out.push_str(color);
    for tok in tokens.take(max_coord_tokens) {
        out.push(' ');
        out.push_str(tok);
    }
}

/// Open an LDD `.lxf` archive (ZIP containing `IMAGE100.LXFML` or any `.lxfml` entry).
///
/// Uses the built-in colour table; see [`open_any_model_bytes_with`] to map colours from
/// `LDConfig.ldr` and get an [`ImportReport`].
pub fn open_lxf_bytes(bytes: &[u8], file: Option<&str>) -> Result<Model, ImportError> {
    open_lxfml_bytes(&read_lxf_entry(bytes)?, file)
}

fn read_lxf_entry(bytes: &[u8]) -> Result<Vec<u8>, ImportError> {
    let lxfml_bytes = read_zip_entry(bytes, |name| {
        let norm = name.trim_start_matches("./");
        norm.eq_ignore_ascii_case("IMAGE100.LXFML")
    })?;
    match lxfml_bytes {
        Some(data) => Ok(data),
        None => read_zip_entry(bytes, |name| name.to_ascii_lowercase().ends_with(".lxfml"))?
            .ok_or_else(|| ImportError::MissingEntry("IMAGE100.LXFML".to_owned())),
    }
}

/// Open a plain LDD `.lxfml` XML document into a flattened [`Model`].
///
/// Uses the built-in colour table; see [`open_any_model_bytes_with`] to map colours from
/// `LDConfig.ldr` and get an [`ImportReport`].
pub fn open_lxfml_bytes(bytes: &[u8], _file: Option<&str>) -> Result<Model, ImportError> {
    parse_lxfml(bytes, &LddColorResolver::new(None)).map(|(model, _)| model)
}

/// Parse LXFML into a [`Model`], also returning the material IDs that had no LDraw colour.
fn parse_lxfml(bytes: &[u8], colors: &LddColorResolver<'_>) -> Result<(Model, BTreeSet<u32>), ImportError> {
    let mut unmapped = BTreeSet::new();
    let text = String::from_utf8_lossy(bytes);
    let xml = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    if !xml.contains("<LXFML") && !xml.contains("<lxfml") {
        return Err(ImportError::InvalidLxfml("missing <LXFML> root element".to_owned()));
    }

    let mut model = Model::new();
    let mut current_part: Option<(PartId, ColorId, bool)> = None;
    let mut pos = 0usize;
    let raw = xml.as_bytes();

    while pos < raw.len() {
        let Some(rel_lt) = xml[pos..].find('<') else {
            break;
        };
        let start = pos + rel_lt;

        // Skip XML comments (`<!-- ... -->`) and processing instructions (`<? ... ?>`).
        if xml[start..].starts_with("<!--") {
            if let Some(end) = xml[start + 4..].find("-->") {
                pos = start + 4 + end + 3;
                continue;
            }
            break;
        }
        if xml[start..].starts_with("<?") {
            if let Some(end) = xml[start + 2..].find("?>") {
                pos = start + 2 + end + 2;
                continue;
            }
            break;
        }

        let Some(end) = find_tag_end(xml, start + 1) else {
            break;
        };
        let tag_body = xml[start + 1..end].trim();
        pos = end + 1;

        if tag_body.is_empty() {
            continue;
        }
        if let Some(closing) = tag_body.strip_prefix('/') {
            let name = closing.split_whitespace().next().unwrap_or("");
            if name.eq_ignore_ascii_case("Part") {
                current_part = None;
            }
            continue;
        }

        let self_closing = tag_body.ends_with('/');
        let inner = tag_body.strip_suffix('/').unwrap_or(tag_body).trim();
        let (tag_name, attrs) = split_tag_name(inner);

        if tag_name.eq_ignore_ascii_case("Part") {
            if self_closing {
                current_part = None;
                continue;
            }
            if let Some(design_id) = find_xml_attr(attrs, "designID") {
                let trimmed = design_id.trim();
                if !trimmed.is_empty() {
                    let part_name = if trimmed.to_ascii_lowercase().ends_with(".dat") {
                        trimmed.to_owned()
                    } else {
                        format!("{trimmed}.dat")
                    };
                    let color = match find_xml_attr(attrs, "materials").and_then(parse_primary_ldd_material) {
                        None => ColorId::MAIN,
                        Some(material) => colors.resolve(material).unwrap_or_else(|| {
                            unmapped.insert(material);
                            ColorId::MAIN
                        }),
                    };
                    current_part = Some((PartId::from(part_name.as_str()), color, false));
                }
            }
        } else if tag_name.eq_ignore_ascii_case("Bone")
            && let Some((ref part_id, color, ref mut placed)) = current_part
            && !*placed
            && let Some(tf_str) = find_xml_attr(attrs, "transformation")
        {
            let transform = parse_ldd_transformation(tf_str)?;
            validate_placement_transform(part_id.as_str(), transform).map_err(|kind: ParseErrorKind| {
                ImportError::InvalidLxfml(format!("invalid transform for {}: {kind}", part_id.as_str()))
            })?;
            model
                .insert(part_id.clone(), color, transform)
                .map_err(|e| ImportError::InvalidLxfml(format!("cannot place {}: {e}", part_id.as_str())))?;
            *placed = true;
        }
    }

    Ok((model, unmapped))
}

fn sniff_format(bytes: &[u8]) -> ModelFormat {
    if bytes.starts_with(b"PK\x03\x04") {
        // Look only at central-directory names: never open entries, so an encrypted or
        // unsupported entry cannot affect detection.
        if let Ok(archive) = ZipArchive::new(Cursor::new(bytes)) {
            for name in archive.file_names().flatten() {
                let norm = name.trim_start_matches("./");
                if norm.eq_ignore_ascii_case("model.ldr") {
                    return ModelFormat::StudioIo;
                }
                if norm.to_ascii_lowercase().ends_with(".lxfml") {
                    return ModelFormat::Lxf;
                }
            }
        }
        return ModelFormat::StudioIo;
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]);
    let trimmed = head.strip_prefix('\u{FEFF}').unwrap_or(&head).trim_start();
    if trimmed.starts_with("<?xml") || trimmed.starts_with("<LXFML") || trimmed.starts_with("<lxfml") {
        ModelFormat::Lxfml
    } else {
        ModelFormat::Mpd
    }
}

fn read_zip_entry(bytes: &[u8], matcher: impl FnMut(&str) -> bool) -> Result<Option<Vec<u8>>, ImportError> {
    read_zip_entry_limited(bytes, matcher, MAX_ARCHIVE_MODEL_BYTES)
}

/// Read the first archive entry whose name satisfies `matcher`, up to `limit` uncompressed bytes.
///
/// Entries are selected by central-directory name before any entry is opened, so an unreadable
/// entry that does not match (encrypted, or an unsupported compression method) cannot abort the
/// import. Only the matched entry is decompressed.
fn read_zip_entry_limited(
    bytes: &[u8],
    mut matcher: impl FnMut(&str) -> bool,
    limit: u64,
) -> Result<Option<Vec<u8>>, ImportError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|err| ImportError::Archive(err.to_string()))?;
    let matched = archive
        .file_names()
        .enumerate()
        .find_map(|(idx, name)| name.ok().filter(|n| matcher(n)).map(|n| (idx, n.into_owned())));
    let Some((idx, name)) = matched else {
        return Ok(None);
    };
    let entry = match archive.by_index(idx) {
        Ok(entry) => entry,
        Err(ZipError::UnsupportedArchive(msg)) if msg == ZipError::PASSWORD_REQUIRED => {
            return Err(ImportError::PasswordProtected(name));
        }
        Err(err) => return Err(ImportError::Archive(format!("{name}: {err}"))),
    };
    let too_large = || ImportError::EntryTooLarge(limit / (1024 * 1024));
    // The declared size can be wrong, so it is only an early reject; `take` enforces the limit.
    if entry.size() > limit {
        return Err(too_large());
    }
    let mut buf = Vec::new();
    entry
        .take(limit + 1)
        .read_to_end(&mut buf)
        .map_err(|err| ImportError::Archive(format!("{name}: {err}")))?;
    if (buf.len() as u64) > limit {
        return Err(too_large());
    }
    Ok(Some(buf))
}

fn find_tag_end(xml: &str, from: usize) -> Option<usize> {
    let bytes = xml.as_bytes();
    let mut i = from;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(i),
            None => {}
        }
        i += 1;
    }
    None
}

fn split_tag_name(inner: &str) -> (&str, &str) {
    match inner.find(|c: char| c.is_ascii_whitespace()) {
        Some(idx) => (&inner[..idx], inner[idx..].trim_start()),
        None => (inner, ""),
    }
}

fn find_xml_attr<'a>(attrs: &'a str, target: &str) -> Option<&'a str> {
    let mut rest = attrs;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let eq = rest.find('=')?;
        let key = rest[..eq].trim();
        let after_eq = rest[eq + 1..].trim_start();
        let quote = after_eq.as_bytes().first().copied()?;
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        let val_start = &after_eq[1..];
        let val_end = val_start.find(quote as char)?;
        let value = &val_start[..val_end];
        if key.eq_ignore_ascii_case(target) {
            return Some(value);
        }
        rest = &val_start[val_end + 1..];
    }
    None
}

fn parse_primary_ldd_material(materials: &str) -> Option<u32> {
    for token in materials.split(',') {
        let primary = token.split(':').next().unwrap_or("").trim();
        if let Ok(id) = primary.parse::<u32>()
            && id > 0
        {
            return Some(id);
        }
    }
    None
}

/// Convert an LXFML 12-float `transformation` string (column-major 3×3 rotation + cm translation
/// in right-handed Y-up LDD coordinates) into an LDraw [`Affine3A`] (LDU, right-handed Y-down).
fn parse_ldd_transformation(s: &str) -> Result<Affine3A, ImportError> {
    let mut vals = [0.0_f32; 12];
    let mut count = 0usize;
    for part in s.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if count >= 12 {
            return Err(ImportError::InvalidLxfml(
                "transformation has more than 12 values".to_owned(),
            ));
        }
        vals[count] = trimmed
            .parse::<f32>()
            .map_err(|_| ImportError::InvalidLxfml(format!("bad float in transformation: {trimmed}")))?;
        count += 1;
    }
    if count != 12 {
        return Err(ImportError::InvalidLxfml(format!(
            "transformation has {count} values, expected 12"
        )));
    }

    // LDD -> LDraw is a 180° rotation about X: S = diag(1, -1, -1), so M_ldraw = S * M_ldd * S.
    let c0 = Vec3::new(vals[0], -vals[1], -vals[2]);
    let c1 = Vec3::new(-vals[3], vals[4], vals[5]);
    let c2 = Vec3::new(-vals[6], vals[7], vals[8]);
    let translation = Vec3::new(vals[9] * LDU_PER_CM, -vals[10] * LDU_PER_CM, -vals[11] * LDU_PER_CM);
    Ok(Affine3A::from_mat3_translation(
        Mat3A::from_cols(c0.into(), c1.into(), c2.into()).into(),
        translation,
    ))
}

/// LDD material ID → LDraw colour code map, built from the `// LEGOID <id> - <name>` comments that
/// LDraw's `LDConfig.ldr` places on the line before each `0 !COLOUR` definition.
///
/// A comment may list several IDs (`// LEGOID 1 / 426 - White`); each maps to the colour that
/// follows. The comment must be followed directly by its `!COLOUR` line (blank lines allowed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LddColorMap {
    by_material: HashMap<u32, ColorId>,
}

impl LddColorMap {
    /// Build the map from raw `LDConfig.ldr` bytes (lossy UTF-8).
    #[must_use]
    pub fn from_ldconfig_bytes(bytes: &[u8]) -> Self {
        Self::from_ldconfig_str(&String::from_utf8_lossy(bytes))
    }

    /// Build the map from `LDConfig.ldr` text.
    #[must_use]
    pub fn from_ldconfig_str(text: &str) -> Self {
        let mut by_material = HashMap::new();
        let mut pending: Vec<u32> = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let body = trimmed.strip_prefix('0').map(str::trim_start);
            if let Some(ids) = body.and_then(|b| b.strip_prefix("//")).and_then(parse_legoid_comment) {
                pending = ids;
                continue;
            }
            if let Some(code) = body.and_then(parse_colour_code)
                && !pending.is_empty()
            {
                for id in pending.drain(..) {
                    by_material.entry(id).or_insert(ColorId(code));
                }
            }
            pending.clear();
        }
        Self { by_material }
    }

    /// The LDraw colour for an LDD material ID, if `LDConfig.ldr` names one.
    #[must_use]
    pub fn get(&self, material: u32) -> Option<ColorId> {
        self.by_material.get(&material).copied()
    }

    /// Number of mapped material IDs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_material.len()
    }

    /// `true` when `LDConfig.ldr` carried no usable `LEGOID` comments.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_material.is_empty()
    }
}

/// Parse the text after `//` of a `LEGOID` comment into its material IDs.
fn parse_legoid_comment(comment: &str) -> Option<Vec<u32>> {
    let rest = comment.trim_start().strip_prefix("LEGOID")?;
    let ids_part = rest.split(" - ").next().unwrap_or(rest);
    let ids: Vec<u32> = ids_part
        .split('/')
        .filter_map(|tok| tok.trim().parse::<u32>().ok())
        .collect();
    (!ids.is_empty()).then_some(ids)
}

/// Parse the `CODE` value of a `!COLOUR ...` meta body (the text after the leading `0`).
fn parse_colour_code(body: &str) -> Option<u32> {
    let rest = body.strip_prefix("!COLOUR")?;
    let mut tokens = rest.split_ascii_whitespace();
    while let Some(tok) = tokens.next() {
        if tok.eq_ignore_ascii_case("CODE") {
            return tokens.next()?.parse().ok();
        }
    }
    None
}

/// Resolves LDD material IDs: the `LDConfig.ldr` map first, then the built-in fallback table.
struct LddColorResolver<'a> {
    map: Option<&'a LddColorMap>,
}

impl<'a> LddColorResolver<'a> {
    const fn new(map: Option<&'a LddColorMap>) -> Self {
        Self { map }
    }

    fn resolve(&self, material: u32) -> Option<ColorId> {
        self.map
            .and_then(|m| m.get(material))
            .or_else(|| ldd_material_fallback_color(material))
    }
}

/// Built-in fallback for common LDD material IDs, used when no `LDConfig.ldr` is available or it
/// does not name the material. Each entry matches the `LEGOID` comment on that colour in LDraw's
/// `LDConfig.ldr`; prefer [`LddColorMap`] built from the user's library, which covers every colour.
#[must_use]
pub const fn ldd_material_fallback_color(material: u32) -> Option<ColorId> {
    let code = match material {
        1 => 15,    // White
        3 => 18,    // Light Yellow
        5 => 19,    // Tan
        6 => 17,    // Light Green
        9 => 13,    // Pink
        21 => 4,    // Red
        23 => 1,    // Blue
        24 => 14,   // Yellow
        26 => 0,    // Black
        28 => 2,    // Green
        29 => 74,   // Medium Green
        37 => 10,   // Bright Green
        38 => 484,  // Dark Orange
        40 => 47,   // Trans Clear
        41 => 36,   // Trans Red
        42 => 43,   // Trans Light Blue
        43 => 33,   // Trans Dark Blue
        44 => 46,   // Trans Yellow
        45 => 9,    // Light Blue
        47 => 38,   // Trans Neon Orange
        48 => 34,   // Trans Green
        102 => 73,  // Medium Blue
        106 => 25,  // Orange
        119 => 27,  // Lime
        124 => 26,  // Magenta
        138 => 28,  // Dark Tan
        140 => 272, // Dark Blue
        141 => 288, // Dark Green
        143 => 41,  // Trans Medium Blue
        151 => 378, // Sand Green
        154 => 320, // Dark Red
        192 => 70,  // Reddish Brown
        194 => 71,  // Light Bluish Grey
        199 => 72,  // Dark Bluish Grey
        221 => 5,   // Dark Pink
        222 => 29,  // Bright Pink
        226 => 226, // Bright Light Yellow
        308 => 308, // Dark Brown
        _ => return None,
    };
    Some(ColorId(code))
}

/// [`ldd_material_fallback_color`], with unknown material IDs mapped to `ColorId::MAIN` (`16`).
#[must_use]
pub const fn ldd_material_to_ldraw_color(material: u32) -> ColorId {
    match ldd_material_fallback_color(material) {
        Some(color) => color,
        None => ColorId::MAIN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            for (name, data) in entries {
                zip.start_file(*name, SimpleFileOptions::default()).unwrap();
                zip.write_all(data).unwrap();
            }
            zip.finish().unwrap();
        }
        cursor.into_inner()
    }

    /// Patch the general-purpose flags and/or compression method of `entry` in both its local
    /// header and its central-directory record, to fake an encrypted or unsupported entry.
    fn patch_zip_entry(bytes: &mut [u8], entry: &str, set_flags: u16, method: Option<u16>) {
        let le16 = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        let mut i = 0;
        let mut patched = 0;
        while i + 4 <= bytes.len() {
            let (flag_at, method_at, name_len_at, name_at) = match &bytes[i..i + 4] {
                b"PK\x03\x04" => (6, 8, 26, 30),
                b"PK\x01\x02" => (8, 10, 28, 46),
                _ => {
                    i += 1;
                    continue;
                }
            };
            let name_len = le16(bytes, i + name_len_at) as usize;
            if &bytes[i + name_at..i + name_at + name_len] == entry.as_bytes() {
                let flags = le16(bytes, i + flag_at) | set_flags;
                bytes[i + flag_at..i + flag_at + 2].copy_from_slice(&flags.to_le_bytes());
                if let Some(m) = method {
                    bytes[i + method_at..i + method_at + 2].copy_from_slice(&m.to_le_bytes());
                }
                patched += 1;
            }
            i += 4;
        }
        assert_eq!(patched, 2, "expected one local and one central header for {entry}");
    }

    const SIMPLE_LDR: &str = "0 FILE main.ldr\n1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n";

    #[test]
    fn zip_import_skips_unreadable_non_matching_entries() {
        // An encrypted entry before model.ldr must not abort the import or sniffing.
        let mut enc = make_zip(&[("secret.bin", b"opaque data"), ("model.ldr", SIMPLE_LDR.as_bytes())]);
        patch_zip_entry(&mut enc, "secret.bin", 0x0001, None);
        let (model, fmt) = open_any_model_bytes(&enc, None).unwrap();
        assert_eq!(fmt, ModelFormat::StudioIo);
        assert_eq!(model.len(), 1);

        // Same for an entry using a compression method this build cannot decode (12 = bzip2).
        let mut odd = make_zip(&[
            ("thumbnail.png", b"not really a png"),
            ("model.ldr", SIMPLE_LDR.as_bytes()),
        ]);
        patch_zip_entry(&mut odd, "thumbnail.png", 0, Some(12));
        let (model, _) = open_any_model_bytes(&odd, Some("odd.io")).unwrap();
        assert_eq!(model.len(), 1);

        let mut lxf = make_zip(&[("junk.bin", b"x"), ("IMAGE100.LXFML", b"<LXFML></LXFML>")]);
        patch_zip_entry(&mut lxf, "junk.bin", 0x0001, None);
        assert_eq!(sniff_format(&lxf), ModelFormat::Lxf);
        assert!(open_any_model_bytes(&lxf, Some("a.lxf")).unwrap().0.is_empty());
    }

    #[test]
    fn zip_import_reports_password_protected_matched_entry() {
        let mut bytes = make_zip(&[("model.ldr", SIMPLE_LDR.as_bytes())]);
        patch_zip_entry(&mut bytes, "model.ldr", 0x0001, None);
        let err = open_any_model_bytes(&bytes, Some("locked.io")).unwrap_err();
        assert!(
            matches!(err, ImportError::PasswordProtected(ref name) if name == "model.ldr"),
            "{err}"
        );
        assert!(err.to_string().contains("password-protected"));
    }

    #[test]
    fn truncated_or_malformed_zip_is_an_error_not_a_panic() {
        let bytes = make_zip(&[("model.ldr", SIMPLE_LDR.as_bytes())]);
        for cut in [4, 10, bytes.len() / 2, bytes.len() - 1] {
            let truncated = &bytes[..cut];
            assert!(matches!(
                open_any_model_bytes(truncated, Some("cut.io")),
                Err(ImportError::Archive(_))
            ));
            assert!(open_any_model_bytes(truncated, Some("cut.lxf")).is_err());
            // Sniffing a broken zip must not panic either; it still picks a zip format.
            assert_eq!(sniff_format(truncated), ModelFormat::StudioIo);
        }
        let mut garbage = b"PK\x03\x04".to_vec();
        garbage.extend_from_slice(&[0xFF; 64]);
        assert!(open_any_model_bytes(&garbage, None).is_err());
        assert!(matches!(
            open_studio_io_bytes(b"not a zip", None),
            Err(ImportError::Archive(_))
        ));
    }

    #[test]
    fn zip_entry_over_limit_is_rejected() {
        let data = vec![b'0'; 4096];
        let bytes = make_zip(&[("model.ldr", data.as_slice())]);
        let err = read_zip_entry_limited(&bytes, |n| n == "model.ldr", 1024).unwrap_err();
        assert!(matches!(err, ImportError::EntryTooLarge(_)), "{err}");
        let ok = read_zip_entry_limited(&bytes, |n| n == "model.ldr", 4096).unwrap();
        assert_eq!(ok.map(|b| b.len()), Some(4096));
        assert!(
            read_zip_entry_limited(&bytes, |n| n == "other", 4096)
                .unwrap()
                .is_none()
        );
    }

    /// Synthetic `LDConfig.ldr` excerpt in LDraw's layout: a `LEGOID` comment before each colour.
    const LDCONFIG_SNIPPET: &str = "\
0 LDraw Colour Configuration File
0 // LDraw Solid Colours
0                              // LEGOID  26 - Black
0 !COLOUR Black                CODE   0   VALUE #1B2A34   EDGE #808080
0                              // LEGOID 140 - Earth Blue
0 !COLOUR Dark_Blue            CODE 272   VALUE #0A3463   EDGE #333333
0                              // LEGOID   1 / 426 - White

0 !COLOUR White                CODE  15   VALUE #FFFFFF   EDGE #808080
0                              // LEGOID 999 - Orphan comment
0 // a different comment breaks the pairing
0 !COLOUR Unpaired             CODE 500   VALUE #123456   EDGE #333333
0 !COLOUR No_Legoid            CODE 501   VALUE #654321   EDGE #333333
";

    #[test]
    fn ldd_color_map_reads_legoid_comments() {
        let map = LddColorMap::from_ldconfig_str(LDCONFIG_SNIPPET);
        assert_eq!(map.get(26), Some(ColorId(0)));
        assert_eq!(map.get(140), Some(ColorId(272)));
        assert_eq!(map.get(1), Some(ColorId(15)));
        assert_eq!(map.get(426), Some(ColorId(15)));
        assert_eq!(
            map.get(999),
            None,
            "a comment not directly before !COLOUR must not pair"
        );
        assert_eq!(map.len(), 4);
        assert!(LddColorMap::from_ldconfig_str("0 !COLOUR Black CODE 0 VALUE #000000 EDGE #333333\n").is_empty());
    }

    #[test]
    fn lxfml_import_uses_ldconfig_map_and_reports_unmapped_materials() {
        let lxfml = r#"<LXFML>
  <Part designID="3001" materials="140"><Bone transformation="1,0,0,0,1,0,0,0,1,0,0,0"/></Part>
  <Part designID="3001" materials="426"><Bone transformation="1,0,0,0,1,0,0,0,1,0.8,0,0"/></Part>
  <Part designID="3001" materials="21"><Bone transformation="1,0,0,0,1,0,0,0,1,1.6,0,0"/></Part>
  <Part designID="3001" materials="7777"><Bone transformation="1,0,0,0,1,0,0,0,1,2.4,0,0"/></Part>
</LXFML>"#;
        let map = LddColorMap::from_ldconfig_str(LDCONFIG_SNIPPET);
        let opts = ImportOptions {
            ldd_colors: Some(&map),
            ..ImportOptions::default()
        };
        let (model, fmt, report) = open_any_model_bytes_with(lxfml.as_bytes(), Some("a.lxfml"), &opts).unwrap();
        assert_eq!(fmt, ModelFormat::Lxfml);
        let colors: Vec<ColorId> = model.placements().iter().map(|p| p.color).collect();
        // 140 and 426 come from LDConfig; 21 is not in the snippet so the fallback table supplies it.
        assert_eq!(colors, [ColorId(272), ColorId(15), ColorId(4), ColorId::MAIN]);
        assert_eq!(report.unmapped_ldd_materials, [7777]);
        assert!(report.summary().contains("7777"), "{}", report.summary());
        assert!(report.summary().contains("experimental"), "{}", report.summary());
        assert_eq!(report.unresolved_parts, 0, "not counted without part_exists");

        // Without LDConfig the fallback table is used; 426 is not in it.
        let (_, _, report) =
            open_any_model_bytes_with(lxfml.as_bytes(), Some("a.lxfml"), &ImportOptions::default()).unwrap();
        assert_eq!(report.unmapped_ldd_materials, [426, 7777]);

        // An LDConfig without LEGOID comments is reported.
        let empty = LddColorMap::default();
        let opts = ImportOptions {
            ldd_colors: Some(&empty),
            ..ImportOptions::default()
        };
        let (_, _, report) = open_any_model_bytes_with(lxfml.as_bytes(), Some("a.lxfml"), &opts).unwrap();
        assert!(report.summary().contains("LEGOID"), "{}", report.summary());
    }

    #[test]
    fn lxfml_import_reports_unresolved_parts() {
        let lxfml = r#"<LXFML>
  <Part designID="3001" materials="21"><Bone transformation="1,0,0,0,1,0,0,0,1,0,0,0"/></Part>
  <Part designID="3001" materials="21"><Bone transformation="1,0,0,0,1,0,0,0,1,0.8,0,0"/></Part>
  <Part designID="99999" materials="21"><Bone transformation="1,0,0,0,1,0,0,0,1,1.6,0,0"/></Part>
  <Part designID="88888" materials="21"><Bone transformation="1,0,0,0,1,0,0,0,1,2.4,0,0"/></Part>
</LXFML>"#;
        let exists = |id: &str| id == "3001.dat";
        let opts = ImportOptions {
            part_exists: Some(&exists),
            ..ImportOptions::default()
        };
        let lxf = make_zip(&[("IMAGE100.LXFML", lxfml.as_bytes())]);
        let (model, _, report) = open_any_model_bytes_with(&lxf, Some("a.lxf"), &opts).unwrap();
        assert_eq!(model.len(), 4);
        assert_eq!(report.unresolved_parts, 2);
        assert!(report.summary().contains("2 of 3 distinct"), "{}", report.summary());

        let all = |_: &str| true;
        let opts = ImportOptions {
            part_exists: Some(&all),
            ..ImportOptions::default()
        };
        let (_, _, report) = open_any_model_bytes_with(&lxf, Some("a.lxf"), &opts).unwrap();
        assert_eq!(report.unresolved_parts, 0);
        assert_eq!(
            report.warnings.len(),
            1,
            "only the experimental note: {:?}",
            report.warnings
        );
    }

    #[test]
    fn studio_io_file_header_match_is_case_insensitive() {
        assert_eq!(strip_file_header("0 FILE a.dat"), Some("a.dat"));
        assert_eq!(strip_file_header("0 File a.dat"), Some("a.dat"));
        assert_eq!(strip_file_header("0  fIlE   my part.dat"), Some("my part.dat"));
        assert_eq!(strip_file_header("0 FILEa.dat"), None);
        assert_eq!(strip_file_header("0 NOFILE"), None);
        assert_eq!(strip_file_header("0 FILE"), None);
        assert_eq!(strip_file_header("1 FILE a.dat"), None);

        let model2 = "0 File Mixed.dat\n3 -1 0 0 0 10 0 0 0 10 0\n";
        let bytes = make_zip(&[("model2.ldr", model2.as_bytes())]);
        let custom = extract_studio_io_custom_parts(&bytes, &["mixed.dat".to_owned()]);
        assert!(custom.contains_key("mixed.dat"), "{:?}", custom.keys());
    }

    #[test]
    fn studio_io_custom_parts_prefer_model_ldr_and_warn_on_model2_colours() {
        // model.ldr embeds a.dat with LDraw colour 4; model2.ldr has a.dat (Studio colour 85) and
        // b.dat with an explicit colour, and c.dat with only inherited colours.
        let model_ldr = "0 FILE main.ldr\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 a.dat\n0 FILE a.dat\n3 4 0 0 0 10 0 0 0 10 0\n";
        let model2 = "0 FILE a.dat\n3 85 0 0 0 10 0 0 0 10 0\n0 FILE b.dat\n3 85 0 0 0 5 0 0 0 5 0\n0 FILE c.dat\n3 -1 0 0 0 5 0 0 0 5 0\n";
        let bytes = make_zip(&[("model.ldr", model_ldr.as_bytes()), ("model2.ldr", model2.as_bytes())]);
        let wanted = ["a.dat", "bl_b.dat", "c.dat"].map(str::to_owned);
        let (parts, warnings) = extract_studio_io_custom_parts_with_report(&bytes, &wanted);
        assert_eq!(parts.len(), 3);
        let a_tri = parts["a.dat"].files[0].lines.iter().find_map(|l| match l {
            Line::Triangle(t) => Some(t.color),
            _ => None,
        });
        assert_eq!(a_tri, Some(ColorId(4)), "a.dat must come from model.ldr");
        assert!(parts.contains_key("bl_b.dat"));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("bl_b.dat") && !warnings[0].contains("c.dat"),
            "{warnings:?}"
        );

        // No model2 colours to warn about when everything comes from model.ldr.
        let (_, warnings) = extract_studio_io_custom_parts_with_report(&bytes, &["a.dat".to_owned()]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    fn lxfml_with_transform(tf: &str) -> String {
        format!(r#"<LXFML><Part designID="3001" materials="21"><Bone transformation="{tf}"/></Part></LXFML>"#)
    }

    #[test]
    fn malformed_lxfml_transformations_are_errors() {
        for (tf, needle) in [
            ("1,0,0,0,1,0,0,0,1,0,0,abc", "bad float"),
            ("1,0,0,0,1,0,0,0,1,0,0", "11 values"),
            ("1,0,0,0,1,0,0,0,1,0,0,0,7", "more than 12"),
            ("", "0 values"),
            ("0,0,0,0,0,0,0,0,0,0,0,0", "invalid transform"),
            ("1,0,0,2,0,0,0,0,1,0,0,0", "invalid transform"),
            ("NaN,0,0,0,1,0,0,0,1,0,0,0", "invalid transform"),
            ("1,0,0,0,1,0,0,0,1,inf,0,0", "invalid transform"),
        ] {
            let xml = lxfml_with_transform(tf);
            match open_lxfml_bytes(xml.as_bytes(), None) {
                Err(ImportError::InvalidLxfml(msg)) => assert!(msg.contains(needle), "{tf:?}: {msg}"),
                other => panic!("{tf:?}: expected InvalidLxfml, got {other:?}"),
            }
        }
        // Empty list entries are skipped, so a trailing comma is tolerated.
        let ok = lxfml_with_transform("1,0,0,0,1,0,0,0,1,0,0,0,");
        assert_eq!(open_lxfml_bytes(ok.as_bytes(), None).unwrap().len(), 1);
    }

    #[test]
    fn malformed_lxfml_documents_do_not_panic() {
        assert!(matches!(
            open_lxfml_bytes(b"<Bricks></Bricks>", None),
            Err(ImportError::InvalidLxfml(_))
        ));
        // Truncated or odd markup is tolerated: parsing stops, nothing panics.
        for xml in [
            "<LXFML><Part designID=\"3001\" materials=\"21\"><Bone transformation=\"1,0,0",
            "<LXFML><!-- unterminated comment",
            "<LXFML><?pi unterminated",
            "<LXFML><Part designID='3001' materials='x,0:0,'><Bone/></Part></LXFML>",
            "<LXFML><Bone transformation=\"1,0,0,0,1,0,0,0,1,0,0,0\"/></LXFML>",
            "<LXFML><Part materials=\"21\"><Bone transformation=\"1,0,0,0,1,0,0,0,1,0,0,0\"/></Part></LXFML>",
        ] {
            let model = open_lxfml_bytes(xml.as_bytes(), None).unwrap();
            assert!(model.is_empty(), "{xml}");
        }
        // Only the first Bone of a Part is placed; a non-numeric material falls back to colour 16.
        let xml = r#"<LXFML><Part designID="3001" materials="x"><Bone transformation="1,0,0,0,1,0,0,0,1,0,0,0"/><Bone transformation="1,0,0,0,1,0,0,0,1,1,0,0"/></Part></LXFML>"#;
        let model = open_lxfml_bytes(xml.as_bytes(), None).unwrap();
        assert_eq!(model.len(), 1);
        assert_eq!(model.placements()[0].color, ColorId::MAIN);
    }

    #[test]
    fn sniff_format_cases() {
        assert_eq!(sniff_format(&make_zip(&[("model.ldr", b"0")])), ModelFormat::StudioIo);
        assert_eq!(sniff_format(&make_zip(&[("./MODEL.LDR", b"0")])), ModelFormat::StudioIo);
        assert_eq!(
            sniff_format(&make_zip(&[("IMAGE100.LXFML", b"<LXFML/>")])),
            ModelFormat::Lxf
        );
        assert_eq!(
            sniff_format(&make_zip(&[("x/scene.lxfml", b"<LXFML/>")])),
            ModelFormat::Lxf
        );
        // A zip with neither entry defaults to .io, whose importer then reports the missing entry.
        let other = make_zip(&[("readme.txt", b"hi")]);
        assert_eq!(sniff_format(&other), ModelFormat::StudioIo);
        assert!(matches!(
            open_any_model_bytes(&other, None),
            Err(ImportError::MissingEntry(_))
        ));

        assert_eq!(sniff_format(b"<?xml version=\"1.0\"?><LXFML/>"), ModelFormat::Lxfml);
        assert_eq!(sniff_format("\u{FEFF}  <LXFML>".as_bytes()), ModelFormat::Lxfml);
        assert_eq!(sniff_format(b"\n<lxfml>"), ModelFormat::Lxfml);
        assert_eq!(sniff_format(b"0 FILE main.ldr\n"), ModelFormat::Mpd);
        assert_eq!(sniff_format(b""), ModelFormat::Mpd);
        assert_eq!(sniff_format(b"PK"), ModelFormat::Mpd, "too short for a zip header");
        assert_eq!(sniff_format(&[0xFF, 0xFE, 0x00]), ModelFormat::Mpd);

        // A known extension wins over the content; an unknown one falls back to sniffing.
        assert_eq!(detect_model_format(b"<LXFML/>", Some("a.ldr")), ModelFormat::Ldr);
        assert_eq!(detect_model_format(b"<LXFML/>", Some("a.txt")), ModelFormat::Lxfml);
        assert_eq!(detect_model_format(b"<LXFML/>", Some("A.LXF")), ModelFormat::Lxf);
    }

    #[test]
    fn ldd_fallback_table_corrected_entries() {
        // Each pair was wrong in the earlier hand table; values match LDConfig.ldr LEGOID comments.
        for (material, code) in [
            (5, 19),
            (138, 28),
            (140, 272),
            (221, 5),
            (222, 29),
            (9, 13),
            (6, 17),
            (3, 18),
            (29, 74),
            (42, 43),
            (43, 33),
            (143, 41),
            (45, 9),
            (47, 38),
        ] {
            assert_eq!(
                ldd_material_fallback_color(material),
                Some(ColorId(code)),
                "LDD material {material}"
            );
            assert_eq!(ldd_material_to_ldraw_color(material), ColorId(code));
        }
        assert_eq!(ldd_material_fallback_color(123_456), None);
        assert_eq!(ldd_material_to_ldraw_color(123_456), ColorId::MAIN);
    }

    #[test]
    fn studio_io_import_flattens_embedded_model_ldr() {
        let ldr = "\u{FEFF}0 FILE main.io\n1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n1 16 20 0 0 1 0 0 0 1 0 0 0 1 sub.ldr\n0 FILE sub.ldr\n1 1 0 -24 0 1 0 0 0 1 0 0 0 1 3005.dat\n";
        let bytes = make_zip(&[("model.ldr", ldr.as_bytes()), (".info", b"{}")]);

        let (model, fmt) = open_any_model_bytes(&bytes, Some("demo.io")).unwrap();
        assert_eq!(fmt, ModelFormat::StudioIo);
        assert!(fmt.is_imported_read_only());
        assert_eq!(model.len(), 2);
        assert_eq!(model.placements()[0].part.as_str(), "3001.dat");
        assert_eq!(model.placements()[0].color, ColorId(4));
        assert_eq!(model.placements()[1].part.as_str(), "3005.dat");
        assert_eq!(model.placements()[1].color, ColorId(1));
        assert_eq!(
            Vec3::from(model.placements()[1].transform.translation),
            Vec3::new(20.0, -24.0, 0.0)
        );
    }

    #[test]
    fn lxf_and_lxfml_import_converts_cm_axes_and_materials() {
        let lxfml = r#"<?xml version="1.0" encoding="utf-8"?>
<LXFML versionMajor="5" versionMinor="0">
  <Bricks>
    <Brick designID="3001">
      <Part designID="3001" materials="21">
        <Bone transformation="1,0,0,0,1,0,0,0,1,0.8,0.96,-1.6" />
      </Part>
    </Brick>
    <Brick designID="3027">
      <Part designID="3027" materials="199:0">
        <Bone transformation="0,0,1,0,1,0,-1,0,0,0,0.32,0" />
      </Part>
    </Brick>
  </Bricks>
</LXFML>"#;

        let lxf_bytes = make_zip(&[("IMAGE100.LXFML", lxfml.as_bytes())]);
        let (model, fmt) = open_any_model_bytes(&lxf_bytes, Some("tower.lxf")).unwrap();
        assert_eq!(fmt, ModelFormat::Lxf);
        assert!(fmt.is_imported_read_only());
        assert_eq!(model.len(), 2);

        let p0 = &model.placements()[0];
        assert_eq!(p0.part.as_str(), "3001.dat");
        assert_eq!(p0.color, ColorId(4)); // LDD 21 Bright Red -> LDraw 4
        assert_eq!(Vec3::from(p0.transform.translation), Vec3::new(20.0, -24.0, 40.0));

        let p1 = &model.placements()[1];
        assert_eq!(p1.part.as_str(), "3027.dat");
        assert_eq!(p1.color, ColorId(72)); // LDD 199 Dark Stone Grey -> LDraw 72
        assert_eq!(Vec3::from(p1.transform.translation), Vec3::new(0.0, -8.0, 0.0));
        // 90° Y rotation converted via S * M * S: row0=(0,0,1), row1=(0,1,0), row2=(-1,0,0).
        let x_axis = Vec3::from(p1.transform.matrix3.x_axis);
        let z_axis = Vec3::from(p1.transform.matrix3.z_axis);
        assert!((x_axis - Vec3::new(0.0, 0.0, -1.0)).length() < 1e-5);
        assert!((z_axis - Vec3::new(1.0, 0.0, 0.0)).length() < 1e-5);

        // Plain .lxfml works identically.
        let (model2, fmt2) = open_any_model_bytes(lxfml.as_bytes(), Some("tower.lxfml")).unwrap();
        assert_eq!(fmt2, ModelFormat::Lxfml);
        assert_eq!(model2.len(), 2);
    }

    #[test]
    fn studio_io_extracts_embedded_custom_parts_and_normalises_negative_colors() {
        let model2 = "\u{FEFF}0 FILE main.io\n1 85 0 0 0 1 0 0 0 1 0 0 0 1 5850.dat\n0 FILE 5850.dat\n0 Arch\n3 -1 0 0 0 10 0 0 0 10 0\n2 -2 0 0 0 10 0 0\n0 FILE 24084.dat\n0 Flail\n3 -1 0 0 0 5 0 0 0 5 0\n";
        let bytes = make_zip(&[("model2.ldr", model2.as_bytes())]);

        let custom = extract_studio_io_custom_parts(&bytes, &["bl_5850.dat".to_owned(), "24084.dat".to_owned()]);
        assert_eq!(custom.len(), 2);
        let mesh = crate::flatten_document(
            custom.get("bl_5850.dat").unwrap(),
            ColorId(4),
            &crate::MemoryResolver::default(),
        )
        .unwrap();
        assert_eq!(mesh.triangles.len(), 1);
        assert_eq!(mesh.triangles[0].color, ColorId(4)); // -1 normalised to 16 -> inherited ColorId(4)
        assert_eq!(mesh.edges.len(), 1);
        assert_eq!(mesh.edges[0].color, ColorId::EDGE); // -1 normalised to 24
    }

    #[test]
    fn studio_io_custom_extraction_includes_nested_sub_files() {
        let model2 = "0 FILE main.io\n1 85 0 0 0 1 0 0 0 1 0 0 0 1 5850.dat\n\
                      0 FILE 5850.dat\n3 -1 0 0 0 10 0 0 0 10 0\n1 -1 0 0 0 1 0 0 0 1 0 0 0 1 s\\5850s01.dat\n\
                      0 FILE s/5850s01.dat\n1 -1 0 0 0 1 0 0 0 1 0 0 0 1 s/5850s02.dat\n\
                      0 FILE s/5850s02.dat\n3 -1 0 0 0 2 0 0 0 2 0\n\
                      0 FILE other.dat\n3 -1 0 0 0 1 0 0 0 1 0\n";
        let bytes = make_zip(&[("model2.ldr", model2.as_bytes())]);

        let custom = extract_studio_io_custom_parts(&bytes, &["bl_5850.dat".to_owned()]);
        let mut keys: Vec<&str> = custom.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["bl_5850.dat", "s/5850s01.dat", "s/5850s02.dat"]);
        let mesh = crate::flatten_part(
            "bl_5850.dat",
            ColorId(4),
            &crate::OverlayResolver {
                overlay: &custom,
                base: &crate::MemoryResolver::default(),
            },
        )
        .unwrap();
        assert_eq!(mesh.triangles.len(), 2);
    }

    #[test]
    fn studio_io_model_ldr_custom_part_brings_its_nested_blocks() {
        let model_ldr = "0 FILE main.ldr\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 combo.dat\n\
                         0 FILE combo.dat\n0 !LDRAW_ORG Unofficial_Part\n\
                         1 16 0 0 0 1 0 0 0 1 0 0 0 1 s\\combos01.dat\n\
                         0 FILE s\\combos01.dat\n0 !LDRAW_ORG Unofficial_Subpart\n\
                         1 16 0 0 0 1 0 0 0 1 0 0 0 1 s\\combos02.dat\n\
                         0 FILE s\\combos02.dat\n3 16 0 0 0 10 0 0 0 10 0\n\
                         0 FILE unrelated.dat\n3 16 0 0 0 1 0 0 0 1 0\n";
        let bytes = make_zip(&[("model.ldr", model_ldr.as_bytes())]);
        for wanted in ["combo.dat", "bl_combo.dat"] {
            let (parts, warnings) = extract_studio_io_custom_parts_with_report(&bytes, &[wanted.to_owned()]);
            assert!(warnings.is_empty(), "{warnings:?}");
            let mut keys: Vec<&str> = parts.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, [wanted, "s/combos01.dat", "s/combos02.dat"]);
            let mesh = crate::flatten_part(
                wanted,
                ColorId(4),
                &crate::OverlayResolver {
                    overlay: &parts,
                    base: &crate::MemoryResolver::default(),
                },
            )
            .unwrap();
            assert_eq!(mesh.triangles.len(), 1);
            assert!(mesh.warnings.is_empty(), "{:?}", mesh.warnings);
        }

        // The nested blocks are written back on save.
        let (model, _, parts) = crate::open_any_model_with_custom_parts(&bytes, Some("a.io"), |_| false).unwrap();
        let saved = crate::save_model_mpd_with_custom_parts(&model, "a.mpd", &parts).unwrap();
        assert!(saved.contains("0 FILE s/combos02.dat"), "{saved}");
    }
}
