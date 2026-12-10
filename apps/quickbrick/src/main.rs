#![cfg_attr(windows, windows_subsystem = "windows")]
//! QuickBrick desktop app (layer 3).
//!
//! Renders LDraw models through an `egui_wgpu` paint callback (#16) with ground grid/baseplate
//! toggle (#17) and live file-watch reload for MCP edits (#36, D9).

mod autosave;
mod clipboard;
mod color_picker;
mod gizmo;
mod hud;
mod library_setup;
mod palette;
mod placement;
mod preferences;
mod qbk;
mod render_dialog;
mod selection;
mod thumbnails;
mod updater;
mod video_render;
mod viewport;
mod watcher;

use autosave::{AutosaveDecision, AutosaveInputs, AutosaveStore, RecoverySnapshot, decide_autosave};
use clipboard::{
    Clipboard, ClipboardAction, OS_CLIPBOARD_MARKER, clipboard_action, clone_selection, delete_selection,
    nudge_selection, select_all,
};
use color_picker::{ActiveTool, ColorCatalogUi, ColorPickerState};
use eframe::egui;
use eframe::egui_wgpu;
use gizmo::{GizmoAxis, GizmoMode, GizmoState, build_gizmo_edges, build_gizmo_meshes, pick_gizmo_axis};
use hud::{ViewAction, ViewportTool, WorkspaceMode, show_tool_rail, show_view_bar};
use library_setup::{LibrarySetup, LoadedLibrary};
use palette::PaletteState;
use placement::{GhostPlacement, PlacementCommitError};
use preferences::UserPreferences;
use qbk::{is_qbk_bytes, is_qbk_path, read_qbk_bytes, write_qbk_bytes};
use quickbrick_connect::{
    CollisionWorld, DEFAULT_INWARD_TOLERANCE, GridMode, Obb, PartConnectivity, PickHit, PickTarget, Ray,
    WorldConnector, body_bounds, infer_connectivity, pick_ray, ray_intersect_obb, world_connectors,
};
use quickbrick_core::{Affine3A, ColorId, ColorTable, CommandStack, Model, PartId, PlacementId, Vec3};
use quickbrick_ldraw::{
    BakedMeshCache, Document, FlattenedMesh, ImportOptions, LddColorMap, MemoryResolver, ModelFormat, OverlayResolver,
    PartColorCatalog, PartIndex, PartResolver, StudDetail, collect_custom_parts_with_report, default_mesh_cache_dir,
    detect_model_format, download_rebrickable_catalog, flatten_part_with_lod, line_color_for_placement, locate_library,
    open_any_model_bytes_with, save_model_mpd_with_custom_parts,
};
use quickbrick_render::{
    Camera, CameraPreset, ConditionalLineVertex, EdgeVertex, GroundConfig, GroundMode, MeshVertex, PtAnimatedScene,
    PtEnvMap, PtFloorTexture, PtMaterial, PtMeshInput, PtPlacementInput, PtScene, RenderInstance,
};
use render_dialog::{RenderDialog, RenderSelection, extract_render_meta};
use selection::{SelectionMode, SelectionState, build_obb_highlight_edges};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use thumbnails::ThumbnailManager;
use updater::UpdaterState;
use viewport::{LineSet, PartLines, STUD_LOD_TIERS, SceneData, StudLodMode, ViewportCallback, ViewportResources};
use watcher::FileWatcher;

/// Whether loading a model reframes the camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CameraFit {
    /// Frame the loaded model (opening a file).
    FitToModel,
    /// Keep the current view (live reload of the open file).
    KeepView,
}

/// How often unsaved changes are written to this session's recovery slot.
const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(15);
/// Idle time after the last Render Studio settings change before preferences.json is written.
const PREFS_SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

/// A document action that replaces or discards the current model and so must first offer to
/// save unsaved changes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DocAction {
    New,
    /// Show the native Open dialog (the file is picked after the save question).
    Open,
    /// Open a specific file path (e.g. from `File -> Open Recent`).
    OpenPath(PathBuf),
    /// Load the first pending recovery snapshot.
    Recover,
    /// Relaunch the newly installed QuickBrick binary after an in-app update and close this window.
    Restart,
    Quit,
}

/// The user's answer to "Save changes?".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnsavedChoice {
    Save,
    DontSave,
    Cancel,
}

/// The user's answer to "overwrite the original of a recovered document?".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverwriteChoice {
    Overwrite,
    SaveAs,
    Cancel,
}

/// The user's answer to "saving as .mpd/.ldr will not save your lighting configuration".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LossyFormatChoice {
    SaveAsQbk,
    ContinueLossy,
    Cancel,
}

/// A modal question waiting for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DocPrompt {
    /// "Save changes?" before running `DocAction`.
    Unsaved(DocAction),
    /// The document was recovered from an autosave of `path`, which may have changed on disk since:
    /// confirm before overwriting it, then run `then` if the save succeeded.
    ConfirmOverwrite { path: PathBuf, then: Option<DocAction> },
    /// Saving to a non-`.qbk` LDraw format while Render Studio state (lights, camera, textures)
    /// is present: offer to save as `.qbk` instead or continue with the chosen LDraw format.
    ConfirmLossyFormat { path: PathBuf, then: Option<DocAction> },
    /// "Save as .qbk" from the lossy-format question would replace an existing file at `path`:
    /// confirm first, then run `then` if the save succeeded.
    ConfirmReplace { path: PathBuf, then: Option<DocAction> },
}

/// Flattened part meshes by `(lower-case part name, StudDetail)`, kept across scene rebuilds so
/// each part/LOD tier is flattened once per session rather than once per placement on every load.
type TriangleList = Arc<Vec<[Vec3; 3]>>;

#[derive(Default)]
struct PartMeshCache {
    /// `None` records a part that could not be flattened, so it is not retried.
    meshes: HashMap<(String, StudDetail), Option<Arc<FlattenedMesh>>>,
    /// Cached triangle arrays for narrow-phase ray picking, built once per unique part.
    pick_triangles: HashMap<String, TriangleList>,
    /// Number of times a part was actually flattened.
    flatten_count: usize,
}

impl PartMeshCache {
    /// The full-detail flattened mesh for `key`, flattening it through `resolver` on first use.
    #[cfg(test)]
    fn get<R: PartResolver>(&mut self, key: &str, resolver: Option<&R>) -> Option<Arc<FlattenedMesh>> {
        self.get_lod(key, StudDetail::Full, resolver)
    }

    /// The full-detail flattened mesh for `key`, checking `custom_parts` before `library`.
    fn get_with_custom(
        &mut self,
        key: &str,
        library: Option<&PartIndex>,
        custom_parts: &HashMap<String, Document>,
    ) -> Option<Arc<FlattenedMesh>> {
        self.get_lod_with_custom(key, StudDetail::Full, library, custom_parts)
    }

    /// The flattened mesh for `key` at `detail`, checking `custom_parts` before `library`.
    fn get_lod_with_custom(
        &mut self,
        key: &str,
        detail: StudDetail,
        library: Option<&PartIndex>,
        custom_parts: &HashMap<String, Document>,
    ) -> Option<Arc<FlattenedMesh>> {
        if custom_parts.contains_key(key) {
            if let Some(lib) = library {
                let overlay = OverlayResolver {
                    overlay: custom_parts,
                    base: lib,
                };
                return self.get_lod(key, detail, Some(&overlay));
            }
            let mut mem = MemoryResolver::default();
            for (k, doc) in custom_parts {
                mem.insert(k, doc.clone());
            }
            return self.get_lod(key, detail, Some(&mem));
        }
        self.get_lod(key, detail, library)
    }

    /// The flattened mesh for `key` at `detail`, flattening it through `resolver` on first use.
    fn get_lod<R: PartResolver>(
        &mut self,
        key: &str,
        detail: StudDetail,
        resolver: Option<&R>,
    ) -> Option<Arc<FlattenedMesh>> {
        let cache_key = (key.to_owned(), detail);
        if let Some(mesh) = self.meshes.get(&cache_key) {
            return mesh.clone();
        }
        let resolver = resolver?;
        self.flatten_count += 1;
        let mesh = flatten_part_with_lod(key, ColorId::MAIN, resolver, detail)
            .ok()
            .map(Arc::new);
        self.meshes.insert(cache_key, mesh.clone());
        mesh
    }

    /// Cached local-space triangle list for narrow-phase ray picking (built once per part key).
    fn get_pick_triangles(
        &mut self,
        key: &str,
        library: Option<&PartIndex>,
        custom_parts: &HashMap<String, Document>,
    ) -> Option<Arc<Vec<[Vec3; 3]>>> {
        if let Some(tris) = self.pick_triangles.get(key) {
            return Some(Arc::clone(tris));
        }
        let mesh = self.get_with_custom(key, library, custom_parts)?;
        if mesh.triangles.is_empty() {
            return None;
        }
        let tris = Arc::new(mesh.triangles.iter().map(|t| t.vertices).collect::<Vec<_>>());
        self.pick_triangles.insert(key.to_owned(), Arc::clone(&tris));
        Some(tris)
    }
}

/// A part's inferred connectivity and collision body bounds (local space).
type PartGeometry = (Arc<PartConnectivity>, (Vec3, Vec3));

/// World-space connectors and collision boxes of every placement in the model, rebuilt only
/// when the model changes (not on every ghost mouse move).
struct PlacementWorld {
    connectors: Vec<WorldConnector>,
    collision: CollisionWorld,
}

/// Active Move/Rotate gizmo drag on the Render Camera in Render mode.
struct RenderCamDrag {
    axis: GizmoAxis,
    mode: GizmoMode,
}

struct QuickBrickApp {
    model: Model,
    command_stack: CommandStack,
    selection: SelectionState,
    clipboard: Clipboard,
    gizmo: GizmoState,
    workspace_mode: WorkspaceMode,
    render_cam_drag: Option<RenderCamDrag>,
    viewport_tool: ViewportTool,
    window_select_start: Option<egui::Pos2>,
    /// Set when `Esc` cancelled a gizmo drag while the primary button was still held: the rest
    /// of that press is ignored instead of turning into a camera orbit.
    suppress_primary_drag: bool,
    ghost: Option<GhostPlacement>,
    grid_mode: GridMode,
    color_picker: ColorPickerState,
    preferences_path: Option<PathBuf>,
    extra_libraries: Vec<PathBuf>,
    recent_files: Vec<PathBuf>,
    color_catalog: Option<PartColorCatalog>,
    color_catalog_rx: Option<mpsc::Receiver<Result<PartColorCatalog, String>>>,
    color_catalog_error: Option<String>,
    palette: PaletteState,
    thumbnails: ThumbnailManager,
    library: Option<PartIndex>,
    /// Release-keyed binary `.qbm` disk cache + multi-core parallel flattener (`None` in tests).
    baked_cache: Option<Arc<BakedMeshCache>>,
    /// Embedded custom part geometry extracted from an imported `.io` archive's `model2.ldr`.
    custom_parts: HashMap<String, Document>,
    library_setup: LibrarySetup,
    render_dialog: RenderDialog,
    updater: UpdaterState,
    part_meshes: PartMeshCache,
    colors: ColorTable,
    camera: Camera,
    ground: GroundConfig,
    stud_lod: StudLodMode,
    scene: Arc<SceneData>,
    scene_version: u64,
    /// Version of `scene.mesh_vertices`; bumped only when the set of distinct parts changes.
    mesh_version: u64,
    /// Part keys in mesh-id order that `scene.mesh_vertices` was built for.
    scene_mesh_keys: Vec<String>,
    /// Part key -> list of `(sub_color, base_mesh_id)` slots for the current scene (includes the
    /// ghost's part). `ColorId::MAIN` inherits the placement colour; any other colour is a fixed
    /// subpart/printed/glass colour (e.g. Trans-Clear `47` on `17454c02.dat`).
    scene_part_to_mesh: HashMap<String, Vec<(ColorId, usize)>>,
    /// Number of model (non-ghost) instances and edge vertices at the start of the scene.
    scene_base_counts: (usize, usize),
    /// Cached `(edit_generation, mesh_version)` for which `scene_base_instances`,
    /// `scene_base_part_lines`, and `scene_base_bounds` are valid. Selection changes reuse these
    /// directly instead of re-transforming every part's edge and conditional lines.
    scene_base_key: Option<(u64, u64)>,
    scene_base_instances: Vec<RenderInstance>,
    scene_base_part_lines: Arc<PartLines>,
    scene_base_bounds: Option<(Vec3, Vec3)>,
    /// Connectivity and body bounds by lower-case part name, inferred once per session.
    part_geometry: HashMap<String, PartGeometry>,
    /// Cached world connectors and collision world; `None` after a model change.
    placement_world: Option<Arc<PlacementWorld>>,
    watcher: Option<FileWatcher>,
    /// File the current model was loaded from or last saved to; `None` for an untitled document.
    loaded_path: Option<PathBuf>,
    /// Original path of a read-only imported file (`.io`, `.lxf`, `.lxfml`) so Save As defaults
    /// to `<stem>.mpd` in the same folder without overwriting the source archive.
    imported_source: Option<PathBuf>,
    /// `true` when the model has unsaved edits since the last Save / Open / New.
    dirty: bool,
    /// This session's own autosave slot in the OS user data directory (`None` in unit tests).
    autosave: Option<AutosaveStore>,
    last_autosave: Instant,
    /// Bumped on every model change; compared with `autosaved_generation` to skip rewriting an
    /// unchanged model.
    edit_generation: u64,
    /// Bumped on every model change and every render-only edit (Render Camera, lights, Render
    /// Studio settings saved in the `.mpd`); autosave compares it with `autosaved_generation`.
    /// Kept separate from `edit_generation`, which also keys geometry/BVH caches that render-only
    /// edits must not invalidate.
    doc_generation: u64,
    /// `doc_generation` last written to this session's slot, or `None` if the slot is empty.
    autosaved_generation: Option<u64>,
    /// When set, preferences.json is written once this instant passes (debounces slider drags).
    prefs_save_due: Option<Instant>,
    /// Unsaved sessions of crashed/killed instances found at startup, offered one at a time via a
    /// recovery banner until each is recovered or discarded.
    pending_recovery: Vec<RecoverySnapshot>,
    /// Modal question currently shown (save changes / confirm overwrite).
    prompt: Option<DocPrompt>,
    /// Set when `loaded_path` came from a recovered autosave: the file on disk may have changed
    /// since, so the first save to it asks before overwriting.
    recovered_from: Option<PathBuf>,
    /// The user chose "Continue saving as .mpd/.ldr" for this document: do not ask again until
    /// another document is opened or a new one started.
    lossy_save_acknowledged: bool,
    /// The user already answered the save question for quitting; let the next close through.
    close_confirmed: bool,
    /// Send `ViewportCommand::Close` on the next frame (a confirmed Quit).
    close_now: bool,
    status_message: String,
    /// Open/save-by-path fallback window, for systems where the native file dialog is unavailable.
    path_prompt: Option<PathPrompt>,
}

/// State of the "Type a path" fallback window.
struct PathPrompt {
    save: bool,
    text: String,
}

const NO_DIALOG_RESULT: &str =
    "No file chosen (cancelled, or no file dialog available: use File -> Open by path / Save to path)";

/// Cache location of the Rebrickable colour catalog: `<data dir>/quickbrick/part_colors.tsv`,
/// next to `library-path.txt`.
fn color_catalog_cache_path() -> Option<PathBuf> {
    let library_dir = quickbrick_ldraw::default_user_library_dir()?;
    Some(library_dir.parent()?.join("part_colors.tsv"))
}

impl Drop for QuickBrickApp {
    fn drop(&mut self) {
        let Some(store) = self.autosave.take() else {
            return;
        };
        if self.dirty && !self.model.is_empty() {
            // Unsaved work the user did not discard: keep it in this session's slot (released by
            // the lock drop, so the next start offers it).
            let _ = store.write(&self.model, &self.custom_parts, self.loaded_path.as_deref());
        } else {
            store.close_clean();
        }
    }
}

impl QuickBrickApp {
    fn new(cc: &eframe::CreationContext<'_>, initial_file: Option<PathBuf>) -> Self {
        if let Some(render_state) = &cc.wgpu_render_state {
            let resources = ViewportResources::new(&render_state.device, render_state.target_format);
            render_state.renderer.write().callback_resources.insert(resources);
        }

        // An explicit environment variable wins, then a path the user loaded earlier; a stale or
        // missing remembered path falls back silently to the usual search.
        let env_override = ["QUICKBRICK_LDRAW_ZIP", "QUICKBRICK_LDRAW_DIR", "LDRAWDIR"]
            .iter()
            .filter_map(std::env::var_os)
            .find_map(|val| locate_library(Some(Path::new(&val))));
        let source = env_override
            .or_else(|| {
                library_setup::remembered_path_file()
                    .and_then(|file| library_setup::read_remembered_path(&file))
                    .and_then(|path| locate_library(Some(&path)))
            })
            .or_else(|| locate_library(None));
        let preferences_path = preferences::default_preferences_path();
        let prefs = preferences_path
            .as_deref()
            .map(preferences::load_preferences)
            .unwrap_or_default();

        let source_path = source.as_ref().map(|src| src.path().to_path_buf());
        let mut library = source.and_then(|src| PartIndex::build(src).ok());
        if let Some(lib) = library.as_mut() {
            library_setup::merge_all_overlays(lib, &prefs.extra_libraries);
        }
        let (colors, color_warning) = match library.as_ref().map(PartIndex::load_color_table) {
            Some(Ok(colors)) => (colors, None),
            Some(Err(err)) => (
                ColorTable::default(),
                Some(format!(
                    "could not read LDConfig.ldr colours ({err}); using default colours"
                )),
            ),
            None => (ColorTable::default(), None),
        };

        let library_loaded = library.is_some();
        let baked_cache = library
            .clone()
            .and_then(|idx| BakedMeshCache::new(idx, default_mesh_cache_dir()).ok())
            .map(Arc::new);
        let mut app = Self::with_library(library, colors, cc.egui_ctx.clone());
        app.baked_cache = baked_cache;
        app.preferences_path = preferences_path;
        app.color_picker.official_only = prefs.official_colors_only;
        app.extra_libraries = prefs.extra_libraries.clone();
        app.recent_files = prefs.recent_files;
        app.library_setup.set_extra_libraries(prefs.extra_libraries);
        app.render_dialog
            .apply_preferences(&prefs.render, &prefs.render_backend);
        app.autosave = AutosaveStore::default_user();
        app.color_catalog = color_catalog_cache_path().and_then(|p| PartColorCatalog::load_tsv(&p).ok());
        app.updater.startup_check(cc.egui_ctx.clone());
        if library_loaded {
            app.library_setup.set_loaded_path(source_path);
        }
        if let Some(warning) = color_warning {
            app.status_message = format!("Warning: {warning}");
        }

        // Look for crashed sessions even when a file is given on the command line.
        if let Some(store) = &app.autosave {
            app.pending_recovery = store.find_orphans();
        }
        if let Some(path) = initial_file {
            app.open_file(&path);
        }

        app
    }

    /// App state with no model loaded and no GPU resources.
    fn with_library(library: Option<PartIndex>, colors: ColorTable, egui_ctx: egui::Context) -> Self {
        let palette = PaletteState::new(library.as_ref());
        let thumbnails = ThumbnailManager::new(library.clone(), egui_ctx);
        Self {
            model: Model::new(),
            command_stack: CommandStack::new(),
            selection: SelectionState::default(),
            clipboard: Clipboard::default(),
            gizmo: GizmoState::default(),
            workspace_mode: WorkspaceMode::Build,
            render_cam_drag: None,
            viewport_tool: ViewportTool::Select,
            window_select_start: None,
            suppress_primary_drag: false,
            ghost: None,
            grid_mode: GridMode::MediumPlate,
            color_picker: ColorPickerState::default(),
            preferences_path: None,
            extra_libraries: Vec::new(),
            recent_files: Vec::new(),
            color_catalog: None,
            color_catalog_rx: None,
            color_catalog_error: None,
            path_prompt: None,
            palette,
            thumbnails,
            library,
            baked_cache: None,
            custom_parts: HashMap::new(),
            library_setup: LibrarySetup::default(),
            render_dialog: RenderDialog::default(),
            updater: UpdaterState::default(),
            part_meshes: PartMeshCache::default(),
            colors,
            camera: Camera::default(),
            ground: GroundConfig::default(),
            stud_lod: StudLodMode::Auto,
            scene: Arc::new(SceneData::default()),
            scene_version: 0,
            mesh_version: 0,
            scene_mesh_keys: Vec::new(),
            scene_part_to_mesh: HashMap::new(),
            scene_base_counts: (0, 0),
            scene_base_key: None,
            scene_base_instances: Vec::new(),
            scene_base_part_lines: Arc::new(PartLines::default()),
            scene_base_bounds: None,
            part_geometry: HashMap::new(),
            placement_world: None,
            watcher: None,
            loaded_path: None,
            imported_source: None,
            dirty: false,
            autosave: None,
            last_autosave: Instant::now(),
            edit_generation: 0,
            doc_generation: 0,
            autosaved_generation: None,
            prefs_save_due: None,
            pending_recovery: Vec::new(),
            prompt: None,
            recovered_from: None,
            lossy_save_acknowledged: false,
            close_confirmed: false,
            close_now: false,
            status_message: "Ready (pick a part from the palette or open an .mpd/.ldr file)".to_owned(),
        }
    }

