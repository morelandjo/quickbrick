//! QuickBrick native project archive (`.qbk`) reader and writer (RFC 0003).
//!
//! A `.qbk` file is a standard ZIP container with:
//! - `manifest.json`: schema identifier + version + entry paths
//! - `model.mpd`: standard LDraw MPD (including embedded custom parts)
//! - `render.json` (optional): versioned [`ModelRenderState`] (Render Camera, lighting, HDRI/floor
//!   texture references, and local point lights)

use crate::render_dialog::ModelRenderState;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{Cursor, Read, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const QBK_FORMAT_ID: &str = "quickbrick-qbk";
pub const QBK_SCHEMA_VERSION: u32 = 1;

const MANIFEST_ENTRY: &str = "manifest.json";
const MODEL_ENTRY: &str = "model.mpd";
const RENDER_ENTRY: &str = "render.json";

const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_RENDER_BYTES: u64 = 4 * 1024 * 1024;
const MAX_MODEL_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QbkManifest {
    pub format: String,
    pub version: u32,
    pub model: String,
    #[serde(default)]
    pub render: Option<String>,
}

/// Decoded contents of a `.qbk` project archive.
#[derive(Debug, Clone)]
pub struct QbkProject {
    pub mpd_bytes: Vec<u8>,
    pub render_state: Option<ModelRenderState>,
    /// Set when `render.json` is listed in the manifest but missing or unreadable. The model
    /// still opens with default render state (RFC 0003); callers show this as a warning.
    pub render_warning: Option<String>,
}

#[derive(Debug, Clone)]
pub enum QbkError {
    Io(String),
    Zip(String),
    Json(String),
    InvalidManifest(String),
    UnsupportedVersion(u32),
    InvalidEntryPath(String),
    EntryTooLarge { entry: String, limit: u64 },
}

impl fmt::Display for QbkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "I/O error: {msg}"),
            Self::Zip(msg) => write!(f, "invalid .qbk archive: {msg}"),
            Self::Json(msg) => write!(f, "invalid .qbk JSON: {msg}"),
            Self::InvalidManifest(msg) => write!(f, "invalid .qbk manifest: {msg}"),
            Self::UnsupportedVersion(v) => {
                write!(
                    f,
                    "unsupported .qbk version {v} (this build supports up to v{QBK_SCHEMA_VERSION})"
                )
            }
            Self::InvalidEntryPath(p) => write!(f, "unsafe .qbk archive entry path '{p}'"),
            Self::EntryTooLarge { entry, limit } => {
                write!(f, ".qbk entry '{entry}' exceeds maximum size ({limit} bytes)")
            }
        }
    }
}

impl std::error::Error for QbkError {}

/// True when `path` has a `.qbk` extension (case-insensitive).
#[must_use]
pub fn is_qbk_path(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("qbk"))
}

/// True when `path` ends with `.qbk`, or `bytes` is a ZIP archive containing `manifest.json`
/// with `"quickbrick-qbk"`.
#[must_use]
pub fn is_qbk_bytes(bytes: &[u8], path: &Path) -> bool {
    if is_qbk_path(path) {
        return true;
    }
    if !bytes.starts_with(b"PK\x03\x04") {
        return false;
    }
    let Ok(mut archive) = ZipArchive::new(Cursor::new(bytes)) else {
        return false;
    };
    let Ok(manifest_bytes) = read_entry_bounded(&mut archive, MANIFEST_ENTRY, MAX_MANIFEST_BYTES) else {
        return false;
    };
    serde_json::from_slice::<QbkManifest>(&manifest_bytes).is_ok_and(|m| m.format == QBK_FORMAT_ID)
}

