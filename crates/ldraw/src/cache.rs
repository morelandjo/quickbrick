//! Per-library-release, lazy, parallel baked mesh cache (issue #9).
//!
//! Flattened part meshes are stored as compact binary `.qbm` files under a directory keyed
//! by a deterministic fingerprint of the LDraw library release. Any change to the library
//! changes the fingerprint and invalidates stale cache entries automatically.

use crate::flatten::{
    FlattenedEdge, FlattenedMesh, FlattenedOptionalLine, FlattenedTriangle, StudDetail, SubfileVisit,
    flatten_part_with_lod,
};
use crate::library::{LibraryError, LibrarySource, PartIndex};
use quickbrick_core::{Affine3A, ColorId, PartId, Vec3, transform_from_ldraw, transform_to_ldraw};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

const CACHE_MAGIC: &[u8; 4] = b"QBM1";
/// Version 2 added the per-line main colour to edge and optional-line records.
const CACHE_VERSION: u32 = 2;

/// Version of the flattening output. Bump it whenever a change to `flatten.rs` (or anything it
/// calls) changes the meshes it produces, so caches baked by older code are not reused. It is
/// mixed into the release fingerprint, so a bump moves the cache to a new release directory.
const FLATTEN_VERSION: u32 = 4;

/// Summary statistics from a parallel batch bake.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BakeStats {
    pub baked: usize,
    pub cache_hits: usize,
    pub failed: usize,
    pub elapsed: Duration,
}

/// Return the default OS cache directory for QuickBrick baked meshes.
pub fn default_mesh_cache_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Library/Caches/quickbrick/meshes");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("quickbrick").join("meshes");
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(xdg).join("quickbrick/meshes");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".cache/quickbrick/meshes");
    }
    std::env::temp_dir().join("quickbrick-meshes")
}

/// Lazy, parallel, release-keyed cache of flattened LDraw part meshes.
pub struct BakedMeshCache {
    index: PartIndex,
    fingerprint: u64,
    release_dir: PathBuf,
    memory: Mutex<HashMap<(String, StudDetail), Arc<FlattenedMesh>>>,
}

impl BakedMeshCache {
    /// Open or create a baked mesh cache for `index` under `cache_root`.
    pub fn new(index: PartIndex, cache_root: PathBuf) -> Result<Self, LibraryError> {
        let fingerprint = compute_library_fingerprint(&index)?;
        let release_dir = cache_root.join(format!("{fingerprint:016x}"));
        fs::create_dir_all(&release_dir)?;
        Ok(Self {
            index,
            fingerprint,
            release_dir,
            memory: Mutex::new(HashMap::new()),
        })
    }

    /// Access the underlying [`PartIndex`].
    pub fn index(&self) -> &PartIndex {
        &self.index
    }

    /// Deterministic fingerprint of the backing library release.
    pub const fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// Directory where `.qbm` files for the current library release are stored.
    pub fn release_dir(&self) -> &Path {
        &self.release_dir
    }

    /// Return the flattened `StudDetail::Full` mesh for `part_id`, loading from memory or disk
    /// cache if available, or flattening lazily and persisting to disk on a cache miss.
    pub fn get_or_bake(&self, part_id: &str) -> Result<Arc<FlattenedMesh>, LibraryError> {
        self.get_or_bake_lod(part_id, StudDetail::Full)
    }

    /// Return the flattened mesh for `part_id` at `detail`, loading from memory or disk cache if
    /// available, or flattening lazily and persisting to disk on a cache miss.
    pub fn get_or_bake_lod(&self, part_id: &str, detail: StudDetail) -> Result<Arc<FlattenedMesh>, LibraryError> {
        self.get_or_bake_lod_with_hit(part_id, detail).map(|(mesh, _)| mesh)
    }

