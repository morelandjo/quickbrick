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
        let saved = session.save_model(Some(&out)).unwrap();
        assert!(saved.exists());
        let text = fs::read_to_string(&saved).unwrap();
        assert!(text.contains("0 FILE"));
        assert!(text.contains("3001.dat"));
        let _ = fs::remove_file(&saved);
    }
}
