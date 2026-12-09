//! Nightly / local corpus test against the full official LDraw `complete.zip`.
//!
//! Run with:
//! ```sh
//! cargo xtask fetch-library
//! cargo test -p quickbrick-ldraw --test library_corpus -- --ignored --nocapture
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_core::{ColorId, Vec3};
use quickbrick_ldraw::{
    BakedMeshCache, LibrarySource, PartIndex, PartKind, PartSearchIndex, flatten_part, parse_bytes, parse_str,
    try_write_document,
};
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

fn locate_complete_zip() -> PathBuf {
    if let Ok(path) = std::env::var("QUICKBRICK_LDRAW_ZIP") {
        return PathBuf::from(path);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("ldraw/complete.zip")
}

#[test]
#[ignore = "requires local LDraw complete.zip (run `cargo xtask fetch-library`)"]
fn parses_entire_complete_zip() {
    let zip_path = locate_complete_zip();
    let file = File::open(&zip_path).unwrap_or_else(|e| {
        panic!(
            "could not open {}: {e}\nrun `cargo xtask fetch-library` first",
            zip_path.display()
        )
    });
    let mut archive = zip::ZipArchive::new(file).unwrap();

    let mut parsed_files = 0usize;
    let mut failures: Vec<String> = Vec::new();
    let mut buf = Vec::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().unwrap().into_owned();
        let lower = name.to_ascii_lowercase();
        if !(lower.ends_with(".dat") || lower.ends_with(".ldr") || lower.ends_with(".mpd")) {
            continue;
        }

        buf.clear();
        entry.read_to_end(&mut buf).unwrap();
        parsed_files += 1;

        if let Err(err) = parse_bytes(&buf, Some(&name)) {
            failures.push(err.to_string());
            if failures.len() >= 25 {
                break;
            }
        }
    }

    assert!(parsed_files > 0, "no LDraw files found in {}", zip_path.display());
    assert!(
        failures.is_empty(),
        "failed to parse {} of {parsed_files} files (showing up to 25):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
#[ignore = "requires local LDraw complete.zip (run `cargo xtask fetch-library`)"]
fn indexes_complete_zip_in_place_and_loads_ldconfig() {
    let zip_path = locate_complete_zip();
    let source = LibrarySource::from_path(&zip_path).unwrap();
    let index = PartIndex::build(source).unwrap();

    assert!(index.len() > 15_000, "expected >15,000 entries, got {}", index.len());
    assert!(index.parts().count() > 10_000);

    let brick = index.get("3001.dat").expect("3001.dat missing from index");
    assert_eq!(brick.kind, PartKind::Part);
    assert_eq!(brick.category.as_deref(), Some("Brick"));
    assert!(brick.description.contains("2 x"));

    let stud = index.get("stud.dat").expect("stud.dat missing from index");
    assert_eq!(stud.kind, PartKind::Primitive);

    let colors = index.load_color_table().unwrap();
    assert!(colors.len() > 50, "expected >50 LDConfig colours, got {}", colors.len());
    let trans_clear = colors.resolve(ColorId(47), ColorId(4)).unwrap();
    assert!(trans_clear.alpha < 255);
}

#[test]
#[ignore = "requires local LDraw complete.zip (run `cargo xtask fetch-library`)"]
fn round_trips_sample_of_complete_zip() {
    let zip_path = locate_complete_zip();
    let file = File::open(&zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(file).unwrap();

    let mut checked = 0usize;
    let mut buf = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().unwrap().into_owned();
        if !name.to_ascii_lowercase().ends_with(".dat") {
            continue;
        }
        buf.clear();
        entry.read_to_end(&mut buf).unwrap();

        let doc1 = parse_bytes(&buf, Some(&name)).unwrap();
        let written = try_write_document(&doc1).unwrap();
        let doc2 = parse_str(&written, Some(&name)).unwrap();
        assert_eq!(doc1, doc2, "round-trip mismatch on {name}");

        checked += 1;
        if checked >= 500 {
            break;
        }
    }
    assert_eq!(checked, 500);
}

#[test]
#[ignore = "requires local LDraw complete.zip (run `cargo xtask fetch-library`)"]
fn flattens_3001_from_complete_zip() {
    let zip_path = locate_complete_zip();
    let source = LibrarySource::from_path(&zip_path).unwrap();
    let index = PartIndex::build(source).unwrap();

    let mesh = flatten_part("3001.dat", ColorId(4), &index).unwrap();
    // Exact counts for 3001.dat (2x4 brick) from the official library, 3001.dat header
    // `!LDRAW_ORG Part UPDATE 2026-11` (complete.zip with LDConfig `UPDATE 2026-11-09`).
    // Derived by flattening 3001.dat with this crate (`flatten_part`, recursing through all
    // sub-parts and primitives, quads split into two triangles) and printing the lengths of
    // `triangles`, `edges` and `optional_lines`; two separate release runs gave identical
    // numbers. If a library update changes 3001.dat or a primitive it uses, re-derive them.
    assert_eq!(mesh.triangles.len(), 700, "triangles");
    assert_eq!(mesh.edges.len(), 472, "edges");
    assert_eq!(mesh.optional_lines.len(), 224, "conditional lines");
    assert_eq!(mesh.subfile_refs.len(), 67, "sub-file references");
    assert!(mesh.warnings.is_empty(), "warnings: {:?}", mesh.warnings);

    let stud_refs = mesh
        .subfile_refs
        .iter()
        .filter(|r| r.part.as_str() == "stud.dat")
        .count();
    assert_eq!(stud_refs, 8, "expected 8 top stud.dat refs on 3001.dat");
    let tube_refs = mesh
        .subfile_refs
        .iter()
        .filter(|r| r.part.as_str().starts_with("stud4"))
        .count();
    assert_eq!(tube_refs, 3, "expected 3 underside stud4* tube refs on 3001.dat");

    // 2x4 brick is 80 LDU (X: -40..40) x 40 LDU (Z: -20..20), 24 LDU body + 4 LDU studs (Y: -4..24).
    let (min, max) = mesh.bounds.unwrap();
    assert!((min - Vec3::new(-40.0, -4.0, -20.0)).length() < 0.5, "min={min}");
    assert!((max - Vec3::new(40.0, 24.0, 20.0)).length() < 0.5, "max={max}");
}

#[test]
#[ignore = "requires local LDraw complete.zip (run `cargo xtask fetch-library`)"]
fn benchmark_library_parse_and_bake() {
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    let zip_path = locate_complete_zip();
    let t_idx = Instant::now();
    let index = PartIndex::build(LibrarySource::from_path(&zip_path).unwrap()).unwrap();
    let idx_ms = t_idx.elapsed().as_secs_f64() * 1000.0;
    let total_parts = index.parts().count();
    let total_entries = index.len();

    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let cache_root = std::env::temp_dir().join(format!("quickbrick_bench_{nanos}"));
    let cache = BakedMeshCache::new(index, cache_root.clone()).unwrap();

    // Pick a deterministic sample of 500 top-level parts for cold & warm timing.
    let mut part_ids: Vec<String> = cache.index().parts().map(|p| p.id.as_str().to_owned()).collect();
    part_ids.sort();
    let sample: Vec<String> = part_ids.iter().take(500).cloned().collect();

    let cold = cache.bake_parts_parallel(&sample);
    cache.clear_memory();
    let warm = cache.bake_parts_parallel(&sample);

    println!(
        "BENCH: entries={total_entries} parts={total_parts} index_ms={idx_ms:.1} \
         cold_500_ms={:.1} (baked={}, failed={}) warm_500_ms={:.1} (hits={})",
        cold.elapsed.as_secs_f64() * 1000.0,
        cold.baked,
        cold.failed,
        warm.elapsed.as_secs_f64() * 1000.0,
        warm.cache_hits,
    );

    assert_eq!(cold.failed, 0);
    assert_eq!(warm.cache_hits, sample.len());
    let _ = std::fs::remove_dir_all(&cache_root);
}

#[test]
#[ignore = "requires local LDraw complete.zip (run `cargo xtask fetch-library`)"]
fn benchmark_part_search_under_50ms() {
    use std::time::Instant;

    let zip_path = locate_complete_zip();
    let index = PartIndex::build(LibrarySource::from_path(&zip_path).unwrap()).unwrap();
    let t_build = Instant::now();
    let search = PartSearchIndex::from_part_index(&index);
    let build_ms = t_build.elapsed().as_secs_f64() * 1000.0;

    let queries = ["brick 2 x 4", "3001", "slope 45", "technic pin"];
    let mut worst_ms = 0.0_f64;
    for q in queries {
        let t = Instant::now();
        let hits = search.search(&index, q, None, 50);
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        if ms > worst_ms {
            worst_ms = ms;
        }
        println!("SEARCH_BENCH: query={q:?} hits={} ms={ms:.2}", hits.len());
        assert!(!hits.is_empty(), "expected hits for {q:?}");
    }
    println!(
        "SEARCH_BENCH_SUMMARY: parts={} categories={} build_ms={build_ms:.1} worst_query_ms={worst_ms:.2}",
        search.len(),
        search.categories().len(),
    );
    assert!(worst_ms < 50.0, "search exceeded 50 ms target: worst={worst_ms:.2} ms");
}