    /// Same as [`Self::get_or_bake_lod`], also returning `true` when served from memory or a valid
    /// on-disk `.qbm` file and `false` when flattened/rebuilt (including after a corrupt cache file).
    fn get_or_bake_lod_with_hit(
        &self,
        part_id: &str,
        detail: StudDetail,
    ) -> Result<(Arc<FlattenedMesh>, bool), LibraryError> {
        let key = normalise_key(part_id);
        {
            let mem = self.memory.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(mesh) = mem.get(&(key.clone(), detail)) {
                return Ok((Arc::clone(mesh), true));
            }
        }

        let disk_path = self.part_cache_path_lod(&key, detail);
        if let Some(mesh) = read_cached_mesh(&disk_path, self.fingerprint) {
            let arc = Arc::new(mesh);
            let mut mem = self.memory.lock().unwrap_or_else(PoisonError::into_inner);
            mem.insert((key, detail), Arc::clone(&arc));
            return Ok((arc, true));
        }

        let mesh = flatten_part_with_lod(&key, ColorId::MAIN, &self.index, detail)?;
        // Best-effort write to disk cache (ignore concurrent write races).
        if mesh.warnings.is_empty() {
            let _ = write_cached_mesh(&disk_path, self.fingerprint, &mesh);
        }

        let arc = Arc::new(mesh);
        let mut mem = self.memory.lock().unwrap_or_else(PoisonError::into_inner);
        mem.insert((key, detail), Arc::clone(&arc));
        Ok((arc, false))
    }

    /// Clear only the in-memory cache (keeping on-disk `.qbm` files for warm-load testing).
    pub fn clear_memory(&self) {
        let mut mem = self.memory.lock().unwrap_or_else(PoisonError::into_inner);
        mem.clear();
    }

    /// Bake a slice of part IDs (`StudDetail::Full`) in parallel across available CPU cores.
    pub fn bake_parts_parallel(&self, part_ids: &[String]) -> BakeStats {
        self.bake_parts_lod_parallel(part_ids, &[StudDetail::Full])
    }

    /// Bake all `(part_id, detail)` combinations in parallel across available CPU cores.
    pub fn bake_parts_lod_parallel(&self, part_ids: &[String], details: &[StudDetail]) -> BakeStats {
        let start = Instant::now();
        if part_ids.is_empty() || details.is_empty() {
            return BakeStats {
                elapsed: start.elapsed(),
                ..BakeStats::default()
            };
        }

        let work: Vec<(String, StudDetail)> = part_ids
            .iter()
            .flat_map(|id| details.iter().map(move |&detail| (normalise_key(id), detail)))
            .collect();

        let threads = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .min(work.len());

        let chunk_size = work.len().div_ceil(threads);
        let totals = Mutex::new((0usize, 0usize, 0usize));

        std::thread::scope(|scope| {
            for chunk in work.chunks(chunk_size) {
                let totals_ref = &totals;
                scope.spawn(move || {
                    let mut baked = 0usize;
                    let mut hits = 0usize;
                    let mut failed = 0usize;
                    for (key, detail) in chunk {
                        match self.get_or_bake_lod_with_hit(key, *detail) {
                            Ok((_, true)) => {
                                hits += 1;
                            }
                            Ok((_, false)) => {
                                baked += 1;
                            }
                            Err(_) => {
                                failed += 1;
                            }
                        }
                    }
                    let mut guard = totals_ref.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.0 += baked;
                    guard.1 += hits;
                    guard.2 += failed;
                });
            }
        });

        let (baked, cache_hits, failed) = *totals.lock().unwrap_or_else(PoisonError::into_inner);
        BakeStats {
            baked,
            cache_hits,
            failed,
            elapsed: start.elapsed(),
        }
    }

    fn part_cache_path_lod(&self, norm_key: &str, detail: StudDetail) -> PathBuf {
        let safe: String = norm_key
            .chars()
            .map(|c| match c {
                'a'..='z' | '0'..='9' | '-' | '_' | '.' => c,
                _ => '_',
            })
            .collect();
        let suffix = match detail {
            StudDetail::Full => "",
            StudDetail::Simplified => "__simp",
            StudDetail::Omitted => "__omit",
        };
        self.release_dir.join(format!("{safe}{suffix}.qbm"))
    }
}

