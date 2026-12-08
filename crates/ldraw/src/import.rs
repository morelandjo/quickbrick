//! Read-only importers for Stud.io (`.io`) and LDD (`.lxf`, `.lxfml`) model files.
//!
//! Specifications: `docs/formats/studio-io.md` and `docs/formats/lxf.md`.

use crate::ast::Document;
use crate::error::{ParseError, ParseErrorKind};
use crate::model_io::{open_model_bytes, validate_placement_transform};
use crate::parser::parse_str;
use quickbrick_core::{Affine3A, ColorId, Mat3A, Model, PartId, Vec3};
use std::collections::HashMap;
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
    let format = path_or_name
        .and_then(|name| ModelFormat::from_path(Path::new(name)))
        .unwrap_or_else(|| sniff_format(bytes));

    let model = match format {
        ModelFormat::Ldr | ModelFormat::Mpd => open_model_bytes(bytes, path_or_name)?,
        ModelFormat::StudioIo => open_studio_io_bytes(bytes, path_or_name)?,
        ModelFormat::Lxf => open_lxf_bytes(bytes, path_or_name)?,
        ModelFormat::Lxfml => open_lxfml_bytes(bytes, path_or_name)?,
    };
    Ok((model, format))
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
#[must_use]
pub fn extract_studio_io_custom_parts(bytes: &[u8], wanted_part_ids: &[String]) -> HashMap<String, Document> {
    let mut result = HashMap::new();
    if wanted_part_ids.is_empty() {
        return result;
    }

    // Map each candidate block name in `model2.ldr` -> list of original requested keys.
    let mut candidate_to_keys: HashMap<String, Vec<String>> = HashMap::new();
    for raw_id in wanted_part_ids {
        let norm = raw_id.trim().replace('\\', "/").to_ascii_lowercase();
        if norm.is_empty() {
            continue;
        }
        candidate_to_keys.entry(norm.clone()).or_default().push(norm.clone());
        if let Some(stripped) = norm.strip_prefix("bl_") {
            candidate_to_keys.entry(stripped.to_owned()).or_default().push(norm);
        }
    }
    if candidate_to_keys.is_empty() {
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

    let mut current_targets: Option<Vec<String>> = None;
    let mut current_buf = String::new();

    let flush = |targets: Option<Vec<String>>, buf: &mut String, out: &mut HashMap<String, Document>| {
        if let Some(keys) = targets
            && !buf.is_empty()
            && let Ok(doc) = parse_str(buf, keys.first().map(String::as_str))
        {
            for key in keys {
                out.entry(key).or_insert_with(|| doc.clone());
            }
        }
        buf.clear();
    };

    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("0 FILE ")
            .or_else(|| trimmed.strip_prefix("0 file "))
        {
            flush(current_targets.take(), &mut current_buf, &mut result);
            let block_key = rest.trim().replace('\\', "/").to_ascii_lowercase();
            current_targets = candidate_to_keys.get(&block_key).cloned();
            continue;
        }
        if trimmed.eq_ignore_ascii_case("0 NOFILE") {
            flush(current_targets.take(), &mut current_buf, &mut result);
            continue;
        }
        if current_targets.is_some() {
            normalise_model2_line(trimmed, &mut current_buf);
            current_buf.push('\n');
        }
    }
    flush(current_targets.take(), &mut current_buf, &mut result);

    result
}

/// Rewrite Studio `model2.ldr` geometry lines into standard LDraw:
/// - negative colour codes (`-1` main, `-2` edge) -> `16` / `24`
/// - trailing UV coordinates on type-3/type-4 faces (Studio appends 6 or 8 UV floats) -> trimmed
///   to standard 11-token triangles / 14-token quads.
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
pub fn open_lxf_bytes(bytes: &[u8], file: Option<&str>) -> Result<Model, ImportError> {
    let lxfml_bytes = read_zip_entry(bytes, |name| {
        let norm = name.trim_start_matches("./");
        norm.eq_ignore_ascii_case("IMAGE100.LXFML")
    })?;
    let lxfml_bytes = match lxfml_bytes {
        Some(data) => data,
        None => read_zip_entry(bytes, |name| name.to_ascii_lowercase().ends_with(".lxfml"))?
            .ok_or_else(|| ImportError::MissingEntry("IMAGE100.LXFML".to_owned()))?,
    };
    open_lxfml_bytes(&lxfml_bytes, file)
}

/// Open a plain LDD `.lxfml` XML document into a flattened [`Model`].
pub fn open_lxfml_bytes(bytes: &[u8], _file: Option<&str>) -> Result<Model, ImportError> {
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
                    let color = find_xml_attr(attrs, "materials")
                        .and_then(parse_primary_ldd_material)
                        .map_or(ColorId::MAIN, ldd_material_to_ldraw_color);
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
            model.insert(part_id.clone(), color, transform);
            *placed = true;
        }
    }

    Ok(model)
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

