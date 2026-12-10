//! LDraw parser supporting line types 0–5, standard META commands, and MPD `0 FILE` blocks.

use crate::ast::{
    BfcCommand, ColourFinish, ColourMeta, Document, EdgeColour, LdrFile, Line, LineSegment, Meta, OptionalLine, Quad,
    SubfileRef, Triangle, Winding,
};
use crate::error::{ParseError, ParseErrorKind};
use quickbrick_core::ColorId;

/// Parse an LDraw document from a UTF-8 string slice.
///
/// `file` is attached to any [`ParseError`] and used as the default file name for non-MPD files.
pub fn parse_str(input: &str, file: Option<&str>) -> Result<Document, ParseError> {
    parse_str_checked(input, file, |_, _, _| Ok(()))
}

/// Parse like [`parse_str`], running `check(block, line_no, line)` on every parsed line so callers
/// can reject lines that are syntactically valid but semantically unacceptable, with the error
/// carrying the source line number and MPD block.
pub(crate) fn parse_str_checked<F>(input: &str, file: Option<&str>, mut check: F) -> Result<Document, ParseError>
where
    F: FnMut(Option<&str>, usize, &Line) -> Result<(), ParseErrorKind>,
{
    let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);

    let mut files: Vec<LdrFile> = Vec::new();
    let mut is_mpd = false;
    let mut in_mpd_file = false;
    let mut current_lines: Vec<Line> = Vec::new();
    let mut current_name: Option<String> = file.map(str::to_owned);

    for (idx, raw_line) in split_ldraw_lines(input).enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Handle MPD framing directives (`0 FILE` and `0 NOFILE`) before general line parsing.
        if let Some(mpd_dir) = parse_mpd_directive(trimmed) {
            match mpd_dir {
                MpdDirective::File(name) => {
                    if is_mpd && in_mpd_file {
                        files.push(LdrFile {
                            name: current_name.take(),
                            lines: std::mem::take(&mut current_lines),
                        });
                    } else if !is_mpd {
                        // Discard any preamble before the first `0 FILE` per the MPD spec.
                        current_lines.clear();
                    }
                    is_mpd = true;
                    in_mpd_file = true;
                    current_name = Some(name);
                }
                MpdDirective::NoFile => {
                    if is_mpd && in_mpd_file {
                        files.push(LdrFile {
                            name: current_name.take(),
                            lines: std::mem::take(&mut current_lines),
                        });
                        in_mpd_file = false;
                    }
                }
            }
            continue;
        }

        // Ignore lines between `0 NOFILE` and the next `0 FILE`.
        if is_mpd && !in_mpd_file {
            continue;
        }

        let block = if is_mpd { current_name.as_deref() } else { None };

        if let Some(parsed) =
            parse_line(trimmed).map_err(|kind| ParseError::new(file, line_no, kind).with_block(block))?
        {
            check(block, line_no, &parsed).map_err(|kind| ParseError::new(file, line_no, kind).with_block(block))?;
            current_lines.push(parsed);
        }
    }

    if is_mpd {
        if in_mpd_file {
            files.push(LdrFile {
                name: current_name,
                lines: current_lines,
            });
        }
    } else {
        files.push(LdrFile {
            name: current_name,
            lines: current_lines,
        });
    }

    Ok(Document { files, is_mpd })
}

/// Parse an LDraw document from raw bytes, tolerating legacy non-UTF-8 bytes in comments/headers.
pub fn parse_bytes(input: &[u8], file: Option<&str>) -> Result<Document, ParseError> {
    let text = String::from_utf8_lossy(input);
    parse_str(&text, file)
}

/// Split text on `\r\n`, `\n`, or lone `\r` line endings.
fn split_ldraw_lines(input: &str) -> impl Iterator<Item = &str> {
    let mut rest = input;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        match rest.find(['\n', '\r']) {
            Some(pos) => {
                let line = &rest[..pos];
                let after = &rest[pos + 1..];
                if rest.as_bytes()[pos] == b'\r' && after.starts_with('\n') {
                    rest = &after[1..];
                } else {
                    rest = after;
                }
                Some(line)
            }
            None => {
                let line = rest;
                rest = "";
                Some(line)
            }
        }
    })
}

