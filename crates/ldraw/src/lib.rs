//! LDraw file format: parsing, writing, LDConfig colours, flattening, model I/O, and library management.
//!
//! Layer 1. Depends only on `quickbrick-core`; it must not depend on `quickbrick-connect`.

pub mod ast;
pub mod cache;
pub mod color;
pub mod color_catalog;
pub mod custom_parts;
pub mod download;
pub mod error;
pub mod flatten;
pub mod import;
pub mod library;
pub mod model_io;
pub mod parser;
pub mod search;
pub mod writer;

pub use ast::{
    BfcCommand, ColourFinish, ColourMeta, Document, EdgeColour, LdrFile, Line, LineSegment, Meta, OptionalLine, Quad,
    SubfileRef, Triangle, Winding, normalise_part_key,
};
pub use cache::{BakeStats, BakedMeshCache, default_mesh_cache_dir};
pub use color::{color_table_from_document, parse_ldconfig_bytes, parse_ldconfig_str};
pub use color_catalog::{
    PartColorCatalog, REBRICKABLE_COLORS_CSV_GZ_URL, REBRICKABLE_ELEMENTS_CSV_GZ_URL, default_color_catalog_path,
    download_rebrickable_catalog,
};
pub use custom_parts::{
    CustomParts, collect_custom_parts, collect_custom_parts_with_report, open_any_model_with_custom_parts,
};
pub use download::{
    DownloadError, DownloadProgress, DownloadResult, LDCAD_SHADOW_ZIP_URL, LDRAW_COMPLETE_ZIP_URL,
    LDRAW_UNOFFICIAL_ZIP_URL, download_ldraw_library, download_shadow_library, download_zip_resumable,
    download_zip_resumable_cancellable, use_existing_library,
};
pub use error::{ParseError, ParseErrorKind};
pub use flatten::{
    FlattenWarning, FlattenedEdge, FlattenedMesh, FlattenedOptionalLine, FlattenedTriangle, MemoryResolver,
    OverlayResolver, PartResolver, StudDetail, SubfileVisit, flatten_document, flatten_part, flatten_part_with_lod,
    line_color_for_placement,
};
pub use import::{
    ImportError, ImportOptions, ImportReport, LddColorMap, ModelFormat, detect_model_format,
    extract_studio_io_custom_parts, extract_studio_io_custom_parts_with_report, ldd_material_fallback_color,
    ldd_material_to_ldraw_color, open_any_model_bytes, open_any_model_bytes_with, open_lxf_bytes, open_lxfml_bytes,
    open_studio_io_bytes,
};
pub use library::{
    DuplicatePart, LibraryError, LibrarySource, PartEntry, PartIndex, PartKind, SHADOW_ZIP_NAME, ShadowLibrary,
    default_custom_parts_dir, default_unofficial_library_path, default_user_library_dir, default_user_library_path,
    locate_library, locate_shadow_library,
};
pub use model_io::{
    SaveModelError, custom_part_closure, extract_mpd_custom_parts, open_model_bytes, open_model_document,
    open_model_str, save_model_document, save_model_document_with_custom_parts, save_model_mpd,
    save_model_mpd_with_custom_parts,
};
pub use parser::{parse_bytes, parse_line, parse_str};
pub use search::{CategoryCount, PartSearchIndex};
pub use writer::{try_write_document, write_document_to, write_file_lines, write_line};
