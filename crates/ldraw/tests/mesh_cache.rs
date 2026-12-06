//! Tests for the baked mesh cache (issue #9).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_ldraw::{BakedMeshCache, LibrarySource, PartIndex};
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("quickbrick_cache_{tag}_{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn caches_baked_meshes_lazily_in_parallel_and_invalidates_on_library_change() {
    let root = temp_dir("lib");
    let cache_root = temp_dir("out");
    fs::create_dir_all(root.join("parts")).unwrap();
    fs::create_dir_all(root.join("p")).unwrap();

    fs::write(
        root.join("p/stud.dat"),
        "0 Stud\n0 BFC CERTIFY CCW\n3 16 0 0 0 6 0 0 0 0 6\n2 24 0 0 0 6 0 0\n",
    )
    .unwrap();
    fs::write(
        root.join("parts/3001.dat"),
        "0 Brick 2 x 4\n0 BFC CERTIFY CCW\n4 16 -40 24 -20 40 24 -20 40 24 20 -40 24 20\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 stud.dat\n",
    )
    .unwrap();
    fs::write(
        root.join("parts/3002.dat"),
        "0 Brick 2 x 3\n0 BFC CERTIFY CCW\n3 16 -30 24 -20 30 24 -20 30 24 20\n",
    )
    .unwrap();

    let index = PartIndex::build(LibrarySource::Folder(root.clone())).unwrap();
    let cache = BakedMeshCache::new(index, cache_root.clone()).unwrap();
    let fp1 = cache.fingerprint();

    // Cold parallel bake
    let ids = vec!["3001.dat".to_owned(), "3002.dat".to_owned()];
    let cold = cache.bake_parts_parallel(&ids);
    assert_eq!(cold.baked, 2);
    assert_eq!(cold.cache_hits, 0);
    assert_eq!(cold.failed, 0);

    let mesh_cold = cache.get_or_bake("3001.dat").unwrap();
    assert_eq!(mesh_cold.triangles.len(), 3); // 1 quad (2 tris) + 1 stud tri

    // Clear in-memory cache and warm-load from disk `.qbm`
    cache.clear_memory();
    let warm = cache.bake_parts_parallel(&ids);
    assert_eq!(warm.baked, 0);
    assert_eq!(warm.cache_hits, 2);
    assert_eq!(warm.failed, 0);

    let mesh_warm = cache.get_or_bake("3001.dat").unwrap();
    assert_eq!(*mesh_cold, *mesh_warm);

    // Modify the library -> fingerprint changes -> cache invalidates into a new release directory.
    fs::write(
        root.join("parts/3003.dat"),
        "0 Brick 2 x 2\n0 BFC CERTIFY CCW\n3 16 -20 24 -20 20 24 -20 20 24 20\n",
    )
    .unwrap();
    let index2 = PartIndex::build(LibrarySource::Folder(root.clone())).unwrap();
    let cache2 = BakedMeshCache::new(index2, cache_root.clone()).unwrap();
    assert_ne!(fp1, cache2.fingerprint());
    assert_ne!(cache.release_dir(), cache2.release_dir());

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&cache_root);
}

#[test]
fn corrupt_or_truncated_cache_files_are_rebuilt() {
    let root = temp_dir("corrupt_lib");
    let cache_root = temp_dir("corrupt_out");
    fs::create_dir_all(root.join("parts")).unwrap();
    fs::write(
        root.join("parts/3002.dat"),
        "0 Brick 2 x 3\n0 BFC CERTIFY CCW\n3 16 -30 24 -20 30 24 -20 30 24 20\n",
    )
    .unwrap();

    let index = PartIndex::build(LibrarySource::Folder(root.clone())).unwrap();
    let cache = BakedMeshCache::new(index, cache_root.clone()).unwrap();
    let good = cache.get_or_bake("3002.dat").unwrap();
    let qbm = cache.release_dir().join("3002.dat.qbm");
    let valid = fs::read(&qbm).unwrap();

    // Header (magic + version + fingerprint) and bounds flag + 2 x vec3 = 4 + 4 + 8 + 1 + 24.
    let header_len = 4 + 4 + 8 + 1 + 24;

    // Forged: valid header, triangle count 0xFFFFFFFF.
    let mut forged = valid[..header_len].to_vec();
    forged.extend_from_slice(&u32::MAX.to_le_bytes());
    // Truncated: cut in the middle of the triangle records.
    let truncated = valid[..valid.len() - 10].to_vec();

    for bad in [forged, truncated] {
        fs::write(&qbm, &bad).unwrap();
        cache.clear_memory();
        let rebuilt = cache.get_or_bake("3002.dat").unwrap();
        assert_eq!(*rebuilt, *good);
        // The rebuild rewrites a valid file over the corrupt one.
        assert_eq!(fs::read(&qbm).unwrap(), valid);
    }

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&cache_root);
}

#[test]
fn folder_fingerprint_changes_when_mtime_changes_but_size_does_not() {
    let root = temp_dir("mtime_lib");
    let cache_root = temp_dir("mtime_out");
    fs::create_dir_all(root.join("parts")).unwrap();
    let part = root.join("parts/3002.dat");
    fs::write(&part, "0 Brick 2 x 3\n3 16 -30 24 -20 30 24 -20 30 24 20\n").unwrap();
    let set_mtime = |secs: u64| {
        let f = fs::OpenOptions::new().write(true).open(&part).unwrap();
        f.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    };

    set_mtime(1_000_000);
    let fp1 = BakedMeshCache::new(
        PartIndex::build(LibrarySource::Folder(root.clone())).unwrap(),
        cache_root.clone(),
    )
    .unwrap()
    .fingerprint();

    // Same length, different content and mtime.
    fs::write(&part, "0 Brick 2 x 3\n3 16 -30 24 -20 30 24 -20 30 24 21\n").unwrap();
    set_mtime(2_000_000);
    let fp2 = BakedMeshCache::new(
        PartIndex::build(LibrarySource::Folder(root.clone())).unwrap(),
        cache_root.clone(),
    )
    .unwrap()
    .fingerprint();
    assert_ne!(fp1, fp2);

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&cache_root);
}