enum MpdDirective {
    File(String),
    NoFile,
}

fn parse_mpd_directive(trimmed: &str) -> Option<MpdDirective> {
    let rest = strip_line_type_zero(trimmed)?;
    let rest = rest.trim_start();
    if rest == "NOFILE" {
        return Some(MpdDirective::NoFile);
    }
    if let Some(name) = strip_keyword(rest, "FILE")
        && !name.is_empty()
    {
        return Some(MpdDirective::File(name.to_owned()));
    }
    None
}

/// Parse a single LDraw line. Returns `Ok(None)` for blank/whitespace-only lines.
pub fn parse_line(raw: &str) -> Result<Option<Line>, ParseErrorKind> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let first_tok = trimmed.split_whitespace().next().unwrap_or_default();
    match first_tok {
        "0" => {
            let rest = strip_line_type_zero(trimmed).unwrap_or_default();
            parse_meta(rest).map(|m| Some(Line::Meta(m)))
        }
        "1" => parse_subfile_ref(trimmed).map(|r| Some(Line::SubfileRef(r))),
        "2" => parse_line_segment(trimmed).map(|s| Some(Line::LineSegment(s))),
        "3" => parse_triangle(trimmed).map(|t| Some(Line::Triangle(t))),
        "4" => parse_quad(trimmed).map(|q| Some(Line::Quad(q))),
        "5" => parse_optional_line(trimmed).map(|o| Some(Line::OptionalLine(o))),
        other => Err(ParseErrorKind::UnknownLineType(other.to_owned())),
    }
}

fn strip_line_type_zero(trimmed: &str) -> Option<&str> {
    if trimmed == "0" {
        return Some("");
    }
    let after = trimmed.strip_prefix('0')?;
    if after.starts_with(char::is_whitespace) {
        Some(after.trim_start())
    } else {
        None
    }
}

fn parse_meta(rest: &str) -> Result<Meta, ParseErrorKind> {
    if rest.is_empty() {
        return Ok(Meta::Comment(String::new()));
    }
    if rest == "STEP" {
        return Ok(Meta::Step);
    }
    if rest == "CLEAR" {
        return Ok(Meta::Clear);
    }
    if rest == "PAUSE" {
        return Ok(Meta::Pause);
    }
    if rest == "SAVE" {
        return Ok(Meta::Save);
    }

    if let Some(val) = strip_keyword(rest, "Name:") {
        return Ok(Meta::Name(val.to_owned()));
    }
    if let Some(val) = strip_keyword(rest, "Author:") {
        return Ok(Meta::Author(val.to_owned()));
    }
    if let Some(val) = strip_keyword(rest, "!LDRAW_ORG") {
        return Ok(Meta::LDrawOrg(val.to_owned()));
    }
    if let Some(val) = strip_keyword(rest, "!LICENSE") {
        return Ok(Meta::License(val.to_owned()));
    }
    if let Some(val) = strip_keyword(rest, "!CATEGORY") {
        return Ok(Meta::Category(val.to_owned()));
    }
    if let Some(val) = strip_keyword(rest, "!KEYWORDS") {
        let keywords = val
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        return Ok(Meta::Keywords(keywords));
    }
    if let Some(val) = strip_keyword(rest, "BFC") {
        // Text after `BFC` that is not a valid BFC statement is an ordinary comment.
        return Ok(parse_bfc(val).map_or_else(|_| Meta::Comment(rest.to_owned()), Meta::Bfc));
    }
    if let Some(val) = strip_keyword(rest, "!COLOUR") {
        return parse_colour_meta(val).map(Meta::Colour);
    }
    if let Some(val) = strip_keyword(rest, "WRITE") {
        return Ok(Meta::Write(val.to_owned()));
    }
    if let Some(val) = strip_keyword(rest, "PRINT") {
        return Ok(Meta::Print(val.to_owned()));
    }

    Ok(Meta::Comment(rest.to_owned()))
}