/// Map standard LDD material IDs to LDraw colour codes (`LDConfig.ldr`).
/// Unknown material IDs fall back to `ColorId::MAIN` (`16`).
#[must_use]
pub const fn ldd_material_to_ldraw_color(material: u32) -> ColorId {
    let code = match material {
        1 => 15,    // White
        2 => 7,     // Grey (Light Gray)
        3 => 14,    // Light Yellow -> Yellow
        4 => 12,    // Brick Red -> Light Red
        5 => 28,    // Brick Yellow -> Dark Tan
        6 => 2,     // Light Green -> Green
        9 => 12,    // Light Reddish Violet -> Pink/Light Red
        11 => 9,    // Pastel Blue -> Light Blue
        18 => 92,   // Nougat -> Flesh
        21 => 4,    // Bright Red -> Red
        22 => 26,   // Medium Reddish Violet -> Magenta
        23 => 1,    // Bright Blue -> Blue
        24 => 14,   // Bright Yellow -> Yellow
        25 => 6,    // Earth Orange -> Brown
        26 => 0,    // Black
        27 => 8,    // Dark Grey -> Dark Gray
        28 => 2,    // Dark Green -> Green
        29 => 10,   // Medium Green -> Bright Green
        37 => 10,   // Bright Green
        38 => 484,  // Dark Orange
        40 => 47,   // Transparent -> Trans-Clear
        41 => 36,   // Tr. Red
        42 => 33,   // Tr. Light Blue -> Trans-Light Blue
        43 => 41,   // Tr. Blue -> Trans-Medium Blue
        44 => 46,   // Tr. Yellow
        45 => 42,   // Tr. Fluore. Blue -> Trans-Neon Green / Light Blue
        47 => 57,   // Tr. Fluore. Reddish Orange -> Trans-Neon Orange
        48 => 34,   // Tr. Green
        49 => 42,   // Tr. Fluore. Green -> Trans-Neon Green
        102 => 73,  // Medium Blue
        106 => 25,  // Bright Orange -> Orange
        107 => 3,   // Bright Bluish Green -> Dark Turquoise
        111 => 40,  // Tr. Brown -> Trans-Black
        113 => 37,  // Tr. Medium Reddish Violet -> Trans-Dark Pink
        119 => 27,  // Br. Yellowish Green -> Lime
        124 => 26,  // Bright Reddish Violet -> Magenta
        126 => 52,  // Tr. Bright Bluish Violet -> Trans-Purple
        131 => 383, // Silver -> Chrome Silver
        135 => 379, // Sand Blue
        138 => 19,  // Sand Yellow -> Tan
        140 => 288, // Earth Green -> Dark Green
        141 => 288, // Earth Green -> Dark Green
        143 => 43,  // Tr. Fluore. Blue -> Trans-Very Lt Blue
        148 => 87,  // Metallic Dark Grey -> Metallic Dark Gray
        151 => 378, // Sand Green
        154 => 320, // New Dark Red -> Dark Red
        182 => 57,  // Tr. Bright Orange -> Trans-Orange
        191 => 191, // Flame Yellowish Orange -> Bright Light Orange
        192 => 70,  // Reddish Brown
        194 => 71,  // Medium Stone Grey -> Light Bluish Gray
        199 => 72,  // Dark Stone Grey -> Dark Bluish Gray
        208 => 151, // Light Stone Grey -> Very Light Bluish Gray
        212 => 212, // Light Royal Blue -> Bright Light Blue
        221 => 29,  // Bright Purple -> Bright Pink
        222 => 13,  // Light Purple -> Pink
        226 => 226, // Cool Yellow -> Bright Light Yellow
        268 => 85,  // Medium Lilac -> Dark Purple
        283 => 78,  // Light Nougat -> Light Flesh
        294 => 294, // Phosph. Green -> Glow In Dark Trans
        297 => 297, // Warm Gold -> Pearl Gold
        308 => 308, // Dark Brown
        309 => 383, // Silver Metallic -> Chrome Silver
        310 => 334, // Gold Metallic -> Chrome Gold
        311 => 35,  // Tr. Bright Green -> Trans-Bright Green
        312 => 84,  // Medium Nougat -> Medium Dark Flesh
        315 => 179, // Silver Metallic -> Flat Silver
        316 => 148, // Titanium Metallic -> Pearl Dark Gray
        321 => 321, // Dark Azur
        322 => 322, // Medium Azur
        323 => 323, // Aqua -> Light Aqua
        324 => 30,  // Medium Lavender
        325 => 31,  // Lavender
        326 => 326, // Spring Yellowish Green -> Yellowish Green
        329 => 47,  // Glow in Dark White -> White/Trans-Clear
        330 => 330, // Olive Green
        353 => 353, // Vibrant Coral -> Coral
        _ => 16,    // Fallback to ColorId::MAIN
    };
    ColorId(code)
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
}
