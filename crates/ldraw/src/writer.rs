//! LDraw writer for `.ldr`, `.mpd`, and `.dat` ASTs (issue #4).

use crate::ast::{BfcCommand, ColourFinish, ColourMeta, Document, EdgeColour, LdrFile, Line, Meta, Winding};
use quickbrick_core::ColorId;
use std::fmt::{self, Write};

/// Serialise a [`Document`] to an LDraw-formatted [`String`] using LF line endings.
///
/// For fallible serialisation that explicitly rejects non-finite (`NaN` / `±inf`) numbers, see
/// [`try_write_document`].
pub fn write_document(doc: &Document) -> String {
    let mut out = String::new();
    let _ = write_document_to(doc, &mut out);
    out
}

/// Serialise a [`Document`] to an LDraw-formatted [`String`], returning `Err(fmt::Error)` if any
/// coordinate or transform component is non-finite (`NaN` or `±inf`).
pub fn try_write_document(doc: &Document) -> Result<String, fmt::Error> {
    let mut out = String::new();
    write_document_to(doc, &mut out)?;
    Ok(out)
}

/// Write a [`Document`] to any [`fmt::Write`] sink.
pub fn write_document_to(doc: &Document, out: &mut impl Write) -> fmt::Result {
    if doc.is_mpd {
        for (idx, file) in doc.files.iter().enumerate() {
            if idx > 0 {
                writeln!(out)?;
            }
            let name = file.name.as_deref().unwrap_or("model.ldr");
            writeln!(out, "0 FILE {name}")?;
            write_file_lines(file, out)?;
            writeln!(out, "0 NOFILE")?;
        }
    } else if let Some(file) = doc.files.first() {
        write_file_lines(file, out)?;
    }
    Ok(())
}

/// Write all lines of a single [`LdrFile`] (without MPD `0 FILE` / `0 NOFILE` framing).
pub fn write_file_lines(file: &LdrFile, out: &mut impl Write) -> fmt::Result {
    for line in &file.lines {
        write_line(line, out)?;
        writeln!(out)?;
    }
    Ok(())
}

/// Write a single LDraw [`Line`] (without a trailing newline).
pub fn write_line(line: &Line, out: &mut impl Write) -> fmt::Result {
    match line {
        Line::Meta(meta) => write_meta(meta, out),
        Line::SubfileRef(r) => {
            write!(out, "1 ")?;
            write_color(r.color, out)?;
            for v in r.transform {
                write!(out, " ")?;
                write_f32(v, out)?;
            }
            write!(out, " {}", r.file)
        }
        Line::LineSegment(s) => {
            write!(out, "2 ")?;
            write_color(s.color, out)?;
            write_vec3(s.v1, out)?;
            write_vec3(s.v2, out)
        }
        Line::Triangle(t) => {
            write!(out, "3 ")?;
            write_color(t.color, out)?;
            write_vec3(t.v1, out)?;
            write_vec3(t.v2, out)?;
            write_vec3(t.v3, out)
        }
        Line::Quad(q) => {
            write!(out, "4 ")?;
            write_color(q.color, out)?;
            write_vec3(q.v1, out)?;
            write_vec3(q.v2, out)?;
            write_vec3(q.v3, out)?;
            write_vec3(q.v4, out)
        }
        Line::OptionalLine(o) => {
            write!(out, "5 ")?;
            write_color(o.color, out)?;
            write_vec3(o.v1, out)?;
            write_vec3(o.v2, out)?;
            write_vec3(o.c1, out)?;
            write_vec3(o.c2, out)
        }
    }
}

fn write_color(color: ColorId, out: &mut impl Write) -> fmt::Result {
    if let Some((r, g, b)) = color.to_direct_rgb() {
        write!(out, "0x2{r:02X}{g:02X}{b:02X}")
    } else {
        write!(out, "{}", color.0)
    }
}

fn write_f32(v: f32, out: &mut impl Write) -> fmt::Result {
    if !v.is_finite() {
        return Err(fmt::Error);
    }
    // Avoid emitting "-0".
    let clean = if v == 0.0 { 0.0 } else { v };
    write!(out, "{clean}")
}

fn write_vec3(v: [f32; 3], out: &mut impl Write) -> fmt::Result {
    for c in v {
        write!(out, " ")?;
        write_f32(c, out)?;
    }
    Ok(())
}