    /// Switch between Build mode (model editing) and Render mode (camera/lighting studio).
    fn set_workspace_mode(&mut self, mode: WorkspaceMode) {
        if self.workspace_mode == mode {
            return;
        }
        self.workspace_mode = mode;
        self.render_cam_drag = None;
        self.gizmo.hovered_axis = None;
        match mode {
            WorkspaceMode::Build => {
                self.render_dialog.dismiss_overlay_image();
                self.render_dialog.view_locked_to_camera = false;
                self.status_message = "Build Mode".to_owned();
            }
            WorkspaceMode::Render => {
                if self.gizmo.drag.is_some() {
                    self.gizmo.cancel_drag(&mut self.model);
                }
                self.ghost = None;
                self.selection.clear();
                self.window_select_start = None;
                if matches!(self.viewport_tool, ViewportTool::Paint | ViewportTool::Eyedropper) {
                    self.viewport_tool = ViewportTool::Select;
                    self.color_picker.tool = ActiveTool::Select;
                }
                self.render_dialog.ensure_camera_initialised(self.camera);
                self.render_dialog.selected = RenderSelection::Camera;
                self.status_message =
                    "Render Mode (bricks locked; Select/Move/Rotate affect Render Camera & Key Light)".to_owned();
            }
        }
        self.rebuild_scene();
    }

    /// Switch the active viewport tool, keeping the colour picker and gizmo mode in sync.
    fn set_tool(&mut self, mut tool: ViewportTool) {
        if self.workspace_mode == WorkspaceMode::Render
            && matches!(tool, ViewportTool::Paint | ViewportTool::Eyedropper)
        {
            tool = ViewportTool::Select;
        }
        if self.viewport_tool == tool {
            return;
        }
        if self.gizmo.drag.is_some() {
            self.gizmo.cancel_drag(&mut self.model);
        }
        self.render_cam_drag = None;
        self.gizmo.hovered_axis = None;
        self.viewport_tool = tool;
        match tool {
            ViewportTool::Select => {
                self.color_picker.tool = ActiveTool::Select;
            }
            ViewportTool::Move => {
                self.color_picker.tool = ActiveTool::Select;
                self.gizmo.mode = GizmoMode::Move;
            }
            ViewportTool::Rotate => {
                self.color_picker.tool = ActiveTool::Select;
                self.gizmo.mode = GizmoMode::Rotate;
            }
            ViewportTool::Paint => {
                self.color_picker.tool = ActiveTool::Paint;
            }
            ViewportTool::Eyedropper => {
                self.color_picker.tool = ActiveTool::Eyedropper;
            }
        }
        self.status_message = format!("Tool: {} ({})", tool.label(), tool.shortcut());
        self.rebuild_scene();
    }

    /// Whether a transform gizmo (Move or Rotate) should be rendered and pickable.
    fn gizmo_active(&self) -> bool {
        matches!(self.viewport_tool, ViewportTool::Move | ViewportTool::Rotate)
    }

    /// Start downloading Rebrickable's public part-colour catalog in the background.
    fn start_color_catalog_download(&mut self, egui_ctx: egui::Context) {
        if self.color_catalog_rx.is_some() {
            return;
        }
        let Some(dest) = color_catalog_cache_path() else {
            self.color_catalog_error =
                Some("No user data directory available; colour catalog download disabled".to_owned());
            return;
        };
        let colors = self.colors.clone();
        let (tx, rx) = mpsc::channel();
        self.color_catalog_rx = Some(rx);
        self.color_catalog_error = None;
        thread::spawn(move || {
            let res = download_rebrickable_catalog(&dest, &colors);
            let _ = tx.send(res);
            egui_ctx.request_repaint();
        });
    }

    /// Complete any background Rebrickable part-colour catalog download.
    fn poll_color_catalog(&mut self) {
        let Some(rx) = &self.color_catalog_rx else {
            return;
        };
        if let Ok(result) = rx.try_recv() {
            self.color_catalog_rx = None;
            match result {
                Ok(cat) => {
                    let n = cat.len();
                    self.color_catalog = Some(cat);
                    self.color_catalog_error = None;
                    self.color_picker.official_only = true;
                    self.save_preferences();
                    self.status_message = format!("Loaded Rebrickable colour catalog ({n} parts)");
                }
                Err(err) => {
                    self.color_catalog_error = Some(err);
                }
            }
        }
    }

    /// Schedule a preferences write after `PREFS_SAVE_DEBOUNCE` without further changes.
    fn schedule_preferences_save(&mut self) {
        self.prefs_save_due = Some(Instant::now() + PREFS_SAVE_DEBOUNCE);
    }

    /// Write a scheduled preferences save if it is due (or `force`). Returns the time left until
    /// a pending save is due, so the caller can schedule a repaint.
    fn flush_preferences_save(&mut self, force: bool) -> Option<Duration> {
        let due = self.prefs_save_due?;
        let now = Instant::now();
        if force || now >= due {
            self.prefs_save_due = None;
            self.save_preferences();
            None
        } else {
            Some(due - now)
        }
    }

    fn save_preferences(&self) {
        let Some(path) = self.preferences_path.as_deref() else {
            return;
        };
        let prefs = UserPreferences {
            official_colors_only: self.color_picker.official_only,
            extra_libraries: self.extra_libraries.clone(),
            recent_files: self.recent_files.clone(),
            render_backend: self.render_dialog.backend().as_str().to_owned(),
            render: self.render_dialog.to_preferences(),
        };
        let _ = preferences::save_preferences(path, &prefs);
    }

    fn record_recent_file(&mut self, path: &Path) {
        preferences::record_recent_file(&mut self.recent_files, &preferences::resolve_recent_path(path));
        self.save_preferences();
    }

    /// Run `action`, first asking "Save changes?" if the model has unsaved edits. Ignored while
    /// another question is open.
    fn request_doc_action(&mut self, action: DocAction) {
        if self.prompt.is_some() {
            return;
        }
        if self.dirty {
            self.prompt = Some(DocPrompt::Unsaved(action));
        } else {
            self.perform_doc_action(action);
        }
    }

    /// Run `action` now; the user has saved or chosen to discard unsaved edits.
    fn perform_doc_action(&mut self, action: DocAction) {
        match action {
            DocAction::New => self.action_new(),
            DocAction::Open => self.action_open_dialog(),
            DocAction::OpenPath(path) => self.open_file(&path),
            DocAction::Recover => self.recover_autosave(),
            DocAction::Restart => self.action_restart(),
            DocAction::Quit => {
                self.close_confirmed = true;
                self.close_now = true;
            }
        }
    }

    /// The file the relaunched process should open: the saved model, or else the imported
    /// source file (`.io`, `.lxf`, ...) of an open import.
    fn relaunch_model_path(&self) -> Option<&Path> {
        self.loaded_path.as_deref().or(self.imported_source.as_deref())
    }

    /// Handle a pending "Restart Now" click. The click stays pending while another question is
    /// open (`request_doc_action` would drop it), so it is handled once that question closes.
    /// Returns `true` if the click was consumed.
    fn poll_restart_request(&mut self) -> bool {
        if self.prompt.is_some() || !self.updater.take_restart_requested() {
            return false;
        }
        self.request_doc_action(DocAction::Restart);
        true
    }

    /// Spawn the updated QuickBrick binary and close this instance cleanly.
    fn action_restart(&mut self) {
        let Some(exe) = updater::relaunch_executable_path() else {
            self.status_message = "Could not locate QuickBrick executable to restart".to_owned();
            return;
        };
        let mut cmd = std::process::Command::new(&exe);
        if let Some(path) = self.relaunch_model_path() {
            cmd.arg(path);
        }
        match cmd.spawn() {
            Ok(_) => {
                self.close_confirmed = true;
                self.close_now = true;
            }
            Err(err) => {
                self.status_message = format!("Could not restart {}: {err}", exe.display());
            }
        }
    }

    /// Apply the user's answer to "Save changes?" for `action`.
    fn answer_unsaved(&mut self, action: DocAction, choice: UnsavedChoice) {
        self.prompt = None;
        match choice {
            UnsavedChoice::Cancel => {}
            UnsavedChoice::DontSave => {
                self.discard_unsaved_changes();
                self.perform_doc_action(action);
            }
            // Runs `action` only if the save went through; a cancelled Save As cancels it.
            UnsavedChoice::Save => self.save_then(Some(action)),
        }
    }

    /// Apply the user's answer to the overwrite question for a recovered document.
    fn answer_overwrite(&mut self, path: &Path, then: Option<DocAction>, choice: OverwriteChoice) {
        self.prompt = None;
        match choice {
            OverwriteChoice::Cancel => {}
            // Both go through the lossy-format check, which keeps `then` pending across its modal.
            OverwriteChoice::Overwrite => self.request_save_to_path(path, then),
            OverwriteChoice::SaveAs => self.action_save_as_then(then),
        }
    }

    /// The user chose not to save: forget the unsaved edits and this session's recovery copy.
    fn discard_unsaved_changes(&mut self) {
        self.dirty = false;
        self.autosaved_generation = None;
        if let Some(store) = &self.autosave {
            store.clear();
        }
    }

    fn continue_if_saved(&mut self, then: Option<DocAction>) {
        if !self.dirty
            && let Some(action) = then
        {
            self.perform_doc_action(action);
        }
    }

    /// Save (Save As when untitled; ask first when overwriting a recovered document's original),
    /// then run `then` if the document ended up saved.
    fn save_then(&mut self, then: Option<DocAction>) {
        match self.loaded_path.clone() {
            Some(path) if self.recovered_from.as_deref() == Some(path.as_path()) => {
                self.prompt = Some(DocPrompt::ConfirmOverwrite { path, then });
            }
            Some(path) => {
                self.request_save_to_path(&path, then);
            }
            None => {
                self.action_save_as_then(then);
            }
        }
    }

    /// Save to `path`, showing a confirmation modal first if `path` is a non-`.qbk` format and
    /// the document has Render Studio lighting/camera/texture state that won't be preserved.
    fn request_save_to_path(&mut self, path: &Path, then: Option<DocAction>) {
        if !is_qbk_path(path) && !self.lossy_save_acknowledged && self.render_dialog.has_lossy_render_state() {
            self.prompt = Some(DocPrompt::ConfirmLossyFormat {
                path: path.to_path_buf(),
                then,
            });
            return;
        }
        self.save_to_path(path);
        self.continue_if_saved(then);
    }

    fn answer_lossy_format(&mut self, path: &Path, then: Option<DocAction>, choice: LossyFormatChoice) {
        self.prompt = None;
        match choice {
            LossyFormatChoice::SaveAsQbk => {
                let qbk_path = path.with_extension("qbk");
                if qbk_path.exists() && self.loaded_path.as_deref() != Some(qbk_path.as_path()) {
                    self.prompt = Some(DocPrompt::ConfirmReplace { path: qbk_path, then });
                } else {
                    self.save_to_path(&qbk_path);
                    self.continue_if_saved(then);
                }
            }
            LossyFormatChoice::ContinueLossy => {
                self.lossy_save_acknowledged = true;
                self.save_to_path(path);
                self.continue_if_saved(then);
            }
            LossyFormatChoice::Cancel => {}
        }
    }

    /// Apply the user's answer to "replace the existing .qbk?" (`true` = replace).
    fn answer_replace(&mut self, path: &Path, then: Option<DocAction>, replace: bool) {
        self.prompt = None;
        if replace {
            self.save_to_path(path);
            self.continue_if_saved(then);
        }
    }

    /// Handle a window close request (title-bar X, Alt+F4, File -> Quit): cancel it and ask
    /// "Save changes?" while there are unsaved edits.
    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.close_now || ctx.input(|i| i.viewport().close_requested()) {
            // Write any debounced preferences change before the window goes away.
            self.flush_preferences_save(true);
        }
        if self.close_now {
            self.close_now = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if ctx.input(|i| i.viewport().close_requested()) && self.dirty && !self.close_confirmed {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if self.prompt.is_none() {
                self.prompt = Some(DocPrompt::Unsaved(DocAction::Quit));
            }
            ctx.request_repaint();
        }
    }