/// Match a leading keyword (case-sensitive, per the spec) followed by whitespace (or end-of-line) and return the trimmed remainder.
fn strip_keyword<'a>(input: &'a str, kw: &str) -> Option<&'a str> {
    if input.len() < kw.len() {
        return None;
    }
    if !input.is_char_boundary(kw.len()) {
        return None;
    }
    let (head, tail) = input.split_at(kw.len());
    if head != kw {
        return None;
    }
    if tail.is_empty() {
        Some("")
    } else if tail.starts_with(char::is_whitespace) {
        Some(tail.trim())
    } else {
        None
    }
}

fn parse_bfc(val: &str) -> Result<BfcCommand, ParseErrorKind> {
    let tokens: Vec<&str> = val.split_whitespace().collect();
    let upper: Vec<String> = tokens.iter().map(|t| t.to_ascii_uppercase()).collect();
    let refs: Vec<&str> = upper.iter().map(String::as_str).collect();

    match refs.as_slice() {
        ["CERTIFY"] | ["CERTIFY", "CCW"] => Ok(BfcCommand::Certify(Winding::Ccw)),
        ["CERTIFY", "CW"] => Ok(BfcCommand::Certify(Winding::Cw)),
        ["NOCERTIFY"] => Ok(BfcCommand::NoCertify),
        ["CLIP"] => Ok(BfcCommand::Clip(None)),
        ["CLIP", "CCW"] | ["CCW", "CLIP"] => Ok(BfcCommand::Clip(Some(Winding::Ccw))),
        ["CLIP", "CW"] | ["CW", "CLIP"] => Ok(BfcCommand::Clip(Some(Winding::Cw))),
        ["NOCLIP"] => Ok(BfcCommand::NoClip),
        ["CCW"] => Ok(BfcCommand::Winding(Winding::Ccw)),
        ["CW"] => Ok(BfcCommand::Winding(Winding::Cw)),
        ["INVERTNEXT"] => Ok(BfcCommand::InvertNext),
        _ => Err(ParseErrorKind::BadBfc(val.to_owned())),
    }
}

