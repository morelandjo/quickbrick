//! Stdio MCP server built on the official `rmcp` SDK (issue #35).

use crate::session::ModelSession;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ModelNewArgs {
    /// Optional `.ldr`/`.mpd` path on the local filesystem to associate with the new model.
    pub file_path: Option<String>,
    /// Allow a later save to replace an existing file at `file_path` (default `false`).
    pub overwrite: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ModelOpenArgs {
    /// Local filesystem path to an existing `.ldr` or `.mpd` file.
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PartSearchArgs {
    /// Whitespace-separated search terms (part number, name, category, or keywords).
    pub query: String,
    /// Maximum number of results to return (default 20, max 100).
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PartAddArgs {
    /// LDraw part identifier (e.g. `3001.dat`).
    pub part: String,
    /// LDraw colour code (e.g. `4` for Red, `14` for Yellow).
    pub color: u32,
    /// Target `[x, y, z]` position in LDraw units (LDU, `-Y` up).
    pub position: [f32; 3],
    /// Optional rotation around the vertical Y axis in degrees (default `0`).
    pub rotation_y_deg: Option<f32>,
    /// Snap stud-to-tube (with grid fallback) near `position` (default `true`).
    pub snap: Option<bool>,
    /// Reject colliding placements (default `true`).
    pub check_collision: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PartMoveArgs {
    /// Placement ID returned by `part_add` or `model_describe`.
    pub id: u64,
    /// Target `[x, y, z]` position in LDU.
    pub position: [f32; 3],
    /// Snap stud-to-tube (with grid fallback) near `position` (default `true`).
    pub snap: Option<bool>,
    /// Reject colliding moves (default `true`).
    pub check_collision: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PartRotateArgs {
    /// Placement ID to rotate.
    pub id: u64,
    /// Rotation delta around the vertical Y axis in degrees (e.g. `90`).
    pub delta_y_deg: f32,
    /// Reject colliding rotations (default `true`).
    pub check_collision: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PartRecolourArgs {
    /// Placement ID to recolour.
    pub id: u64,
    /// New LDraw colour code.
    pub color: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PartRemoveArgs {
    /// Placement ID to remove.
    pub id: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ModelSaveArgs {
    /// Optional local `.ldr`/`.mpd` output path (defaults to the currently open/associated path).
    pub path: Option<String>,
    /// Replace an existing file other than the one this session opened or last saved (default `false`).
    pub overwrite: Option<bool>,
}

/// Note appended to every tool description that takes a path.
macro_rules! path_note {
    () => {
        " Paths are local filesystem paths, read and written with the permissions of the user running \
         the server; when the server was started with --root, they must resolve inside that directory \
         and relative paths are resolved against it. Only .ldr and .mpd extensions are accepted."
    };
}

/// QuickBrick MCP server exposing core model commands over `rmcp`.
#[derive(Clone)]
pub struct QuickBrickMcpServer {
    session: Arc<Mutex<ModelSession>>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl QuickBrickMcpServer {
    pub fn new(session: ModelSession) -> Self {
        Self {
            session: Arc::new(Mutex::new(session)),
            tool_router: Self::tool_router(),
        }
    }

    /// Return the list of registered MCP tool names.
    pub fn tool_names(&self) -> Vec<String> {
        self.tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.into_owned())
            .collect()
    }

    /// Return the description of a registered tool, if it exists.
    pub fn tool_description(&self, name: &str) -> Option<String> {
        self.tool_router
            .list_all()
            .into_iter()
            .find(|t| t.name == name)
            .and_then(|t| t.description.map(|d| d.into_owned()))
    }

    fn lock_session(&self) -> std::sync::MutexGuard<'_, ModelSession> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[tool(description = concat!(
        "Create a new empty QuickBrick model, optionally associated with a file path. Refuses an \
         existing file unless overwrite is true.",
        path_note!()
    ))]
    fn model_new(&self, Parameters(args): Parameters<ModelNewArgs>) -> Result<String, String> {
        let mut s = self.lock_session();
        let path = args.file_path.map(PathBuf::from);
        let desc = s.new_model(path.as_deref(), args.overwrite.unwrap_or(false))?;
        serde_json::to_string_pretty(&desc).map_err(|e| e.to_string())
    }

    #[tool(description = concat!("Open an existing .ldr or .mpd model file.", path_note!()))]
    fn model_open(&self, Parameters(args): Parameters<ModelOpenArgs>) -> Result<String, String> {
        let mut s = self.lock_session();
        let desc = s.open_model(&PathBuf::from(args.path))?;
        serde_json::to_string_pretty(&desc).map_err(|e| e.to_string())
    }

    #[tool(description = "Search the LDraw parts library by number, name, category, or keywords")]
    fn part_search(&self, Parameters(args): Parameters<PartSearchArgs>) -> Result<String, String> {
        let s = self.lock_session();
        let results = s.search_parts(&args.query, args.limit.unwrap_or(20))?;
        serde_json::to_string_pretty(&results).map_err(|e| e.to_string())
    }

    #[tool(description = "Add a part to the model with optional stud-to-tube snapping and collision check")]
    fn part_add(&self, Parameters(args): Parameters<PartAddArgs>) -> Result<String, String> {
        let mut s = self.lock_session();
        let out = s.add_part(
            &args.part,
            args.color,
            args.position,
            args.rotation_y_deg.unwrap_or(0.0),
            args.snap.unwrap_or(true),
            args.check_collision.unwrap_or(true),
        )?;
        serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
    }

    #[tool(description = "Move an existing part by PlacementId (undoable)")]
    fn part_move(&self, Parameters(args): Parameters<PartMoveArgs>) -> Result<String, String> {
        let mut s = self.lock_session();
        let out = s.move_part(
            args.id,
            args.position,
            args.snap.unwrap_or(true),
            args.check_collision.unwrap_or(true),
        )?;
        serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
    }

    #[tool(description = "Rotate an existing part around the vertical Y axis in degrees (undoable)")]
    fn part_rotate(&self, Parameters(args): Parameters<PartRotateArgs>) -> Result<String, String> {
        let mut s = self.lock_session();
        let out = s.rotate_part(args.id, args.delta_y_deg, args.check_collision.unwrap_or(true))?;
        serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
    }

    #[tool(description = "Recolour an existing part by PlacementId (undoable)")]
    fn part_recolour(&self, Parameters(args): Parameters<PartRecolourArgs>) -> Result<String, String> {
        let mut s = self.lock_session();
        let out = s.recolour_part(args.id, args.color)?;
        serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
    }

    #[tool(description = "Remove an existing part by PlacementId (undoable)")]
    fn part_remove(&self, Parameters(args): Parameters<PartRemoveArgs>) -> Result<String, String> {
        let mut s = self.lock_session();
        let id = s.remove_part(args.id)?;
        to_json(&serde_json::json!({ "removed_id": id }))
    }

    #[tool(description = "Undo the most recent model edit")]
    fn model_undo(&self) -> Result<String, String> {
        let mut s = self.lock_session();
        let undone = s.undo()?;
        to_json(&serde_json::json!({ "undone": undone }))
    }

    #[tool(description = "Redo the most recently undone model edit")]
    fn model_redo(&self) -> Result<String, String> {
        let mut s = self.lock_session();
        let redone = s.redo()?;
        to_json(&serde_json::json!({ "redone": redone }))
    }

    #[tool(description = "Describe the current model and all placed parts")]
    fn model_describe(&self) -> Result<String, String> {
        let s = self.lock_session();
        let desc = s.describe_model();
        serde_json::to_string_pretty(&desc).map_err(|e| e.to_string())
    }

    #[tool(description = concat!(
        "Save the current model as LDraw MPD text. Refuses to replace an existing file other than \
         the one this session opened or last saved unless overwrite is true.",
        path_note!()
    ))]
    fn model_save(&self, Parameters(args): Parameters<ModelSaveArgs>) -> Result<String, String> {
        let mut s = self.lock_session();
        let path = args.path.map(PathBuf::from);
        let saved = s.save_model(path.as_deref(), args.overwrite.unwrap_or(false))?;
        to_json(&serde_json::json!({ "saved": saved.display().to_string() }))
    }
}

/// Serialise a tool result as pretty JSON.
fn to_json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|e| e.to_string())
}

