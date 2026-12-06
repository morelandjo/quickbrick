//! Nightly / local corpus test against the full official LDraw `complete.zip`.
//!
//! Run with:
//! ```sh
//! cargo xtask fetch-library
//! cargo test -p quickbrick-ldraw --test library_corpus -- --ignored --nocapture
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_ldraw::parse_bytes;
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
