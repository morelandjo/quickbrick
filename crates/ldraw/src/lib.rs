//! LDraw file format: parsing, writing, LDConfig colours, flattening, model I/O, and library management.
//!
//! Layer 1. Depends only on `quickbrick-core`; it must not depend on `quickbrick-connect`.

pub mod ast;
pub mod cache;
pub mod color;
pub mod color_catalog;
pub mod download;
pub mod error;
pub mod flatten;
pub mod library;
pub mod model_io;
pub mod parser;
pub mod search;
pub mod writer;

pub use ast::{
    BfcCommand, ColourFinish, ColourMeta, Document, EdgeColour, LdrFile, Line, LineSegment, Meta, OptionalLine, Quad,
    SubfileRef, Triangle, Winding,
};
pub use cache::{BakeStats, BakedMeshCache, default_mesh_cache_dir};
pub use color::{color_table_from_document, parse_ldconfig_bytes, parse_ldconfig_str};
pub use color_catalog::{
    PartColorCatalog, REBRICKABLE_COLORS_CSV_GZ_URL, REBRICKABLE_ELEMENTS_CSV_GZ_URL, default_color_catalog_path,
    download_rebrickable_catalog,
};
pub use download::{
    DownloadError, DownloadProgress, DownloadResult, LDCAD_SHADOW_ZIP_URL, LDRAW_COMPLETE_ZIP_URL,
    download_ldraw_library, download_shadow_library, download_zip_resumable, download_zip_resumable_cancellable,
    use_existing_library,
};
pub use error::{ParseError, ParseErrorKind};
pub use flatten::{
    FlattenWarning, FlattenedEdge, FlattenedMesh, FlattenedOptionalLine, FlattenedTriangle, MemoryResolver,
    PartResolver, StudDetail, SubfileVisit, flatten_document, flatten_part, flatten_part_with_lod,
    line_color_for_placement,
};
pub use library::{
    LibraryError, LibrarySource, PartEntry, PartIndex, PartKind, SHADOW_ZIP_NAME, ShadowLibrary,
    default_user_library_dir, default_user_library_path, locate_library, locate_shadow_library,
};
pub use model_io::{open_model_bytes, open_model_document, open_model_str, save_model_document, save_model_mpd};
pub use parser::{parse_bytes, parse_line, parse_str};
pub use search::{CategoryCount, PartSearchIndex};
pub use writer::{write_document, write_document_to, write_file_lines, write_line};