/// Serialize `mpd_text` and optional `render_state` into a `.qbk` ZIP archive.
pub fn write_qbk_bytes(mpd_text: &str, render_state: Option<&ModelRenderState>) -> Result<Vec<u8>, QbkError> {
    let manifest = QbkManifest {
        format: QBK_FORMAT_ID.to_owned(),
        version: QBK_SCHEMA_VERSION,
        model: MODEL_ENTRY.to_owned(),
        render: render_state.map(|_| RENDER_ENTRY.to_owned()),
    };
    let manifest_json = serde_json::to_string_pretty(&manifest).map_err(|e| QbkError::Json(e.to_string()))?;

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        zip.start_file(MANIFEST_ENTRY, opts)
            .map_err(|e| QbkError::Zip(e.to_string()))?;
        zip.write_all(manifest_json.as_bytes())
            .map_err(|e| QbkError::Io(e.to_string()))?;

        zip.start_file(MODEL_ENTRY, opts)
            .map_err(|e| QbkError::Zip(e.to_string()))?;
        zip.write_all(mpd_text.as_bytes())
            .map_err(|e| QbkError::Io(e.to_string()))?;

        if let Some(state) = render_state {
            let render_json = serde_json::to_string_pretty(state).map_err(|e| QbkError::Json(e.to_string()))?;
            zip.start_file(RENDER_ENTRY, opts)
                .map_err(|e| QbkError::Zip(e.to_string()))?;
            zip.write_all(render_json.as_bytes())
                .map_err(|e| QbkError::Io(e.to_string()))?;
        }

        zip.finish().map_err(|e| QbkError::Zip(e.to_string()))?;
    }
    Ok(cursor.into_inner())
}

/// Read and validate a `.qbk` archive from raw bytes.
pub fn read_qbk_bytes(bytes: &[u8]) -> Result<QbkProject, QbkError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|e| QbkError::Zip(e.to_string()))?;

    let manifest_bytes = read_entry_bounded(&mut archive, MANIFEST_ENTRY, MAX_MANIFEST_BYTES)?;
    let manifest: QbkManifest = serde_json::from_slice(&manifest_bytes).map_err(|e| QbkError::Json(e.to_string()))?;

    if manifest.format != QBK_FORMAT_ID {
        return Err(QbkError::InvalidManifest(format!(
            "unexpected format '{}' (expected '{QBK_FORMAT_ID}')",
            manifest.format
        )));
    }
    if manifest.version == 0 || manifest.version > QBK_SCHEMA_VERSION {
        return Err(QbkError::UnsupportedVersion(manifest.version));
    }

    validate_entry_name(&manifest.model)?;
    let mpd_bytes = read_entry_bounded(&mut archive, &manifest.model, MAX_MODEL_BYTES)?;

    // Render state is optional: a missing or corrupt `render.json` loses only lighting and
    // camera, so the model still opens and the problem is reported as a warning.
    let render_result = manifest.render.as_deref().map(|render_entry| {
        validate_entry_name(render_entry)?;
        let render_bytes = read_entry_bounded(&mut archive, render_entry, MAX_RENDER_BYTES)?;
        serde_json::from_slice::<ModelRenderState>(&render_bytes).map_err(|e| QbkError::Json(e.to_string()))
    });
    let (render_state, render_warning) = match render_result {
        None => (None, None),
        Some(Ok(state)) => (Some(state), None),
        Some(Err(err)) => (
            None,
            Some(format!("render settings could not be read ({err}); using defaults")),
        ),
    };

    Ok(QbkProject {
        mpd_bytes,
        render_state,
        render_warning,
    })
}

fn validate_entry_name(name: &str) -> Result<(), QbkError> {
    if name.is_empty()
        || name.starts_with('/')
        || name.contains('\\')
        || name.split('/').any(|seg| seg == ".." || seg.is_empty())
    {
        return Err(QbkError::InvalidEntryPath(name.to_owned()));
    }
    Ok(())
}

