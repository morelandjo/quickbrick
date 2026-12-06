//! Tests for the LDCad Shadow Library locator (D5). Fixtures are hand-written, not library data.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_ldraw::{LibrarySource, ShadowLibrary, locate_shadow_library};
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("quickbrick_shadow_{tag}_{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

const STUD: &str = "0 test stud shadow\n0 !LDCAD SNAP_CYL [gender=M] [secs=R 6 4]\n";
const SUB: &str = "0 test subpart shadow\n0 !LDCAD SNAP_CLEAR\n";
const PART: &str = "0 test part shadow\n";

#[test]
fn reads_github_archive_zip_with_branch_root() {
    let root = temp_dir("zip");
    let zip_path = root.join("shadow.zip");
    {
        let mut zw = zip::ZipWriter::new(File::create(&zip_path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.add_directory("LDCadShadowLibrary-main/", opts).unwrap();
        for (name, body) in [
            ("LDCadShadowLibrary-main/p/stud.dat", STUD),
            ("LDCadShadowLibrary-main/parts/s/9999s01.dat", SUB),
            ("LDCadShadowLibrary-main/parts/9999.dat", PART),
            ("LDCadShadowLibrary-main/README.md", "readme"),
        ] {
            zw.start_file(name, opts).unwrap();
            zw.write_all(body.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
    }

    let lib = locate_shadow_library(Some(&zip_path)).unwrap();
    assert!(matches!(lib.source(), LibrarySource::Zip(_)));
    assert_eq!(lib.len(), 3);
    assert_eq!(lib.read_text("STUD.DAT").unwrap().as_deref(), Some(STUD));
    assert_eq!(lib.read_text("s\\9999s01.dat").unwrap().as_deref(), Some(SUB));
    assert_eq!(lib.read_text("9999.dat").unwrap().as_deref(), Some(PART));
    assert_eq!(lib.read_text("3001.dat").unwrap(), None);
    fs::remove_dir_all(&root).ok();
}

#[test]
fn reads_unpacked_folder_directly_or_one_level_down() {
    let root = temp_dir("folder");
    let lib_root = root.join("LDCadShadowLibrary-main");
    fs::create_dir_all(lib_root.join("p")).unwrap();
    fs::create_dir_all(lib_root.join("parts/s")).unwrap();
    fs::write(lib_root.join("p/stud.dat"), STUD).unwrap();
    fs::write(lib_root.join("parts/s/9999s01.dat"), SUB).unwrap();

    for path in [&lib_root, &root] {
        let lib = ShadowLibrary::open(path).unwrap();
        assert!(matches!(lib.source(), LibrarySource::Folder(_)));
        assert!(lib.contains("stud.dat"));
        assert_eq!(lib.read_text("s/9999s01.dat").unwrap().as_deref(), Some(SUB));
    }

    let empty = temp_dir("empty");
    assert!(ShadowLibrary::open(&empty).is_err());
    fs::remove_dir_all(&root).ok();
    fs::remove_dir_all(&empty).ok();
}