fn normalise_key(id: &str) -> String {
    id.trim().replace('\\', "/").to_ascii_lowercase()
}

/// FNV-1a 64-bit hash over the library source metadata and indexed entries.
fn compute_library_fingerprint(index: &PartIndex) -> Result<u64, LibraryError> {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };

    // Code identity: a new on-disk format or new flattening code must not reuse old entries.
    mix(&mut h, b"qbm:");
    mix(&mut h, &CACHE_VERSION.to_le_bytes());
    mix(&mut h, &FLATTEN_VERSION.to_le_bytes());

    match index.source() {
        LibrarySource::Zip(p) => {
            mix(&mut h, b"zip:");
            let meta = fs::metadata(p)?;
            mix(&mut h, &meta.len().to_le_bytes());
            if let Ok(mtime) = meta.modified()
                && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
            {
                mix(&mut h, &dur.as_secs().to_le_bytes());
                mix(&mut h, &dur.subsec_nanos().to_le_bytes());
            }
        }
        LibrarySource::Folder(_) => {
            mix(&mut h, b"dir:");
            // Per-entry stats are mixed below, for the primary folder and folder overlays alike.
        }
    }

    // Mix sorted entry names, file sizes and mtimes for every folder-backed entry, each stat'd
    // against its own source root, so any file edit invalidates the cache, including an edit that
    // keeps the size. Zip-backed entries are covered by the archive len/mtime.
    let mut items: Vec<(&str, u64, u64, u32)> = Vec::with_capacity(index.len());
    for (entry, source) in index.entries_with_sources() {
        let LibrarySource::Folder(root) = source else {
            continue;
        };
        let (len, secs, nanos) = match fs::metadata(root.join(&entry.archive_path)) {
            Ok(m) => {
                let (secs, nanos) = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
                (m.len(), secs, nanos)
            }
            Err(_) => (0, 0, 0),
        };
        items.push((entry.id.as_str(), len, secs, nanos));
    }
    items.sort_unstable_by_key(|(id, ..)| *id);
    for (id, len, secs, nanos) in items {
        mix(&mut h, id.as_bytes());
        mix(&mut h, &len.to_le_bytes());
        mix(&mut h, &secs.to_le_bytes());
        mix(&mut h, &nanos.to_le_bytes());
    }

    // Mix any overlay libraries (unofficial parts, custom folders/ZIPs) into the fingerprint so
    // adding or updating an overlay invalidates stale cache entries cleanly.
    for extra in index.all_sources().skip(1) {
        match extra {
            LibrarySource::Zip(p) => {
                mix(&mut h, b"ovz:");
                mix(&mut h, p.to_string_lossy().as_bytes());
                if let Ok(meta) = fs::metadata(p) {
                    mix(&mut h, &meta.len().to_le_bytes());
                    if let Ok(mtime) = meta.modified()
                        && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
                    {
                        mix(&mut h, &dur.as_secs().to_le_bytes());
                        mix(&mut h, &dur.subsec_nanos().to_le_bytes());
                    }
                }
            }
            LibrarySource::Folder(root) => {
                mix(&mut h, b"ovd:");
                mix(&mut h, root.to_string_lossy().as_bytes());
            }
        }
    }

    mix(&mut h, &(index.len() as u64).to_le_bytes());
    Ok(h)
}

fn write_cached_mesh(path: &Path, fingerprint: u64, mesh: &FlattenedMesh) -> std::io::Result<()> {
    let tmp = temp_path_for(path);
    let result = write_mesh_file(&tmp, fingerprint, mesh).and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Process-wide counter that makes temp file names unique within one process.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temp path next to `path` that is unique across processes (PID) and across threads and
/// calls within a process (atomic counter), so concurrent writers never share a temp file.
fn temp_path_for(path: &Path) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("qbm.{}.{n}.tmp", std::process::id()))
}

