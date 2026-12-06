//! `quickbrick-cli validate` against the real LDraw `complete.zip`.
//!
//! Run with:
//! ```sh
//! cargo xtask fetch-library
//! cargo test --release -p quickbrick-cli --test validate_real_library -- --ignored
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn locate_complete_zip() -> PathBuf {
    if let Ok(path) = std::env::var("QUICKBRICK_LDRAW_ZIP") {
        return PathBuf::from(path);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ldraw/complete.zip")
}

fn validate(model: &PathBuf) -> (bool, String) {
    let zip = locate_complete_zip();
    assert!(
        zip.exists(),
        "{} not found; run `cargo xtask fetch-library` first",
        zip.display()
    );
    let out = Command::new(env!("CARGO_BIN_EXE_quickbrick-cli"))
        .arg("validate")
        .arg(model)
        .arg("--library")
        .arg(&zip)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

fn write_model(tag: &str, body: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("quickbrick_cli_real_{tag}_{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{tag}.ldr"));
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
#[ignore = "requires local LDraw complete.zip (run `cargo xtask fetch-library`)"]
fn stacked_bricks_do_not_collide() {
    let model = write_model(
        "stacked",
        "0 Two stacked 2x4 bricks\n\
         1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n\
         1 1 0 -24 0 1 0 0 0 1 0 0 0 1 3001.dat\n",
    );
    let (ok, text) = validate(&model);
    assert!(ok, "{text}");
    assert!(text.contains("0 collision(s)"), "{text}");
}

#[test]
#[ignore = "requires local LDraw complete.zip (run `cargo xtask fetch-library`)"]
fn simple_model_fixture_does_not_collide() {
    let model = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../crates/ldraw/tests/fixtures/simple_model.ldr");
    let (ok, text) = validate(&model);
    assert!(ok, "{text}");
    assert!(text.contains("0 collision(s)"), "{text}");
}

#[test]
#[ignore = "requires local LDraw complete.zip (run `cargo xtask fetch-library`)"]
fn coincident_bricks_collide() {
    let model = write_model(
        "coincident",
        "0 Two 2x4 bricks in the same place\n\
         1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n\
         1 1 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n",
    );
    let (ok, text) = validate(&model);
    assert!(!ok, "{text}");
    assert!(text.contains("1 collision(s)"), "{text}");
}