#[tool_handler]
impl ServerHandler for QuickBrickMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("quickbrick", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "QuickBrick MCP server: build and edit LDraw .mpd brick models using core undoable commands.",
            )
    }
}

/// Run the QuickBrick MCP server over stdio until the client disconnects.
///
/// With `root` set, every model path the tools accept must resolve inside that directory.
pub async fn serve_stdio(
    library_path: Option<PathBuf>,
    initial_model: Option<PathBuf>,
    root: Option<PathBuf>,
) -> Result<(), String> {
    let session = ModelSession::from_paths(library_path.as_deref(), initial_model.as_deref(), root.as_deref())?;
    let server = QuickBrickMcpServer::new(session);
    let running = server
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| format!("failed to start MCP stdio server: {e}"))?;
    let _ = running.waiting().await.map_err(|e| format!("MCP server error: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn model_save_returns_valid_json_for_unusual_paths() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("quickbrick_mcp_json_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        // A quote, a DEL control character and a non-ASCII letter: `{:?}` escapes DEL as
        // `\u{7f}`, which is not valid JSON. Windows forbids `"` in file names; there the
        // path's own backslashes still need JSON escaping.
        let name = if cfg!(windows) {
            "we'ird \u{7f}\u{e9}.mpd"
        } else {
            "we\"ird \u{7f}\u{e9}.mpd"
        };
        let path = dir.join(name);
        let server = QuickBrickMcpServer::new(ModelSession::new(None));
        let out = server
            .model_save(Parameters(ModelSaveArgs {
                path: Some(path.to_string_lossy().into_owned()),
                overwrite: None,
            }))
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["saved"].as_str(), Some(path.to_string_lossy().as_ref()));

        let undone: serde_json::Value = serde_json::from_str(&server.model_undo().unwrap()).unwrap();
        assert_eq!(undone["undone"], serde_json::Value::Bool(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn part_search_errors_without_a_library() {
        let server = QuickBrickMcpServer::new(ModelSession::new(None));
        let err = server
            .part_search(Parameters(PartSearchArgs {
                query: "brick".to_owned(),
                limit: None,
            }))
            .unwrap_err();
        assert!(err.contains("no LDraw library is loaded"), "{err}");
    }
}
