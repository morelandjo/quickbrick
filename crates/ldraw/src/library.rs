//! LDraw library locator and in-place part index for `complete.zip` or an unpacked folder (issue #6),
//! plus a locator for the LDCad Shadow Library, whose `parts/` and `p/` tree mirrors LDraw (D5).

use crate::ast::Document;
use crate::color::parse_ldconfig_bytes;
use crate::error::ParseError;
use crate::parser::parse_bytes;
use quickbrick_core::{ColorTable, PartId};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use thiserror::Error;

/// Errors when locating, indexing, or reading from an LDraw parts library.
#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ZIP archive error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("LDraw parse error: {0}")]
    Parse(#[from] ParseError),
    #[error("library entry not found: {0}")]
    NotFound(String),
    /// A sub-file reference chain loops back on itself (for example `a.ldr` referencing `a.ldr`).
    #[error("sub-file reference cycle: {}", .0.join(" -> "))]
    ReferenceCycle(Vec<String>),
    /// Sub-file nesting exceeded the flattening depth limit.
    #[error("sub-file nesting deeper than {limit} levels at {name}")]
    NestingTooDeep { name: String, limit: usize },
    #[error("not a valid LDraw library zip or folder: {}", .0.display())]
    InvalidSource(PathBuf),
}

/// Where the LDraw parts library lives on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibrarySource {
    /// An official `complete.zip` archive, read in place without extracting.
    Zip(PathBuf),
    /// An unpacked LDraw directory (containing `parts/`, `p/`, and `LDConfig.ldr`).
    Folder(PathBuf),
}

impl LibrarySource {
    /// Classify a path as a [`LibrarySource::Zip`] or [`LibrarySource::Folder`].
    pub fn from_path(path: &Path) -> Result<Self, LibraryError> {
        if path.is_file() {
            let is_zip = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("zip"));
            if is_zip {
                return Ok(Self::Zip(path.to_path_buf()));
            }
        } else if path.is_dir() {
            let has_parts = path.join("parts").is_dir() || path.join("PARTS").is_dir();
            if has_parts {
                return Ok(Self::Folder(path.to_path_buf()));
            }
        }
        Err(LibraryError::InvalidSource(path.to_path_buf()))
    }

    pub fn path(&self) -> &Path {
        match self {
            Self::Zip(p) | Self::Folder(p) => p,
        }
    }
}

/// Platform rules used to pick the per-user data directory.
// Outside tests only the host platform's variant is constructed.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataDirPlatform {
    /// Linux and other Unix: XDG Base Directory rules.
    Xdg,
    MacOs,
    Windows,
}

#[cfg(target_os = "macos")]
const CURRENT_PLATFORM: DataDirPlatform = DataDirPlatform::MacOs;
#[cfg(target_os = "windows")]
const CURRENT_PLATFORM: DataDirPlatform = DataDirPlatform::Windows;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const CURRENT_PLATFORM: DataDirPlatform = DataDirPlatform::Xdg;

/// Environment values that decide the default library directory.
#[derive(Debug, Clone, Copy, Default)]
struct DataDirEnv<'a> {
    xdg_data_home: Option<&'a OsStr>,
    home: Option<&'a OsStr>,
    local_app_data: Option<&'a OsStr>,
    user_profile: Option<&'a OsStr>,
}

/// An environment value as a path, if it is set, non-empty and absolute. Relative values are
/// ignored (the XDG Base Directory spec requires this for `XDG_DATA_HOME`; the same rule is
/// applied to the other variables so a relative value never resolves against the working dir).
fn absolute_env_path(value: Option<&OsStr>) -> Option<PathBuf> {
    let path = PathBuf::from(value.filter(|v| !v.is_empty())?);
    path.is_absolute().then_some(path)
}

/// Pure form of [`default_user_library_dir`]: picks the directory from explicit env values.
fn default_user_library_dir_from(platform: DataDirPlatform, env: &DataDirEnv<'_>) -> Option<PathBuf> {
    let data_dir = match platform {
        DataDirPlatform::Xdg => absolute_env_path(env.xdg_data_home)
            .or_else(|| absolute_env_path(env.home).map(|home| home.join(".local").join("share"))),
        DataDirPlatform::MacOs => {
            absolute_env_path(env.home).map(|home| home.join("Library").join("Application Support"))
        }
        DataDirPlatform::Windows => absolute_env_path(env.local_app_data)
            .or_else(|| absolute_env_path(env.user_profile).map(|profile| profile.join("AppData").join("Local"))),
    }?;
    Some(data_dir.join("quickbrick").join("ldraw"))
}

/// Default per-user directory for QuickBrick's downloaded LDraw library.
///
/// - Linux/Unix: `$XDG_DATA_HOME/quickbrick/ldraw` or `$HOME/.local/share/quickbrick/ldraw`
/// - macOS: `$HOME/Library/Application Support/quickbrick/ldraw`
/// - Windows: `%LOCALAPPDATA%\quickbrick\ldraw` or `%USERPROFILE%\AppData\Local\quickbrick\ldraw`
///
/// Empty or relative environment values are ignored.
pub fn default_user_library_dir() -> Option<PathBuf> {
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    let local_app_data = std::env::var_os("LOCALAPPDATA");
    let user_profile = std::env::var_os("USERPROFILE");
    let env = DataDirEnv {
        xdg_data_home: xdg_data_home.as_deref(),
        home: home.as_deref(),
        local_app_data: local_app_data.as_deref(),
        user_profile: user_profile.as_deref(),
    };
    default_user_library_dir_from(CURRENT_PLATFORM, &env)
}

/// Default per-user destination path for QuickBrick's downloaded `complete.zip`.
pub fn default_user_library_path() -> Option<PathBuf> {
    default_user_library_dir().map(|dir| dir.join("complete.zip"))
}

