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