fn write_mesh_file(tmp: &Path, fingerprint: u64, mesh: &FlattenedMesh) -> std::io::Result<()> {
    {
        let file = File::create(tmp)?;
        let mut w = BufWriter::new(file);
        w.write_all(CACHE_MAGIC)?;
        w.write_all(&CACHE_VERSION.to_le_bytes())?;
        w.write_all(&fingerprint.to_le_bytes())?;

        // Bounds
        match mesh.bounds {
            Some((min, max)) => {
                w.write_all(&[1u8])?;
                write_vec3(&mut w, min)?;
                write_vec3(&mut w, max)?;
            }
            None => w.write_all(&[0u8])?,
        }

        // Triangles
        w.write_all(&(mesh.triangles.len() as u32).to_le_bytes())?;
        for t in &mesh.triangles {
            w.write_all(&t.color.0.to_le_bytes())?;
            for v in t.vertices {
                write_vec3(&mut w, v)?;
            }
            write_vec3(&mut w, t.normal)?;
            w.write_all(&[u8::from(t.bfc_culled)])?;
        }

        // Edges
        w.write_all(&(mesh.edges.len() as u32).to_le_bytes())?;
        for e in &mesh.edges {
            w.write_all(&e.color.0.to_le_bytes())?;
            w.write_all(&e.main_color.0.to_le_bytes())?;
            write_vec3(&mut w, e.v1)?;
            write_vec3(&mut w, e.v2)?;
        }

        // Optional lines
        w.write_all(&(mesh.optional_lines.len() as u32).to_le_bytes())?;
        for o in &mesh.optional_lines {
            w.write_all(&o.color.0.to_le_bytes())?;
            w.write_all(&o.main_color.0.to_le_bytes())?;
            write_vec3(&mut w, o.v1)?;
            write_vec3(&mut w, o.v2)?;
            write_vec3(&mut w, o.c1)?;
            write_vec3(&mut w, o.c2)?;
        }

        // Subfile refs
        w.write_all(&(mesh.subfile_refs.len() as u32).to_le_bytes())?;
        for s in &mesh.subfile_refs {
            let bytes = s.part.as_str().as_bytes();
            w.write_all(&(bytes.len() as u32).to_le_bytes())?;
            w.write_all(bytes)?;
            for f in transform_to_ldraw(s.transform) {
                w.write_all(&f.to_le_bytes())?;
            }
        }
        w.flush()?;
    }
    Ok(())
}

/// Encoded size in bytes of one triangle record (color + 3 vertices + normal + culled flag).
const TRI_RECORD: usize = 4 + 4 * 12 + 1;
/// Encoded size in bytes of one edge record (color + main color + 2 vertices).
const EDGE_RECORD: usize = 4 + 4 + 2 * 12;
/// Encoded size in bytes of one optional-line record (color + main color + 4 vertices).
const OPT_RECORD: usize = 4 + 4 + 4 * 12;
/// Minimum encoded size in bytes of one subfile record (name length + empty name + 12 floats).
const SUBFILE_MIN_RECORD: usize = 4 + 12 * 4;

/// Read a `.qbm` file. Any I/O or decode problem (wrong magic, version or fingerprint,
/// truncation, counts larger than the remaining bytes, trailing bytes, bad UTF-8) returns
/// `None`, which callers treat as a cache miss and rebuild.
fn read_cached_mesh(path: &Path, expected_fingerprint: u64) -> Option<FlattenedMesh> {
    let bytes = fs::read(path).ok()?;
    decode_cached_mesh(&bytes, expected_fingerprint)
}

