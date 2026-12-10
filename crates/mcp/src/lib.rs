//! MCP (Model Context Protocol) tool layer over the core command API (issue #35).
//!
//! Layer 2. Uses the official `rmcp` crate over stdio transport. Each mutating tool maps 1:1
//! onto a [`quickbrick_core::Command`] executed through [`quickbrick_core::CommandStack`].
//! Has no dependency on `quickbrick-render` or any UI crate (enforced by `cargo xtask layers`).

pub mod server;
pub mod session;

pub use server::{QuickBrickMcpServer, serve_stdio};
pub use session::{AddPartOutput, ModelDescription, ModelSession, PartSummary, PlacementSummary};

/// Description of one MCP tool, as listed to clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolInfo {
    pub name: &'static str,
    pub description: &'static str,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn tool_info_holds_fields() {
        let t = ToolInfo {
            name: "place_part",
            description: "Place a part",
        };
        assert_eq!(t.name, "place_part");

        let server = QuickBrickMcpServer::new(ModelSession::new(None));
        let names = server.tool_names();
        assert_eq!(names.len(), 12);
        assert!(names.iter().any(|n| n == "part_add"));
        assert!(names.iter().any(|n| n == "model_save"));
    }

    #[test]
    fn session_builds_snapped_model_recolours_undoes_and_saves_mpd() {
        let mut session = ModelSession::new(None);
        // Place base brick at origin.
        let b1 = session
            .add_part("3001.dat", 4, [0.0, 0.0, 0.0], 0.0, true, true)
            .unwrap();
        assert_eq!(b1.placement.id, 1);

        // Place second brick slightly off above b1 -> snaps to (0, -24, 0) with 8 matched studs.
        let b2 = session
            .add_part("3001.dat", 14, [3.0, -21.0, -2.0], 0.0, true, true)
            .unwrap();
        assert_eq!(b2.snapped_to, Some(1));
        assert_eq!(b2.matched_pairs, 8);
        assert_eq!(b2.placement.position, [0.0, -24.0, 0.0]);

        // Overlapping placement is rejected by collision check.
        assert!(
            session
                .add_part("3001.dat", 1, [0.0, -10.0, 0.0], 0.0, false, true)
                .is_err()
        );

        // Recolour and undo/redo work through CommandStack.
        let recoloured = session.recolour_part(2, 1).unwrap();
        assert_eq!(recoloured.color, 1);
        assert!(session.undo().unwrap());
        assert_eq!(session.describe_model().placements[1].color, 14);
        assert!(session.redo().unwrap());
        assert_eq!(session.describe_model().placements[1].color, 1);

        // Save to a temporary `.mpd` and verify it parses cleanly.
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let out = std::env::temp_dir().join(format!("quickbrick_mcp_{nanos}.mpd"));
        let saved = session.save_model(Some(&out), false).unwrap();
        assert!(saved.exists());
        let text = fs::read_to_string(&saved).unwrap();
        assert!(text.contains("0 FILE"));
        assert!(text.contains("3001.dat"));
        let _ = fs::remove_file(&saved);
    }

    #[test]
    fn opening_scaled_1000_model_errors_fast_and_non_finite_input_is_rejected() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("quickbrick_mcp_big_{nanos}.ldr"));
        fs::write(&path, "1 16 0 0 0 1000 0 0 0 1000 0 0 0 1000 3001.dat\n").unwrap();
        let mut session = ModelSession::new(None);
        let started = std::time::Instant::now();
        let err = session.open_model(&path).unwrap_err();
        let _ = fs::remove_file(&path);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(err.contains(":1:"), "{err}");
        assert_eq!(session.model().len(), 0);

        assert!(
            session
                .add_part("3001.dat", 4, [f32::INFINITY, 0.0, 0.0], 0.0, true, true)
                .is_err()
        );
        session
            .add_part("3001.dat", 4, [0.0, 0.0, 0.0], 0.0, false, true)
            .unwrap();
        assert!(session.move_part(1, [0.0, f32::NAN, 0.0], false, true).is_err());
        assert!(session.rotate_part(1, f32::INFINITY, true).is_err());
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("quickbrick_mcp_{tag}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn model_paths_require_ldr_or_mpd_extension() {
        let dir = temp_dir("ext");
        let mut session = ModelSession::new(None);
        assert!(session.new_model(Some(&dir.join("x.txt")), false).is_err());
        assert!(session.open_model(&dir.join("x.dat")).is_err());
        assert!(session.save_model(Some(&dir.join("x")), false).is_err());
        assert!(session.save_model(Some(&dir.join("x.LDR")), false).is_ok());
        assert!(session.save_model(Some(&dir.join("y.mpd")), false).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_over_an_existing_file_needs_overwrite_except_for_the_open_file() {
        let dir = temp_dir("overwrite");
        let existing = dir.join("existing.ldr");
        fs::write(&existing, "0 keep me\n").unwrap();

        let mut session = ModelSession::new(None);
        let err = session.save_model(Some(&existing), false).unwrap_err();
        assert!(err.contains("overwrite"), "{err}");
        assert_eq!(fs::read_to_string(&existing).unwrap(), "0 keep me\n");

        assert!(session.new_model(Some(&existing), false).is_err());
        session.new_model(Some(&existing), true).unwrap();
        session.save_model(None, false).unwrap();
        assert!(fs::read_to_string(&existing).unwrap().contains("0 FILE"));

        // A file this session opened may be saved back without overwrite.
        let other = dir.join("other.ldr");
        fs::write(&other, "1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n").unwrap();
        session.open_model(&other).unwrap();
        session.save_model(None, false).unwrap();
        // ...but a different existing file still needs it.
        assert!(session.save_model(Some(&existing), false).is_err());
        session.save_model(Some(&existing), true).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_open_and_save_keep_embedded_custom_parts() {
        let dir = temp_dir("custom-parts");
        let input = dir.join("custom.mpd");
        fs::write(
            &input,
            "0 FILE main.ldr\n\
             1 4 0 0 0 1 0 0 0 1 0 0 0 1 bl_5850.dat\n\
             0 FILE bl_5850.dat\n\
             3 16 0 0 0 1 0 0 0 0 1\n\
             1 16 0 0 0 1 0 0 0 1 0 0 0 1 s/bl_5850s01.dat\n\
             0 FILE s/bl_5850s01.dat\n\
             3 16 0 0 0 2 0 0 0 0 2\n",
        )
        .unwrap();
        let mut session = ModelSession::new(None);
        let desc = session.open_model(&input).unwrap();
        assert_eq!(desc.placement_count, 1, "the custom part is placed, not expanded");

        let out = dir.join("saved.mpd");
        session.save_model(Some(&out), false).unwrap();
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.contains("0 FILE bl_5850.dat"), "{text}");
        assert!(text.contains("0 FILE s/bl_5850s01.dat"), "{text}");

        // A new model drops the previous file's custom parts.
        session.new_model(None, false).unwrap();
        session.save_model(Some(&out), true).unwrap();
        assert!(!fs::read_to_string(&out).unwrap().contains("bl_5850"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_replaces_the_file_by_rename_and_leaves_no_temp_files() {
        let dir = temp_dir("atomic-save");
        let target = dir.join("model.mpd");
        fs::write(&target, "0 old contents\n").unwrap();
        let mut session = ModelSession::new(None);
        session.new_model(Some(&target), true).unwrap();
        session.save_model(None, false).unwrap();
        session.save_model(None, false).unwrap();

        let text = fs::read_to_string(&target).unwrap();
        assert!(text.contains("0 FILE"), "{text}");
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["model.mpd"], "temporary save files left behind");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn colliding_pairs_reports_overlapping_placements_only() {
        let mut session = ModelSession::new(None);
        session
            .add_part("3001.dat", 4, [0.0, 0.0, 0.0], 0.0, false, true)
            .unwrap();
        session
            .add_part("3001.dat", 4, [80.0, 0.0, 0.0], 0.0, false, true)
            .unwrap();
        assert!(session.colliding_pairs().is_empty());
        // Overlaps the first brick by half its length.
        session
            .add_part("3001.dat", 4, [40.0, 0.0, 0.0], 0.0, false, false)
            .unwrap();
        assert_eq!(session.colliding_pairs(), [(1, 3), (2, 3)]);
    }

    #[test]
    fn root_confines_paths_after_canonicalisation() {
        let base = temp_dir("root");
        let root = base.join("root");
        fs::create_dir_all(root.join("sub")).unwrap();
        let outside = base.join("outside.ldr");
        fs::write(&outside, "1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n").unwrap();

        let mut session = ModelSession::new(None);
        session.set_root(&root).unwrap();

        // Relative paths resolve inside the root, including new subdirectories.
        let saved = session
            .save_model(Some(std::path::Path::new("sub/new/a.mpd")), false)
            .unwrap();
        assert!(saved.starts_with(root.canonicalize().unwrap()));
        assert!(saved.exists());

        assert!(session.open_model(&outside).is_err());
        assert!(session.open_model(std::path::Path::new("../outside.ldr")).is_err());
        assert!(
            session
                .save_model(Some(std::path::Path::new("../escape.ldr")), false)
                .is_err()
        );
        assert!(
            session
                .save_model(Some(std::path::Path::new("missing/../../escape.ldr")), false)
                .is_err()
        );
        assert!(session.new_model(Some(&base.join("x.ldr")), false).is_err());
        assert!(!base.join("escape.ldr").exists());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&base, root.join("link")).unwrap();
            assert!(session.open_model(std::path::Path::new("link/outside.ldr")).is_err());
            assert!(
                session
                    .save_model(Some(std::path::Path::new("link/escape.ldr")), false)
                    .is_err()
            );
            assert!(!base.join("escape.ldr").exists());
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn path_tool_descriptions_mention_local_filesystem_permissions() {
        let server = QuickBrickMcpServer::new(ModelSession::new(None));
        for name in ["model_new", "model_open", "model_save"] {
            let description = server.tool_description(name).unwrap();
            assert!(description.contains("local filesystem paths"), "{name}: {description}");
            assert!(description.contains("--root"), "{name}: {description}");
        }
    }

    #[test]
    fn part_names_with_control_characters_are_rejected() {
        let mut session = ModelSession::new(None);
        for bad in [
            "3001.dat\n0 NOFILE",
            "3001.dat\r",
            "30\u{0}01.dat",
            "",
            "  ",
            " 3001.dat",
        ] {
            assert!(
                session.add_part(bad, 4, [0.0, 0.0, 0.0], 0.0, false, false).is_err(),
                "{bad:?} accepted"
            );
        }
        assert_eq!(session.model().len(), 0);
    }

    #[test]
    fn without_library_the_placeholder_fallback_is_reported() {
        let mut session = ModelSession::new(None);
        let out = session
            .add_part("9999.dat", 4, [0.0, 0.0, 0.0], 0.0, false, true)
            .unwrap();
        assert_eq!(out.note.as_deref(), Some(session::NO_LIBRARY_NOTE));
        let json = serde_json::to_string(&out).unwrap();
        assert!(json.contains("placeholder"), "{json}");
    }

    #[test]
    fn with_library_unknown_parts_are_rejected() {
        let dir = temp_dir("lib");
        fs::create_dir_all(dir.join("parts")).unwrap();
        fs::write(
            dir.join("parts/3001.dat"),
            "0 Brick 2x4\n4 16 -40 0 -20 40 0 -20 40 24 20 -40 24 20\n",
        )
        .unwrap();
        let index = quickbrick_ldraw::PartIndex::build(quickbrick_ldraw::LibrarySource::Folder(dir.clone())).unwrap();
        let mut session = ModelSession::new(Some(index));
        let found = session.search_parts("brick", 10).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "3001.dat");

        let err = session
            .add_part("9999.dat", 4, [0.0, 0.0, 0.0], 0.0, false, true)
            .unwrap_err();
        assert!(err.contains("not in the loaded LDraw library"), "{err}");

        let out = session
            .add_part("3001.dat", 4, [0.0, 0.0, 0.0], 0.0, false, true)
            .unwrap();
        assert!(out.note.is_none());
        let json = serde_json::to_string(&out).unwrap();
        assert!(!json.contains("note"), "{json}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_part_added_to_a_stepped_model_joins_the_last_step() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("quickbrick_mcp_steps_{nanos}.ldr"));
        fs::write(
            &path,
            "1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n0 STEP\n1 4 0 -24 0 1 0 0 0 1 0 0 0 1 3001.dat\n",
        )
        .unwrap();
        let mut session = ModelSession::new(None);
        session.open_model(&path).unwrap();
        session
            .add_part("3001.dat", 1, [0.0, -48.0, 0.0], 0.0, false, true)
            .unwrap();
        session.save_model(None, false).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let model = quickbrick_ldraw::open_model_str(&text, Some("steps.ldr")).unwrap();
        let steps: Vec<u32> = model.placements().iter().map(|p| p.step).collect();
        assert_eq!(steps, [0, 1, 1], "{text}");
    }
}