    /// Show the open modal question, if any, and apply the answer.
    fn show_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.prompt.clone() else {
            return;
        };
        match prompt {
            DocPrompt::Unsaved(action) => {
                let mut choice = None;
                let name = self
                    .loaded_path
                    .as_deref()
                    .and_then(Path::file_name)
                    .and_then(|s| s.to_str())
                    .unwrap_or("Untitled")
                    .to_owned();
                let response = egui::Modal::new(egui::Id::unique("unsaved_changes_prompt")).show(ctx, |ui| {
                    ui.heading("Save changes?");
                    ui.label(format!("{name} has unsaved changes. Save them first?"));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() {
                            choice = Some(UnsavedChoice::Save);
                        }
                        if ui.button("Don't Save").clicked() {
                            choice = Some(UnsavedChoice::DontSave);
                        }
                        if ui.button("Cancel").clicked() {
                            choice = Some(UnsavedChoice::Cancel);
                        }
                    });
                });
                if choice.is_none() && response.should_close() {
                    choice = Some(UnsavedChoice::Cancel);
                }
                if let Some(choice) = choice {
                    self.answer_unsaved(action, choice);
                }
            }
            DocPrompt::ConfirmOverwrite { path, then } => {
                let mut choice = None;
                let response = egui::Modal::new(egui::Id::unique("overwrite_recovered_prompt")).show(ctx, |ui| {
                    ui.heading("Overwrite original file?");
                    ui.label(format!(
                        "This document was recovered from an autosave of {}.\nThe file on disk may have changed since then.",
                        path.display()
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Overwrite").clicked() {
                            choice = Some(OverwriteChoice::Overwrite);
                        }
                        if ui.button("Save As...").clicked() {
                            choice = Some(OverwriteChoice::SaveAs);
                        }
                        if ui.button("Cancel").clicked() {
                            choice = Some(OverwriteChoice::Cancel);
                        }
                    });
                });
                if choice.is_none() && response.should_close() {
                    choice = Some(OverwriteChoice::Cancel);
                }
                if let Some(choice) = choice {
                    self.answer_overwrite(&path, then, choice);
                }
            }
            DocPrompt::ConfirmLossyFormat { path, then } => {
                let ext = path
                    .extension()
                    .and_then(|s| s.to_str())
                    .map_or_else(|| ".mpd".to_owned(), |e| format!(".{}", e.to_ascii_lowercase()));
                let mut choice = None;
                let response = egui::Modal::new(egui::Id::unique("lossy_format_prompt")).show(ctx, |ui| {
                    ui.heading("Lighting & camera will not be saved");
                    ui.label(format!(
                        "This format ({ext}) will not save your lighting, camera, point lights, or texture configuration.\nAre you sure?"
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save as .qbk").clicked() {
                            choice = Some(LossyFormatChoice::SaveAsQbk);
                        }
                        if ui.button(format!("Continue saving as {ext}")).clicked() {
                            choice = Some(LossyFormatChoice::ContinueLossy);
                        }
                        if ui.button("Cancel").clicked() {
                            choice = Some(LossyFormatChoice::Cancel);
                        }
                    });
                });
                if choice.is_none() && response.should_close() {
                    choice = Some(LossyFormatChoice::Cancel);
                }
                if let Some(choice) = choice {
                    self.answer_lossy_format(&path, then, choice);
                }
            }
            DocPrompt::ConfirmReplace { path, then } => {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("The .qbk file")
                    .to_owned();
                let mut choice = None;
                let response = egui::Modal::new(egui::Id::unique("replace_qbk_prompt")).show(ctx, |ui| {
                    ui.heading("Replace existing file?");
                    ui.label(format!(
                        "{name} already exists in {}.\nReplacing it overwrites its contents.",
                        path.parent().map_or_else(String::new, |p| p.display().to_string())
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Replace").clicked() {
                            choice = Some(true);
                        }
                        if ui.button("Cancel").clicked() {
                            choice = Some(false);
                        }
                    });
                });
                if choice.is_none() && response.should_close() {
                    choice = Some(false);
                }
                if let Some(replace) = choice {
                    self.answer_replace(&path, then, replace);
                }
            }
        }
    }

    /// Start a blank untitled model (File -> New / Ctrl+N). Callers go through
    /// [`Self::request_doc_action`] so unsaved edits are offered for saving first.
    fn action_new(&mut self) {
        self.model = Model::new();
        self.command_stack.clear();
        self.selection.clear();
        self.gizmo.drag = None;
        self.gizmo.hovered_axis = None;
        self.ghost = None;
        self.loaded_path = None;
        self.imported_source = None;
        self.clear_custom_parts();
        self.recovered_from = None;
        self.lossy_save_acknowledged = false;
        self.watcher = None;
        self.dirty = false;
        // Only this session's own slot; unresolved recoveries of other sessions stay offered.
        self.autosaved_generation = None;
        if let Some(store) = &self.autosave {
            store.clear();
        }
        self.placement_world = None;
        self.scene_base_key = None;
        self.render_dialog.reset_for_new_model();
        self.rebuild_scene();
        self.ground.follow_model_bounds(None);
        self.camera = Camera::default();
        self.status_message = "New untitled model".to_owned();
    }

    /// Open a model using the native OS file picker (File -> Open / Ctrl+O).
    fn action_open_dialog(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Open Model")
            .add_filter(
                "All Brick Models (*.qbk, *.mpd, *.ldr, *.io, *.lxf, *.lxfml)",
                &["qbk", "mpd", "ldr", "io", "lxf", "lxfml"],
            )
            .add_filter("QuickBrick Project (*.qbk)", &["qbk"])
            .add_filter("LDraw Model (*.mpd, *.ldr)", &["mpd", "ldr"])
            .add_filter("Stud.io Model (*.io)", &["io"])
            .add_filter("LDD Model (*.lxf, *.lxfml)", &["lxf", "lxfml"]);
        if let Some(parent) = self
            .loaded_path
            .as_deref()
            .or(self.imported_source.as_deref())
            .and_then(Path::parent)
        {
            dialog = dialog.set_directory(parent);
        }
        if let Some(path) = dialog.pick_file() {
            self.open_file(&path);
        } else {
            self.status_message = NO_DIALOG_RESULT.to_owned();
        }
    }

    /// Recover the first pending autosave snapshot into the current session, replacing the
    /// current model (callers ask to save it first). The document keeps the original path, but
    /// the first save to it asks before overwriting, since that file may have changed on disk.
    fn recover_autosave(&mut self) {
        if self.pending_recovery.is_empty() {
            return;
        }
        let snap = self.pending_recovery.remove(0);
        let display_path = snap
            .meta
            .source_path
            .clone()
            .unwrap_or_else(|| PathBuf::from("recovered.mpd"));
        let generation_before = self.edit_generation;
        self.load_model_bytes(&snap.mpd_bytes, &display_path, CameraFit::FitToModel);
        if self.edit_generation == generation_before {
            // Parse failure: keep the snapshot on disk so it is offered again next start.
            return;
        }
        // No live-reload watcher for a recovered document: the original file is not ours yet.
        self.watcher = None;
        self.lossy_save_acknowledged = false;
        self.loaded_path = snap.meta.source_path.clone();
        self.recovered_from = snap.meta.source_path.clone();
        self.dirty = true;
        // Move the work into this session's own slot before deleting the orphan, so a crash in
        // between never loses it.
        let moved = match &self.autosave {
            Some(store) => store
                .write(&self.model, &self.custom_parts, self.loaded_path.as_deref())
                .is_ok(),
            None => true,
        };
        if moved {
            self.autosaved_generation = Some(self.doc_generation);
            self.last_autosave = Instant::now();
            snap.remove();
        }
        self.status_message = format!("Recovered unsaved session ({} placement(s))", self.model.len());
    }

    /// Discard the first pending autosave snapshot (another session's slot) from disk.
    fn discard_autosave(&mut self) {
        if self.pending_recovery.is_empty() {
            return;
        }
        self.pending_recovery.remove(0).remove();
        self.status_message = "Discarded autosave recovery".to_owned();
    }

    /// Load `path` as the current document. Callers that replace a dirty model go through
    /// [`Self::request_doc_action`] first. Pending recoveries stay offered.
    fn open_file(&mut self, path: &Path) {
        match fs::read(path) {
            Ok(bytes) => {
                let generation_before = self.edit_generation;
                self.load_model_bytes(&bytes, path, CameraFit::FitToModel);
                if self.edit_generation != generation_before {
                    self.record_recent_file(path);
                }
                self.dirty = false;
                self.recovered_from = None;
                self.lossy_save_acknowledged = false;
                self.watcher = self
                    .loaded_path
                    .as_ref()
                    .map(|p| FileWatcher::new(p.clone(), Duration::from_millis(200)));
            }
            Err(err) => {
                self.status_message = format!("Failed to read {}: {err}", path.display());
            }
        }
    }

    /// Drop every per-part cache entry for `key` (meshes at each stud tier, pick triangles and
    /// connectivity), so a custom part that shadows or stops shadowing a library part is rebuilt.
    fn invalidate_part_key(&mut self, key: &str) {
        for detail in [StudDetail::Full, StudDetail::Simplified, StudDetail::Omitted] {
            self.part_meshes.meshes.remove(&(key.to_owned(), detail));
        }
        self.part_meshes.pick_triangles.remove(key);
        self.part_geometry.remove(key);
    }

    fn clear_custom_parts(&mut self) {
        if self.custom_parts.is_empty() {
            return;
        }
        let keys: Vec<String> = self.custom_parts.keys().cloned().collect();
        for key in &keys {
            self.invalidate_part_key(key);
        }
        self.custom_parts.clear();
        self.scene_mesh_keys.clear();
        self.scene_base_key = None;
    }

    fn load_model_bytes(&mut self, bytes: &[u8], path: &Path, fit: CameraFit) {
        let mut render_warnings: Vec<String> = Vec::new();
        let (model_bytes_owned, qbk_render_state, is_qbk) = if is_qbk_bytes(bytes, path) {
            match read_qbk_bytes(bytes) {
                Ok(project) => {
                    render_warnings.extend(project.render_warning);
                    (Some(project.mpd_bytes), project.render_state, true)
                }
                Err(err) => {
                    self.status_message = format!("Failed to open {}: {err}", path.display());
                    return;
                }
            }
        } else {
            (None, None, false)
        };
        let parse_bytes: &[u8] = model_bytes_owned.as_deref().unwrap_or(bytes);
        let name = if is_qbk {
            Some("model.mpd")
        } else {
            path.file_name().and_then(|s| s.to_str())
        };
        let ldd_colors = if matches!(
            detect_model_format(parse_bytes, name),
            ModelFormat::Lxf | ModelFormat::Lxfml
        ) {
            self.library
                .as_ref()
                .and_then(|lib| lib.read_ldconfig_bytes().ok())
                .map(|ldconfig| LddColorMap::from_ldconfig_bytes(&ldconfig))
        } else {
            None
        };
        let part_exists = |id: &str| {
            self.library
                .as_ref()
                .is_some_and(|lib| lib.get(&id.to_ascii_lowercase()).is_some())
        };
        let options = ImportOptions {
            ldd_colors: ldd_colors.as_ref(),
            part_exists: self.library.is_some().then_some(&part_exists as &dyn Fn(&str) -> bool),
        };
        match open_any_model_bytes_with(parse_bytes, name, &options) {
            Ok((model, format, mut report)) => {
                self.model = model;
                // Placement IDs restart at 1 in a loaded model, so old undo entries, the
                // selection, any in-progress ghost and any gizmo drag (whose start transforms
                // name placement IDs) would refer to unrelated parts.
                self.command_stack.clear();
                self.selection.clear();
                self.ghost = None;
                self.gizmo.drag = None;
                self.gizmo.hovered_axis = None;
                self.clear_custom_parts();
                let library = self.library.as_ref();
                let (custom_parts, custom_warnings) =
                    collect_custom_parts_with_report(parse_bytes, format, &self.model, |key| {
                        library.is_some_and(|lib| lib.get(key).is_some())
                    });
                self.custom_parts = custom_parts;
                report.warnings.extend(custom_warnings);
                if !self.custom_parts.is_empty() {
                    let keys: Vec<String> = self.custom_parts.keys().cloned().collect();
                    for key in &keys {
                        self.invalidate_part_key(key);
                    }
                    self.scene_mesh_keys.clear();
                }
                if !is_qbk && format.is_imported_read_only() {
                    self.loaded_path = None;
                    self.imported_source = Some(path.to_path_buf());
                } else {
                    self.loaded_path = Some(path.to_path_buf());
                    self.imported_source = None;
                }
                self.mark_model_changed();
                let bounds = self.rebuild_scene();
                self.ground.follow_model_bounds(bounds);
                if fit == CameraFit::FitToModel
                    && let Some((min, max)) = bounds
                {
                    self.camera.fit_to_bounds(min, max, 16.0 / 10.0);
                }
                let loaded_render = qbk_render_state.or_else(|| extract_render_meta(parse_bytes));
                if let Some(render_state) = loaded_render {
                    render_warnings.extend(self.render_dialog.apply_model_render_state(&render_state));
                } else {
                    self.render_dialog.reset_for_new_model();
                    if self.workspace_mode == WorkspaceMode::Render {
                        self.render_dialog.ensure_camera_initialised(self.camera);
                    }
                }
                let custom_note = if self.custom_parts.is_empty() {
                    String::new()
                } else {
                    format!(", {} custom part(s)", self.custom_parts.len())
                };
                let report_note = if report.warnings.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", report.summary())
                };
                self.status_message = if !is_qbk && format.is_imported_read_only() {
                    format!(
                        "Imported {} ({} placement(s){custom_note}) — Save will write a new .qbk file{report_note}",
                        path.display(),
                        self.model.len()
                    )
                } else {
                    format!("Loaded {} ({} placement(s))", path.display(), self.model.len())
                };
                for warning in &render_warnings {
                    self.status_message.push_str(" — Warning: ");
                    self.status_message.push_str(warning);
                }
            }
            Err(err) => {
                self.status_message = format!("Parse error in {}: {err}", path.display());
            }
        }
    }

    /// Rebuild the model part of the scene (instances, edges, selection highlight) and re-apply
    /// the ghost overlay. Part meshes are only rebuilt (and re-uploaded to the GPU) when the set
    /// of distinct parts changes, so selection clicks and paints keep the existing GPU meshes.
    fn rebuild_scene(&mut self) -> Option<(Vec3, Vec3)> {
        self.scene_version = self.scene_version.wrapping_add(1);

        // Distinct part keys in deterministic order; each part is split by triangle colour
        // (`ColorId::MAIN` + any explicit subpart/pattern/glass colours), and each colour group
        // occupies `STUD_LOD_TIERS` consecutive mesh slots (`Full`, `Simplified`, `Omitted`).
        let mut seen_parts: HashMap<String, ()> = HashMap::new();
        let mut mesh_keys: Vec<String> = Vec::new();
        let ghost_key = self.ghost.as_ref().map(|g| g.part_id.to_ascii_lowercase());
        for key in self
            .model
            .placements()
            .iter()
            .map(|p| p.part.as_str().to_ascii_lowercase())
            .chain(ghost_key)
        {
            if !seen_parts.contains_key(&key) {
                seen_parts.insert(key.clone(), ());
                mesh_keys.push(key);
            }
        }

        let (mesh_vertices, part_to_mesh) = if mesh_keys == self.scene_mesh_keys && !self.scene_part_to_mesh.is_empty()
        {
            (Arc::clone(&self.scene.mesh_vertices), self.scene_part_to_mesh.clone())
        } else {
            self.mesh_version = self.mesh_version.wrapping_add(1);
            // Warm any uncached library parts in parallel across CPU cores using the binary
            // on-disk `.qbm` cache before assembling GPU vertex buffers.
            if let Some(cache) = self.baked_cache.as_ref().map(Arc::clone) {
                let details = [StudDetail::Full, StudDetail::Simplified, StudDetail::Omitted];
                let to_warm: Vec<String> = mesh_keys
                    .iter()
                    .filter(|k| !self.custom_parts.contains_key(k.as_str()))
                    .filter(|k| {
                        details
                            .iter()
                            .any(|&d| !self.part_meshes.meshes.contains_key(&((*k).clone(), d)))
                    })
                    .cloned()
                    .collect();
                if !to_warm.is_empty() {
                    cache.bake_parts_lod_parallel(&to_warm, &details);
                    for key in &to_warm {
                        for &detail in &details {
                            let mesh = cache.get_or_bake_lod(key, detail).ok();
                            self.part_meshes.meshes.insert((key.clone(), detail), mesh);
                        }
                    }
                }
            }

            let mut verts: Vec<Vec<MeshVertex>> = Vec::with_capacity(mesh_keys.len() * STUD_LOD_TIERS);
            let mut map: HashMap<String, Vec<(ColorId, usize)>> = HashMap::with_capacity(mesh_keys.len());
            for key in &mesh_keys {
                let lod_meshes = [
                    self.part_meshes.get_lod_with_custom(
                        key,
                        StudDetail::Full,
                        self.library.as_ref(),
                        &self.custom_parts,
                    ),
                    self.part_meshes.get_lod_with_custom(
                        key,
                        StudDetail::Simplified,
                        self.library.as_ref(),
                        &self.custom_parts,
                    ),
                    self.part_meshes.get_lod_with_custom(
                        key,
                        StudDetail::Omitted,
                        self.library.as_ref(),
                        &self.custom_parts,
                    ),
                ];
                let mut sub_colors: Vec<ColorId> = Vec::new();
                if let Some(full) = &lod_meshes[0] {
                    for t in &full.triangles {
                        if !sub_colors.contains(&t.color) {
                            sub_colors.push(t.color);
                        }
                    }
                }
                if sub_colors.is_empty() {
                    let edge_only = lod_meshes[0]
                        .as_ref()
                        .is_some_and(|m| m.warnings.is_empty() && !m.edges.is_empty());
                    if !edge_only {
                        // Fallback box slot when the part could not be flattened, or has nothing
                        // to draw (for example because its sub-files are missing).
                        let base = verts.len();
                        for _ in 0..STUD_LOD_TIERS {
                            verts.push(Vec::new());
                        }
                        map.insert(key.clone(), vec![(ColorId::MAIN, base)]);
                    } else {
                        // Flattened cleanly to edge lines alone (e.g. a wireframe-only edge
                        // primitive like `4-4edge.dat`): omit solid fallback box.
                        map.insert(key.clone(), Vec::new());
                    }
                } else {
                    let mut groups = Vec::with_capacity(sub_colors.len());
                    for col in sub_colors {
                        let base = verts.len();
                        for mesh_opt in &lod_meshes {
                            let tier_verts = match mesh_opt {
                                Some(mesh) => mesh
                                    .triangles
                                    .iter()
                                    .filter(|t| t.color == col)
                                    .flat_map(|t| {
                                        let n = t.normal.to_array();
                                        t.vertices.map(|v| MeshVertex {
                                            position: v.to_array(),
                                            normal: n,
                                        })
                                    })
                                    .collect(),
                                None => Vec::new(),
                            };
                            verts.push(tier_verts);
                        }
                        groups.push((col, base));
                    }
                    map.insert(key.clone(), groups);
                }
            }
            self.scene_mesh_keys = mesh_keys;
            (Arc::new(verts), map)
        };

        let base_cache_hit =
            self.gizmo.drag.is_none() && self.scene_base_key == Some((self.edit_generation, self.mesh_version));

        let (instances, part_lines, model_bounds) = if base_cache_hit {
            (
                self.scene_base_instances.clone(),
                Arc::clone(&self.scene_base_part_lines),
                self.scene_base_bounds,
            )
        } else {
            let mut instances: Vec<RenderInstance> = Vec::with_capacity(self.model.len() + 1);
            let mut part_lines = PartLines::default();
            let mut model_bounds: Option<(Vec3, Vec3)> = None;

            for placement in self.model.placements() {
                let key = placement.part.as_str().to_ascii_lowercase();
                let flattened = self
                    .part_meshes
                    .get_with_custom(&key, self.library.as_ref(), &self.custom_parts);
                // Lines without male-stud outlines, drawn when the instance's stud LOD tier is not
                // `Full` (shared by `Simplified` and `Omitted`; see `PartLines`).
                let reduced = self.part_meshes.get_lod_with_custom(
                    &key,
                    StudDetail::Omitted,
                    self.library.as_ref(),
                    &self.custom_parts,
                );

                if let Some(groups) = part_to_mesh.get(&key) {
                    if groups.is_empty() {
                        push_part_lines(
                            &mut part_lines.unmeshed,
                            flattened.as_deref(),
                            placement.transform,
                            placement.color,
                            &self.colors,
                        );
                    }
                    for (idx, &(sub_color, mesh_id)) in groups.iter().enumerate() {
                        let effective_color = if sub_color == ColorId::MAIN {
                            if placement.color == ColorId::MAIN {
                                ColorId(15)
                            } else {
                                placement.color
                            }
                        } else {
                            sub_color
                        };
                        let rgba = resolve_rgba(&self.colors, effective_color);
                        instances.push(RenderInstance {
                            mesh_id,
                            color_id: effective_color,
                            rgba,
                            transform: placement.transform,
                        });
                        if idx == 0 {
                            push_part_lines(
                                &mut part_lines.full,
                                flattened.as_deref(),
                                placement.transform,
                                placement.color,
                                &self.colors,
                            );
                            push_part_lines(
                                &mut part_lines.reduced,
                                reduced.as_deref(),
                                placement.transform,
                                placement.color,
                                &self.colors,
                            );
                        } else {
                            part_lines.full.end_instance();
                            part_lines.reduced.end_instance();
                        }
                    }
                }

                if let Some(mesh) = flattened.as_deref() {
                    if let Some((bmin, bmax)) = mesh.bounds {
                        let wmin = placement.transform.transform_point3(bmin);
                        let wmax = placement.transform.transform_point3(bmax);
                        let lo = wmin.min(wmax);
                        let hi = wmin.max(wmax);
                        model_bounds = Some(match model_bounds {
                            Some((cur_min, cur_max)) => (cur_min.min(lo), cur_max.max(hi)),
                            None => (lo, hi),
                        });
                    }
                } else {
                    let pos = Vec3::from(placement.transform.translation);
                    let lo = pos + Vec3::new(-40.0, 0.0, -20.0);
                    let hi = pos + Vec3::new(40.0, 24.0, 20.0);
                    model_bounds = Some(match model_bounds {
                        Some((cur_min, cur_max)) => (cur_min.min(lo), cur_max.max(hi)),
                        None => (lo, hi),
                    });
                }
            }

            let part_lines = Arc::new(part_lines);
            if self.gizmo.drag.is_none() {
                self.scene_base_key = Some((self.edit_generation, self.mesh_version));
                self.scene_base_instances = instances.clone();
                self.scene_base_part_lines = Arc::clone(&part_lines);
                self.scene_base_bounds = model_bounds;
                // Edits only grow the grid; the placement plane (`y_level`) moves on load/new.
                self.ground.grow_to_fit(model_bounds);
            } else {
                self.scene_base_key = None;
            }
            (instances, part_lines, model_bounds)
        };

        let mut edges: Vec<EdgeVertex> = Vec::new();

        // Selection wireframe highlight (#26).
        let highlight_color = [0.15, 0.90, 1.0, 1.0];
        for placement in self.model.placements() {
            if !self.selection.contains(placement.id) {
                continue;
            }
            let key = placement.part.as_str().to_ascii_lowercase();
            let mesh = self
                .part_meshes
                .get_with_custom(&key, self.library.as_ref(), &self.custom_parts);
            let (bmin, bmax) = mesh
                .as_ref()
                .and_then(|m| m.bounds)
                .unwrap_or((Vec3::new(-40.0, 0.0, -20.0), Vec3::new(40.0, 24.0, 20.0)));
            let obb = Obb::from_local_bounds(bmin, bmax, placement.transform, 0.0);
            edges.extend(build_obb_highlight_edges(&obb, highlight_color));
        }

        // Blender-style 3D Render Camera frustum + 3D Key Light + Point Light markers in Render mode.
        if self.workspace_mode == WorkspaceMode::Render {
            if !self.render_dialog.view_locked_to_camera {
                edges.extend(self.render_dialog.build_camera_frustum_edges());
            }
            edges.extend(self.render_dialog.build_key_light_edges(model_bounds));
            edges.extend(self.render_dialog.build_point_light_edges());
        }

        // Move / Rotate 3D gizmo overlay: on the selected Render item (Camera or Key Light) in
        // Render mode, or on selected parts in Build mode (#27).
        let mut overlay_meshes = Vec::new();
        let gizmo_center = if self.workspace_mode == WorkspaceMode::Render {
            if self.gizmo_active() {
                self.render_dialog.selected_gizmo_center(model_bounds)
            } else {
                None
            }
        } else if self.gizmo_active() && self.ghost.is_none() {
            GizmoState::selection_center(&self.model, &self.selection)
        } else {
            None
        };
        if let Some(center) = gizmo_center {
            let handle_len = self.gizmo_handle_len();
            let active = self
                .render_cam_drag
                .as_ref()
                .map(|d| d.axis)
                .or_else(|| self.gizmo.drag.as_ref().map(|d| d.axis))
                .or(self.gizmo.hovered_axis);
            edges.extend(build_gizmo_edges(self.gizmo.mode, center, handle_len, active));
            overlay_meshes = build_gizmo_meshes(self.gizmo.mode, center, handle_len, active);
        }

        let center_xz = match model_bounds {
            Some((min, max)) => ((min.x + max.x) * 0.5, (min.z + max.z) * 0.5),
            None => (0.0, 0.0),
        };

        self.scene_base_counts = (instances.len(), edges.len());
        self.scene_part_to_mesh = part_to_mesh;
        let mut scene = SceneData {
            version: self.scene_version,
            mesh_version: self.mesh_version,
            mesh_vertices,
            instances,
            edges,
            overlay_meshes,
            part_lines,
            model_center_xz: center_xz,
        };
        self.push_ghost_overlay(&mut scene);
        self.scene = Arc::new(scene);

        model_bounds
    }

    /// Re-apply the ghost overlay after the ghost moved, rotated or was cancelled, without
    /// rebuilding the model scene or changing the mesh version (so no GPU mesh is re-created).
    fn refresh_ghost(&mut self) {
        let needs_mesh = self
            .ghost
            .as_ref()
            .is_some_and(|g| !self.scene_part_to_mesh.contains_key(&g.part_id.to_ascii_lowercase()));
        if needs_mesh {
            self.rebuild_scene();
            return;
        }
        self.scene_version = self.scene_version.wrapping_add(1);
        let (n_instances, n_edges) = self.scene_base_counts;
        let mut scene = SceneData {
            version: self.scene_version,
            mesh_version: self.scene.mesh_version,
            mesh_vertices: Arc::clone(&self.scene.mesh_vertices),
            instances: self.scene.instances[..n_instances.min(self.scene.instances.len())].to_vec(),
            edges: self.scene.edges[..n_edges.min(self.scene.edges.len())].to_vec(),
            overlay_meshes: self.scene.overlay_meshes.clone(),
            part_lines: Arc::clone(&self.scene.part_lines),
            model_center_xz: self.scene.model_center_xz,
        };
        self.push_ghost_overlay(&mut scene);
        self.scene = Arc::new(scene);
    }

    /// Whether `part_id` can be recoloured by the user.
    ///
    /// Stickers (LDraw category `Sticker`) and fixed-colour assemblies whose flattened triangles
    /// never reference `ColorId::MAIN` (16) have fixed artwork/colours and cannot be painted.
    fn is_part_recolourable(&mut self, part_id: &str) -> bool {
        if let Some(entry) = self.library.as_ref().and_then(|idx| idx.get(part_id))
            && entry
                .category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("Sticker"))
        {
            return false;
        }
        let key = part_id.to_ascii_lowercase();
        if let Some(mesh) = self
            .part_meshes
            .get_with_custom(&key, self.library.as_ref(), &self.custom_parts)
            && !mesh.triangles.is_empty()
            && !mesh.triangles.iter().any(|t| t.color == ColorId::MAIN)
        {
            return false;
        }
        true
    }

    /// Append the translucent ghost preview instance and its outline to `scene` (#25).
    fn push_ghost_overlay(&mut self, scene: &mut SceneData) {
        let Some(ghost) = self.ghost.clone() else {
            return;
        };
        let key = ghost.part_id.to_ascii_lowercase();
        let Some(groups) = self.scene_part_to_mesh.get(&key).cloned() else {
            return;
        };
        let recolourable = self.is_part_recolourable(&ghost.part_id);
        let flattened = self
            .part_meshes
            .get_with_custom(&key, self.library.as_ref(), &self.custom_parts);

        for (sub_color, mesh_id) in groups {
            let effective_color = if sub_color == ColorId::MAIN {
                if recolourable {
                    self.color_picker.active_color
                } else {
                    ColorId(15)
                }
            } else {
                sub_color
            };
            let mut ghost_rgba = if ghost.colliding {
                [0.95, 0.15, 0.15, 0.60]
            } else {
                let mut c = resolve_rgba(&self.colors, effective_color);
                c[3] = c[3].min(0.55);
                c
            };
            ghost_rgba[3] = ghost_rgba[3].min(0.65);

            scene.instances.push(RenderInstance {
                mesh_id,
                color_id: effective_color,
                rgba: ghost_rgba,
                transform: ghost.transform,
            });
        }

        let (bmin, bmax) = flattened
            .as_ref()
            .and_then(|m| m.bounds)
            .unwrap_or((Vec3::new(-40.0, 0.0, -20.0), Vec3::new(40.0, 24.0, 20.0)));
        let obb = Obb::from_local_bounds(bmin, bmax, ghost.transform, 0.0);
        let outline = if ghost.colliding {
            [1.0, 0.2, 0.2, 1.0]
        } else {
            [0.2, 1.0, 0.45, 1.0]
        };
        scene.edges.extend(build_obb_highlight_edges(&obb, outline));
    }

    /// Commit the ghost at its last checked (snapped) transform in the colour picker's active
    /// colour (or `ColorId::MAIN` for fixed-colour/sticker parts); refused while it collides.
    fn commit_ghost(&mut self) {
        let Some(ghost) = self.ghost.clone() else {
            return;
        };
        let place_color = if self.is_part_recolourable(&ghost.part_id) {
            self.color_picker.active_color
        } else {
            ColorId::MAIN
        };
        match ghost.commit(&mut self.model, &mut self.command_stack, place_color) {
            Ok(new_id) => {
                self.status_message = format!("Placed {} (#{new_id})", ghost.part_id);
                self.mark_model_changed();
                self.rebuild_scene();
            }
            Err(PlacementCommitError::Colliding) => {
                self.status_message = "Placement refused: collides with existing part".to_owned();
            }
            Err(PlacementCommitError::Command(err)) => {
                self.status_message = format!("Placement failed: {err}");
            }
        }
    }

    /// Forget everything derived from the model's geometry; call after any model mutation.
    fn mark_model_changed(&mut self) {
        self.placement_world = None;
        self.dirty = true;
        self.edit_generation = self.edit_generation.wrapping_add(1);
        self.doc_generation = self.doc_generation.wrapping_add(1);
    }

    /// Mark a render-only edit (Render Camera, lights, Render Studio settings) that is saved in
    /// the `.mpd` but does not change geometry: dirty for save/autosave, caches kept.
    fn mark_render_changed(&mut self) {
        self.dirty = true;
        self.doc_generation = self.doc_generation.wrapping_add(1);
    }

    /// Connectivity and collision body bounds of `part`, inferred once per part per session.
    fn connectivity_and_body_bounds(&mut self, part: &str) -> PartGeometry {
        let key = part.to_ascii_lowercase();
        if let Some(geom) = self.part_geometry.get(&key) {
            return geom.clone();
        }
        let geom = self.infer_part_geometry(&key);
        self.part_geometry.insert(key, geom.clone());
        geom
    }

    fn infer_part_geometry(&mut self, key: &str) -> PartGeometry {
        if let Some(mesh) = self
            .part_meshes
            .get_with_custom(key, self.library.as_ref(), &self.custom_parts)
        {
            let refs: Vec<(PartId, Affine3A)> = mesh
                .subfile_refs
                .iter()
                .map(|r| (r.part.clone(), r.transform))
                .collect();
            let conn = infer_connectivity(PartId::new(key), &refs, mesh.bounds);
            let bounds = mesh
                .bounds
                .map(|(lo, hi)| body_bounds(lo, hi, &conn))
                .unwrap_or((Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 24.0, 20.0)));
            (Arc::new(conn), bounds)
        } else {
            let bounds = (Vec3::new(-40.0, 0.0, -20.0), Vec3::new(40.0, 24.0, 20.0));
            let stud_refs: Vec<(PartId, Affine3A)> = [-30.0, -10.0, 10.0, 30.0]
                .into_iter()
                .flat_map(|x| {
                    [-10.0, 10.0].into_iter().map(move |z| {
                        (
                            PartId::from("stud.dat"),
                            Affine3A::from_translation(Vec3::new(x, 0.0, z)),
                        )
                    })
                })
                .collect();
            let conn = infer_connectivity(PartId::new(key), &stud_refs, Some(bounds));
            (Arc::new(conn), bounds)
        }
    }

    /// World connectors and collision world of the current model, built once per model change.
    fn placement_world(&mut self) -> Arc<PlacementWorld> {
        if let Some(world) = &self.placement_world {
            return Arc::clone(world);
        }
        let placements = self.model.placements().to_vec();
        let mut connectors = Vec::new();
        let mut collision = CollisionWorld::new();
        for p in placements {
            let (conn, (bmin, bmax)) = self.connectivity_and_body_bounds(p.part.as_str());
            connectors.extend(world_connectors(p.id, &conn, p.transform));
            collision.insert(
                p.id,
                Obb::from_local_bounds(bmin, bmax, p.transform, DEFAULT_INWARD_TOLERANCE),
            );
        }
        let world = Arc::new(PlacementWorld { connectors, collision });
        self.placement_world = Some(Arc::clone(&world));
        world
    }

    /// Cast a screen-space pick ray from `(ndc_x, ndc_y)` into the current model.
    ///
    /// Runs an OBB broad-phase filter over all placements first so only the handful of parts along
    /// the ray fetch their cached triangle arrays for narrow-phase testing.
    fn pick_hit_at_ndc(&mut self, ndc_x: f32, ndc_y: f32, aspect: f32) -> (Ray, Option<PickHit>) {
        let (origin, dir) = self.camera.screen_ray(ndc_x, ndc_y, aspect);
        let ray = Ray::new(origin, dir);

        let mut candidates: Vec<(PlacementId, Affine3A, Obb, Option<TriangleList>)> = Vec::new();

        for placement in self.model.placements() {
            let key = placement.part.as_str().to_ascii_lowercase();
            let mesh = self
                .part_meshes
                .get_with_custom(&key, self.library.as_ref(), &self.custom_parts);
            let (bmin, bmax) = mesh
                .as_ref()
                .and_then(|m| m.bounds)
                .unwrap_or((Vec3::new(-40.0, 0.0, -20.0), Vec3::new(40.0, 24.0, 20.0)));
            let obb = Obb::from_local_bounds(bmin, bmax, placement.transform, 0.0);
            if ray_intersect_obb(&ray, &obb).is_none() {
                continue;
            }
            let tris = self
                .part_meshes
                .get_pick_triangles(&key, self.library.as_ref(), &self.custom_parts);
            candidates.push((placement.id, placement.transform, obb, tris));
        }

        let targets: Vec<PickTarget<'_>> = candidates
            .iter()
            .map(|(id, transform, obb, tris)| PickTarget {
                placement_id: *id,
                transform: *transform,
                obb: *obb,
                local_triangles: tris.as_deref().map(Vec::as_slice),
            })
            .collect();

        let hit = pick_ray(&ray, &targets);
        (ray, hit)
    }

    /// Gizmo handle length (LDU) for the current camera distance.
    fn gizmo_handle_len(&self) -> f32 {
        (self.camera.distance * 0.18).clamp(30.0, 160.0)
    }

    /// Camera ray through screen point `pos` of the viewport `rect`.
    fn viewport_ray(&self, pos: egui::Pos2, rect: egui::Rect) -> Option<Ray> {
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return None;
        }
        let ndc_x = ((pos.x - rect.left()) / rect.width()) * 2.0 - 1.0;
        let ndc_y = 1.0 - ((pos.y - rect.top()) / rect.height()) * 2.0;
        let cam = if self.workspace_mode == WorkspaceMode::Render {
            self.render_dialog.viewport_camera_for_frame(self.camera, rect)
        } else {
            self.camera
        };
        let (origin, dir) = cam.screen_ray(ndc_x, ndc_y, rect.width() / rect.height());
        Some(Ray::new(origin, dir))
    }

    /// Gizmo axis under `ray`, if the gizmo is shown (Move/Rotate tool on selected Render item
    /// in Render mode, or on selected parts in Build mode).
    fn gizmo_axis_under(&self, ray: &Ray) -> Option<GizmoAxis> {
        if !self.gizmo_active() {
            return None;
        }
        let center = if self.workspace_mode == WorkspaceMode::Render {
            self.render_dialog.selected_gizmo_center(self.scene_base_bounds)?
        } else {
            if self.ghost.is_some() {
                return None;
            }
            GizmoState::selection_center(&self.model, &self.selection)?
        };
        pick_gizmo_axis(self.gizmo.mode, ray, center, self.gizmo_handle_len())
    }

    fn undo(&mut self) {
        if let Ok(true) = self.command_stack.undo(&mut self.model) {
            self.selection.retain_existing(&self.model);
            self.mark_model_changed();
            self.rebuild_scene();
            self.status_message = "Undid last edit".to_owned();
        }
    }

    fn redo(&mut self) {
        if let Ok(true) = self.command_stack.redo(&mut self.model) {
            self.selection.retain_existing(&self.model);
            self.mark_model_changed();
            self.rebuild_scene();
            self.status_message = "Redid edit".to_owned();
        }
    }

    /// Copy the selection into the in-app clipboard and put [`OS_CLIPBOARD_MARKER`] on the OS
    /// clipboard so a later `Ctrl+V` arrives as an `Event::Paste`.
    fn action_copy(&mut self, ctx: &egui::Context) {
        let n = self.clipboard.copy(&self.model, &self.selection);
        if n > 0 {
            ctx.copy_text(OS_CLIPBOARD_MARKER.to_owned());
            self.status_message = format!("Copied {n} placement(s)");
        }
    }

    fn action_cut(&mut self, ctx: &egui::Context) {
        if let Ok(n) = self
            .clipboard
            .cut(&mut self.model, &mut self.command_stack, &mut self.selection)
            && n > 0
        {
            ctx.copy_text(OS_CLIPBOARD_MARKER.to_owned());
            self.mark_model_changed();
            self.rebuild_scene();
            self.status_message = format!("Cut {n} placement(s)");
        }
    }

    fn action_paste(&mut self) {
        let (h, _) = self.grid_mode.steps();
        if let Ok(ids) = self.clipboard.paste(
            &mut self.model,
            &mut self.command_stack,
            &mut self.selection,
            Vec3::new(h, 0.0, 0.0),
        ) && !ids.is_empty()
        {
            self.mark_model_changed();
            self.rebuild_scene();
            self.status_message = format!("Pasted {} placement(s)", ids.len());
        }
    }

    fn action_clone(&mut self) {
        let (h, _) = self.grid_mode.steps();
        if let Ok(ids) = clone_selection(
            &mut self.model,
            &mut self.command_stack,
            &mut self.selection,
            Vec3::new(h, 0.0, 0.0),
        ) && !ids.is_empty()
        {
            self.mark_model_changed();
            self.rebuild_scene();
            self.status_message = format!("Cloned {} placement(s)", ids.len());
        }
    }

    fn action_delete(&mut self) {
        if let Ok(n) = delete_selection(&mut self.model, &mut self.command_stack, &mut self.selection)
            && n > 0
        {
            self.mark_model_changed();
            self.rebuild_scene();
            self.status_message = format!("Deleted {n} placement(s)");
        }
    }

    /// Swap in a freshly downloaded or user-selected LDraw library and re-flatten the scene.
    fn apply_loaded_library(&mut self, loaded: LoadedLibrary, egui_ctx: &egui::Context) {
        let count = loaded.index.len();
        let was_dirty = self.dirty;
        self.library = Some(loaded.index.clone());
        self.baked_cache = BakedMeshCache::new(loaded.index, default_mesh_cache_dir())
            .ok()
            .map(Arc::new);
        self.colors = loaded.colors;
        self.palette = PaletteState::new(self.library.as_ref());
        self.thumbnails = ThumbnailManager::new(self.library.clone(), egui_ctx.clone());
        self.part_meshes = PartMeshCache::default();
        self.part_geometry.clear();
        self.scene_mesh_keys.clear();
        self.scene_part_to_mesh.clear();
        self.scene_base_key = None;
        self.placement_world = None;
        self.dirty = was_dirty;
        self.rebuild_scene();
        let mut message = format!(
            "Loaded LDraw library ({count} parts) from {}",
            loaded.source_path.display()
        );
        if let Some(warning) = &loaded.warning {
            message.push_str(&format!(". Warning: {warning}"));
        }
        if let Some(file) = library_setup::remembered_path_file()
            && let Err(err) = library_setup::write_remembered_path(&file, &loaded.source_path)
        {
            message.push_str(&format!(". Warning: could not remember the library path ({err})"));
        }
        self.status_message = message;
        self.library_setup.set_loaded_path(Some(loaded.source_path));
    }

    /// Save the current model to `loaded_path`, or open the native Save As dialog if untitled.
    /// A recovered document asks before overwriting its original.
    fn action_save(&mut self) {
        self.save_then(None);
    }

    /// Prompt for a destination path via the native OS Save dialog and write the model there.
    fn action_save_as(&mut self) {
        self.action_save_as_then(None);
    }

    fn action_save_as_then(&mut self, then: Option<DocAction>) {
        let default_name: String = if let Some(path) = self.loaded_path.as_deref() {
            if self.render_dialog.has_lossy_render_state() && !is_qbk_path(path) {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .map_or_else(|| "untitled.qbk".to_owned(), |stem| format!("{stem}.qbk"))
            } else {
                path.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("untitled.qbk")
                    .to_owned()
            }
        } else if let Some(stem) = self
            .imported_source
            .as_deref()
            .and_then(Path::file_stem)
            .and_then(|s| s.to_str())
        {
            format!("{stem}.qbk")
        } else {
            "untitled.qbk".to_owned()
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save QuickBrick Project")
            .set_file_name(&default_name)
            .add_filter("QuickBrick Project (*.qbk)", &["qbk"])
            .add_filter("LDraw MPD (*.mpd)", &["mpd"])
            .add_filter("LDraw LDR (*.ldr)", &["ldr"]);
        if let Some(parent) = self
            .loaded_path
            .as_deref()
            .or(self.imported_source.as_deref())
            .and_then(Path::parent)
        {
            dialog = dialog.set_directory(parent);
        }
        if let Some(mut path) = dialog.save_file() {
            if path.extension().is_none() {
                path.set_extension("qbk");
            }
            self.request_save_to_path(&path, then);
        } else {
            self.status_message = NO_DIALOG_RESULT.to_owned();
        }
    }

    /// Show the minimal "Type a path" window used when the native dialog is cancelled or missing.
    fn ui_path_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &mut self.path_prompt else {
            return;
        };
        let mut open = true;
        let mut submit = false;
        let title = if prompt.save { "Save to path" } else { "Open path" };
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                let resp = ui.text_edit_singleline(&mut prompt.text);
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.button(if prompt.save { "Save" } else { "Open" }).clicked() || enter {
                    submit = true;
                }
            });
        if submit {
            let text = prompt.text.trim().to_owned();
            let save = prompt.save;
            if !text.is_empty() {
                self.path_prompt = None;
                let mut path = PathBuf::from(text);
                if save {
                    if path.extension().is_none() {
                        path.set_extension("qbk");
                    }
                    self.request_save_to_path(&path, None);
                } else {
                    self.open_file(&path);
                }
            }
        } else if !open {
            self.path_prompt = None;
        }
    }

    /// Write the model to `path`, update `loaded_path` + watcher, and clear the dirty/autosave state.
    ///
    /// Writes a `.qbk` ZIP archive (with `model.mpd` + `render.json`) when `path` ends with
    /// `.qbk`, or standard LDraw MPD text otherwise.
    fn save_to_path(&mut self, path: &Path) {
        let mpd_name = if is_qbk_path(path) {
            "model.mpd"
        } else {
            path.file_name().and_then(|s| s.to_str()).unwrap_or("model.mpd")
        };
        let mpd_text = match save_model_mpd_with_custom_parts(&self.model, mpd_name, &self.custom_parts) {
            Ok(text) => text,
            Err(err) => {
                self.status_message = format!("Failed to save {}: {err}", path.display());
                return;
            }
        };
        let bytes = if is_qbk_path(path) {
            let render_state = self.render_dialog.export_model_render_state();
            match write_qbk_bytes(&mpd_text, render_state.as_ref()) {
                Ok(archive) => archive,
                Err(err) => {
                    self.status_message = format!("Failed to encode {}: {err}", path.display());
                    return;
                }
            }
        } else {
            mpd_text.into_bytes()
        };
        match autosave::write_atomic(path, &bytes) {
            Ok(()) => {
                self.loaded_path = Some(path.to_path_buf());
                self.imported_source = None;
                self.recovered_from = None;
                self.dirty = false;
                // Only this session's own slot; pending recoveries of other sessions stay offered.
                self.autosaved_generation = None;
                if let Some(store) = &self.autosave {
                    store.clear();
                }
                // Our own write must not look like an external edit to the live-reload watcher.
                if let Some(watcher) = &mut self.watcher
                    && watcher.path() == path
                {
                    watcher.acknowledge_write(&bytes);
                } else {
                    let mut watcher = FileWatcher::new(path.to_path_buf(), Duration::from_millis(200));
                    watcher.acknowledge_write(&bytes);
                    self.watcher = Some(watcher);
                }
                self.record_recent_file(path);
                self.status_message = format!("Saved {} ({} placement(s))", path.display(), self.model.len());
            }
            Err(err) => {
                self.status_message = format!("Failed to save {}: {err}", path.display());
            }
        }
    }

    /// Periodically write this session's autosave snapshot when the model has unsaved edits
    /// that were not written yet. Returns how long until the next check is due, if one is (egui
    /// only redraws on input, so the caller schedules a repaint for it).
    fn maybe_autosave(&mut self) -> Option<Duration> {
        let store = self.autosave.as_ref()?;
        let decision = decide_autosave(AutosaveInputs {
            dirty: self.dirty,
            model_empty: self.model.is_empty(),
            generation: self.doc_generation,
            written_generation: self.autosaved_generation,
            since_last_write: self.last_autosave.elapsed(),
            interval: AUTOSAVE_INTERVAL,
            target_is_unresolved_recovery: self.pending_recovery.iter().any(|snap| snap.occupies(store)),
        });
        match decision {
            AutosaveDecision::Idle => None,
            AutosaveDecision::WaitFor(remaining) => Some(remaining),
            AutosaveDecision::WriteNow => {
                // On failure, retry after a full interval rather than every frame.
                self.last_autosave = Instant::now();
                let render_state = self.render_dialog.export_model_render_state();
                if store
                    .write_with_render_state(
                        &self.model,
                        &self.custom_parts,
                        self.loaded_path.as_deref(),
                        render_state.as_ref(),
                    )
                    .is_ok()
                {
                    self.autosaved_generation = Some(self.doc_generation);
                    None
                } else {
                    Some(AUTOSAVE_INTERVAL)
                }
            }
        }
    }

    /// Snapshot everything [`PathtraceInputs::build`] needs so the scene can be built on a worker
    /// thread. Cheap: meshes are `Arc`s; only the placements, colour table, library index and
    /// custom parts are cloned.
    fn pathtrace_inputs(&self) -> PathtraceInputs {
        let cached_meshes = self
            .part_meshes
            .meshes
            .iter()
            .filter(|((_, detail), _)| *detail == StudDetail::Full)
            .map(|((key, _), mesh)| (key.clone(), mesh.clone()))
            .collect();
        PathtraceInputs {
            placements: self.model.placements().to_vec(),
            colors: self.colors.clone(),
            library: self.library.clone(),
            custom_parts: self.custom_parts.clone(),
            cached_meshes,
            fallback_floor_y: self.ground.y_level,
        }
    }
}