fn decode_cached_mesh(bytes: &[u8], expected_fingerprint: u64) -> Option<FlattenedMesh> {
    let mut r = ByteCursor { buf: bytes };

    if r.take(4)? != CACHE_MAGIC {
        return None;
    }
    if r.u32()? != CACHE_VERSION {
        return None;
    }
    if r.u64()? != expected_fingerprint {
        return None;
    }

    let has_bounds = r.u8()?;
    let bounds = if has_bounds != 0 {
        Some((r.vec3()?, r.vec3()?))
    } else {
        None
    };

    let tri_len = r.count(TRI_RECORD)?;
    let mut triangles = Vec::with_capacity(tri_len);
    for _ in 0..tri_len {
        let color = ColorId(r.u32()?);
        let v0 = r.vec3()?;
        let v1 = r.vec3()?;
        let v2 = r.vec3()?;
        let normal = r.vec3()?;
        let bfc_culled = r.u8()? != 0;
        triangles.push(FlattenedTriangle {
            color,
            vertices: [v0, v1, v2],
            normal,
            bfc_culled,
        });
    }

    let edge_len = r.count(EDGE_RECORD)?;
    let mut edges = Vec::with_capacity(edge_len);
    for _ in 0..edge_len {
        let color = ColorId(r.u32()?);
        let main_color = ColorId(r.u32()?);
        let v1 = r.vec3()?;
        let v2 = r.vec3()?;
        edges.push(FlattenedEdge {
            color,
            main_color,
            v1,
            v2,
        });
    }

    let opt_len = r.count(OPT_RECORD)?;
    let mut optional_lines = Vec::with_capacity(opt_len);
    for _ in 0..opt_len {
        let color = ColorId(r.u32()?);
        let main_color = ColorId(r.u32()?);
        let v1 = r.vec3()?;
        let v2 = r.vec3()?;
        let c1 = r.vec3()?;
        let c2 = r.vec3()?;
        optional_lines.push(FlattenedOptionalLine {
            color,
            main_color,
            v1,
            v2,
            c1,
            c2,
        });
    }

    let sub_len = r.count(SUBFILE_MIN_RECORD)?;
    let mut subfile_refs = Vec::with_capacity(sub_len);
    for _ in 0..sub_len {
        let name_len = r.count(1)?;
        let name = std::str::from_utf8(r.take(name_len)?).ok()?.to_owned();
        let mut raw = [0.0f32; 12];
        for slot in &mut raw {
            *slot = r.f32()?;
        }
        let transform: Affine3A = transform_from_ldraw(raw);
        subfile_refs.push(SubfileVisit {
            part: PartId::new(name),
            transform,
        });
    }

    if !r.buf.is_empty() {
        return None;
    }

    Some(FlattenedMesh {
        triangles,
        edges,
        optional_lines,
        subfile_refs,
        bounds,
        // Meshes with warnings are never written to the cache, so a cached mesh has none.
        warnings: Vec::new(),
    })
}

/// Bounds-checked little-endian reader over an in-memory `.qbm` buffer.
struct ByteCursor<'a> {
    buf: &'a [u8],
}

impl<'a> ByteCursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.buf.len() {
            return None;
        }
        let (head, tail) = self.buf.split_at(n);
        self.buf = tail;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.array()?))
    }

    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_le_bytes(self.array()?))
    }

    fn vec3(&mut self) -> Option<Vec3> {
        Some(Vec3::new(self.f32()?, self.f32()?, self.f32()?))
    }

    /// Read a `u32` element count and reject it unless `count * record_size` bytes remain,
    /// so a corrupt count can never drive an oversized allocation.
    fn count(&mut self, record_size: usize) -> Option<usize> {
        let n = usize::try_from(self.u32()?).ok()?;
        let needed = n.checked_mul(record_size)?;
        (needed <= self.buf.len()).then_some(n)
    }
}