/// Default per-user path for the optional LDraw Unofficial Parts archive (`ldrawunf.zip`).
pub fn default_unofficial_library_path() -> Option<PathBuf> {
    default_user_library_dir().map(|dir| dir.join("ldrawunf.zip"))
}

/// Default per-user directory for standalone custom `.dat` parts (`<data dir>/quickbrick/custom-parts`).
pub fn default_custom_parts_dir() -> Option<PathBuf> {
    Some(default_user_library_dir()?.parent()?.join("custom-parts"))
}

/// Locate an LDraw library from an explicit path, environment variables, or standard OS locations.
pub fn locate_library(explicit: Option<&Path>) -> Option<LibrarySource> {
    if let Some(p) = explicit {
        return LibrarySource::from_path(p).ok();
    }

    for var in ["QUICKBRICK_LDRAW_ZIP", "QUICKBRICK_LDRAW_DIR", "LDRAWDIR"] {
        if let Ok(val) = std::env::var(var)
            && let Ok(src) = LibrarySource::from_path(Path::new(&val))
        {
            return Some(src);
        }
    }

    let mut candidates: Vec<PathBuf> = vec![PathBuf::from("ldraw/complete.zip"), PathBuf::from("ldraw")];

    if let Some(user_dir) = default_user_library_dir() {
        candidates.push(user_dir.join("complete.zip"));
        candidates.push(user_dir);
    }

    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let home = PathBuf::from(home);
        candidates.push(home.join("ldraw/complete.zip"));
        candidates.push(home.join("ldraw"));
        candidates.push(home.join("LDraw"));
        #[cfg(target_os = "macos")]
        candidates.push(home.join("Library/LDraw"));
    }

    #[cfg(unix)]
    {
        candidates.push(PathBuf::from("/usr/share/ldraw"));
        candidates.push(PathBuf::from("/usr/local/share/ldraw"));
    }
    #[cfg(windows)]
    {
        candidates.push(PathBuf::from(r"C:\LDraw"));
    }

    candidates.into_iter().find_map(|p| LibrarySource::from_path(&p).ok())
}

/// Classification of a `.dat` file in an LDraw library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    Part,
    Subpart,
    Primitive,
    HiResPrimitive,
    LowResPrimitive,
    Other,
}

/// Metadata extracted from a single LDraw library part/subpart/primitive header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartEntry {
    /// Canonical lowercase LDraw identifier (e.g. `3001.dat`, `s/3001s01.dat`, `stud.dat`).
    pub id: PartId,
    /// First-line human description (e.g. `Brick  2 x  4`).
    pub description: String,
    /// Explicit `!CATEGORY`, or inferred from the first word of `description` for standard parts.
    pub category: Option<String>,
    /// Combined keywords from all `!KEYWORDS` header lines.
    pub keywords: Vec<String>,
    pub kind: PartKind,
    /// Exact entry path inside the ZIP archive or relative path inside the library folder.
    pub archive_path: String,
}

#[derive(Debug, Clone)]
struct IndexedSource {
    source: LibrarySource,
    /// Opened ZIP kept for the index lifetime so reads skip re-parsing the central directory.
    zip_archive: Option<Arc<Mutex<zip::ZipArchive<File>>>>,
}

/// A library entry that lost a canonical-ID clash to a higher-precedence entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicatePart {
    /// Canonical lowercase LDraw identifier that clashed.
    pub id: PartId,
    /// Archive/relative path of the entry that won.
    pub winner_path: String,
    /// Archive/relative path of the skipped duplicate entry.
    pub loser_path: String,
}

/// In-memory metadata index over an LDraw library (ZIP or folder) plus optional layered overlay
/// libraries (unofficial parts, custom-parts folders, or custom ZIP packs), built in place.
///
/// Duplicate canonical IDs resolve deterministically in the following precedence order:
/// 1. Official `parts/` (including `parts/s/`)
/// 2. Official `p/` (including `p/48/`, `p/8/`)
/// 3. `unofficial/parts/` (including `unofficial/parts/s/`)
/// 4. `unofficial/p/` (including `unofficial/p/48/`, `unofficial/p/8/`)
/// 5. Merged overlay libraries in merge order
///
/// Within the same tier (for example, case-only duplicates on Linux), the lexicographically
/// smaller relative path wins. Losing entries are recorded in [`Self::duplicates`].
#[derive(Debug, Clone)]
pub struct PartIndex {
    sources: Vec<IndexedSource>,
    entries: Vec<PartEntry>,
    /// Index into `sources` for each entry in `entries` (`0` = primary library, `1..` = overlays).
    entry_source: Vec<usize>,
    by_id: HashMap<String, usize>,
    duplicates: Vec<DuplicatePart>,
    ldconfig_path: Option<String>,
    /// Parsed LDraw AST cache keyed by canonical part/subpart/primitive ID so heavily reused
    /// primitives (`stud.dat`, `4-4cyli.dat`, etc.) are decompressed and parsed once per session.
    doc_cache: Arc<RwLock<HashMap<String, Arc<Document>>>>,
}