/// Owned inputs for building the path-tracer scene off the UI thread.
struct PathtraceInputs {
    placements: Vec<quickbrick_core::Placement>,
    colors: ColorTable,
    library: Option<PartIndex>,
    custom_parts: HashMap<String, Document>,
    /// Already-flattened full-detail meshes from the UI's [`PartMeshCache`], by lower-case part name.
    cached_meshes: HashMap<String, Option<Arc<FlattenedMesh>>>,
    fallback_floor_y: f32,
}

impl PathtraceInputs {
    fn build_geometry(self) -> (Vec<PtMeshInput>, Vec<PtMaterial>, Vec<PtPlacementInput>, f32) {
        let mut part_meshes = PartMeshCache::default();
        for (key, mesh) in self.cached_meshes {
            part_meshes.meshes.insert((key, StudDetail::Full), mesh);
        }
        let mut part_buckets: HashMap<String, Vec<(ColorId, usize)>> = HashMap::new();
        let mut meshes: Vec<PtMeshInput> = Vec::new();
        let mut material_map: HashMap<ColorId, usize> = HashMap::new();
        let mut materials: Vec<PtMaterial> = Vec::new();

        let colors = &self.colors;
        let mut intern_material = |color: ColorId| -> usize {
            if let Some(&id) = material_map.get(&color) {
                return id;
            }
            let mat = match colors.resolve(color, ColorId::MAIN) {
                Some(resolved) => PtMaterial::from_resolved(&resolved),
                None => PtMaterial::from_rgba_and_finish(resolve_rgba(colors, color), None, 0),
            };
            let id = materials.len();
            materials.push(mat);
            material_map.insert(color, id);
            id
        };

        let mut placements: Vec<PtPlacementInput> = Vec::new();
        for (source, placement) in self.placements.iter().enumerate() {
            let key = placement.part.as_str().to_ascii_lowercase();
            if !part_buckets.contains_key(&key) {
                let mut buckets = Vec::new();
                if let Some(flat) = part_meshes.get_with_custom(&key, self.library.as_ref(), &self.custom_parts) {
                    let mut by_color: BTreeMap<ColorId, Vec<([Vec3; 3], Vec3)>> = BTreeMap::new();
                    for tri in &flat.triangles {
                        by_color.entry(tri.color).or_default().push((tri.vertices, tri.normal));
                    }
                    for (tri_color, tris) in by_color {
                        if tris.is_empty() {
                            continue;
                        }
                        let mesh_idx = meshes.len();
                        meshes.push(PtMeshInput { triangles: tris });
                        buckets.push((tri_color, mesh_idx));
                    }
                }
                part_buckets.insert(key.clone(), buckets);
            }

            if let Some(buckets) = part_buckets.get(&key) {
                for &(tri_color, mesh_index) in buckets {
                    let resolved_color = if tri_color == ColorId::MAIN {
                        placement.color
                    } else {
                        tri_color
                    };
                    let material_index = intern_material(resolved_color);
                    placements.push(PtPlacementInput {
                        mesh_index,
                        material_index,
                        transform: placement.transform,
                        step: placement.step,
                        source,
                    });
                }
            }
        }

        (meshes, materials, placements, self.fallback_floor_y)
    }