fn parse_colour_meta(val: &str) -> Result<ColourMeta, ParseErrorKind> {
    let tokens: Vec<&str> = val.split_whitespace().collect();
    if tokens.is_empty() {
        return Err(ParseErrorKind::BadColourMeta("missing colour name".to_owned()));
    }

    let name = tokens[0].to_owned();
    let mut code: Option<ColorId> = None;
    let mut value: Option<[u8; 3]> = None;
    let mut edge: Option<EdgeColour> = None;
    let mut alpha: Option<u8> = None;
    let mut luminance: Option<u8> = None;
    let mut finish: Option<ColourFinish> = None;
    let mut extra: Vec<(String, String)> = Vec::new();

    let mut i = 1;
    while i < tokens.len() {
        let key = tokens[i].to_ascii_uppercase();
        match key.as_str() {
            "CODE" => {
                let raw = tokens
                    .get(i + 1)
                    .ok_or_else(|| ParseErrorKind::BadColourMeta("missing value after CODE".to_owned()))?;
                code = Some(
                    parse_color(raw).map_err(|_| ParseErrorKind::BadColourMeta(format!("invalid CODE: {raw:?}")))?,
                );
                i += 2;
            }
            "VALUE" => {
                let raw = tokens
                    .get(i + 1)
                    .ok_or_else(|| ParseErrorKind::BadColourMeta("missing value after VALUE".to_owned()))?;
                value = Some(
                    parse_hex_rgb(raw)
                        .ok_or_else(|| ParseErrorKind::BadColourMeta(format!("invalid VALUE hex: {raw:?}")))?,
                );
                i += 2;
            }
            "EDGE" => {
                let raw = tokens
                    .get(i + 1)
                    .ok_or_else(|| ParseErrorKind::BadColourMeta("missing value after EDGE".to_owned()))?;
                edge = Some(if let Some(rgb) = parse_hex_rgb(raw) {
                    EdgeColour::Rgb(rgb)
                } else {
                    let c = parse_color(raw)
                        .map_err(|_| ParseErrorKind::BadColourMeta(format!("invalid EDGE: {raw:?}")))?;
                    EdgeColour::Code(c)
                });
                i += 2;
            }
            "ALPHA" => {
                let raw = tokens
                    .get(i + 1)
                    .ok_or_else(|| ParseErrorKind::BadColourMeta("missing value after ALPHA".to_owned()))?;
                alpha = Some(
                    raw.parse::<u8>()
                        .map_err(|_| ParseErrorKind::BadColourMeta(format!("invalid ALPHA: {raw:?}")))?,
                );
                i += 2;
            }
            "LUMINANCE" => {
                let raw = tokens
                    .get(i + 1)
                    .ok_or_else(|| ParseErrorKind::BadColourMeta("missing value after LUMINANCE".to_owned()))?;
                luminance = Some(
                    raw.parse::<u8>()
                        .map_err(|_| ParseErrorKind::BadColourMeta(format!("invalid LUMINANCE: {raw:?}")))?,
                );
                i += 2;
            }
            "CHROME" => {
                finish = Some(ColourFinish::Chrome);
                i += 1;
            }
            "PEARLESCENT" => {
                finish = Some(ColourFinish::Pearlescent);
                i += 1;
            }
            "RUBBER" => {
                finish = Some(ColourFinish::Rubber);
                i += 1;
            }
            "MATTE_METALLIC" => {
                finish = Some(ColourFinish::MatteMetallic);
                i += 1;
            }
            "METAL" => {
                finish = Some(ColourFinish::Metal);
                i += 1;
            }
            "MATERIAL" => {
                let rest = tokens[i + 1..].join(" ");
                finish = Some(ColourFinish::Material(rest));
                break;
            }
            _ => {
                // Unknown key: keep it (with its value, when the next token is not itself a known keyword).
                let value = tokens
                    .get(i + 1)
                    .filter(|t| !is_colour_keyword(&t.to_ascii_uppercase()))
                    .copied();
                extra.push((tokens[i].to_owned(), value.unwrap_or_default().to_owned()));
                i += if value.is_some() { 2 } else { 1 };
            }
        }
    }

    Ok(ColourMeta {
        name,
        code: code.ok_or_else(|| ParseErrorKind::BadColourMeta("missing CODE".to_owned()))?,
        value: value.ok_or_else(|| ParseErrorKind::BadColourMeta("missing VALUE".to_owned()))?,
        edge: edge.ok_or_else(|| ParseErrorKind::BadColourMeta("missing EDGE".to_owned()))?,
        alpha,
        luminance,
        finish,
        extra,
    })
}

fn is_colour_keyword(upper: &str) -> bool {
    matches!(
        upper,
        "CODE"
            | "VALUE"
            | "EDGE"
            | "ALPHA"
            | "LUMINANCE"
            | "CHROME"
            | "PEARLESCENT"
            | "RUBBER"
            | "MATTE_METALLIC"
            | "METAL"
            | "MATERIAL"
    )
}

fn parse_hex_rgb(raw: &str) -> Option<[u8; 3]> {
    let hex = raw.strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some([r, g, b])
}

fn parse_color(raw: &str) -> Result<ColorId, ParseErrorKind> {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        let val = u32::from_str_radix(hex, 16).map_err(|_| ParseErrorKind::BadColor { value: raw.to_owned() })?;
        return Ok(ColorId(val));
    }
    let val = raw
        .parse::<u32>()
        .map_err(|_| ParseErrorKind::BadColor { value: raw.to_owned() })?;
    Ok(ColorId(val))
}

