//! Parse errors carrying source file and 1-based line number.

use std::fmt;
use thiserror::Error;

/// Specific reason an LDraw line failed to parse.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ParseErrorKind {
    #[error("unknown line type: {0:?}")]
    UnknownLineType(String),
    #[error("line type {line_type} expects {expected} fields, found {found}")]
    WrongFieldCount {
        line_type: u8,
        expected: usize,
        found: usize,
    },
    #[error("invalid color code: {value:?}")]
    BadColor { value: String },
    #[error("invalid number in field {field}: {value:?}")]
    BadNumber { field: usize, value: String },
    #[error("invalid BFC directive: {0:?}")]
    BadBfc(String),
    #[error("invalid !COLOUR meta: {0}")]
    BadColourMeta(String),
    #[error("placement of {file:?} has a non-finite (NaN or infinite) transform value")]
    NonFiniteTransform { file: String },
    #[error("placement of {file:?} has a singular (zero or near-zero determinant) transform matrix")]
    SingularTransform { file: String },
    #[error(
        "placement of {file:?} scales an axis by about {scale}, beyond the allowed maximum of {}",
        crate::model_io::MAX_PLACEMENT_SCALE
    )]
    TransformScaleTooLarge { file: String, scale: u32 },
    #[error("model has more placements than the placement ID space allows")]
    PlacementIdsExhausted,
}

/// An LDraw parse error with optional file name and 1-based line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Outer source name (for an MPD, the name of the whole file).
    pub file: Option<String>,
    /// 1-based line number, absolute within the outer source.
    pub line: usize,
    /// Name of the MPD `0 FILE` block containing the line, if the source is an MPD.
    pub block: Option<String>,
    pub kind: ParseErrorKind,
}

impl ParseError {
    pub fn new(file: Option<&str>, line: usize, kind: ParseErrorKind) -> Self {
        Self {
            file: file.map(str::to_owned),
            line,
            block: None,
            kind,
        }
    }

    /// Attach the name of the MPD block in which the error occurred.
    #[must_use]
    pub fn with_block(mut self, block: Option<&str>) -> Self {
        self.block = block.map(str::to_owned);
        self
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Line 0 means the error is not tied to a single source line (for example a transform
        // that only becomes invalid once submodel transforms are composed).
        match (&self.file, self.line) {
            (Some(file), 0) => write!(f, "{file}")?,
            (Some(file), line) => write!(f, "{file}:{line}")?,
            (None, 0) => write!(f, "model")?,
            (None, line) => write!(f, "line {line}")?,
        }
        if let Some(block) = &self.block {
            write!(f, " (in block {block})")?;
        }
        write!(f, ": {}", self.kind)
    }
}

impl std::error::Error for ParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.kind)
    }
}