    /// Build a flat 2-level BVH [`PtScene`] from the model placements, full-detail meshes, and
    /// `LDConfig` colour table. Returns `(scene, floor_y)`.
    fn build(self) -> (PtScene, f32) {
        let (meshes, materials, placements, fallback_floor_y) = self.build_geometry();
        let scene = PtScene::build(&meshes, materials, &placements);
        let floor_y = scene.bounds.map_or(fallback_floor_y, |(_, max)| max.y);
        (scene, floor_y)
    }

    /// Build an animated [`PtAnimatedScene`] template (BLASes built once) for multi-frame video
    /// renders. Returns `(animated_scene, floor_y)`.
    fn build_animated(
        self,
        env_map: Option<Arc<PtEnvMap>>,
        floor_texture: Option<Arc<PtFloorTexture>>,
    ) -> (PtAnimatedScene, f32) {
        let (meshes, materials, placements, fallback_floor_y) = self.build_geometry();
        let anim = PtAnimatedScene::build(&meshes, materials, &placements, env_map, floor_texture);
        let floor_y = anim.bounds().map_or(fallback_floor_y, |(_, max)| max.y);
        (anim, floor_y)
    }
}

/// Append the world-space edges and conditional lines of `mesh` placed at `transform` in
/// `color` to `set` as one instance run (an empty run when the part has no mesh).
fn push_part_lines(
    set: &mut LineSet,
    mesh: Option<&FlattenedMesh>,
    transform: Affine3A,
    color: ColorId,
    colors: &ColorTable,
) {
    if let Some(mesh) = mesh {
        for e in &mesh.edges {
            let rgba = line_rgba(colors, e.color, e.main_color, color);
            for v in [e.v1, e.v2] {
                set.edges.push(EdgeVertex {
                    position: transform.transform_point3(v).to_array(),
                    color: rgba,
                });
            }
        }
        for c in &mesh.optional_lines {
            let pair = ConditionalLineVertex::pair(
                transform.transform_point3(c.v1),
                transform.transform_point3(c.v2),
                transform.transform_point3(c.c1),
                transform.transform_point3(c.c2),
                line_rgba(colors, c.color, c.main_color, color),
            );
            set.conds.extend_from_slice(&pair);
        }
    }
    set.end_instance();
}

/// Surface colour of a part placed in `color`.
fn resolve_rgba(table: &ColorTable, color: ColorId) -> [f32; 4] {
    if let Some(resolved) = table.resolve(color, ColorId(4)) {
        let [r, g, b] = resolved.rgb;
        [
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
            f32::from(resolved.alpha) / 255.0,
        ]
    } else {
        // Basic fallback palette when LDConfig.ldr is not loaded.
        let rgb = match color.0 {
            0 => [0.11, 0.16, 0.20],
            1 => [0.00, 0.33, 0.75],
            2 => [0.14, 0.47, 0.25],
            4 => [0.79, 0.10, 0.04],
            14 => [0.95, 0.80, 0.05],
            15 => [0.95, 0.95, 0.95],
            _ => [0.65, 0.68, 0.72],
        };
        [rgb[0], rgb[1], rgb[2], 1.0]
    }
}

/// Colour of a flattened edge or conditional line (`color`, `main_color`) in a part placed in
/// `placement`: 16 is the placement colour, 24 the edge colour of the line's main colour.
///
/// Translucent surfaces (like Trans-Clear `47`) and very dark surfaces (like Dark Brown `308` or
/// Black `0`) have bright or white `EDGE` entries in `LDConfig.ldr` meant for unlit wireframe
/// viewers; softening those keeps brick seams legible without distracting white outlines.
fn line_rgba(table: &ColorTable, color: ColorId, main_color: ColorId, placement: ColorId) -> [f32; 4] {
    let (color, parent) = line_color_for_placement(color, main_color, placement);
    let parent_resolved = table.resolve(parent, parent);
    let parent_alpha = parent_resolved.as_ref().map_or(1.0, |c| f32::from(c.alpha) / 255.0);
    let alpha = if parent_alpha < 0.99 { 0.28 } else { 1.0 };

    if let Some(resolved) = table.resolve(color, parent) {
        let [r, g, b] = resolved.rgb;
        let edge = [f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0];
        if color == ColorId::EDGE
            && let Some(parent_c) = &parent_resolved
        {
            let base = [
                f32::from(parent_c.rgb[0]) / 255.0,
                f32::from(parent_c.rgb[1]) / 255.0,
                f32::from(parent_c.rgb[2]) / 255.0,
            ];
            let luma = |c: [f32; 3]| 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
            if luma(edge) > luma(base) + 0.12 {
                // Subtle lifted tone of the brick's own colour instead of harsh white.
                return [
                    (base[0] + 0.16).min(0.42),
                    (base[1] + 0.16).min(0.42),
                    (base[2] + 0.16).min(0.42),
                    if parent_alpha < 0.99 { 0.24 } else { 0.48 },
                ];
            }
        }
        [edge[0], edge[1], edge[2], alpha]
    } else if color == ColorId::EDGE {
        [0.12, 0.12, 0.12, alpha]
    } else {
        let [r, g, b, _] = resolve_rgba(table, color);
        [r, g, b, alpha]
    }
}

