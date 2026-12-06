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
        match &self.file {
            Some(file) => write!(f, "{file}:{}", self.line)?,
            None => write!(f, "line {}", self.line)?,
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
