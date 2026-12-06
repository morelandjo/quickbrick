//! LDraw file format: parsing (and later writing) of `.ldr`, `.mpd` and `.dat` files.
//!
//! Layer 1. Depends only on `quickbrick-core`; it must not depend on `quickbrick-connect`.

pub mod ast;
pub mod error;
pub mod parser;

pub use ast::{
    BfcCommand, ColourFinish, ColourMeta, Document, EdgeColour, LdrFile, Line, LineSegment, Meta, OptionalLine, Quad,
    SubfileRef, Triangle, Winding,
};
pub use error::{ParseError, ParseErrorKind};
pub use parser::{parse_bytes, parse_line, parse_str};