impl eframe::App for QuickBrickApp {
    /// Runs every frame, also while the window is minimized, so close requests and autosave are
    /// handled even when `ui` is skipped.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_close_request(ctx);
        // Autosave of unsaved changes into this session's slot; wake up for the next one.
        if let Some(wait) = self.maybe_autosave() {
            ctx.request_repaint_after(wait);
        }
        if let Some(wait) = self.flush_preferences_save(false) {
            ctx.request_repaint_after(wait);
        }
    }

    fn on_exit(&mut self) {
        self.render_dialog.shut_down();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Complete any background LDraw library or Rebrickable colour catalog download.
        if let Some(loaded) = self.library_setup.poll() {
            self.apply_loaded_library(loaded, ui.ctx());
            ui.ctx().request_repaint();
        }
        self.poll_color_catalog();
        self.updater.poll();

        // Upload any newly rendered background thumbnails (#32).
        if self.thumbnails.poll_ready(ui.ctx()) {
            ui.ctx().request_repaint();
        }

        // Poll the open file for live MCP edits (D9, #36).
        if let Some(watcher) = &mut self.watcher {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
            if let Some(bytes) = watcher.poll_changed() {
                let path = watcher.path().to_path_buf();
                // A live reload keeps the user's view; only opening a file frames the model.
                self.load_model_bytes(&bytes, &path, CameraFit::KeepView);
                self.dirty = false;
            }
        }

        egui::Panel::top("menu_bar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("New (Ctrl+N)").clicked() {
                        self.request_doc_action(DocAction::New);
                        ui.close();
                    }
                    if ui.button("Open... (Ctrl+O)").clicked() {
                        ui.close();
                        self.request_doc_action(DocAction::Open);
                    }
                    ui.menu_button("Open Recent", |ui| {
                        if self.recent_files.is_empty() {
                            ui.add_enabled(false, egui::Button::new("(No recent files)"));
                        } else {
                            let recents = self.recent_files.clone();
                            for path in recents {
                                let label = path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .map_or_else(|| path.display().to_string(), str::to_owned);
                                if ui.button(&label).on_hover_text(path.display().to_string()).clicked() {
                                    ui.close();
                                    self.request_doc_action(DocAction::OpenPath(path));
                                }
                            }
                            ui.separator();
                            if ui.button("Clear Recent").clicked() {
                                self.recent_files.clear();
                                self.save_preferences();
                                ui.close();
                            }
                        }
                    });
                    if ui.button("Open by path...").clicked() {
                        self.path_prompt = Some(PathPrompt {
                            save: false,
                            text: self
                                .loaded_path
                                .as_ref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default(),
                        });
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Save (Ctrl+S)").clicked() {
                        ui.close();
                        self.action_save();
                    }
                    if ui.button("Save As... (Ctrl+Shift+S)").clicked() {
                        ui.close();
                        self.action_save_as();
                    }
                    if ui.button("Save to path...").clicked() {
                        self.path_prompt = Some(PathPrompt {
                            save: true,
                            text: self
                                .loaded_path
                                .as_ref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_default(),
                        });
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("LDraw Library...").clicked() {
                        self.library_setup.open_window();
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("Quit").clicked() {
                        ui.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
                ui.menu_button("Edit", |ui| {
                    if ui
                        .add_enabled(self.command_stack.can_undo(), egui::Button::new("Undo (Ctrl+Z)"))
                        .clicked()
                    {
                        self.undo();
                    }
                    if ui
                        .add_enabled(self.command_stack.can_redo(), egui::Button::new("Redo (Ctrl+Y)"))
                        .clicked()
                    {
                        self.redo();
                    }
                    ui.separator();
                    let has_sel = self.selection.len() > 0;
                    if ui.add_enabled(has_sel, egui::Button::new("Cut (Ctrl+X)")).clicked() {
                        self.action_cut(ui.ctx());
                    }
                    if ui.add_enabled(has_sel, egui::Button::new("Copy (Ctrl+C)")).clicked() {
                        self.action_copy(ui.ctx());
                    }
                    if ui
                        .add_enabled(!self.clipboard.is_empty(), egui::Button::new("Paste (Ctrl+V)"))
                        .clicked()
                    {
                        self.action_paste();
                    }
                    if ui.add_enabled(has_sel, egui::Button::new("Clone (Ctrl+D)")).clicked() {
                        self.action_clone();
                    }
                    if ui.add_enabled(has_sel, egui::Button::new("Delete (Del)")).clicked() {
                        self.action_delete();
                    }
                    ui.separator();
                    if ui.button("Select All (Ctrl+A)").clicked() {
                        select_all(&self.model, &mut self.selection);
                        self.rebuild_scene();
                    }
                });
                ui.menu_button("Tools", |ui| {
                    for tool in ViewportTool::ALL {
                        let label = format!("{} ({})", tool.label(), tool.shortcut());
                        if ui.selectable_label(self.viewport_tool == tool, label).clicked() {
                            self.set_tool(tool);
                            ui.close();
                        }
                    }
                });
                ui.menu_button("View", |ui| {
                    for (label, preset) in [
                        ("Isometric", CameraPreset::Isometric),
                        ("Front", CameraPreset::Front),
                        ("Back", CameraPreset::Back),
                        ("Left", CameraPreset::Left),
                        ("Right", CameraPreset::Right),
                        ("Top", CameraPreset::Top),
                        ("Bottom", CameraPreset::Bottom),
                    ] {
                        if ui.button(label).clicked() {
                            self.camera.set_preset(preset);
                        }
                    }
                    ui.separator();
                    if ui.button("Toggle Orthographic").clicked() {
                        self.camera.toggle_orthographic();
                    }
                    ui.separator();
                    ui.label("Ground:");
                    ui.radio_value(&mut self.ground.mode, GroundMode::Grid, "Stud Grid");
                    ui.radio_value(&mut self.ground.mode, GroundMode::Baseplate, "Baseplate");
                    ui.radio_value(&mut self.ground.mode, GroundMode::Hidden, "Hidden");
                    ui.separator();
                    ui.label("Stud LOD:");
                    ui.radio_value(&mut self.stud_lod, StudLodMode::Auto, "Auto");
                    ui.radio_value(&mut self.stud_lod, StudLodMode::ForceFull, "Full");
                    ui.radio_value(&mut self.stud_lod, StudLodMode::ForceSimplified, "Simplified");
                    ui.radio_value(&mut self.stud_lod, StudLodMode::ForceOmitted, "Omitted");
                });
                ui.menu_button("Help", |ui| {
                    if ui.button("Check for Updates...").clicked() {
                        self.updater.open_window(ui.ctx().clone());
                        ui.close();
                    }
                    if ui.button("About QuickBrick").clicked() {
                        self.updater.open_about();
                        ui.close();
                    }
                });
                ui.separator();
                let doc_name = if let Some(name) = self
                    .loaded_path
                    .as_deref()
                    .and_then(Path::file_name)
                    .and_then(|s| s.to_str())
                {
                    name.to_owned()
                } else if let Some(name) = self
                    .imported_source
                    .as_deref()
                    .and_then(Path::file_name)
                    .and_then(|s| s.to_str())
                {
                    format!("{name} (imported)")
                } else {
                    "Untitled".to_owned()
                };
                let dirty_mark = if self.dirty { "*" } else { "" };
                ui.strong(format!("{doc_name}{dirty_mark}"));
                ui.separator();
                ui.label(&self.status_message);
            });
        });

        self.updater.ui_banner(ui);

        if let Some(snap) = self.pending_recovery.first() {
            let count = snap.meta.placement_count;
            let more = match self.pending_recovery.len() {
                1 => String::new(),
                n => format!(" (1 of {n})"),
            };
            let src = snap
                .meta
                .source_path
                .as_deref()
                .and_then(Path::file_name)
                .and_then(|s| s.to_str())
                .unwrap_or("Untitled")
                .to_owned();
            let mut do_recover = false;
            let mut do_discard = false;
            egui::Panel::top("recovery_banner").show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        egui::Color32::from_rgb(245, 190, 65),
                        format!("Unsaved session found ({src}, {count} placement(s)){more}."),
                    );
                    if ui.button("Recover").clicked() {
                        do_recover = true;
                    }
                    if ui.button("Discard").clicked() {
                        do_discard = true;
                    }
                });
            });
            if do_recover {
                self.request_doc_action(DocAction::Recover);
            } else if do_discard {
                self.discard_autosave();
            }
        }

        egui::Panel::left("parts")
            .default_size(240.0)
            .min_size(200.0)
            .show(ui, |ui| {
                if self.workspace_mode == WorkspaceMode::Render {
                    let default_light_spawn = self
                        .scene_base_bounds
                        .map_or(self.camera.target, |(min, max)| (min + max) * 0.5);
                    let left_act = self.render_dialog.ui_left_panel(ui, default_light_spawn);
                    if left_act.move_view_to_camera {
                        self.camera = self.render_dialog.render_camera;
                        self.render_dialog.view_locked_to_camera = true;
                        self.render_dialog.dismiss_overlay_image();
                        self.rebuild_scene();
                    }
                    if left_act.move_camera_to_view {
                        self.render_dialog.move_camera_to_view(self.camera);
                        self.mark_render_changed();
                        self.rebuild_scene();
                    }
                    if left_act.lights_changed {
                        self.mark_render_changed();
                        if matches!(self.render_dialog.selected, RenderSelection::PointLight(_))
                            && self.viewport_tool != ViewportTool::Move
                        {
                            self.set_tool(ViewportTool::Move);
                        }
                        self.rebuild_scene();
                    }
                    if left_act.started_camera_drag || left_act.selection_changed {
                        self.rebuild_scene();
                    }
                } else if self.library.is_none() {
                    self.library_setup.ui_contents(ui);
                } else if let Some(picked_part) = self.palette.ui(ui, self.library.as_ref(), &mut self.thumbnails) {
                    self.ghost = Some(GhostPlacement::new(picked_part.clone(), self.grid_mode));
                    self.status_message = format!("Placing {picked_part} (R: rotate 90°, Esc: cancel)");
                    self.rebuild_scene();
                }
            });

        let save_stem = self
            .loaded_path
            .as_deref()
            .or(self.imported_source.as_deref())
            .and_then(Path::file_stem)
            .and_then(|s| s.to_str())
            .unwrap_or("render")
            .to_owned();
        let save_dir = self
            .loaded_path
            .as_deref()
            .or(self.imported_source.as_deref())
            .and_then(Path::parent)
            .map(Path::to_path_buf);

        egui::Panel::right("properties")
            .default_size(280.0)
            .min_size(250.0)
            .max_size(340.0)
            .show(ui, |ui| {
                if self.workspace_mode == WorkspaceMode::Render {
                    let egui_ctx = ui.ctx().clone();
                    let render_act = self.render_dialog.ui_right_panel(
                        &egui_ctx,
                        ui,
                        &save_stem,
                        save_dir.as_deref(),
                        self.model.manual_step_count(),
                    );
                    if render_act.prefs_changed {
                        // A slider drag changes prefs every frame: debounce the disk write.
                        self.schedule_preferences_save();
                        self.mark_render_changed();
                        self.rebuild_scene();
                    }
                    if render_act.lights_changed {
                        self.mark_render_changed();
                        self.rebuild_scene();
                    }
                    if render_act.start_preview || render_act.start_final_render {
                        self.camera = self.render_dialog.render_camera;
                        self.render_dialog.view_locked_to_camera = true;
                        let inputs = self.pathtrace_inputs();
                        let is_preview = render_act.start_preview;
                        let scene_key = self.edit_generation;
                        self.render_dialog.start_render(
                            scene_key,
                            move || inputs.build(),
                            is_preview,
                            ui.ctx().clone(),
                        );
                        self.rebuild_scene();
                    }
                    if render_act.start_video_render {
                        self.camera = self.render_dialog.render_camera;
                        self.render_dialog.view_locked_to_camera = true;
                        let inputs = self.pathtrace_inputs();
                        self.render_dialog
                            .start_video_render(move |env, floor| inputs.build_animated(env, floor), ui.ctx().clone());
                        self.rebuild_scene();
                    }
                    return;
                }

                let prev_picker_tool = self.color_picker.tool;
                let prev_official_only = self.color_picker.official_only;
                // Parts in the current context: the ghost, else the selection in model order.
                let context_parts: Vec<String> = if let Some(g) = self.ghost.as_ref() {
                    vec![g.part_id.clone()]
                } else {
                    self.model
                        .placements()
                        .iter()
                        .filter(|p| self.selection.contains(p.id))
                        .map(|p| p.part.as_str().to_owned())
                        .collect()
                };

                // Fixed-height Part header so selecting/deselecting never shifts controls below.
                let (header, subline) = if let Some(first_part) = context_parts.first() {
                    let all_same = context_parts.iter().all(|p| p.eq_ignore_ascii_case(first_part));
                    let part_num = first_part.strip_suffix(".dat").unwrap_or(first_part);
                    let header = if self.ghost.is_some() {
                        format!("Placing: {part_num}")
                    } else if context_parts.len() == 1 {
                        format!("Part: {part_num}")
                    } else if all_same {
                        format!("Part: {part_num} (×{})", context_parts.len())
                    } else {
                        format!("{} parts ({part_num}, …)", context_parts.len())
                    };
                    let desc = if all_same {
                        self.library
                            .as_ref()
                            .and_then(|idx| idx.get(first_part))
                            .map(|e| e.description.clone())
                            .unwrap_or_default()
                    } else {
                        "Multiple part types selected".to_owned()
                    };
                    (header, desc)
                } else {
                    ("Part: —".to_owned(), "No part selected".to_owned())
                };
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 44.0),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(&header).heading()).truncate());
                        let sub_resp =
                            ui.add(egui::Label::new(egui::RichText::new(&subline).small().weak()).truncate());
                        if !subline.is_empty() && subline != "No part selected" {
                            sub_resp.on_hover_text(&subline);
                        }
                    },
                );
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("properties_panel_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let mut fixed_flags: HashMap<String, bool> = HashMap::new();
                        for part in &context_parts {
                            if !fixed_flags.contains_key(part) {
                                let fixed = !self.is_part_recolourable(part);
                                fixed_flags.insert(part.clone(), fixed);
                            }
                        }
                        let fixed_count = context_parts
                            .iter()
                            .filter(|p| fixed_flags.get(*p).copied().unwrap_or(false))
                            .count();
                        let context_count = context_parts.len();
                        // Catalogue context prefers the first recolourable part so a sticker does not hide it.
                        let context_part: Option<String> = context_parts
                            .iter()
                            .find(|p| !fixed_flags.get(*p).copied().unwrap_or(false))
                            .or_else(|| context_parts.first())
                            .cloned();
                        let allowed_colors: Option<Vec<ColorId>> =
                            if let (Some(cat), Some(part_id)) = (&self.color_catalog, context_part.as_deref()) {
                                let keywords: &[String] = self
                                    .library
                                    .as_ref()
                                    .and_then(|idx| idx.get(part_id))
                                    .map_or(&[], |e| e.keywords.as_slice());
                                cat.colors_for_part(part_id, keywords).map(<[ColorId]>::to_vec)
                            } else {
                                None
                            };
                        let catalog_ui = ColorCatalogUi {
                            loaded: self.color_catalog.is_some(),
                            downloading: self.color_catalog_rx.is_some(),
                            error: self.color_catalog_error.as_deref(),
                            context_part: context_part.as_deref(),
                            fixed_count,
                            context_count,
                            allowed_colors: allowed_colors.as_deref(),
                        };
                        let want_catalog_download = self.color_picker.ui(ui, &self.colors, &catalog_ui);
                        if self.color_picker.official_only != prev_official_only {
                            self.save_preferences();
                        }
                        if want_catalog_download {
                            self.start_color_catalog_download(ui.ctx().clone());
                        }
                        if self.color_picker.tool != prev_picker_tool {
                            match self.color_picker.tool {
                                ActiveTool::Select => self.set_tool(ViewportTool::Select),
                                ActiveTool::Paint => self.set_tool(ViewportTool::Paint),
                                ActiveTool::Eyedropper => self.set_tool(ViewportTool::Eyedropper),
                            }
                        }
                        ui.separator();
                        ui.label(format!(
                            "Selected: {} of {} placement(s)",
                            self.selection.len(),
                            self.model.len()
                        ));
                        ui.separator();
                        ui.heading("Grid & Camera");
                        ui.horizontal_wrapped(|ui| {
                            ui.selectable_value(&mut self.grid_mode, GridMode::Coarse, "Coarse");
                            ui.selectable_value(&mut self.grid_mode, GridMode::Medium, "Med");
                            ui.selectable_value(&mut self.grid_mode, GridMode::MediumPlate, "Plate");
                            ui.selectable_value(&mut self.grid_mode, GridMode::Fine, "Fine");
                        });
                        ui.label(format!("Distance: {:.0} LDU", self.camera.distance));
                        ui.label("Left-drag: orbit | Shift-drag: box select");
                        ui.label("Right-drag: pan | Scroll: zoom");
                    });
            });

        // Keyboard shortcuts (guarded so text inputs keep typing/editing keys).
        let typing = ui.ctx().egui_wants_keyboard_input();
        if !typing {
            let cmd_held = ui.input(|i| i.modifiers.command);
            let shift_held_kb = ui.input(|i| i.modifiers.shift);
            let in_render_mode = self.workspace_mode == WorkspaceMode::Render;
            // Model-mutating shortcuts are ignored mid-drag or in Render mode (bricks are locked).
            let dragging = self.gizmo.drag.is_some() || self.render_cam_drag.is_some();

            // Ctrl/Cmd+C/X/V arrive as clipboard events, never as key presses (egui-winit).
            if !in_render_mode {
                let clip_actions: Vec<ClipboardAction> =
                    ui.input(|i| i.events.iter().filter_map(clipboard_action).collect());
                for action in clip_actions {
                    match action {
                        ClipboardAction::Copy => self.action_copy(ui.ctx()),
                        ClipboardAction::Cut if !dragging => self.action_cut(ui.ctx()),
                        ClipboardAction::Paste if !dragging => self.action_paste(),
                        ClipboardAction::Cut | ClipboardAction::Paste => {}
                    }
                }
            }

            if dragging && cmd_held && ui.input(|i| i.key_pressed(egui::Key::Z) || i.key_pressed(egui::Key::Y)) {
                // Undo/redo mid-drag would fight the preview transforms.
            } else if !in_render_mode && cmd_held && ui.input(|i| i.key_pressed(egui::Key::Z)) {
                if shift_held_kb {
                    self.redo();
                } else {
                    self.undo();
                }
            } else if !in_render_mode && cmd_held && ui.input(|i| i.key_pressed(egui::Key::Y)) {
                self.redo();
            } else if in_render_mode && !dragging && cmd_held && ui.input(|i| i.key_pressed(egui::Key::D)) {
                if self.render_dialog.duplicate_selected_point_light() {
                    self.mark_render_changed();
                    if self.viewport_tool != ViewportTool::Move {
                        self.set_tool(ViewportTool::Move);
                    }
                    if let RenderSelection::PointLight(idx) = self.render_dialog.selected
                        && let Some(light) = self.render_dialog.point_lights.get(idx)
                    {
                        self.status_message = format!("Duplicated {} in place — drag arrows to position", light.name);
                    }
                    self.rebuild_scene();
                }
            } else if !in_render_mode && !dragging && cmd_held && ui.input(|i| i.key_pressed(egui::Key::D)) {
                self.action_clone();
            } else if !in_render_mode && cmd_held && ui.input(|i| i.key_pressed(egui::Key::A)) {
                select_all(&self.model, &mut self.selection);
                self.rebuild_scene();
            } else if !dragging && cmd_held && ui.input(|i| i.key_pressed(egui::Key::N)) {
                self.request_doc_action(DocAction::New);
            } else if !dragging && cmd_held && ui.input(|i| i.key_pressed(egui::Key::O)) {
                self.request_doc_action(DocAction::Open);
            } else if !dragging && cmd_held && ui.input(|i| i.key_pressed(egui::Key::S)) {
                if shift_held_kb {
                    self.action_save_as();
                } else {
                    self.action_save();
                }
            } else if cmd_held && ui.input(|i| i.key_pressed(egui::Key::G)) {
                self.grid_mode = match self.grid_mode {
                    GridMode::Coarse => GridMode::Medium,
                    GridMode::Medium => GridMode::MediumPlate,
                    GridMode::MediumPlate => GridMode::Fine,
                    GridMode::Fine => GridMode::Coarse,
                };
            } else if cmd_held && ui.input(|i| i.key_pressed(egui::Key::B)) {
                self.ground.mode = match self.ground.mode {
                    GroundMode::Grid => GroundMode::Baseplate,
                    GroundMode::Baseplate => GroundMode::Hidden,
                    GroundMode::Hidden => GroundMode::Grid,
                };
            } else if in_render_mode
                && !dragging
                && ui.input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
            {
                if self.render_dialog.delete_selected_point_light() {
                    self.mark_render_changed();
                    self.rebuild_scene();
                }
            } else if !in_render_mode
                && !dragging
                && ui.input(|i| i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace))
            {
                self.action_delete();
            } else if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                if in_render_mode && self.render_dialog.is_showing_overlay_image() {
                    self.render_dialog.cancel_active_render();
                    self.render_dialog.dismiss_overlay_image();
                } else if in_render_mode && self.render_dialog.view_locked_to_camera {
                    self.render_dialog.view_locked_to_camera = false;
                    self.rebuild_scene();
                } else if self.render_cam_drag.is_some() {
                    self.render_cam_drag = None;
                    self.rebuild_scene();
                } else if self.gizmo.drag.is_some() {
                    self.gizmo.cancel_drag(&mut self.model);
                    self.suppress_primary_drag = ui.input(|i| i.pointer.primary_down());
                    self.rebuild_scene();
                } else if self.ghost.is_some() {
                    self.ghost = None;
                    self.status_message = "Cancelled placement".to_owned();
                    self.refresh_ghost();
                } else if self.viewport_tool != ViewportTool::Select {
                    self.set_tool(ViewportTool::Select);
                } else if in_render_mode && self.render_dialog.selected != RenderSelection::None {
                    self.render_dialog.selected = RenderSelection::None;
                    self.rebuild_scene();
                } else if self.selection.len() > 0 {
                    self.selection.clear();
                    self.rebuild_scene();
                }
            } else if ui.input(|i| i.key_pressed(egui::Key::Q)) {
                self.set_tool(ViewportTool::Select);
            } else if ui.input(|i| i.key_pressed(egui::Key::G)) {
                self.set_tool(ViewportTool::Move);
            } else if ui.input(|i| i.key_pressed(egui::Key::R)) {
                if let Some(g) = &mut self.ghost {
                    g.rotate_steps(if shift_held_kb { 1 } else { 2 });
                    self.refresh_ghost();
                } else {
                    self.set_tool(ViewportTool::Rotate);
                }
            } else if !in_render_mode && ui.input(|i| i.key_pressed(egui::Key::B)) {
                self.set_tool(ViewportTool::Paint);
            } else if !in_render_mode && ui.input(|i| i.key_pressed(egui::Key::I)) {
                self.set_tool(ViewportTool::Eyedropper);
            } else if ui.input(|i| i.key_pressed(egui::Key::F)) {
                if let Some((min, max)) = self.rebuild_scene() {
                    self.camera.fit_to_bounds(min, max, 16.0 / 10.0);
                    self.render_dialog.view_locked_to_camera = false;
                    self.render_dialog.dismiss_overlay_image();
                }
            } else if !in_render_mode && !dragging && self.selection.len() > 0 {
                let (h, v) = self.grid_mode.steps();
                let nudge = if ui.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                    Some(Vec3::new(h, 0.0, 0.0))
                } else if ui.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
                    Some(Vec3::new(-h, 0.0, 0.0))
                } else if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                    Some(if shift_held_kb {
                        Vec3::new(0.0, -v, 0.0)
                    } else {
                        Vec3::new(0.0, 0.0, -h)
                    })
                } else if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                    Some(if shift_held_kb {
                        Vec3::new(0.0, v, 0.0)
                    } else {
                        Vec3::new(0.0, 0.0, h)
                    })
                } else {
                    None
                };
                if let Some(delta) = nudge
                    && let Ok(n) = nudge_selection(&mut self.model, &mut self.command_stack, &self.selection, delta)
                    && n > 0
                {
                    self.mark_model_changed();
                    self.rebuild_scene();
                }
            }
        }

        egui::CentralPanel::default().show(ui, |ui| {
            let avail = ui.available_size();
            let (rect, response) = ui.allocate_exact_size(avail, egui::Sense::click_and_drag());
            let shift_held = ui.input(|i| i.modifiers.shift);
            if self.suppress_primary_drag && !ui.input(|i| i.pointer.primary_down()) {
                self.suppress_primary_drag = false;
            }

            // Live ghost part preview following the cursor (#25).
            if self.ghost.is_some()
                && response.hovered()
                && let Some(pos) = ui.input(|i| i.pointer.hover_pos())
                && rect.width() > 0.0
                && rect.height() > 0.0
            {
                let ndc_x = ((pos.x - rect.left()) / rect.width()) * 2.0 - 1.0;
                let ndc_y = 1.0 - ((pos.y - rect.top()) / rect.height()) * 2.0;
                let aspect = rect.width() / rect.height();
                let (ray, hit) = self.pick_hit_at_ndc(ndc_x, ndc_y, aspect);
                if let Some(part_id) = self.ghost.as_ref().map(|g| g.part_id.clone()) {
                    let (inc_conn, inc_bounds) = self.connectivity_and_body_bounds(&part_id);
                    let world = self.placement_world();
                    if let Some(g) = &mut self.ghost {
                        g.grid_mode = self.grid_mode;
                        g.update_from_ray(
                            &ray,
                            hit,
                            self.ground.y_level,
                            &inc_conn,
                            inc_bounds,
                            &world.connectors,
                            &world.collision,
                        );
                    }
                    self.refresh_ghost();
                }
            }

            // Dragging the Render Camera card from the left Render Scene panel into the viewport
            // moves the Render Camera freely to follow the pointer.
            if self.workspace_mode == WorkspaceMode::Render && self.render_dialog.dragging_camera_from_panel {
                if let Some(pos) = ui.input(|i| i.pointer.latest_pos())
                    && rect.contains(pos)
                    && let Some(ray) = self.viewport_ray(pos, rect)
                {
                    let model_center = self
                        .scene_base_bounds
                        .map_or(Vec3::ZERO, |(min, max)| (min + max) * 0.5);
                    let dist = (self.camera.eye() - model_center).length().max(120.0);
                    let target_eye = ray.origin + ray.direction * (dist * 0.65);
                    let delta = target_eye - self.render_dialog.render_camera.eye();
                    self.render_dialog.translate_camera(delta);
                    self.mark_render_changed();
                    self.rebuild_scene();
                }
                if !ui.input(|i| i.pointer.primary_down()) {
                    self.render_dialog.dragging_camera_from_panel = false;
                }
            }

            if response.clicked_by(egui::PointerButton::Primary)
                && let Some(pos) = response.interact_pointer_pos()
                && rect.width() > 0.0
                && rect.height() > 0.0
            {
                if self.workspace_mode == WorkspaceMode::Render {
                    if let Some(ray) = self.viewport_ray(pos, rect) {
                        let picked = self.render_dialog.pick_render_item(&ray, self.scene_base_bounds);
                        if picked != self.render_dialog.selected {
                            self.render_dialog.selected = picked;
                            self.rebuild_scene();
                        }
                        self.status_message = match picked {
                            RenderSelection::Camera => "Selected Render Camera (G: move, R: rotate)".to_owned(),
                            RenderSelection::KeyLight => "Selected Key Light (G: move, R: rotate)".to_owned(),
                            RenderSelection::PointLight(idx) => {
                                let name = self
                                    .render_dialog
                                    .point_lights
                                    .get(idx)
                                    .map_or("Point Light", |l| l.name.as_str());
                                format!("Selected {name} (G: move, Ctrl+D: duplicate, Del: delete)")
                            }
                            RenderSelection::None => "Render Mode".to_owned(),
                        };
                    }
                } else if self.ghost.is_some() {
                    self.commit_ghost();
                } else {
                    let ndc_x = ((pos.x - rect.left()) / rect.width()) * 2.0 - 1.0;
                    let ndc_y = 1.0 - ((pos.y - rect.top()) / rect.height()) * 2.0;
                    let aspect = rect.width() / rect.height();
                    let (_ray, hit) = self.pick_hit_at_ndc(ndc_x, ndc_y, aspect);
                    if let Some(hit_id) = hit.map(|h| h.placement_id) {
                        match self.color_picker.tool {
                            ActiveTool::Select => {
                                match self.selection.mode {
                                    SelectionMode::Single => {
                                        self.selection.select_single(hit_id, shift_held);
                                    }
                                    SelectionMode::ByColour => {
                                        let distinct_parts: Vec<String> = self
                                            .model
                                            .placements()
                                            .iter()
                                            .map(|p| p.part.as_str().to_owned())
                                            .collect();
                                        let mut recolourable_map: HashMap<String, bool> = HashMap::new();
                                        for part in distinct_parts {
                                            recolourable_map
                                                .entry(part.clone())
                                                .or_insert_with(|| self.is_part_recolourable(&part));
                                        }
                                        self.selection.select_by_colour_filtered(
                                            &self.model,
                                            hit_id,
                                            shift_held,
                                            |part| recolourable_map.get(part).copied().unwrap_or(true),
                                        );
                                    }
                                    SelectionMode::ByType => {
                                        self.selection.select_by_type(&self.model, hit_id, shift_held);
                                    }
                                    SelectionMode::ByConnected => {
                                        let world = self.placement_world();
                                        self.selection
                                            .select_by_connected(hit_id, &world.connectors, shift_held);
                                    }
                                }
                                self.status_message = format!("Selected {} placement(s)", self.selection.len());
                                self.rebuild_scene();
                            }
                            ActiveTool::Paint => {
                                let part_name = self.model.get(hit_id).map(|p| p.part.as_str().to_owned());
                                if let Some(part) = part_name.as_deref()
                                    && !self.is_part_recolourable(part)
                                {
                                    self.status_message =
                                        format!("Cannot recolour {part} (fixed-colour / sticker part)");
                                } else if let Ok(true) =
                                    self.color_picker
                                        .paint_placement(&mut self.model, &mut self.command_stack, hit_id)
                                {
                                    self.mark_model_changed();
                                    self.rebuild_scene();
                                    self.status_message =
                                        format!("Painted #{hit_id} with colour {}", self.color_picker.active_color.0);
                                }
                            }
                            ActiveTool::Eyedropper => {
                                let part_name = self.model.get(hit_id).map(|p| p.part.as_str().to_owned());
                                if let Some(part) = part_name.as_deref()
                                    && !self.is_part_recolourable(part)
                                {
                                    self.status_message = format!("{part} has fixed colours");
                                } else if let Some(col) = self.color_picker.eyedrop_placement(&self.model, hit_id) {
                                    self.status_message = format!("Picked colour {} from #{hit_id}", col.0);
                                }
                            }
                        }
                    } else if self.color_picker.tool == ActiveTool::Select && !shift_held {
                        self.selection.clear();
                        self.rebuild_scene();
                    }
                }
            }

            // Highlight the gizmo axis under the cursor while no button is held (#27).
            if self.gizmo.drag.is_none() && self.render_cam_drag.is_none() && !self.suppress_primary_drag {
                let hovered = if response.hovered() && !ui.input(|i| i.pointer.any_down()) {
                    ui.input(|i| i.pointer.hover_pos())
                        .and_then(|pos| self.viewport_ray(pos, rect))
                        .and_then(|ray| self.gizmo_axis_under(&ray))
                } else {
                    self.gizmo.hovered_axis.filter(|_| ui.input(|i| i.pointer.any_down()))
                };
                if hovered != self.gizmo.hovered_axis {
                    self.gizmo.hovered_axis = hovered;
                    self.rebuild_scene();
                }
            }

            // Primary drag: a press on a gizmo handle always drags it (#27), even with Shift
            // held (Shift then selects 45° rotate steps); otherwise Shift window select (#26) in
            // Build mode, otherwise camera orbit.
            if response.drag_started_by(egui::PointerButton::Primary) {
                let press_pos = ui
                    .input(|i| i.pointer.press_origin())
                    .or_else(|| response.interact_pointer_pos());
                let press_ray = press_pos.and_then(|pos| self.viewport_ray(pos, rect));
                let axis = press_ray.as_ref().and_then(|ray| self.gizmo_axis_under(ray));
                if let (Some(axis), Some(ray)) = (axis, press_ray) {
                    if self.workspace_mode == WorkspaceMode::Render {
                        self.render_cam_drag = Some(RenderCamDrag {
                            axis,
                            mode: self.gizmo.mode,
                        });
                    } else {
                        self.gizmo.begin_drag(&self.model, &self.selection, axis, &ray);
                    }
                } else if shift_held && self.workspace_mode == WorkspaceMode::Build {
                    self.window_select_start = press_pos;
                }
            }

            if let Some(cam_drag) = self.render_cam_drag.as_ref() {
                if response.drag_stopped() {
                    self.render_cam_drag = None;
                    self.mark_render_changed();
                    if self.render_dialog.selected == RenderSelection::KeyLight {
                        self.save_preferences();
                    }
                    self.rebuild_scene();
                } else {
                    let d = response.drag_delta();
                    let axis_vec = match cam_drag.axis {
                        GizmoAxis::X => Vec3::X,
                        GizmoAxis::Y => Vec3::Y,
                        GizmoAxis::Z => Vec3::Z,
                    };
                    match cam_drag.mode {
                        GizmoMode::Move => {
                            // Project the 3D axis onto screen space so dragging along the visible
                            // handle moves the selected Render item (Camera or Key Light) freely.
                            let aspect = rect.width() / rect.height().max(1.0);
                            let vp = self.camera.view_proj(aspect);
                            let origin = self
                                .render_dialog
                                .selected_gizmo_center(self.scene_base_bounds)
                                .unwrap_or_else(|| self.render_dialog.render_camera.eye());
                            let p0 = vp.project_point3(origin);
                            let p1 = vp.project_point3(origin + axis_vec * 20.0);
                            let screen_dir = egui::Vec2::new(
                                (p1.x - p0.x) * rect.width() * 0.5,
                                -(p1.y - p0.y) * rect.height() * 0.5,
                            );
                            let len = screen_dir.length();
                            let step = if len > 1e-3 {
                                d.dot(screen_dir / len) * (self.camera.distance * 0.0022)
                            } else {
                                (d.x - d.y) * (self.camera.distance * 0.002)
                            };
                            if step.abs() > 1e-4 {
                                self.render_dialog
                                    .translate_selected(axis_vec * step, self.scene_base_bounds);
                                self.rebuild_scene();
                            }
                        }
                        GizmoMode::Rotate => {
                            let angle = (d.x - d.y) * 0.008;
                            if angle.abs() > 1e-5 {
                                self.render_dialog.rotate_selected(axis_vec, angle);
                                self.rebuild_scene();
                            }
                        }
                    }
                }
            } else if self.gizmo.drag.is_some() {
                if response.drag_stopped() {
                    if let Ok(true) = self.gizmo.finish_drag(&mut self.model, &mut self.command_stack) {
                        self.mark_model_changed();
                        self.rebuild_scene();
                    }
                } else if let Some(pos) = response.interact_pointer_pos()
                    && rect.width() > 0.0
                    && rect.height() > 0.0
                {
                    let ndc_x = ((pos.x - rect.left()) / rect.width()) * 2.0 - 1.0;
                    let ndc_y = 1.0 - ((pos.y - rect.top()) / rect.height()) * 2.0;
                    let aspect = rect.width() / rect.height();
                    let (origin, dir) = self.camera.screen_ray(ndc_x, ndc_y, aspect);
                    let ray = Ray::new(origin, dir);
                    if self
                        .gizmo
                        .update_drag(&mut self.model, &ray, self.grid_mode, shift_held)
                    {
                        self.rebuild_scene();
                    }
                }
            } else if let Some(start) = self.window_select_start {
                if response.drag_stopped() {
                    if let Some(end) = response.interact_pointer_pos()
                        && rect.width() > 0.0
                        && rect.height() > 0.0
                    {
                        let to_ndc = |p: egui::Pos2| {
                            (
                                ((p.x - rect.left()) / rect.width()) * 2.0 - 1.0,
                                1.0 - ((p.y - rect.top()) / rect.height()) * 2.0,
                            )
                        };
                        let aspect = rect.width() / rect.height();
                        self.selection.select_window(
                            &self.model,
                            &self.camera,
                            aspect,
                            to_ndc(start),
                            to_ndc(end),
                            false,
                        );
                        self.status_message = format!("Window selected {} placement(s)", self.selection.len());
                        self.rebuild_scene();
                    }
                    self.window_select_start = None;
                }
            } else if response.dragged_by(egui::PointerButton::Primary) && !self.suppress_primary_drag {
                let d = response.drag_delta();
                self.camera.orbit(-d.x * 0.008, d.y * 0.008);
                if self.workspace_mode == WorkspaceMode::Render
                    && (self.render_dialog.view_locked_to_camera || self.render_dialog.is_showing_overlay_image())
                {
                    self.render_dialog.view_locked_to_camera = false;
                    self.render_dialog.dismiss_overlay_image();
                    self.rebuild_scene();
                }
            }
            if response.dragged_by(egui::PointerButton::Secondary) || response.dragged_by(egui::PointerButton::Middle) {
                let d = response.drag_delta();
                let scale = self.camera.distance * 0.002;
                self.camera.pan(-d.x * scale, d.y * scale);
                if self.workspace_mode == WorkspaceMode::Render
                    && (self.render_dialog.view_locked_to_camera || self.render_dialog.is_showing_overlay_image())
                {
                    self.render_dialog.view_locked_to_camera = false;
                    self.render_dialog.dismiss_overlay_image();
                    self.rebuild_scene();
                }
            }
            if response.hovered() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll.abs() > 0.1 {
                    let factor = (1.0 - scroll * 0.002).clamp(0.5, 2.0);
                    self.camera.zoom(factor);
                    if self.workspace_mode == WorkspaceMode::Render
                        && (self.render_dialog.view_locked_to_camera || self.render_dialog.is_showing_overlay_image())
                    {
                        self.render_dialog.view_locked_to_camera = false;
                        self.render_dialog.dismiss_overlay_image();
                        self.rebuild_scene();
                    }
                }
            }

            let ppp = ui.ctx().pixels_per_point();
            let width = ((rect.width() * ppp).round() as u32).max(1);
            let height = ((rect.height() * ppp).round() as u32).max(1);

            let viewport_cam = if self.workspace_mode == WorkspaceMode::Render {
                self.render_dialog.viewport_camera_for_frame(self.camera, rect)
            } else {
                self.camera
            };
            let cb = egui_wgpu::Callback::new_paint_callback(
                rect,
                ViewportCallback {
                    camera: viewport_cam,
                    ground: self.ground,
                    stud_lod: self.stud_lod,
                    scene: Arc::clone(&self.scene),
                    egui_ctx: ui.ctx().clone(),
                    width,
                    height,
                },
            );
            ui.painter().add(cb);

            // Live angle / distance readout badge while dragging a Move or Rotate gizmo.
            if let Some(drag) = &self.gizmo.drag
                && let Some(pointer) = ui.input(|i| i.pointer.latest_pos())
            {
                let readout = match drag.mode {
                    GizmoMode::Rotate => format!("{}°", drag.applied_angle_rad.to_degrees().round() as i32),
                    GizmoMode::Move => format!("{} LDU", drag.applied_delta.length().round() as i32),
                };
                let badge_pos = pointer + egui::Vec2::new(18.0, 14.0);
                let painter = ui.painter();
                let galley = painter.layout_no_wrap(
                    readout,
                    egui::FontId::proportional(14.0),
                    egui::Color32::from_rgb(255, 168, 60),
                );
                let badge_rect = egui::Rect::from_min_size(badge_pos, galley.size() + egui::Vec2::new(12.0, 6.0));
                painter.rect_filled(
                    badge_rect,
                    egui::CornerRadius::same(6),
                    egui::Color32::from_rgba_premultiplied(20, 24, 32, 220),
                );
                painter.galley(badge_pos + egui::Vec2::new(6.0, 3.0), galley, egui::Color32::WHITE);
            }

            // Render Mode viewport overlay: Blender-style aspect-ratio passepartout, 3D key-light
            // direction indicator, and live Preview/Render image overlay inside the camera frame.
            if self.workspace_mode == WorkspaceMode::Render {
                self.render_dialog
                    .draw_viewport_overlay(ui.ctx(), rect, &viewport_cam, self.scene_base_bounds);
            }

            // Translucent Blender-style Tool rail (Build/Render mode switcher + tools) & View bar.
            let (clicked_mode, clicked_tool, clicked_sel) = show_tool_rail(
                ui.ctx(),
                rect,
                self.workspace_mode,
                self.viewport_tool,
                self.selection.mode,
            );
            if let Some(mode) = clicked_mode {
                self.set_workspace_mode(mode);
            }
            if let Some(tool) = clicked_tool {
                self.set_tool(tool);
            }
            if let Some(mode) = clicked_sel {
                self.selection.mode = mode;
            }
            if let Some(view_act) = show_view_bar(ui.ctx(), rect, &self.camera, self.ground.mode) {
                match view_act {
                    ViewAction::Preset(preset) => self.camera.set_preset(preset),
                    ViewAction::ToggleOrtho => self.camera.toggle_orthographic(),
                    ViewAction::CycleGround => {
                        self.ground.mode = match self.ground.mode {
                            GroundMode::Grid => GroundMode::Baseplate,
                            GroundMode::Baseplate => GroundMode::Hidden,
                            GroundMode::Hidden => GroundMode::Grid,
                        };
                    }
                    ViewAction::FitToModel => {
                        if let Some((min, max)) = self.rebuild_scene() {
                            self.camera
                                .fit_to_bounds(min, max, rect.width() / rect.height().max(1.0));
                        }
                    }
                }
            }
        });

        // Floating dialogs drawn after the viewport HUD so they always sit in front of the
        // Tool rail and View bar.
        self.library_setup.ui_window(ui.ctx());
        if let Some(extras) = self.library_setup.take_extra_libraries_changed() {
            self.extra_libraries = extras;
            self.save_preferences();
        }
        self.updater.ui_windows(ui.ctx());
        if self.poll_restart_request() {
            ui.ctx().request_repaint();
        }
        self.ui_path_prompt(ui.ctx());
        self.show_prompt(ui.ctx());
    }
}

