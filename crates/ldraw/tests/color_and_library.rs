//! Tests for LDConfig colour loading (#5) and library locator / part index (#6).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_core::{ColorFinish, ColorId};
use quickbrick_ldraw::{LibrarySource, PartIndex, PartKind, locate_library, parse_ldconfig_str};
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel)
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("quickbrick_{tag}_{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn loads_ldconfig_fixture_and_resolves_colors() {
    let src = fs::read_to_string(fixture_path("ldconfig_sample.ldr")).unwrap();
    let table = parse_ldconfig_str(&src).unwrap();
    assert_eq!(table.len(), 13);

    // Colour 16 inherits parent (Test_Berry = 4)
    let red_main = table.resolve(ColorId::MAIN, ColorId(4)).unwrap();
    assert_eq!(red_main.rgb, [0x8A, 0x1F, 0x4B]);
    assert_eq!(red_main.edge_rgb, [0x2B, 0x2B, 0x3C]);
    assert_eq!(red_main.alpha, 255);

    // Colour 24 resolves to parent's edge colour
    let black_edge = table.resolve(ColorId::EDGE, ColorId(0)).unwrap();
    assert_eq!(black_edge.rgb, [0xA0, 0xA0, 0xA0]);

    // Test_Glass (47) has alpha 100
    let trans = table.resolve(ColorId(47), ColorId(4)).unwrap();
    assert_eq!(trans.alpha, 100);

    // Test_Mirror (334) has Chrome finish
    let chrome = table.resolve(ColorId(334), ColorId(4)).unwrap();
    assert_eq!(chrome.finish, ColorFinish::Chrome);
}

#[test]
fn indexes_folder_and_zip_libraries_identically() {
    let root = temp_dir("lib_test");
    let parts_dir = root.join("parts");
    let sub_dir = parts_dir.join("s");
    let prim_dir = root.join("p");
    fs::create_dir_all(&sub_dir).unwrap();
    fs::create_dir_all(&prim_dir).unwrap();

    let ldconfig = fs::read_to_string(fixture_path("ldconfig_sample.ldr")).unwrap();
    let brick_3001 = "\
0 Brick  2 x  4
0 Name: 3001.dat
0 !LICENSE Redistributable under CCAL version 2.0 : see CAreadme.txt
0 BFC CERTIFY CCW
0 !CATEGORY Basic
0 !KEYWORDS basic, classic, system
0 !KEYWORDS brick 2x4
1 16 0 0 0 1 0 0 0 1 0 0 0 1 s\\3001s01.dat
";
    let plate_3020 = "\
0 Plate  2 x  4
0 Name: 3020.dat
0 !KEYWORDS plate
3 16 0 0 0 10 0 0 0 0 10
";
    let sub_3001s01 = "\
0 ~Brick 2 x 4 Subpart
0 Name: s\\3001s01.dat
3 16 0 0 0 10 0 0 0 0 10
";
    let stud_prim = "\
0 Stud
0 Name: stud.dat
3 16 0 0 0 4 0 0 0 0 4
";

    fs::write(root.join("LDConfig.ldr"), &ldconfig).unwrap();
    fs::write(parts_dir.join("3001.dat"), brick_3001).unwrap();
    fs::write(parts_dir.join("3020.dat"), plate_3020).unwrap();
    fs::write(sub_dir.join("3001s01.dat"), sub_3001s01).unwrap();
    fs::write(prim_dir.join("stud.dat"), stud_prim).unwrap();

    // Create an equivalent ZIP archive with a leading `ldraw/` prefix like official `complete.zip`.
    let zip_path = root.join("complete.zip");
    {
        let file = File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in [
            ("ldraw/LDConfig.ldr", ldconfig.as_str()),
            ("ldraw/parts/3001.dat", brick_3001),
            ("ldraw/parts/3020.dat", plate_3020),
            ("ldraw/parts/s/3001s01.dat", sub_3001s01),
            ("ldraw/p/stud.dat", stud_prim),
        ] {
            zw.start_file(name, opts).unwrap();
            zw.write_all(body.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
    }

    let folder_src = locate_library(Some(&root)).unwrap();
    assert!(matches!(folder_src, LibrarySource::Folder(_)));
    let zip_src = locate_library(Some(&zip_path)).unwrap();
    assert!(matches!(zip_src, LibrarySource::Zip(_)));

    for source in [folder_src, zip_src] {
        let index = PartIndex::build(source).unwrap();
        assert_eq!(index.len(), 4);
        assert_eq!(index.parts().count(), 2);

        let p3001 = index.get("3001.DAT").unwrap();
        assert_eq!(p3001.kind, PartKind::Part);
        assert_eq!(p3001.description, "Brick  2 x  4");
        assert_eq!(p3001.category.as_deref(), Some("Basic"));
        assert_eq!(p3001.keywords, vec!["basic", "classic", "system", "brick 2x4"]);

        // Category inferred from first word of description when `!CATEGORY` is absent.
        let p3020 = index.get("3020.dat").unwrap();
        assert_eq!(p3020.category.as_deref(), Some("Plate"));

        // Backslash + case-insensitive lookup for subpart.
        let sub = index.get("S\\3001S01.DAT").unwrap();
        assert_eq!(sub.kind, PartKind::Subpart);

        // Primitive lookup and raw byte reading.
        let stud = index.get("stud.dat").unwrap();
        assert_eq!(stud.kind, PartKind::Primitive);
        let raw = index.read_entry_bytes("3001.dat").unwrap();
        assert!(String::from_utf8_lossy(&raw).contains("3001s01.dat"));

        // LDConfig loads directly into ColorTable.
        let colors = index.load_color_table().unwrap();
        assert_eq!(colors.len(), 13);
        assert_eq!(
            colors.resolve(ColorId::MAIN, ColorId(4)).unwrap().rgb,
            [0x8A, 0x1F, 0x4B]
        );
    }

    let _ = fs::remove_dir_all(&root);
}
