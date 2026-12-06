//! LDraw file format: parsing (and later writing) of `.ldr`, `.mpd` and `.dat` files.
//!
//! Layer 1. Depends only on `quickbrick-core`; it must not depend on `quickbrick-connect`.

use quickbrick_core::ColorId;
use thiserror::Error;

/// Errors from parsing an LDraw line.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("not a line type 1 (sub-file reference)")]
    NotSubfileRef,
    #[error("expected 14 fields, found {0}")]
    WrongFieldCount(usize),
    #[error("invalid number in field {field}: {value:?}")]
    BadNumber { field: usize, value: String },
}

/// An LDraw line type 1: a reference to a sub-file (usually a part) with color and transform.
#[derive(Debug, Clone, PartialEq)]
pub struct SubfileRef {
    pub color: ColorId,
    /// `[x, y, z, a, b, c, d, e, f, g, h, i]` in LDraw order.
    pub transform: [f32; 12],
    pub file: String,
}

/// Parse a single line-type-1 line, e.g. `1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat`.
pub fn parse_subfile_ref(line: &str) -> Result<SubfileRef, ParseError> {
    let mut it = line.split_whitespace();
    if it.next() != Some("1") {
        return Err(ParseError::NotSubfileRef);
    }
    // The file name may contain spaces, so everything after the 13 numeric fields is the name.
    let fields: Vec<&str> = it.collect();
    if fields.len() < 14 {
        return Err(ParseError::WrongFieldCount(fields.len() + 1));
    }
    let color = fields[0].parse::<u32>().map_err(|_| ParseError::BadNumber {
        field: 1,
        value: fields[0].to_string(),
    })?;
    let mut transform = [0.0f32; 12];
    for (i, slot) in transform.iter_mut().enumerate() {
        let raw = fields[i + 1];
        *slot = raw.parse::<f32>().map_err(|_| ParseError::BadNumber {
            field: i + 2,
            value: raw.to_string(),
        })?;
    }
    Ok(SubfileRef {
        color: ColorId(color),
        transform,
        file: fields[13..].join(" "),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_brick_reference() {
        let r = parse_subfile_ref("1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat").unwrap();
        assert_eq!(r.color, ColorId(4));
        assert_eq!(r.file, "3001.dat");
        assert_eq!(r.transform, [0., 0., 0., 1., 0., 0., 0., 1., 0., 0., 0., 1.]);
    }

    #[test]
    fn rejects_other_line_types_and_short_lines() {
        assert_eq!(parse_subfile_ref("0 comment"), Err(ParseError::NotSubfileRef));
        assert_eq!(parse_subfile_ref("1 4 0 0 0"), Err(ParseError::WrongFieldCount(5)));
    }
}