fn parse_f32_field(raw: &str, field: usize) -> Result<f32, ParseErrorKind> {
    let v = raw.parse::<f32>().map_err(|_| ParseErrorKind::BadNumber {
        field,
        value: raw.to_owned(),
    })?;
    if !v.is_finite() {
        return Err(ParseErrorKind::BadNumber {
            field,
            value: raw.to_owned(),
        });
    }
    Ok(v)
}

/// Split out the first `n` whitespace-delimited tokens and return `(tokens, remaining_slice)`.
fn split_leading_tokens(s: &str, n: usize) -> Option<(Vec<&str>, &str)> {
    let mut tokens = Vec::with_capacity(n);
    let mut rest = s;
    for _ in 0..n {
        rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        tokens.push(&rest[..end]);
        rest = &rest[end..];
    }
    Some((tokens, rest))
}

fn parse_subfile_ref(trimmed: &str) -> Result<SubfileRef, ParseErrorKind> {
    // 1 <color> x y z a b c d e f g h i <file>
    let Some((tokens, rest)) = split_leading_tokens(trimmed, 14) else {
        let found = trimmed.split_whitespace().count();
        return Err(ParseErrorKind::WrongFieldCount {
            line_type: 1,
            expected: 15,
            found,
        });
    };
    let file = rest.trim();
    if file.is_empty() {
        return Err(ParseErrorKind::WrongFieldCount {
            line_type: 1,
            expected: 15,
            found: 14,
        });
    }

    let color = parse_color(tokens[1])?;
    let mut transform = [0.0f32; 12];
    for (i, slot) in transform.iter_mut().enumerate() {
        *slot = parse_f32_field(tokens[i + 2], i + 2)?;
    }

    Ok(SubfileRef {
        color,
        transform,
        file: file.to_owned(),
    })
}

fn parse_fixed_floats<const N: usize>(trimmed: &str, line_type: u8) -> Result<(ColorId, [f32; N]), ParseErrorKind> {
    let expected = N + 2; // line_type + color + N floats
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() != expected {
        return Err(ParseErrorKind::WrongFieldCount {
            line_type,
            expected,
            found: tokens.len(),
        });
    }
    let color = parse_color(tokens[1])?;
    let mut floats = [0.0f32; N];
    for (i, slot) in floats.iter_mut().enumerate() {
        *slot = parse_f32_field(tokens[i + 2], i + 2)?;
    }
    Ok((color, floats))
}

fn parse_line_segment(trimmed: &str) -> Result<LineSegment, ParseErrorKind> {
    let (color, f) = parse_fixed_floats::<6>(trimmed, 2)?;
    Ok(LineSegment {
        color,
        v1: [f[0], f[1], f[2]],
        v2: [f[3], f[4], f[5]],
    })
}

fn parse_triangle(trimmed: &str) -> Result<Triangle, ParseErrorKind> {
    let (color, f) = parse_fixed_floats::<9>(trimmed, 3)?;
    Ok(Triangle {
        color,
        v1: [f[0], f[1], f[2]],
        v2: [f[3], f[4], f[5]],
        v3: [f[6], f[7], f[8]],
    })
}

fn parse_quad(trimmed: &str) -> Result<Quad, ParseErrorKind> {
    let (color, f) = parse_fixed_floats::<12>(trimmed, 4)?;
    Ok(Quad {
        color,
        v1: [f[0], f[1], f[2]],
        v2: [f[3], f[4], f[5]],
        v3: [f[6], f[7], f[8]],
        v4: [f[9], f[10], f[11]],
    })
}

fn parse_optional_line(trimmed: &str) -> Result<OptionalLine, ParseErrorKind> {
    let (color, f) = parse_fixed_floats::<12>(trimmed, 5)?;
    Ok(OptionalLine {
        color,
        v1: [f[0], f[1], f[2]],
        v2: [f[3], f[4], f[5]],
        c1: [f[6], f[7], f[8]],
        c2: [f[9], f[10], f[11]],
    })
}