fn write_vec3(w: &mut impl Write, v: Vec3) -> std::io::Result<()> {
    w.write_all(&v.x.to_le_bytes())?;
    w.write_all(&v.y.to_le_bytes())?;
    w.write_all(&v.z.to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(fingerprint: u64) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(CACHE_MAGIC);
        b.extend_from_slice(&CACHE_VERSION.to_le_bytes());
        b.extend_from_slice(&fingerprint.to_le_bytes());
        b.push(0); // no bounds
        b
    }

    #[test]
    fn temp_paths_are_unique_and_carry_the_pid() {
        let target = Path::new("/cache/3001.dat.qbm");
        let a = temp_path_for(target);
        let b = temp_path_for(target);
        assert_ne!(a, b);
        let name = a.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
        assert!(
            name.starts_with(&format!("3001.dat.qbm.{}.", std::process::id())),
            "{name}"
        );
        assert!(name.ends_with(".tmp"), "{name}");
    }

    #[test]
    fn huge_count_is_rejected_without_allocating() {
        let mut b = header(7);
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_cached_mesh(&b, 7).is_none());
    }

    #[test]
    fn huge_subfile_name_length_is_rejected() {
        let mut b = header(7);
        for _ in 0..3 {
            b.extend_from_slice(&0u32.to_le_bytes());
        }
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        b.extend_from_slice(&[0u8; 48]);
        assert!(decode_cached_mesh(&b, 7).is_none());
    }

    #[test]
    fn empty_mesh_round_trips_and_trailing_bytes_are_rejected() {
        let mut b = header(7);
        for _ in 0..4 {
            b.extend_from_slice(&0u32.to_le_bytes());
        }
        assert_eq!(decode_cached_mesh(&b, 7), Some(FlattenedMesh::default()));
        b.push(0);
        assert!(decode_cached_mesh(&b, 7).is_none());
        // Truncated at every length: never panics, always a miss.
        b.pop();
        for len in 0..b.len() {
            assert!(decode_cached_mesh(&b[..len], 7).is_none());
        }
    }

    #[test]
    fn folder_overlay_edits_change_the_fingerprint() {
        let base = std::env::temp_dir().join(format!("qb-fp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let lib = base.join("ldraw");
        let custom = base.join("custom-parts");
        fs::create_dir_all(lib.join("parts")).unwrap();
        fs::create_dir_all(lib.join("p")).unwrap();
        fs::create_dir_all(&custom).unwrap();
        fs::write(lib.join("parts/3001.dat"), "0 Brick 2 x 4\n").unwrap();
        let file = custom.join("custom1.dat");
        fs::write(&file, "0 Custom one\n").unwrap();

        let build = || {
            let mut index = PartIndex::build(LibrarySource::Folder(lib.clone())).unwrap();
            index.merge_overlay_path(&custom).unwrap();
            assert!(index.get("custom1.dat").is_some());
            compute_library_fingerprint(&index).unwrap()
        };
        let before = build();
        assert_eq!(before, build(), "fingerprint must be stable when nothing changes");

        fs::write(&file, "0 Custom one, fixed version\n").unwrap();
        let after = build();
        assert_ne!(before, after, "overlay edit with a different length must invalidate");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn corrupt_qbm_rebuild_is_counted_as_miss_not_hit() {
        let base = std::env::temp_dir().join(format!("qb-corrupt-hit-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let lib = base.join("ldraw");
        let cache_dir = base.join("cache");
        fs::create_dir_all(lib.join("parts")).unwrap();
        fs::write(lib.join("parts/3001.dat"), "0 Brick 2 x 4\n3 16 0 0 0 10 0 0 0 10 0\n").unwrap();

        let index = PartIndex::build(LibrarySource::Folder(lib)).unwrap();
        let cache = BakedMeshCache::new(index, cache_dir).unwrap();
        // Write a corrupt .qbm file where 3001.dat's cache entry lives.
        let qbm_path = cache.part_cache_path_lod("3001.dat", StudDetail::Full);
        fs::write(&qbm_path, b"corrupt-qbm-bytes").unwrap();

        let stats = cache.bake_parts_parallel(&["3001.dat".to_owned()]);
        assert_eq!(stats.cache_hits, 0, "corrupt .qbm must not count as a cache hit");
        assert_eq!(stats.baked, 1);
        assert_eq!(stats.failed, 0);

        // Second run with the freshly written valid .qbm must be a hit (even after clearing memory).
        cache.clear_memory();
        let warm = cache.bake_parts_parallel(&["3001.dat".to_owned()]);
        assert_eq!(warm.cache_hits, 1);
        assert_eq!(warm.baked, 0);

        let _ = fs::remove_dir_all(&base);
    }
}
