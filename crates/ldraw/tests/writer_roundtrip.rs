//! Round-trip tests for the LDraw writer (issue #4).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_ldraw::{parse_str, write_document};
use std::path::PathBuf;

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel)
}

#[test]
fn round_trips_all_valid_fixtures() {
    let fixtures = [
        "simple_model.ldr",
        "synthetic_part.dat",
        "multi_part.mpd",
        "ldconfig_sample.ldr",
        "edge_cases.ldr",
    ];

    for name in fixtures {
        let src = std::fs::read_to_string(fixture_path(name)).unwrap();
        let doc1 = parse_str(&src, Some(name)).unwrap();
        let written1 = write_document(&doc1);
        let doc2 = parse_str(&written1, Some(name)).unwrap();
        assert_eq!(doc1, doc2, "parse -> write -> parse mismatch on fixture {name}");

        // Second write should be byte-identical to the first normalising write.
        let written2 = write_document(&doc2);
        assert_eq!(
            written1, written2,
            "writer is not byte-stable after one normalising write on {name}"
        );
    }
}