fn load_app_icon() -> Option<egui::IconData> {
    const ICON_PNG: &[u8] = include_bytes!("../../../packaging/linux/quickbrick-64.png");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(ICON_PNG));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => bytes
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|&[r, g, b]| [r, g, b, 255])
            .collect(),
        _ => return None,
    };
    Some(egui::IconData {
        rgba,
        width: info.width,
        height: info.height,
    })
}

fn main() -> anyhow::Result<()> {
    // `rfd` uses `ashpd` with the `tokio` feature on Linux (xdg-desktop-portal), which requires an
    // active Tokio reactor on the calling thread whenever native file dialogs are invoked.
    // Without it the app still runs; only native file dialogs may fail.
    #[cfg(target_os = "linux")]
    let dialog_rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
    {
        Ok(rt) => Some(rt),
        Err(err) => {
            eprintln!("QuickBrick: could not start the file-dialog runtime, native file dialogs may fail: {err}");
            None
        }
    };
    #[cfg(target_os = "linux")]
    let _rt_guard = dialog_rt.as_ref().map(tokio::runtime::Runtime::enter);

    let initial_file = std::env::args().nth(1).map(PathBuf::from);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("QuickBrick")
        .with_app_id("quickbrick")
        .with_inner_size([1280.0, 800.0])
        // Left (200) + right (240) panel minimums plus room for the viewport HUD overlays.
        .with_min_inner_size([760.0, 480.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let result = eframe::run_native(
        "QuickBrick",
        options,
        Box::new(move |cc| Ok(Box::new(QuickBrickApp::new(cc, initial_file)))),
    )
    .map_err(|e| anyhow::anyhow!("failed to run QuickBrick: {e}"));
    if let Err(err) = &result {
        // A Windows GUI-subsystem build has no console, so stderr is lost there: also leave the
        // error in a log file the user can find.
        write_startup_error_log(&format!("{err:#}"));
    }
    result
}

/// Best-effort: write a fatal startup error to `<data dir>/quickbrick/quickbrick-error.log`.
fn write_startup_error_log(message: &str) {
    let Some(dir) = quickbrick_ldraw::default_user_library_dir().and_then(|d| d.parent().map(Path::to_path_buf)) else {
        return;
    };
    if fs::create_dir_all(&dir).is_ok() {
        let _ = fs::write(dir.join("quickbrick-error.log"), format!("{message}\n"));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    const ONE_BRICK: &str = "1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n";
    const TWO_BRICKS: &str = "1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n1 4 400 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n";

    #[test]
    fn recent_files_are_absolute() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        // Tests run in the package directory. Both spellings are one file.
        app.record_recent_file(Path::new("Cargo.toml"));
        app.record_recent_file(Path::new("src/../Cargo.toml"));
        assert_eq!(app.recent_files.len(), 1, "{:?}", app.recent_files);
        let recent = &app.recent_files[0];
        assert!(recent.is_absolute() && recent.is_file(), "{recent:?}");
        assert!(!recent.to_string_lossy().starts_with(r"\\?\"), "{recent:?}");
    }

    #[test]
    fn pathtrace_colour_buckets_share_their_source_placement() {
        let app = {
            let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
            app.load_model_bytes(TWO_BRICKS.as_bytes(), Path::new("two.ldr"), CameraFit::KeepView);
            app
        };
        let triangle = |color| quickbrick_ldraw::FlattenedTriangle {
            vertices: [Vec3::ZERO, Vec3::X, Vec3::Y],
            normal: Vec3::Z,
            color: ColorId(color),
            bfc_culled: false,
        };
        let two_colours = FlattenedMesh {
            triangles: vec![triangle(16), triangle(1)],
            ..FlattenedMesh::default()
        };
        let mut inputs = app.pathtrace_inputs();
        inputs.cached_meshes = HashMap::from([("3001.dat".to_owned(), Some(Arc::new(two_colours)))]);
        let (_, _, placements, _) = inputs.build_geometry();
        let sources: Vec<usize> = placements.iter().map(|p| p.source).collect();
        assert_eq!(sources, [0, 0, 1, 1]);
    }

    #[test]
    fn each_part_is_flattened_once_across_placements_and_rebuilds() {
        use quickbrick_ldraw::{MemoryResolver, parse_str};

        let mut resolver = MemoryResolver::new();
        resolver.insert(
            "a.dat",
            parse_str("0 a\n3 16 0 0 0 1 0 0 0 1 0\n", Some("a.dat")).unwrap(),
        );
        let mut cache = PartMeshCache::default();
        for _ in 0..5 {
            let mesh = cache.get("a.dat", Some(&resolver)).unwrap();
            assert_eq!(mesh.triangles.len(), 1);
        }
        assert!(cache.get("missing.dat", Some(&resolver)).is_none());
        assert!(cache.get("missing.dat", Some(&resolver)).is_none());
        assert_eq!(cache.flatten_count, 2);

        // Without a library nothing is flattened or cached.
        let mut empty = PartMeshCache::default();
        assert!(empty.get::<MemoryResolver>("a.dat", None).is_none());
        assert_eq!(empty.flatten_count, 0);
    }

    #[test]
    fn opening_a_file_fits_the_camera_but_a_reload_keeps_the_view() {
        let dir = std::env::temp_dir().join(format!("quickbrick-app-fit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("model.ldr");
        fs::write(&path, ONE_BRICK).unwrap();

        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        app.open_file(&path);
        assert_eq!(app.model.len(), 1);
        let fitted = app.camera;
        assert_ne!(fitted, Camera::default(), "opening a file should frame the model");

        // The user moves the camera, then the watcher reloads an edited file.
        app.camera.orbit(0.3, 0.1);
        app.camera.zoom(0.5);
        let user_view = app.camera;
        app.load_model_bytes(TWO_BRICKS.as_bytes(), &path, CameraFit::KeepView);
        assert_eq!(app.model.len(), 2);
        assert_eq!(app.camera, user_view, "a reload must not move the camera");

        // Opening the file again frames the (now larger) model.
        fs::write(&path, TWO_BRICKS).unwrap();
        app.open_file(&path);
        assert_ne!(app.camera, user_view);
        assert!(app.camera.distance > fitted.distance);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ghost_moves_keep_meshes_and_placement_world_cached() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        app.load_model_bytes(TWO_BRICKS.as_bytes(), Path::new("two.ldr"), CameraFit::KeepView);
        let base_instances = app.scene.instances.len();
        assert_eq!(base_instances, 2);
        // One per-tier line run per model instance, in instance order (#19).
        assert_eq!(app.scene.part_lines.full.ends.len(), base_instances);
        assert_eq!(app.scene.part_lines.reduced.ends.len(), base_instances);

        app.ghost = Some(GhostPlacement::new("3001.dat".to_owned(), GridMode::MediumPlate));
        app.refresh_ghost();
        let mesh_version = app.scene.mesh_version;
        assert_eq!(app.scene.instances.len(), base_instances + 1);

        let world = app.placement_world();
        for i in 0..5 {
            if let Some(g) = &mut app.ghost {
                g.transform = Affine3A::from_translation(Vec3::new(0.0, -24.0 * (i + 1) as f32, 0.0));
            }
            app.refresh_ghost();
            assert_eq!(
                app.scene.mesh_version, mesh_version,
                "ghost moves must not re-create meshes"
            );
            assert_eq!(app.scene.instances.len(), base_instances + 1);
            assert!(Arc::ptr_eq(&world, &app.placement_world()));
        }

        // Committing uses the colour picker's active colour (#33) and invalidates the cached
        // placement world.
        app.color_picker.active_color = ColorId(14);
        app.commit_ghost();
        let placed = app.model.placements().last().unwrap();
        assert_eq!(placed.color, ColorId(14));
        assert_eq!(placed.transform, app.ghost.as_ref().unwrap().transform);
        assert!(!Arc::ptr_eq(&world, &app.placement_world()));
        assert_eq!(app.placement_world().collision.len(), 3);

        // Cancelling the ghost drops its instance.
        app.ghost = None;
        app.refresh_ghost();
        assert_eq!(app.scene.instances.len(), 3);
    }

    #[test]
    fn save_writes_to_path_clears_dirty_and_does_not_trigger_a_reload() {
        let dir = std::env::temp_dir().join(format!("quickbrick-app-save-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("model.ldr");
        let untitled_dest = dir.join("from-untitled.mpd");
        fs::write(&path, ONE_BRICK).unwrap();

        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        app.autosave = Some(AutosaveStore::open(dir.join("autosave"), "save-test").unwrap());

        // Untitled document can be saved directly to a chosen path without opening a file first.
        app.model
            .insert(PartId::new("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        app.mark_model_changed();
        assert!(app.dirty);
        app.save_to_path(&untitled_dest);
        assert!(untitled_dest.exists());
        assert!(!app.dirty);
        assert_eq!(app.loaded_path.as_deref(), Some(untitled_dest.as_path()));

        // File -> New resets to a clean blank scene without needing a path.
        app.action_new();
        assert!(app.model.is_empty());
        assert!(app.loaded_path.is_none());
        assert!(!app.dirty);

        // Open, edit, and Save back to the loaded file without triggering live reload.
        app.open_file(&path);
        assert!(!app.dirty);
        app.selection.select_single(app.model.placements()[0].id, false);
        app.action_clone();
        assert!(app.dirty);
        assert!(app.command_stack.can_undo());
        app.action_save();
        assert!(!app.dirty);

        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(saved.matches("3001.dat").count(), 2);
        assert!(
            app.watcher.as_mut().unwrap().check_now().is_none(),
            "our own save must not look like an external edit"
        );
        assert!(app.command_stack.can_undo(), "undo history survives a save");

        fs::remove_dir_all(&dir).unwrap();
    }

    fn app_with_store(dir: &Path, session: &str) -> QuickBrickApp {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        app.autosave = Some(AutosaveStore::open(dir.to_path_buf(), session).unwrap());
        app
    }

    fn add_brick(app: &mut QuickBrickApp) {
        app.model
            .insert(PartId::new("3001.dat"), ColorId(4), Affine3A::IDENTITY)
            .unwrap();
        app.mark_model_changed();
    }

    /// Make the next `maybe_autosave` due now.
    fn autosave_due(app: &mut QuickBrickApp) {
        app.last_autosave = Instant::now().checked_sub(AUTOSAVE_INTERVAL * 2).unwrap();
    }

    #[test]
    fn render_only_edit_is_autosaved_without_invalidating_scene_caches() {
        let dir = std::env::temp_dir().join(format!("quickbrick-app-render-edit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut app = app_with_store(&dir, "render-edit");
        add_brick(&mut app);
        autosave_due(&mut app);
        assert_eq!(app.maybe_autosave(), None);
        let written = app.autosaved_generation;

        let edit_generation = app.edit_generation;
        app.mark_render_changed();
        assert_eq!(app.edit_generation, edit_generation, "geometry/BVH caches stay valid");
        assert!(app.dirty);
        assert_ne!(Some(app.doc_generation), written, "autosave sees the render-only edit");
        autosave_due(&mut app);
        assert_eq!(app.maybe_autosave(), None);
        assert_eq!(app.autosaved_generation, Some(app.doc_generation));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preferences_save_is_debounced() {
        let dir = std::env::temp_dir().join(format!("quickbrick-app-prefs-debounce-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let prefs_path = dir.join("preferences.json");
        let mut app = app_with_store(&dir, "prefs");
        app.preferences_path = Some(prefs_path.clone());

        app.schedule_preferences_save();
        let wait = app.flush_preferences_save(false);
        assert!(wait.is_some_and(|w| w <= PREFS_SAVE_DEBOUNCE));
        assert!(!prefs_path.exists(), "no write while the drag is still active");

        app.prefs_save_due = Some(Instant::now().checked_sub(Duration::from_millis(1)).unwrap());
        assert_eq!(app.flush_preferences_save(false), None);
        assert!(prefs_path.exists());
        assert!(app.prefs_save_due.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_and_quit_ask_before_discarding_unsaved_work() {
        let dir = std::env::temp_dir().join(format!("quickbrick-app-prompt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let own_slot = autosave::slot_paths(&dir, "flow").mpd;
        let mut app = app_with_store(&dir, "flow");

        // A clean document is replaced without a question.
        app.request_doc_action(DocAction::New);
        assert!(app.prompt.is_none());

        add_brick(&mut app);
        autosave_due(&mut app);
        assert_eq!(app.maybe_autosave(), None);
        assert!(own_slot.exists());

        // New on a dirty model asks first and touches nothing until answered.
        app.request_doc_action(DocAction::New);
        assert_eq!(app.prompt, Some(DocPrompt::Unsaved(DocAction::New)));
        assert_eq!(app.model.len(), 1);
        assert!(
            own_slot.exists(),
            "New must not clear the recovery copy before the user chose"
        );
        // A second request while the question is open is ignored.
        app.request_doc_action(DocAction::Quit);
        assert_eq!(app.prompt, Some(DocPrompt::Unsaved(DocAction::New)));

        app.answer_unsaved(DocAction::New, UnsavedChoice::Cancel);
        assert!(app.prompt.is_none());
        assert_eq!(app.model.len(), 1);
        assert!(app.dirty);
        assert!(own_slot.exists());

        app.request_doc_action(DocAction::New);
        app.answer_unsaved(DocAction::New, UnsavedChoice::DontSave);
        assert!(app.model.is_empty());
        assert!(!app.dirty);
        assert!(!own_slot.exists());

        // Save on a titled document saves, then runs the action.
        let path = dir.join("model.ldr");
        fs::write(&path, ONE_BRICK).unwrap();
        app.open_file(&path);
        add_brick(&mut app);
        app.request_doc_action(DocAction::New);
        app.answer_unsaved(DocAction::New, UnsavedChoice::Save);
        assert_eq!(fs::read_to_string(&path).unwrap().matches("3001.dat").count(), 2);
        assert!(app.model.is_empty() && app.loaded_path.is_none());

        // Quit on a dirty model asks; Don't Save lets the close through and forgets the slot.
        add_brick(&mut app);
        app.request_doc_action(DocAction::Quit);
        assert!(!app.close_now);
        app.answer_unsaved(DocAction::Quit, UnsavedChoice::DontSave);
        assert!(app.close_now && app.close_confirmed);
        assert!(!app.dirty);

        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Run one egui frame of close handling and return its output (texture deltas discarded).
    fn run_frame(ctx: &egui::Context, app: &mut QuickBrickApp, input: egui::RawInput) -> egui::FullOutput {
        let mut out = ctx.run_ui(input, |ui| app.handle_close_request(ui.ctx()));
        out.textures_delta.clear();
        out
    }

    #[test]
    fn window_close_with_unsaved_work_is_cancelled_and_asks() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        let ctx = egui::Context::default();
        let close_input = || {
            let mut input = egui::RawInput::default();
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .events
                .push(egui::ViewportEvent::Close);
            input
        };
        let cancelled = |out: &egui::FullOutput| {
            out.viewport_output
                .get(&egui::ViewportId::ROOT)
                .is_some_and(|v| v.commands.contains(&egui::ViewportCommand::CancelClose))
        };

        // Clean: the close goes through.
        let out = run_frame(&ctx, &mut app, close_input());
        assert!(!cancelled(&out));

        // Dirty: cancelled, and the save question is shown.
        add_brick(&mut app);
        let out = run_frame(&ctx, &mut app, close_input());
        assert!(cancelled(&out));
        assert_eq!(app.prompt, Some(DocPrompt::Unsaved(DocAction::Quit)));

        // After "Don't Save" the next frame closes and the close is not cancelled again.
        app.answer_unsaved(DocAction::Quit, UnsavedChoice::DontSave);
        let out = run_frame(&ctx, &mut app, egui::RawInput::default());
        assert!(
            out.viewport_output
                .get(&egui::ViewportId::ROOT)
                .is_some_and(|v| v.commands.contains(&egui::ViewportCommand::Close))
        );
        let out = run_frame(&ctx, &mut app, close_input());
        assert!(!cancelled(&out));
    }

    #[test]
    fn recovery_survives_open_and_recovered_documents_ask_before_overwriting() {
        let dir = std::env::temp_dir().join(format!("quickbrick-app-recover-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let original = dir.join("ship.ldr");
        fs::write(&original, ONE_BRICK).unwrap();

        // A crashed session left two bricks for ship.ldr.
        {
            let crashed = AutosaveStore::open(dir.join("autosave"), "crashed").unwrap();
            let mut model = Model::new();
            model
                .insert(PartId::new("3001.dat"), ColorId(4), Affine3A::IDENTITY)
                .unwrap();
            model
                .insert(PartId::new("3001.dat"), ColorId(4), Affine3A::IDENTITY)
                .unwrap();
            crashed
                .write(&model, &quickbrick_ldraw::CustomParts::new(), Some(&original))
                .unwrap();
        }
        let orphan_slot = autosave::slot_paths(&dir.join("autosave"), "crashed").mpd;

        let mut app = app_with_store(&dir.join("autosave"), "me");
        app.pending_recovery = app.autosave.as_ref().unwrap().find_orphans();
        assert_eq!(app.pending_recovery.len(), 1);

        // Opening a file keeps the recovery offered.
        app.open_file(&original);
        assert_eq!(app.pending_recovery.len(), 1);

        // Editing and autosaving goes to this session's slot, not the orphan.
        add_brick(&mut app);
        autosave_due(&mut app);
        app.maybe_autosave();
        assert!(autosave::slot_paths(&dir.join("autosave"), "me").mpd.exists());
        assert!(orphan_slot.exists());

        // Recover on a dirty model asks first.
        app.request_doc_action(DocAction::Recover);
        assert_eq!(app.prompt, Some(DocPrompt::Unsaved(DocAction::Recover)));
        app.answer_unsaved(DocAction::Recover, UnsavedChoice::DontSave);
        assert!(app.pending_recovery.is_empty());
        assert_eq!(app.model.len(), 2);
        assert!(app.dirty);
        assert!(!orphan_slot.exists(), "recovered work moved into this session's slot");
        assert!(autosave::slot_paths(&dir.join("autosave"), "me").mpd.exists());

        // Ctrl+S on the recovered document asks before overwriting the original.
        app.action_save();
        assert_eq!(
            app.prompt,
            Some(DocPrompt::ConfirmOverwrite {
                path: original.clone(),
                then: None
            })
        );
        assert_eq!(fs::read_to_string(&original).unwrap(), ONE_BRICK);
        app.answer_overwrite(&original, None, OverwriteChoice::Cancel);
        assert_eq!(fs::read_to_string(&original).unwrap(), ONE_BRICK);
        assert!(app.dirty);
        app.action_save();
        app.answer_overwrite(&original, None, OverwriteChoice::Overwrite);
        assert!(!app.dirty);
        assert_eq!(fs::read_to_string(&original).unwrap().matches("3001.dat").count(), 2);
        // Later saves go straight through.
        add_brick(&mut app);
        app.action_save();
        assert!(app.prompt.is_none() && !app.dirty);

        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_autosave_schedules_a_wakeup_and_skips_unchanged_models() {
        let dir = std::env::temp_dir().join(format!("quickbrick-app-idle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut app = app_with_store(&dir, "idle");
        let slot = autosave::slot_paths(&dir, "idle").mpd;

        assert_eq!(app.maybe_autosave(), None, "clean: nothing to schedule");
        add_brick(&mut app);
        let wait = app.maybe_autosave().expect("dirty model schedules a wake-up");
        assert!(wait <= AUTOSAVE_INTERVAL && !slot.exists());

        autosave_due(&mut app);
        assert_eq!(app.maybe_autosave(), None);
        assert!(slot.exists());
        fs::remove_file(&slot).unwrap();

        // Unchanged since the last write: no rewrite and no wake-up.
        autosave_due(&mut app);
        assert_eq!(app.maybe_autosave(), None);
        assert!(!slot.exists());

        drop(app);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_tools_controls_gizmo_visibility_and_picker_mode() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        assert_eq!(app.viewport_tool, ViewportTool::Select);
        assert!(!app.gizmo_active());

        app.set_tool(ViewportTool::Rotate);
        assert!(app.gizmo_active());
        assert_eq!(app.gizmo.mode, GizmoMode::Rotate);
        assert_eq!(app.color_picker.tool, ActiveTool::Select);

        app.set_tool(ViewportTool::Select);
        assert!(!app.gizmo_active());

        app.set_tool(ViewportTool::Paint);
        assert!(!app.gizmo_active());
        assert_eq!(app.color_picker.tool, ActiveTool::Paint);
    }

    #[test]
    fn custom_override_of_a_cached_part_drops_stale_pick_triangles() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        // A previous model left library triangles for 3001.dat in the pick cache.
        let stale: TriangleList = Arc::new(vec![[
            Vec3::new(1000.0, 0.0, 0.0),
            Vec3::new(1001.0, 0.0, 0.0),
            Vec3::new(1000.0, 1.0, 0.0),
        ]]);
        app.part_meshes
            .pick_triangles
            .insert("3001.dat".to_owned(), Arc::clone(&stale));

        // The new model embeds its own 3001.dat.
        let mpd = "0 FILE main.ldr\n1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n\
                   0 FILE 3001.dat\n3 16 0 0 0 10 0 0 0 10 0\n";
        app.load_model_bytes(mpd.as_bytes(), Path::new("override.mpd"), CameraFit::KeepView);
        assert!(app.custom_parts.contains_key("3001.dat"));

        let tris = app
            .part_meshes
            .get_pick_triangles("3001.dat", None, &app.custom_parts)
            .expect("custom part has triangles");
        assert!(!Arc::ptr_eq(&tris, &stale), "stale library pick triangles survived");
        assert_eq!(tris.len(), 1);
        assert_eq!(tris[0][1], Vec3::new(10.0, 0.0, 0.0));
    }

    #[test]
    fn edits_grow_the_ground_grid_but_keep_its_height() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        app.load_model_bytes(ONE_BRICK.as_bytes(), Path::new("one.ldr"), CameraFit::KeepView);
        let y_level = app.ground.y_level;
        let half_studs = app.ground.half_studs;

        // Add a brick lower (+Y in LDraw) and far along X, which widens and lowers the bounds.
        app.model
            .insert(
                PartId::new("3001.dat"),
                ColorId(4),
                Affine3A::from_translation(Vec3::new(4000.0, 200.0, 0.0)),
            )
            .unwrap();
        app.mark_model_changed();
        app.rebuild_scene();
        assert_eq!(app.ground.y_level, y_level, "an edit must not move the placement plane");
        assert!(app.ground.half_studs > half_studs, "the grid grows to fit the model");

        // Loading a model still re-fits the height.
        app.load_model_bytes(
            b"1 4 0 200 0 1 0 0 0 1 0 0 0 1 3001.dat\n",
            Path::new("low.ldr"),
            CameraFit::KeepView,
        );
        assert_ne!(app.ground.y_level, y_level);
    }

    #[test]
    fn restart_relaunches_with_the_saved_or_imported_model() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        assert_eq!(app.relaunch_model_path(), None);

        app.imported_source = Some(PathBuf::from("ship.io"));
        assert_eq!(app.relaunch_model_path(), Some(Path::new("ship.io")));

        app.loaded_path = Some(PathBuf::from("ship.mpd"));
        assert_eq!(app.relaunch_model_path(), Some(Path::new("ship.mpd")));
    }

    #[test]
    fn restart_click_waits_while_another_question_is_open() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        add_brick(&mut app);
        app.prompt = Some(DocPrompt::Unsaved(DocAction::New));
        app.updater.set_restart_requested();

        // The open question blocks the restart but the click is kept.
        assert!(!app.poll_restart_request());
        assert_eq!(app.prompt, Some(DocPrompt::Unsaved(DocAction::New)));

        // Once the question closes, the pending click is handled (here: asks to save first).
        app.answer_unsaved(DocAction::New, UnsavedChoice::Cancel);
        assert!(app.poll_restart_request());
        assert_eq!(app.prompt, Some(DocPrompt::Unsaved(DocAction::Restart)));
        assert!(!app.poll_restart_request(), "the click is consumed once");
    }

    #[test]
    fn selection_rebuild_after_an_edit_shows_the_edited_scene() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        app.load_model_bytes(ONE_BRICK.as_bytes(), Path::new("one.ldr"), CameraFit::KeepView);
        let id = app.model.placements()[0].id;
        // A selection-only rebuild fills the cached base scene.
        app.selection.select_single(id, false);
        app.rebuild_scene();
        assert_eq!(app.scene.instances[0].color_id, ColorId(4));

        // Paint, then change only the selection: the cached base must not resurrect red.
        app.color_picker.active_color = ColorId(14);
        assert!(
            app.color_picker
                .paint_placement(&mut app.model, &mut app.command_stack, id)
                .unwrap()
        );
        app.mark_model_changed();
        app.rebuild_scene();
        app.selection.clear();
        app.rebuild_scene();
        assert_eq!(
            app.scene_base_key,
            Some((app.edit_generation, app.mesh_version)),
            "the selection-only rebuild used the cache"
        );
        assert_eq!(app.scene.instances[0].color_id, ColorId(14));

        // Nudge, then change only the selection: the moved transform is shown.
        app.selection.select_single(id, false);
        app.rebuild_scene();
        let n = nudge_selection(
            &mut app.model,
            &mut app.command_stack,
            &app.selection,
            Vec3::new(20.0, 0.0, 0.0),
        )
        .unwrap();
        assert_eq!(n, 1);
        app.mark_model_changed();
        app.rebuild_scene();
        app.selection.clear();
        app.rebuild_scene();
        assert_eq!(
            Vec3::from(app.scene.instances[0].transform.translation),
            Vec3::new(20.0, 0.0, 0.0)
        );
    }

    #[test]
    fn restart_on_a_dirty_model_asks_to_save_first() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        add_brick(&mut app);
        app.request_doc_action(DocAction::Restart);
        assert_eq!(app.prompt, Some(DocPrompt::Unsaved(DocAction::Restart)));
        assert!(
            !app.close_now && !app.close_confirmed,
            "nothing restarts before the answer"
        );

        app.answer_unsaved(DocAction::Restart, UnsavedChoice::Cancel);
        assert!(app.prompt.is_none());
        assert!(app.dirty && !app.close_now);
    }

    #[test]
    fn line_rgba_softens_bright_edges_of_dark_parts() {
        let table = quickbrick_ldraw::parse_ldconfig_str(
            "0 !COLOUR Black CODE 0 VALUE #1B2A34 EDGE #FFFFFF\n\
             0 !COLOUR Red CODE 4 VALUE #C91A09 EDGE #333333\n\
             0 !COLOUR Trans_Black CODE 40 VALUE #635F52 EDGE #FFFFFF ALPHA 128\n",
        )
        .unwrap();

        // Black's white EDGE becomes a dim lift of black at reduced alpha.
        let black = line_rgba(&table, ColorId::EDGE, ColorId::MAIN, ColorId(0));
        assert!(black[..3].iter().all(|&c| c <= 0.42), "{black:?}");
        assert!(black[..3].iter().all(|&c| c > 27.0 / 255.0), "{black:?}");
        assert!((black[3] - 0.48).abs() < 1e-6);

        // A darker-than-base edge (Red's #333333) is kept as is, fully opaque.
        let red = line_rgba(&table, ColorId::EDGE, ColorId::MAIN, ColorId(4));
        assert_eq!(red, [51.0 / 255.0, 51.0 / 255.0, 51.0 / 255.0, 1.0]);

        // A translucent dark part is softened further.
        let trans = line_rgba(&table, ColorId::EDGE, ColorId::MAIN, ColorId(40));
        assert!((trans[3] - 0.24).abs() < 1e-6);

        // Explicit (non-EDGE) line colours are never softened.
        let explicit = line_rgba(&table, ColorId(4), ColorId::MAIN, ColorId(0));
        assert_eq!(explicit[3], 1.0);
    }

    #[test]
    fn loading_a_model_drops_an_in_progress_gizmo_drag() {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        app.load_model_bytes(TWO_BRICKS.as_bytes(), Path::new("two.ldr"), CameraFit::KeepView);
        select_all(&app.model, &mut app.selection);
        let ray = Ray::new(Vec3::new(0.0, 0.0, 500.0), Vec3::NEG_Z);
        assert!(
            app.gizmo
                .begin_drag(&app.model, &app.selection, gizmo::GizmoAxis::X, &ray)
        );
        app.load_model_bytes(ONE_BRICK.as_bytes(), Path::new("one.ldr"), CameraFit::KeepView);
        assert!(app.gizmo.drag.is_none());
    }

    #[test]
    fn lossy_format_prompt_warns_on_mpd_and_saves_qbk_with_lights() {
        let dir = std::env::temp_dir().join(format!("qb_qbk_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mpd_path = dir.join("castle.mpd");
        let qbk_path = dir.join("castle.qbk");

        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        app.load_model_bytes(TWO_BRICKS.as_bytes(), Path::new("castle.ldr"), CameraFit::KeepView);
        assert_eq!(app.model.len(), 2);
        assert!(app.render_dialog.add_point_light(Vec3::new(10.0, -60.0, 20.0)));
        app.dirty = true;

        // Choosing .mpd while lights are present must open the lossy-format confirmation modal.
        app.request_save_to_path(&mpd_path, None);
        assert!(matches!(
            app.prompt,
            Some(DocPrompt::ConfirmLossyFormat { ref path, then: None }) if path == &mpd_path
        ));
        assert!(!mpd_path.exists());

        // Choosing "Save as .qbk" writes castle.qbk with the model and point lights intact.
        app.answer_lossy_format(&mpd_path, None, LossyFormatChoice::SaveAsQbk);
        assert!(app.prompt.is_none());
        assert!(!app.dirty);
        assert_eq!(app.loaded_path.as_deref(), Some(qbk_path.as_path()));
        assert!(qbk_path.exists());

        // Reopening castle.qbk restores both placements and point lights.
        let mut reloaded = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        reloaded.open_file(&qbk_path);
        assert_eq!(reloaded.model.len(), 2);
        assert_eq!(reloaded.render_dialog.point_lights.len(), 1);
        assert_eq!(reloaded.render_dialog.point_lights[0].position, [10.0, -60.0, 20.0]);

        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn lossy_save_asks_once_per_document_and_confirms_replacing_an_existing_qbk() {
        let dir = std::env::temp_dir().join(format!("qb_lossy_once_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mpd_path = dir.join("tower.mpd");
        let qbk_path = dir.join("tower.qbk");
        fs::write(&qbk_path, b"existing").unwrap();

        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        app.load_model_bytes(TWO_BRICKS.as_bytes(), Path::new("tower.ldr"), CameraFit::KeepView);
        assert!(app.render_dialog.add_point_light(Vec3::new(0.0, -40.0, 0.0)));
        app.dirty = true;

        // "Save as .qbk" onto an existing file asks first; Cancel leaves it untouched.
        app.request_save_to_path(&mpd_path, Some(DocAction::New));
        app.answer_lossy_format(&mpd_path, Some(DocAction::New), LossyFormatChoice::SaveAsQbk);
        assert_eq!(
            app.prompt,
            Some(DocPrompt::ConfirmReplace {
                path: qbk_path.clone(),
                then: Some(DocAction::New)
            })
        );
        app.answer_replace(&qbk_path, Some(DocAction::New), false);
        assert_eq!(fs::read(&qbk_path).unwrap(), b"existing");
        assert!(app.dirty);

        // "Continue saving as .mpd" is remembered for this document.
        app.request_save_to_path(&mpd_path, None);
        app.answer_lossy_format(&mpd_path, None, LossyFormatChoice::ContinueLossy);
        assert!(mpd_path.exists());
        app.dirty = true;
        app.request_save_to_path(&mpd_path, None);
        assert!(
            app.prompt.is_none(),
            "second save of the same document does not ask again"
        );
        assert!(!app.dirty);

        // A new document asks again.
        app.action_new();
        assert!(app.render_dialog.add_point_light(Vec3::new(0.0, -40.0, 0.0)));
        app.request_save_to_path(&mpd_path, None);
        assert!(matches!(app.prompt, Some(DocPrompt::ConfirmLossyFormat { .. })));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recovered_overwrite_goes_through_lossy_check_and_keeps_pending_action() {
        let dir = std::env::temp_dir().join(format!("qb_recovered_lossy_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let original = dir.join("house.ldr");
        fs::write(&original, ONE_BRICK).unwrap();

        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        app.open_file(&original);
        app.recovered_from = Some(original.clone());
        assert!(app.render_dialog.add_point_light(Vec3::new(0.0, -40.0, 0.0)));
        app.dirty = true;

        app.answer_overwrite(&original, Some(DocAction::Quit), OverwriteChoice::Overwrite);
        assert_eq!(
            app.prompt,
            Some(DocPrompt::ConfirmLossyFormat {
                path: original.clone(),
                then: Some(DocAction::Quit)
            })
        );
        assert_eq!(fs::read_to_string(&original).unwrap(), ONE_BRICK);

        let _ = fs::remove_dir_all(&dir);
    }

    /// An app whose model has one `odd.dat` followed by one brick, with `mesh` as `odd.dat`.
    fn app_with_odd_part(mesh: FlattenedMesh) -> QuickBrickApp {
        let mut app = QuickBrickApp::with_library(None, ColorTable::default(), egui::Context::default());
        let mesh = Arc::new(mesh);
        for detail in [StudDetail::Full, StudDetail::Simplified, StudDetail::Omitted] {
            app.part_meshes
                .meshes
                .insert(("odd.dat".to_owned(), detail), Some(Arc::clone(&mesh)));
        }
        for part in ["odd.dat", "3001.dat"] {
            app.model
                .insert(PartId::new(part), ColorId(4), Affine3A::IDENTITY)
                .unwrap();
        }
        app.mark_model_changed();
        app.rebuild_scene();
        app
    }

    fn drawn_part_edges(app: &QuickBrickApp) -> usize {
        let (mut edges, mut conds) = (Vec::new(), Vec::new());
        viewport::assemble_part_lines(&app.scene.part_lines, |_| true, &mut edges, &mut conds);
        edges.len()
    }

    fn one_edge() -> quickbrick_ldraw::FlattenedEdge {
        quickbrick_ldraw::FlattenedEdge {
            color: ColorId::EDGE,
            main_color: ColorId::MAIN,
            v1: Vec3::ZERO,
            v2: Vec3::X,
        }
    }

    #[test]
    fn a_part_with_missing_geometry_shows_the_fallback_box() {
        let missing = || quickbrick_ldraw::FlattenWarning::MissingSubfile {
            name: "gone.dat".to_owned(),
            referenced_from: None,
        };
        let app = app_with_odd_part(FlattenedMesh {
            warnings: vec![missing()],
            ..FlattenedMesh::default()
        });
        assert_eq!(app.scene.instances.len(), 2, "box for odd.dat and for 3001.dat");

        // Edge lines do not make up for missing geometry.
        let app = app_with_odd_part(FlattenedMesh {
            edges: vec![one_edge()],
            warnings: vec![missing()],
            ..FlattenedMesh::default()
        });
        assert_eq!(app.scene.instances.len(), 2);
        assert_eq!(drawn_part_edges(&app), 2);

        // Nothing at all to draw: still visible as a box.
        let app = app_with_odd_part(FlattenedMesh::default());
        assert_eq!(app.scene.instances.len(), 2);
    }

    #[test]
    fn an_edge_only_part_draws_its_lines_without_a_box() {
        let app = app_with_odd_part(FlattenedMesh {
            edges: vec![one_edge()],
            ..FlattenedMesh::default()
        });
        assert_eq!(app.scene.instances.len(), 1, "only 3001.dat has a box");
        assert_eq!(drawn_part_edges(&app), 2, "the edge of odd.dat is drawn");
        // Line runs stay paired with instances, so stud LOD picks the right run.
        assert_eq!(app.scene.part_lines.full.ends.len(), 1);
        assert_eq!(app.scene.part_lines.reduced.ends.len(), 1);
    }
}
