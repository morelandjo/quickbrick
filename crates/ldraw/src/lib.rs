//! LDraw file format: parsing, writing, LDConfig colours, and parts library indexing.
//!
//! Layer 1. Depends only on `quickbrick-core`; it must not depend on `quickbrick-connect`.

pub mod ast;
pub mod color;
pub mod error;
pub mod library;
pub mod parser;
pub mod writer;

pub use ast::{
    BfcCommand, ColourFinish, ColourMeta, Document, EdgeColour, LdrFile, Line, LineSegment, Meta, OptionalLine, Quad,
    SubfileRef, Triangle, Winding,
};
pub use color::{color_table_from_document, parse_ldconfig_bytes, parse_ldconfig_str};
pub use error::{ParseError, ParseErrorKind};
pub use library::{LibraryError, LibrarySource, PartEntry, PartIndex, PartKind, locate_library};
pub use parser::{parse_bytes, parse_line, parse_str};
pub use writer::{write_document, write_document_to, write_file_lines, write_line};