fn read_entry_bounded(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    name: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, QbkError> {
    let file = archive.by_name(name).map_err(|e| QbkError::Zip(e.to_string()))?;
    if file.size() > max_bytes {
        return Err(QbkError::EntryTooLarge {
            entry: name.to_owned(),
            limit: max_bytes,
        });
    }
    let mut out = Vec::with_capacity(file.size().min(1024 * 1024) as usize);
    let mut limited = file.take(max_bytes.saturating_add(1));
    limited.read_to_end(&mut out).map_err(|e| QbkError::Io(e.to_string()))?;
    if out.len() as u64 > max_bytes {
        return Err(QbkError::EntryTooLarge {
            entry: name.to_owned(),
            limit: max_bytes,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::RenderPreferences;
    use crate::render_dialog::{SavedCamera, ScenePointLight};
    use quickbrick_core::Model;
    use quickbrick_ldraw::{CustomParts, open_any_model_bytes, save_model_mpd_with_custom_parts};
    use std::path::PathBuf;

    #[test]
    fn qbk_round_trips_model_camera_and_point_lights() {
        let mpd = save_model_mpd_with_custom_parts(&Model::new(), "tower.mpd", &CustomParts::default()).unwrap();
        let state = ModelRenderState {
            version: 1,
            camera: SavedCamera {
                target: [10.0, -50.0, 20.0],
                distance: 350.0,
                yaw: 0.75,
                pitch: 0.35,
                ortho: false,
                fov_y_radians: 45.0_f32.to_radians(),
                ortho_half_height: 120.0,
                near: 1.0,
                far: 20_000.0,
            },
            settings: RenderPreferences {
                studio: "dark".to_owned(),
                shadow_contrast: 0.3,
                floor_texture_path: Some(PathBuf::from("/tmp/stone.jpg")),
                floor_tile_ldu: 180.0,
                ..RenderPreferences::default()
            },
            point_lights: vec![ScenePointLight {
                name: "Torch 1".to_owned(),
                position: [-20.0, -90.0, 15.0],
                color: [255, 168, 72],
                intensity: 12.0,
                radius: 6.0,
            }],
        };

        let archive_bytes = write_qbk_bytes(&mpd, Some(&state)).unwrap();
        assert!(is_qbk_bytes(&archive_bytes, Path::new("tower.qbk")));
        assert!(is_qbk_bytes(&archive_bytes, Path::new("renamed.bin")));

        let loaded = read_qbk_bytes(&archive_bytes).unwrap();
        assert_eq!(loaded.render_state.as_ref(), Some(&state));
        let (_model, _fmt) = open_any_model_bytes(&loaded.mpd_bytes, Some("model.mpd")).unwrap();
    }

    #[test]
    fn qbk_with_corrupt_or_missing_render_json_still_opens_the_model() {
        let mpd = save_model_mpd_with_custom_parts(&Model::new(), "model.mpd", &CustomParts::default()).unwrap();
        let build = |render: Option<&[u8]>| {
            let mut cursor = Cursor::new(Vec::new());
            {
                let mut zip = ZipWriter::new(&mut cursor);
                let opts = SimpleFileOptions::default();
                zip.start_file(MANIFEST_ENTRY, opts).unwrap();
                zip.write_all(br#"{"format":"quickbrick-qbk","version":1,"model":"model.mpd","render":"render.json"}"#)
                    .unwrap();
                zip.start_file(MODEL_ENTRY, opts).unwrap();
                zip.write_all(mpd.as_bytes()).unwrap();
                if let Some(bytes) = render {
                    zip.start_file(RENDER_ENTRY, opts).unwrap();
                    zip.write_all(bytes).unwrap();
                }
                zip.finish().unwrap();
            }
            cursor.into_inner()
        };
        for archive in [build(Some(b"{ not json")), build(None)] {
            let project = read_qbk_bytes(&archive).unwrap();
            assert!(project.render_state.is_none());
            assert!(project.render_warning.is_some());
            assert_eq!(project.mpd_bytes, mpd.as_bytes());
        }
    }

    #[test]
    fn qbk_rejects_path_traversal_and_future_versions() {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default();
            zip.start_file(MANIFEST_ENTRY, opts).unwrap();
            zip.write_all(br#"{"format":"quickbrick-qbk","version":1,"model":"../evil.mpd"}"#)
                .unwrap();
            zip.finish().unwrap();
        }
        assert!(matches!(
            read_qbk_bytes(&cursor.into_inner()),
            Err(QbkError::InvalidEntryPath(_))
        ));

        let mut cursor2 = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut cursor2);
            let opts = SimpleFileOptions::default();
            zip.start_file(MANIFEST_ENTRY, opts).unwrap();
            zip.write_all(br#"{"format":"quickbrick-qbk","version":99,"model":"model.mpd"}"#)
                .unwrap();
            zip.finish().unwrap();
        }
        assert!(matches!(
            read_qbk_bytes(&cursor2.into_inner()),
            Err(QbkError::UnsupportedVersion(99))
        ));
    }
}