impl PartIndex {
    /// Build a [`PartIndex`] in place from a [`LibrarySource::Zip`] or [`LibrarySource::Folder`].
    pub fn build(source: LibrarySource) -> Result<Self, LibraryError> {
        let mut raw_entries: Vec<(u8, PartEntry)> = Vec::new();
        let mut ldconfig_path = None;
        let mut zip_archive = None;

        match &source {
            LibrarySource::Zip(zip_path) => {
                let file = File::open(zip_path)?;
                let mut archive = zip::ZipArchive::new(file)?;
                for i in 0..archive.len() {
                    let entry = archive.by_index(i)?;
                    if entry.is_dir() {
                        continue;
                    }
                    let raw_name = entry.name()?.into_owned();
                    let norm = raw_name.replace('\\', "/");
                    let stripped = strip_ldraw_root(&norm);

                    if stripped.eq_ignore_ascii_case("ldconfig.ldr") {
                        ldconfig_path = Some(raw_name);
                        continue;
                    }

                    let Some((kind, canonical_id, rank)) = classify_library_path_ranked(stripped) else {
                        continue;
                    };

                    let header = parse_part_header(BufReader::new(entry), kind);
                    raw_entries.push((
                        rank,
                        PartEntry {
                            id: PartId::new(canonical_id),
                            description: header.description,
                            category: header.category,
                            keywords: header.keywords,
                            kind,
                            archive_path: raw_name,
                        },
                    ));
                }
                zip_archive = Some(Arc::new(Mutex::new(archive)));
            }
            LibrarySource::Folder(root) => {
                walk_folder(root, root, 0, &mut raw_entries, &mut ldconfig_path, false)?;
            }
        }

        // Deterministic precedence: official parts > official p > unofficial parts > unofficial p,
        // breaking ties within a tier by lexicographical archive/relative path.
        raw_entries.sort_by(|(ra, a), (rb, b)| ra.cmp(rb).then_with(|| a.archive_path.cmp(&b.archive_path)));

        let mut entries: Vec<PartEntry> = Vec::with_capacity(raw_entries.len());
        let mut by_id: HashMap<String, usize> = HashMap::with_capacity(raw_entries.len());
        let mut duplicates = Vec::new();
        for (_, entry) in raw_entries {
            let key = entry.id.as_str().to_owned();
            if let Some(&winner_idx) = by_id.get(&key) {
                duplicates.push(DuplicatePart {
                    id: entry.id,
                    winner_path: entries[winner_idx].archive_path.clone(),
                    loser_path: entry.archive_path,
                });
            } else {
                let idx = entries.len();
                entries.push(entry);
                by_id.insert(key, idx);
            }
        }
        let entry_source = vec![0usize; entries.len()];

        Ok(Self {
            sources: vec![IndexedSource { source, zip_archive }],
            entries,
            entry_source,
            by_id,
            duplicates,
            ldconfig_path,
            doc_cache: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Merge an overlay library (ZIP archive or folder — standard LDraw layout or flat `.dat`
    /// directory) behind existing entries. Entries whose canonical ID is already present are
    /// skipped so official parts always take precedence, and are recorded in [`Self::duplicates`].
    /// Returns the number of new entries added.
    pub fn merge_overlay_path(&mut self, path: &Path) -> Result<usize, LibraryError> {
        let source = if path.is_file() {
            LibrarySource::Zip(path.to_path_buf())
        } else if path.is_dir() {
            LibrarySource::Folder(path.to_path_buf())
        } else {
            return Err(LibraryError::InvalidSource(path.to_path_buf()));
        };

        let mut overlay_entries: Vec<(u8, PartEntry)> = Vec::new();
        let mut unused_ldconfig = None;
        let mut zip_archive = None;

        match &source {
            LibrarySource::Zip(zip_path) => {
                let file = File::open(zip_path)?;
                let mut archive = zip::ZipArchive::new(file)?;
                for i in 0..archive.len() {
                    let entry = archive.by_index(i)?;
                    if entry.is_dir() {
                        continue;
                    }
                    let raw_name = entry.name()?.into_owned();
                    let norm = raw_name.replace('\\', "/");
                    let Some((kind, canonical_id, rank)) = classify_overlay_path_ranked(&norm) else {
                        continue;
                    };
                    let header = parse_part_header(BufReader::new(entry), kind);
                    overlay_entries.push((
                        rank,
                        PartEntry {
                            id: PartId::new(canonical_id),
                            description: header.description,
                            category: header.category,
                            keywords: header.keywords,
                            kind,
                            archive_path: raw_name,
                        },
                    ));
                }
                zip_archive = Some(Arc::new(Mutex::new(archive)));
            }
            LibrarySource::Folder(root) => {
                walk_folder(root, root, 0, &mut overlay_entries, &mut unused_ldconfig, true)?;
            }
        }

        overlay_entries.sort_by(|(ra, a), (rb, b)| ra.cmp(rb).then_with(|| a.archive_path.cmp(&b.archive_path)));

        let source_idx = self.sources.len();
        self.sources.push(IndexedSource { source, zip_archive });
        let mut added = 0usize;
        for (_, entry) in overlay_entries {
            let key = entry.id.as_str().to_owned();
            if let Some(&winner_idx) = self.by_id.get(&key) {
                self.duplicates.push(DuplicatePart {
                    id: entry.id,
                    winner_path: self.entries[winner_idx].archive_path.clone(),
                    loser_path: entry.archive_path,
                });
                continue;
            }
            let idx = self.entries.len();
            self.entries.push(entry);
            self.entry_source.push(source_idx);
            self.by_id.insert(key, idx);
            added += 1;
        }
        if added > 0 {
            self.doc_cache.write().unwrap_or_else(PoisonError::into_inner).clear();
        }
        Ok(added)
    }

    /// Entries that were skipped during indexing or overlay merging because a higher-precedence
    /// entry already claimed the same canonical part ID.
    pub fn duplicates(&self) -> &[DuplicatePart] {
        &self.duplicates
    }

    pub fn source(&self) -> &LibrarySource {
        &self.sources[0].source
    }

    /// Primary library source followed by all merged overlay sources in priority order.
    pub fn all_sources(&self) -> impl Iterator<Item = &LibrarySource> {
        self.sources.iter().map(|s| &s.source)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// All indexed entries (parts, subparts, and primitives).
    pub fn entries(&self) -> &[PartEntry] {
        &self.entries
    }

    /// All indexed entries, each paired with the source (primary library or overlay) it was
    /// indexed from, so callers can resolve the entry's file against its own root.
    pub fn entries_with_sources(&self) -> impl Iterator<Item = (&PartEntry, &LibrarySource)> {
        self.entries
            .iter()
            .zip(&self.entry_source)
            .map(|(entry, &src_idx)| (entry, &self.sources[src_idx].source))
    }

    /// Iterate only over top-level user-placeable parts (`PartKind::Part`).
    pub fn parts(&self) -> impl Iterator<Item = &PartEntry> {
        self.entries.iter().filter(|e| e.kind == PartKind::Part)
    }

    /// Look up an entry by LDraw identifier (case-insensitive, `\` and `/` normalised).
    pub fn get(&self, id: &str) -> Option<&PartEntry> {
        let key = normalise_part_id(id);
        self.by_id.get(&key).map(|&idx| &self.entries[idx])
    }

    /// Search top-level parts by case-insensitive whitespace-separated query terms across
    /// part ID, description, `!CATEGORY`, and `!KEYWORDS`.
    pub fn search(&self, query: &str, limit: usize) -> Vec<&PartEntry> {
        let terms: Vec<String> = query.split_whitespace().map(str::to_ascii_lowercase).collect();
        if terms.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut matches: Vec<(u8, &PartEntry)> = Vec::new();
        for entry in self.parts() {
            let id_l = entry.id.as_str();
            let desc_l = entry.description.to_ascii_lowercase();
            let cat_l = entry
                .category
                .as_deref()
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let kw_l: Vec<String> = entry.keywords.iter().map(|k| k.to_ascii_lowercase()).collect();

            let all_match = terms.iter().all(|t| {
                id_l.contains(t) || desc_l.contains(t) || cat_l.contains(t) || kw_l.iter().any(|k| k.contains(t))
            });
            if all_match {
                // Rank exact ID / prefix ID matches ahead of description/keyword matches.
                let rank = if terms.len() == 1 && (id_l == terms[0] || id_l == format!("{}.dat", terms[0])) {
                    0
                } else if id_l.starts_with(&terms[0]) {
                    1
                } else {
                    2
                };
                matches.push((rank, entry));
            }
        }
        matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
        matches.into_iter().take(limit).map(|(_, e)| e).collect()
    }

    /// Read the raw bytes of an indexed part/subpart/primitive from its backing ZIP or folder.
    pub fn read_entry_bytes(&self, id: &str) -> Result<Vec<u8>, LibraryError> {
        let norm = normalise_part_id(id);
        let Some(&idx) = self.by_id.get(&norm) else {
            return Err(LibraryError::NotFound(id.to_owned()));
        };
        let entry = &self.entries[idx];
        let src_idx = self.entry_source[idx];
        self.read_from_source(src_idx, &entry.archive_path)
    }

    /// Load and parse an indexed part/subpart/primitive, caching the parsed [`Document`] in memory
    /// so shared primitives and subparts are never re-decompressed or re-parsed across parts.
    pub fn load_document_cached(&self, id: &str) -> Result<Option<Arc<Document>>, LibraryError> {
        let norm = normalise_part_id(id);
        let Some(&idx) = self.by_id.get(&norm) else {
            return Ok(None);
        };
        let entry = &self.entries[idx];
        let key = entry.id.as_str();
        {
            let guard = self.doc_cache.read().unwrap_or_else(PoisonError::into_inner);
            if let Some(doc) = guard.get(key) {
                return Ok(Some(Arc::clone(doc)));
            }
        }
        let src_idx = self.entry_source[idx];
        let bytes = self.read_from_source(src_idx, &entry.archive_path)?;
        let doc = Arc::new(parse_bytes(&bytes, Some(key))?);
        let mut guard = self.doc_cache.write().unwrap_or_else(PoisonError::into_inner);
        guard.insert(key.to_owned(), Arc::clone(&doc));
        Ok(Some(doc))
    }

    /// Read the raw bytes of `LDConfig.ldr` from the primary library.
    pub fn read_ldconfig_bytes(&self) -> Result<Vec<u8>, LibraryError> {
        let path = self
            .ldconfig_path
            .as_deref()
            .ok_or_else(|| LibraryError::NotFound("LDConfig.ldr".to_owned()))?;
        self.read_from_source(0, path)
    }

    /// Load and parse `LDConfig.ldr` from the library into a [`ColorTable`].
    pub fn load_color_table(&self) -> Result<ColorTable, LibraryError> {
        let bytes = self.read_ldconfig_bytes()?;
        Ok(parse_ldconfig_bytes(&bytes)?)
    }

    fn read_from_source(&self, source_idx: usize, archive_path: &str) -> Result<Vec<u8>, LibraryError> {
        let handle = &self.sources[source_idx];
        read_source_path(&handle.source, handle.zip_archive.as_ref(), archive_path)
    }
}

fn read_source_path(
    source: &LibrarySource,
    zip_archive: Option<&Arc<Mutex<zip::ZipArchive<File>>>>,
    archive_path: &str,
) -> Result<Vec<u8>, LibraryError> {
    match source {
        LibrarySource::Zip(zip_path) => {
            let Some(shared) = zip_archive else {
                return Err(LibraryError::InvalidSource(zip_path.clone()));
            };
            let mut archive = shared.lock().unwrap_or_else(PoisonError::into_inner);
            let mut entry = archive.by_name(archive_path)?;
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            Ok(buf)
        }
        LibrarySource::Folder(root) => Ok(fs::read(root.join(archive_path))?),
    }
}

/// File name the library download writes the LDCad Shadow Library archive to, inside the
/// download directory (see `download_shadow_library`).
pub const SHADOW_ZIP_NAME: &str = "shadow.zip";

/// Index over the LDCad Shadow Library (CC BY-SA 4.0), read in place from the downloaded GitHub
/// archive (`shadow.zip`, entries under a `LDCadShadowLibrary-<branch>/` root) or an unpacked folder.
///
/// The library mirrors the LDraw tree (`parts/`, `parts/s/`, `p/`, `p/48/`), so entries are keyed
/// by the same canonical ids as [`PartIndex`] (`3001.dat`, `s/3001s01.dat`, `stud.dat`).
#[derive(Debug, Clone)]
pub struct ShadowLibrary {
    source: LibrarySource,
    by_id: HashMap<String, String>,
    zip_archive: Option<Arc<Mutex<zip::ZipArchive<File>>>>,
}

impl ShadowLibrary {
    /// Open a shadow library zip, or a folder that contains `parts/` or `p/` directly or one
    /// level down (an extracted GitHub archive).
    pub fn open(path: &Path) -> Result<Self, LibraryError> {
        let mut by_id = HashMap::new();
        if path.is_file() {
            let file = File::open(path)?;
            let mut archive = zip::ZipArchive::new(file)?;
            for i in 0..archive.len() {
                let entry = archive.by_index(i)?;
                if entry.is_dir() {
                    continue;
                }
                let raw_name = entry.name()?.into_owned();
                let norm = raw_name.replace('\\', "/");
                if let Some((_, id)) = classify_library_path(strip_shadow_root(&norm)) {
                    by_id.insert(id, raw_name);
                }
            }
            return Ok(Self {
                source: LibrarySource::Zip(path.to_path_buf()),
                by_id,
                zip_archive: Some(Arc::new(Mutex::new(archive))),
            });
        }
        if path.is_dir() {
            walk_shadow_folder(path, path, 0, &mut by_id)?;
            if !by_id.is_empty() {
                return Ok(Self {
                    source: LibrarySource::Folder(path.to_path_buf()),
                    by_id,
                    zip_archive: None,
                });
            }
        }
        Err(LibraryError::InvalidSource(path.to_path_buf()))
    }

    pub fn source(&self) -> &LibrarySource {
        &self.source
    }

    /// Number of shadow files indexed.
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// `true` if the library has a shadow file for this LDraw id.
    pub fn contains(&self, id: &str) -> bool {
        self.by_id.contains_key(&normalise_part_id(id))
    }

    /// Read the shadow file for an LDraw id (`stud.dat`, `s/3001s01.dat`); `Ok(None)` if there is none.
    pub fn read_text(&self, id: &str) -> Result<Option<String>, LibraryError> {
        let Some(path) = self.by_id.get(&normalise_part_id(id)) else {
            return Ok(None);
        };
        let bytes = read_source_path(&self.source, self.zip_archive.as_ref(), path)?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

/// Locate the LDCad Shadow Library: an explicit path, then `$QUICKBRICK_SHADOW_LIB`, then
/// `shadow.zip` in the default download directories (`./ldraw`, `~/ldraw`).
pub fn locate_shadow_library(explicit: Option<&Path>) -> Option<ShadowLibrary> {
    if let Some(p) = explicit {
        return ShadowLibrary::open(p).ok();
    }
    if let Ok(val) = std::env::var("QUICKBRICK_SHADOW_LIB")
        && let Ok(lib) = ShadowLibrary::open(Path::new(&val))
    {
        return Some(lib);
    }
    let mut candidates = vec![PathBuf::from("ldraw").join(SHADOW_ZIP_NAME)];
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        candidates.push(PathBuf::from(home).join("ldraw").join(SHADOW_ZIP_NAME));
    }
    candidates.into_iter().find_map(|p| ShadowLibrary::open(&p).ok())
}

/// Strip an archive root such as `LDCadShadowLibrary-main/` so the path starts at `parts/` or `p/`.
fn strip_shadow_root(path: &str) -> &str {
    let trimmed = path.trim_start_matches('/');
    let starts_lib = |p: &str| {
        let lower = p.to_ascii_lowercase();
        lower.starts_with("parts/") || lower.starts_with("p/")
    };
    if starts_lib(trimmed) {
        return trimmed;
    }
    match trimmed.split_once('/') {
        Some((_, rest)) if starts_lib(rest) => rest,
        _ => trimmed,
    }
}

/// Deepest folder level a library walk descends into. The LDraw layout is at most a few levels
/// deep (`parts/textures/s/`), so this only stops a walk of a huge folder picked by mistake.
const MAX_WALK_DEPTH: usize = 8;
/// Most files a single library walk records before it stops (the official library has ~25k).
const MAX_WALK_ENTRIES: usize = 50_000;

fn walk_shadow_folder(
    root: &Path,
    dir: &Path,
    depth: usize,
    by_id: &mut HashMap<String, String>,
) -> Result<(), LibraryError> {
    for item in fs::read_dir(dir)? {
        let item = item?;
        let file_type = item.file_type()?;
        let path = item.path();
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if depth < MAX_WALK_DEPTH {
                walk_shadow_folder(root, &path, depth + 1, by_id)?;
            }
            continue;
        }
        if by_id.len() >= MAX_WALK_ENTRIES {
            return Ok(());
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if let Some((_, id)) = classify_library_path(strip_shadow_root(&rel_str)) {
            by_id.insert(id, rel_str);
        }
    }
    Ok(())
}

fn walk_folder(
    root: &Path,
    dir: &Path,
    depth: usize,
    entries: &mut Vec<(u8, PartEntry)>,
    ldconfig_path: &mut Option<String>,
    overlay_mode: bool,
) -> Result<(), LibraryError> {
    for item in fs::read_dir(dir)? {
        let item = item?;
        let file_type = item.file_type()?;
        let path = item.path();
        // Symlinks are skipped so a link loop (or a link to `/`) can't make the walk unbounded.
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            if depth < MAX_WALK_DEPTH {
                walk_folder(root, &path, depth + 1, entries, ldconfig_path, overlay_mode)?;
            }
            continue;
        }
        if entries.len() >= MAX_WALK_ENTRIES {
            return Ok(());
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !overlay_mode && rel_str.eq_ignore_ascii_case("ldconfig.ldr") {
            *ldconfig_path = Some(rel_str);
            continue;
        }
        let classified = if overlay_mode {
            classify_overlay_path_ranked(&rel_str)
        } else {
            classify_library_path_ranked(&rel_str)
        };
        let Some((kind, canonical_id, rank)) = classified else {
            continue;
        };
        let file = File::open(&path)?;
        let header = parse_part_header(BufReader::new(file), kind);
        entries.push((
            rank,
            PartEntry {
                id: PartId::new(canonical_id),
                description: header.description,
                category: header.category,
                keywords: header.keywords,
                kind,
                archive_path: rel_str,
            },
        ));
    }
    Ok(())
}

fn strip_ldraw_root(path: &str) -> &str {
    let trimmed = path.trim_start_matches('/');
    if trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case("ldraw/") {
        &trimmed[6..]
    } else {
        trimmed
    }
}

fn normalise_part_id(id: &str) -> String {
    id.trim().replace('\\', "/").to_ascii_lowercase()
}

fn classify_library_path(rel: &str) -> Option<(PartKind, String)> {
    classify_library_path_ranked(rel).map(|(kind, id, _)| (kind, id))
}

/// Classify a path inside a primary LDraw library (`parts/`, `p/`, `unofficial/parts/`,
/// `unofficial/p/`), returning `(PartKind, canonical_id, precedence_rank)` where lower rank wins
/// duplicate clashes: `0` = official `parts/`, `1` = official `p/`, `2` = `unofficial/parts/`,
/// `3` = `unofficial/p/`.
fn classify_library_path_ranked(rel: &str) -> Option<(PartKind, String, u8)> {
    let lower = rel.to_ascii_lowercase();
    if !lower.ends_with(".dat") {
        return None;
    }
    let (sub, rank_offset) = match lower.strip_prefix("unofficial/") {
        Some(rest) => (rest, 2u8),
        None => (lower.as_str(), 0u8),
    };
    if let Some(rest) = sub.strip_prefix("parts/s/") {
        return Some((PartKind::Subpart, format!("s/{rest}"), rank_offset));
    }
    if let Some(rest) = sub.strip_prefix("parts/") {
        return Some((PartKind::Part, rest.to_owned(), rank_offset));
    }
    if let Some(rest) = sub.strip_prefix("p/48/") {
        return Some((PartKind::HiResPrimitive, format!("48/{rest}"), rank_offset + 1));
    }
    if let Some(rest) = sub.strip_prefix("p/8/") {
        return Some((PartKind::LowResPrimitive, format!("8/{rest}"), rank_offset + 1));
    }
    if let Some(rest) = sub.strip_prefix("p/") {
        return Some((PartKind::Primitive, rest.to_owned(), rank_offset + 1));
    }
    None
}

/// Classify a path from an overlay library (unofficial archive, custom ZIP pack, or flat custom
/// parts folder). Accepts standard LDraw trees (`parts/`, `p/`, `unofficial/parts/`, with an
/// optional single wrapper folder) as well as flat `.dat` files and `s/` / `48/` / `8/` subdirs.
fn classify_overlay_path_ranked(rel: &str) -> Option<(PartKind, String, u8)> {
    let trimmed = rel.trim_start_matches('/');
    if let Some(found) = classify_library_path_ranked(strip_ldraw_root(trimmed)) {
        return Some(found);
    }
    if let Some((_, rest)) = trimmed.split_once('/')
        && let Some(found) = classify_library_path_ranked(rest)
    {
        return Some(found);
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.ends_with(".dat") {
        return None;
    }
    if let Some(rest) = lower.strip_prefix("s/") {
        return Some((PartKind::Subpart, format!("s/{rest}"), 0));
    }
    if let Some(rest) = lower.strip_prefix("48/") {
        return Some((PartKind::HiResPrimitive, format!("48/{rest}"), 1));
    }
    if let Some(rest) = lower.strip_prefix("8/") {
        return Some((PartKind::LowResPrimitive, format!("8/{rest}"), 1));
    }
    if !lower.contains('/') {
        return Some((PartKind::Part, lower, 0));
    }
    None
}

struct PartHeader {
    description: String,
    category: Option<String>,
    keywords: Vec<String>,
}

/// Fast header-only scanner: stops at the first geometry/reference line (type 1-5) or end of file.
/// `0 BFC` lines precede `!CATEGORY`/`!KEYWORDS` in spec order, so they are scanned past.
fn parse_part_header<R: BufRead>(mut reader: R, kind: PartKind) -> PartHeader {
    let mut description = String::new();
    let mut category: Option<String> = None;
    let mut keywords: Vec<String> = Vec::new();
    let mut buf = Vec::new();
    let mut saw_first_line = false;

    loop {
        buf.clear();
        let Ok(n) = reader.read_until(b'\n', &mut buf) else {
            break;
        };
        if n == 0 {
            break;
        }
        let raw = String::from_utf8_lossy(&buf);
        let line = raw.trim_start_matches('\u{FEFF}').trim();
        if line.is_empty() {
            continue;
        }

        let Some(after_zero) = line.strip_prefix('0') else {
            // Reached geometry or subfile reference lines; header is complete.
            break;
        };
        if !after_zero.is_empty() && !after_zero.starts_with(char::is_whitespace) {
            break;
        }
        let rest = after_zero.trim();

        if !saw_first_line {
            saw_first_line = true;
            description = rest.to_owned();
            continue;
        }

        if let Some(cat) = strip_meta_kw(rest, "!CATEGORY") {
            if !cat.is_empty() {
                category = Some(cat.to_owned());
            }
        } else if let Some(kw_str) = strip_meta_kw(rest, "!KEYWORDS") {
            for kw in kw_str.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                keywords.push(kw.to_owned());
            }
        }
    }

    // Per the LDraw Header Spec, if `!CATEGORY` is omitted on a standard part,
    // the first word of the description is the category (unless prefixed with `~` or `_`).
    if category.is_none()
        && kind == PartKind::Part
        && !description.is_empty()
        && !description.starts_with('~')
        && !description.starts_with('_')
        && let Some(first_word) = description.split_whitespace().next()
    {
        category = Some(first_word.to_owned());
    }

    PartHeader {
        description,
        category,
        keywords,
    }
}

fn strip_meta_kw<'a>(input: &'a str, kw: &str) -> Option<&'a str> {
    if input.len() < kw.len() || !input.is_char_boundary(kw.len()) {
        return None;
    }
    let (head, tail) = input.split_at(kw.len());
    if !head.eq_ignore_ascii_case(kw) {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> Option<&OsStr> {
        Some(OsStr::new(s))
    }

    #[test]
    fn walk_folder_skips_symlinks_and_stops_at_max_depth() {
        let base = std::env::temp_dir().join(format!("quickbrick-walk-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("parts")).unwrap();
        fs::write(base.join("parts/3001.dat"), "0 Brick\n").unwrap();
        // A file nested deeper than MAX_WALK_DEPTH is not reached.
        let mut deep = base.join("parts");
        for i in 0..=MAX_WALK_DEPTH {
            deep = deep.join(format!("d{i}"));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("9999.dat"), "0 Deep\n").unwrap();
        // A symlink loop back to the root is skipped rather than followed.
        #[cfg(unix)]
        std::os::unix::fs::symlink(&base, base.join("parts/loop")).unwrap();

        let mut entries = Vec::new();
        let mut ldconfig = None;
        walk_folder(&base, &base, 0, &mut entries, &mut ldconfig, false).unwrap();
        let ids: Vec<&str> = entries.iter().map(|(_, e)| e.id.as_str()).collect();
        assert!(ids.iter().any(|id| id.ends_with("3001.dat")), "{ids:?}");
        assert!(!ids.iter().any(|id| id.contains("9999")), "{ids:?}");
        assert_eq!(entries.len(), 1, "{ids:?}");
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(not(windows))]
    #[test]
    fn xdg_absolute_data_home_is_used() {
        let env = DataDirEnv {
            xdg_data_home: os("/data/xdg"),
            home: os("/home/u"),
            ..DataDirEnv::default()
        };
        assert_eq!(
            default_user_library_dir_from(DataDirPlatform::Xdg, &env),
            Some(PathBuf::from("/data/xdg/quickbrick/ldraw"))
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn xdg_relative_data_home_is_ignored() {
        let env = DataDirEnv {
            xdg_data_home: os("relative/data"),
            home: os("/home/u"),
            ..DataDirEnv::default()
        };
        assert_eq!(
            default_user_library_dir_from(DataDirPlatform::Xdg, &env),
            Some(PathBuf::from("/home/u/.local/share/quickbrick/ldraw"))
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn xdg_unset_or_empty_falls_back_to_home() {
        for xdg in [None, os("")] {
            let env = DataDirEnv {
                xdg_data_home: xdg,
                home: os("/home/u"),
                ..DataDirEnv::default()
            };
            assert_eq!(
                default_user_library_dir_from(DataDirPlatform::Xdg, &env),
                Some(PathBuf::from("/home/u/.local/share/quickbrick/ldraw"))
            );
        }
    }

    #[test]
    fn nothing_set_gives_none_on_every_platform() {
        for platform in [DataDirPlatform::Xdg, DataDirPlatform::MacOs, DataDirPlatform::Windows] {
            assert_eq!(default_user_library_dir_from(platform, &DataDirEnv::default()), None);
        }
        let relative_only = DataDirEnv {
            xdg_data_home: os("a"),
            home: os("b"),
            local_app_data: os("c"),
            user_profile: os("d"),
        };
        for platform in [DataDirPlatform::Xdg, DataDirPlatform::MacOs, DataDirPlatform::Windows] {
            assert_eq!(default_user_library_dir_from(platform, &relative_only), None);
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn macos_uses_application_support_and_ignores_xdg() {
        let env = DataDirEnv {
            xdg_data_home: os("/data/xdg"),
            home: os("/Users/u"),
            ..DataDirEnv::default()
        };
        assert_eq!(
            default_user_library_dir_from(DataDirPlatform::MacOs, &env),
            Some(PathBuf::from("/Users/u/Library/Application Support/quickbrick/ldraw"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_prefers_local_app_data_then_user_profile() {
        let env = DataDirEnv {
            local_app_data: os(r"C:\Users\u\AppData\Local"),
            user_profile: os(r"C:\Users\other"),
            ..DataDirEnv::default()
        };
        assert_eq!(
            default_user_library_dir_from(DataDirPlatform::Windows, &env),
            Some(PathBuf::from(r"C:\Users\u\AppData\Local\quickbrick\ldraw"))
        );
        let env = DataDirEnv {
            local_app_data: os(r"relative\dir"),
            user_profile: os(r"C:\Users\u"),
            ..DataDirEnv::default()
        };
        assert_eq!(
            default_user_library_dir_from(DataDirPlatform::Windows, &env),
            Some(PathBuf::from(r"C:\Users\u\AppData\Local\quickbrick\ldraw"))
        );
    }

    #[test]
    fn default_user_library_path_ends_with_complete_zip() {
        // Whatever the host env, a returned path must be absolute and end in ldraw/complete.zip.
        if let Some(path) = default_user_library_path() {
            assert!(path.is_absolute());
            assert_eq!(path.file_name().and_then(|s| s.to_str()), Some("complete.zip"));
            assert_eq!(
                path.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()),
                Some("ldraw")
            );
        }
    }

    #[test]
    fn merge_overlay_adds_custom_folder_and_zip_without_overwriting_primary() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;

        let base = std::env::temp_dir().join(format!("quickbrick-overlay-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let primary_dir = base.join("primary");
        fs::create_dir_all(primary_dir.join("parts")).unwrap();
        fs::write(
            primary_dir.join("parts/3001.dat"),
            "0 Official Brick 2x4\n3 16 0 0 0 10 0 0 0 10 0\n",
        )
        .unwrap();

        let custom_dir = base.join("custom-parts");
        fs::create_dir_all(&custom_dir).unwrap();
        fs::write(
            custom_dir.join("3001.dat"),
            "0 Override Attempt\n3 16 0 0 0 1 0 0 0 1 0\n",
        )
        .unwrap();
        fs::write(
            custom_dir.join("custom1.dat"),
            "0 Custom Flat Part\n3 16 0 0 0 5 0 0 0 5 0\n",
        )
        .unwrap();

        let custom_zip = base.join("pack.zip");
        {
            let file = File::create(&custom_zip).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file("unofficial/parts/99999.dat", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"0 Unofficial Pack Part\n3 16 0 0 0 8 0 0 0 8 0\n")
                .unwrap();
            zip.finish().unwrap();
        }

        let mut index = PartIndex::build(LibrarySource::Folder(primary_dir)).unwrap();
        assert_eq!(index.len(), 1);
        assert_eq!(index.merge_overlay_path(&custom_dir).unwrap(), 1);
        assert_eq!(index.merge_overlay_path(&custom_zip).unwrap(), 1);
        assert_eq!(index.len(), 3);
        assert_eq!(index.get("3001.dat").unwrap().description, "Official Brick 2x4");
        assert_eq!(index.get("custom1.dat").unwrap().description, "Custom Flat Part");
        assert_eq!(index.get("99999.dat").unwrap().description, "Unofficial Pack Part");
        assert!(index.read_entry_bytes("custom1.dat").is_ok());
        assert!(index.read_entry_bytes("99999.dat").is_ok());
        // The skipped custom override of 3001.dat is recorded as a duplicate loser.
        assert_eq!(index.duplicates().len(), 1);
        assert_eq!(index.duplicates()[0].id.as_str(), "3001.dat");
        assert_eq!(index.duplicates()[0].winner_path, "parts/3001.dat");
        assert_eq!(index.duplicates()[0].loser_path, "3001.dat");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn unofficial_folder_is_indexed_with_deterministic_precedence_and_duplicate_list() {
        let base = std::env::temp_dir().join(format!("quickbrick-unofficial-dup-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("parts")).unwrap();
        fs::create_dir_all(base.join("p")).unwrap();
        fs::create_dir_all(base.join("unofficial/parts")).unwrap();
        fs::create_dir_all(base.join("unofficial/p")).unwrap();

        // Official part + unofficial part with same ID -> official wins.
        fs::write(base.join("parts/3001.dat"), "0 Official Brick\n").unwrap();
        fs::write(base.join("unofficial/parts/3001.dat"), "0 Unofficial Shadow\n").unwrap();
        // Part in both parts/ and p/ -> parts/ wins.
        fs::write(base.join("parts/clash.dat"), "0 From Parts\n").unwrap();
        fs::write(base.join("p/clash.dat"), "0 From Primitives\n").unwrap();
        // Unofficial-only part & primitive -> both indexed.
        fs::write(base.join("unofficial/parts/u100.dat"), "0 Unofficial Only Part\n").unwrap();
        fs::write(base.join("unofficial/p/uprim.dat"), "0 Unofficial Primitive\n").unwrap();

        let index = PartIndex::build(LibrarySource::Folder(base.clone())).unwrap();
        assert_eq!(index.len(), 4);
        assert_eq!(index.get("3001.dat").unwrap().description, "Official Brick");
        assert_eq!(index.get("clash.dat").unwrap().description, "From Parts");
        assert_eq!(index.get("u100.dat").unwrap().description, "Unofficial Only Part");
        assert_eq!(index.get("uprim.dat").unwrap().description, "Unofficial Primitive");

        // Both losing duplicates are recorded deterministically.
        assert_eq!(index.duplicates().len(), 2);
        assert!(
            index
                .duplicates()
                .iter()
                .any(|d| d.id.as_str() == "3001.dat" && d.loser_path == "unofficial/parts/3001.dat")
        );
        assert!(
            index
                .duplicates()
                .iter()
                .any(|d| d.id.as_str() == "clash.dat" && d.loser_path == "p/clash.dat")
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn folder_walk_handles_symlink_loop_without_recursing() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!("quickbrick-symlink-loop-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("parts")).unwrap();
        fs::write(base.join("parts/3001.dat"), "0 Real Brick\n").unwrap();
        // Create a directory symlink loop inside parts/.
        symlink(&base, base.join("parts/loop_to_root")).unwrap();

        let index = PartIndex::build(LibrarySource::Folder(base.clone())).unwrap();
        assert_eq!(index.len(), 1);
        assert_eq!(index.get("3001.dat").unwrap().description, "Real Brick");

        let _ = fs::remove_dir_all(&base);
    }
}