fn write_meta(meta: &Meta, out: &mut impl Write) -> fmt::Result {
    match meta {
        Meta::Name(s) => write!(out, "0 Name: {s}"),
        Meta::Author(s) => write!(out, "0 Author: {s}"),
        Meta::LDrawOrg(s) => write!(out, "0 !LDRAW_ORG {s}"),
        Meta::License(s) => write!(out, "0 !LICENSE {s}"),
        Meta::Category(s) => write!(out, "0 !CATEGORY {s}"),
        Meta::Keywords(kw) => write!(out, "0 !KEYWORDS {}", kw.join(", ")),
        Meta::Bfc(cmd) => write_bfc(*cmd, out),
        Meta::Colour(c) => write_colour_meta(c, out),
        Meta::Step => write!(out, "0 STEP"),
        Meta::Write(s) if s.is_empty() => write!(out, "0 WRITE"),
        Meta::Write(s) => write!(out, "0 WRITE {s}"),
        Meta::Print(s) if s.is_empty() => write!(out, "0 PRINT"),
        Meta::Print(s) => write!(out, "0 PRINT {s}"),
        Meta::Clear => write!(out, "0 CLEAR"),
        Meta::Pause => write!(out, "0 PAUSE"),
        Meta::Save => write!(out, "0 SAVE"),
        Meta::Comment(s) if s.is_empty() => write!(out, "0"),
        Meta::Comment(s) => write!(out, "0 {s}"),
    }
}

fn write_bfc(cmd: BfcCommand, out: &mut impl Write) -> fmt::Result {
    match cmd {
        BfcCommand::Certify(Winding::Ccw) => write!(out, "0 BFC CERTIFY CCW"),
        BfcCommand::Certify(Winding::Cw) => write!(out, "0 BFC CERTIFY CW"),
        BfcCommand::NoCertify => write!(out, "0 BFC NOCERTIFY"),
        BfcCommand::Clip(None) => write!(out, "0 BFC CLIP"),
        BfcCommand::Clip(Some(Winding::Ccw)) => write!(out, "0 BFC CLIP CCW"),
        BfcCommand::Clip(Some(Winding::Cw)) => write!(out, "0 BFC CLIP CW"),
        BfcCommand::NoClip => write!(out, "0 BFC NOCLIP"),
        BfcCommand::Winding(Winding::Ccw) => write!(out, "0 BFC CCW"),
        BfcCommand::Winding(Winding::Cw) => write!(out, "0 BFC CW"),
        BfcCommand::InvertNext => write!(out, "0 BFC INVERTNEXT"),
    }
}

fn write_colour_meta(c: &ColourMeta, out: &mut impl Write) -> fmt::Result {
    let [r, g, b] = c.value;
    write!(out, "0 !COLOUR {} CODE ", c.name)?;
    write_color(c.code, out)?;
    write!(out, " VALUE #{r:02X}{g:02X}{b:02X} EDGE ")?;
    match c.edge {
        EdgeColour::Rgb([er, eg, eb]) => write!(out, "#{er:02X}{eg:02X}{eb:02X}")?,
        EdgeColour::Code(code) => write_color(code, out)?,
    }
    if let Some(alpha) = c.alpha {
        write!(out, " ALPHA {alpha}")?;
    }
    if let Some(lum) = c.luminance {
        write!(out, " LUMINANCE {lum}")?;
    }
    // Unknown tokens go before the finish: `MATERIAL` swallows the rest of the line.
    for (key, value) in &c.extra {
        if value.is_empty() {
            write!(out, " {key}")?;
        } else {
            write!(out, " {key} {value}")?;
        }
    }
    if let Some(finish) = &c.finish {
        match finish {
            ColourFinish::Chrome => write!(out, " CHROME")?,
            ColourFinish::Pearlescent => write!(out, " PEARLESCENT")?,
            ColourFinish::Rubber => write!(out, " RUBBER")?,
            ColourFinish::MatteMetallic => write!(out, " MATTE_METALLIC")?,
            ColourFinish::Metal => write!(out, " METAL")?,
            ColourFinish::Material(rest) => write!(out, " MATERIAL {rest}")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::SubfileRef;

    #[test]
    fn empty_write_and_print_have_no_trailing_space() {
        let mut out = String::new();
        write_line(&Line::Meta(Meta::Write(String::new())), &mut out).unwrap();
        assert_eq!(out, "0 WRITE");

        out.clear();
        write_line(&Line::Meta(Meta::Print(String::new())), &mut out).unwrap();
        assert_eq!(out, "0 PRINT");
    }

    #[test]
    fn non_finite_transform_values_are_rejected() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let doc = Document {
                is_mpd: false,
                files: vec![LdrFile {
                    name: None,
                    lines: vec![Line::SubfileRef(SubfileRef {
                        color: ColorId(4),
                        transform: [bad, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                        file: "3001.dat".to_owned(),
                    })],
                }],
            };
            assert!(try_write_document(&doc).is_err());
        }
    }
}
