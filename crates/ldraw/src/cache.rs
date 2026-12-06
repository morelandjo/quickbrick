//! Per-library-release, lazy, parallel baked mesh cache (issue #9).
//!
//! Flattened part meshes are stored as compact binary `.qbm` files under a directory keyed
//! by a deterministic fingerprint of the LDraw library release. Any change to the library
//! changes the fingerprint and invalidates stale cache entries automatically.

use crate::flatten::{
    FlattenedEdge, FlattenedMesh, FlattenedOptionalLine, FlattenedTriangle, SubfileVisit, flatten_part,
};
use crate::library::{LibraryError, LibrarySource, PartIndex};
use quickbrick_core::{Affine3A, ColorId, PartId, Vec3, transform_from_ldraw, transform_to_ldraw};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

const CACHE_MAGIC: &[u8; 4] = b"QBM1";
const CACHE_VERSION: u32 = 1;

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
    memory: Mutex<HashMap<String, Arc<FlattenedMesh>>>,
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

    /// Return the flattened mesh for `part_id`, loading from memory or disk cache if available,
    /// or flattening lazily and persisting to disk on a cache miss.
    pub fn get_or_bake(&self, part_id: &str) -> Result<Arc<FlattenedMesh>, LibraryError> {
        let key = normalise_key(part_id);
        {
            let mem = self.memory.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(mesh) = mem.get(&key) {
                return Ok(Arc::clone(mesh));
            }
        }

        let disk_path = self.part_cache_path(&key);
        if let Some(mesh) = read_cached_mesh(&disk_path, self.fingerprint) {
            let arc = Arc::new(mesh);
            let mut mem = self.memory.lock().unwrap_or_else(PoisonError::into_inner);
            mem.insert(key, Arc::clone(&arc));
            return Ok(arc);
        }

        let mesh = flatten_part(&key, ColorId::MAIN, &self.index)?;
        // Best-effort write to disk cache (ignore concurrent write races).
        if mesh.warnings.is_empty() {
            let _ = write_cached_mesh(&disk_path, self.fingerprint, &mesh);
        }

        let arc = Arc::new(mesh);
        let mut mem = self.memory.lock().unwrap_or_else(PoisonError::into_inner);
        mem.insert(key, Arc::clone(&arc));
        Ok(arc)
    }

    /// Clear only the in-memory cache (keeping on-disk `.qbm` files for warm-load testing).
    pub fn clear_memory(&self) {
        let mut mem = self.memory.lock().unwrap_or_else(PoisonError::into_inner);
        mem.clear();
    }

    /// Bake a slice of part IDs in parallel across available CPU cores.
    pub fn bake_parts_parallel(&self, part_ids: &[String]) -> BakeStats {
        let start = Instant::now();
        if part_ids.is_empty() {
            return BakeStats {
                elapsed: start.elapsed(),
                ..BakeStats::default()
            };
        }

        let threads = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .min(part_ids.len());

        let chunk_size = part_ids.len().div_ceil(threads);
        let totals = Mutex::new((0usize, 0usize, 0usize));

        std::thread::scope(|scope| {
            for chunk in part_ids.chunks(chunk_size) {
                let totals_ref = &totals;
                scope.spawn(move || {
                    let mut baked = 0usize;
                    let mut hits = 0usize;
                    let mut failed = 0usize;
                    for id in chunk {
                        let key = normalise_key(id);
                        let path = self.part_cache_path(&key);
                        let was_on_disk = path.exists();
                        match self.get_or_bake(&key) {
                            Ok(_) => {
                                if was_on_disk {
                                    hits += 1;
                                } else {
                                    baked += 1;
                                }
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

    fn part_cache_path(&self, norm_key: &str) -> PathBuf {
        let safe: String = norm_key
            .chars()
            .map(|c| match c {
                'a'..='z' | '0'..='9' | '-' | '_' | '.' => c,
                _ => '_',
            })
            .collect();
        self.release_dir.join(format!("{safe}.qbm"))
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
        LibrarySource::Folder(root) => {
            mix(&mut h, b"dir:");
            // Mix sorted entry names and file sizes so any file edit invalidates the cache.
            let mut items: Vec<(&str, u64)> = Vec::with_capacity(index.len());
            for entry in index.entries() {
                let len = fs::metadata(root.join(&entry.archive_path))
                    .map(|m| m.len())
                    .unwrap_or(0);
                items.push((entry.id.as_str(), len));
            }
            items.sort_unstable_by_key(|(id, _)| *id);
            for (id, len) in items {
                mix(&mut h, id.as_bytes());
                mix(&mut h, &len.to_le_bytes());
            }
        }
    }

    mix(&mut h, &(index.len() as u64).to_le_bytes());
    Ok(h)
}

fn write_cached_mesh(path: &Path, fingerprint: u64, mesh: &FlattenedMesh) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("qbm.{:?}.tmp", std::thread::current().id()));
    {
        let file = File::create(&tmp)?;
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
            write_vec3(&mut w, e.v1)?;
            write_vec3(&mut w, e.v2)?;
        }

        // Optional lines
        w.write_all(&(mesh.optional_lines.len() as u32).to_le_bytes())?;
        for o in &mesh.optional_lines {
            w.write_all(&o.color.0.to_le_bytes())?;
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
    fs::rename(&tmp, path)?;
    Ok(())
}

fn read_cached_mesh(path: &Path, expected_fingerprint: u64) -> Option<FlattenedMesh> {
    let file = File::open(path).ok()?;
    let mut r = BufReader::new(file);

    let mut magic = [0u8; 4];
    r.read_exact(&mut magic).ok()?;
    if &magic != CACHE_MAGIC {
        return None;
    }
    let version = read_u32(&mut r)?;
    if version != CACHE_VERSION {
        return None;
    }
    let fp = read_u64(&mut r)?;
    if fp != expected_fingerprint {
        return None;
    }

    let has_bounds = read_u8(&mut r)?;
    let bounds = if has_bounds != 0 {
        Some((read_vec3(&mut r)?, read_vec3(&mut r)?))
    } else {
        None
    };

    let tri_len = read_u32(&mut r)? as usize;
    let mut triangles = Vec::with_capacity(tri_len);
    for _ in 0..tri_len {
        let color = ColorId(read_u32(&mut r)?);
        let v0 = read_vec3(&mut r)?;
        let v1 = read_vec3(&mut r)?;
        let v2 = read_vec3(&mut r)?;
        let normal = read_vec3(&mut r)?;
        let bfc_culled = read_u8(&mut r)? != 0;
        triangles.push(FlattenedTriangle {
            color,
            vertices: [v0, v1, v2],
            normal,
            bfc_culled,
        });
    }

    let edge_len = read_u32(&mut r)? as usize;
    let mut edges = Vec::with_capacity(edge_len);
    for _ in 0..edge_len {
        let color = ColorId(read_u32(&mut r)?);
        let v1 = read_vec3(&mut r)?;
        let v2 = read_vec3(&mut r)?;
        edges.push(FlattenedEdge { color, v1, v2 });
    }

    let opt_len = read_u32(&mut r)? as usize;
    let mut optional_lines = Vec::with_capacity(opt_len);
    for _ in 0..opt_len {
        let color = ColorId(read_u32(&mut r)?);
        let v1 = read_vec3(&mut r)?;
        let v2 = read_vec3(&mut r)?;
        let c1 = read_vec3(&mut r)?;
        let c2 = read_vec3(&mut r)?;
        optional_lines.push(FlattenedOptionalLine { color, v1, v2, c1, c2 });
    }

    let sub_len = read_u32(&mut r)? as usize;
    let mut subfile_refs = Vec::with_capacity(sub_len);
    for _ in 0..sub_len {
        let name_len = read_u32(&mut r)? as usize;
        let mut name_bytes = vec![0u8; name_len];
        r.read_exact(&mut name_bytes).ok()?;
        let name = String::from_utf8(name_bytes).ok()?;
        let mut raw = [0.0f32; 12];
        for slot in &mut raw {
            *slot = read_f32(&mut r)?;
        }
        let transform: Affine3A = transform_from_ldraw(raw);
        subfile_refs.push(SubfileVisit {
            part: PartId::new(name),
            transform,
        });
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

fn write_vec3(w: &mut impl Write, v: Vec3) -> std::io::Result<()> {
    w.write_all(&v.x.to_le_bytes())?;
    w.write_all(&v.y.to_le_bytes())?;
    w.write_all(&v.z.to_le_bytes())
}

fn read_u8(r: &mut impl Read) -> Option<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b).ok()?;
    Some(b[0])
}

fn read_u32(r: &mut impl Read) -> Option<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> Option<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b).ok()?;
    Some(u64::from_le_bytes(b))
}

fn read_f32(r: &mut impl Read) -> Option<f32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b).ok()?;
    Some(f32::from_le_bytes(b))
}

fn read_vec3(r: &mut impl Read) -> Option<Vec3> {
    Some(Vec3::new(read_f32(r)?, read_f32(r)?, read_f32(r)?))
}
