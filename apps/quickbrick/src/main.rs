//! QuickBrick desktop app (layer 3).
//!
//! Renders LDraw models through an `egui_wgpu` paint callback (#16) with ground grid/baseplate
//! toggle (#17) and live file-watch reload for MCP edits (#36, D9).

mod color_picker;
mod palette;
mod placement;
mod selection;
mod thumbnails;
mod viewport;
mod watcher;

use color_picker::{ActiveTool, ColorPickerState};
use eframe::egui;
use eframe::egui_wgpu;
use palette::PaletteState;
use placement::{GhostPlacement, PlacementCommitError};
use quickbrick_connect::{
    CollisionWorld, DEFAULT_INWARD_TOLERANCE, GridMode, Obb, PartConnectivity, PickHit, PickTarget, Ray,
    WorldConnector, body_bounds, infer_connectivity, pick_ray, world_connectors,
};
use quickbrick_core::{Affine3A, ColorId, ColorTable, CommandStack, Model, PartId, Vec3};
use quickbrick_ldraw::{
    FlattenedMesh, PartIndex, PartResolver, flatten_part, line_color_for_placement, locate_library, open_model_bytes,
};
use quickbrick_render::{
    Camera, CameraPreset, ConditionalLineVertex, EdgeVertex, GroundConfig, GroundMode, MeshVertex, RenderInstance,
};
use selection::{SelectionMode, SelectionState, build_obb_highlight_edges};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use thumbnails::ThumbnailManager;
use viewport::{SceneData, ViewportCallback, ViewportResources};
use watcher::FileWatcher;

/// Whether loading a model reframes the camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CameraFit {
    /// Frame the loaded model (opening a file).
    FitToModel,
    /// Keep the current view (live reload of the open file).
    KeepView,
}

/// Flattened part meshes by lower-case part name, kept across scene rebuilds so each part is
/// flattened once per session rather than once per placement on every load or reload.
#[derive(Default)]
struct PartMeshCache {
    /// `None` records a part that could not be flattened, so it is not retried.
    meshes: HashMap<String, Option<Arc<FlattenedMesh>>>,
    /// Number of times a part was actually flattened.
    flatten_count: usize,
}

impl PartMeshCache {
    /// The flattened mesh for `key`, flattening it through `resolver` on first use.
    fn get<R: PartResolver>(&mut self, key: &str, resolver: Option<&R>) -> Option<Arc<FlattenedMesh>> {
        if let Some(mesh) = self.meshes.get(key) {
            return mesh.clone();
        }
        let resolver = resolver?;
        self.flatten_count += 1;
        let mesh = flatten_part(key, ColorId::MAIN, resolver).ok().map(Arc::new);
        self.meshes.insert(key.to_owned(), mesh.clone());
        mesh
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

struct QuickBrickApp {
    model: Model,
    command_stack: CommandStack,
    selection: SelectionState,
    window_select_start: Option<egui::Pos2>,
    ghost: Option<GhostPlacement>,
    grid_mode: GridMode,
    color_picker: ColorPickerState,
    palette: PaletteState,
    thumbnails: ThumbnailManager,
    library: Option<PartIndex>,
    part_meshes: PartMeshCache,
    colors: ColorTable,
    camera: Camera,
    ground: GroundConfig,
    scene: Arc<SceneData>,
    scene_version: u64,
    /// Version of `scene.mesh_vertices`; bumped only when the set of distinct parts changes.
    mesh_version: u64,
    /// Part keys in mesh-id order that `scene.mesh_vertices` was built for.
    scene_mesh_keys: Vec<String>,
    /// Part key -> mesh id for the current scene (includes the ghost's part).
    scene_part_to_mesh: HashMap<String, usize>,
    /// Number of model (non-ghost) instances and edge vertices at the start of the scene.
    scene_base_counts: (usize, usize),
    /// Connectivity and body bounds by lower-case part name, inferred once per session.
    part_geometry: HashMap<String, PartGeometry>,
    /// Cached world connectors and collision world; `None` after a model change.
    placement_world: Option<Arc<PlacementWorld>>,
    watcher: Option<FileWatcher>,
    open_path_input: String,
    status_message: String,
}

impl QuickBrickApp {
    fn new(cc: &eframe::CreationContext<'_>, initial_file: Option<PathBuf>) -> Self {
        if let Some(render_state) = &cc.wgpu_render_state {
            let resources = ViewportResources::new(&render_state.device, render_state.target_format);
            render_state.renderer.write().callback_resources.insert(resources);
        }

        let library = locate_library(None).and_then(|src| PartIndex::build(src).ok());
        let colors = library
            .as_ref()
            .and_then(|idx| idx.load_color_table().ok())
            .unwrap_or_default();

        let mut app = Self::with_library(library, colors, cc.egui_ctx.clone());

        if let Some(path) = initial_file {
            app.open_path_input = path.display().to_string();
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
            window_select_start: None,
            ghost: None,
            grid_mode: GridMode::MediumPlate,
            color_picker: ColorPickerState::default(),
            palette,
            thumbnails,
            library,
            part_meshes: PartMeshCache::default(),
            colors,
            camera: Camera::default(),
            ground: GroundConfig::default(),
            scene: Arc::new(SceneData::default()),
            scene_version: 0,
            mesh_version: 0,
            scene_mesh_keys: Vec::new(),
            scene_part_to_mesh: HashMap::new(),
            scene_base_counts: (0, 0),
            part_geometry: HashMap::new(),
            placement_world: None,
            watcher: None,
            open_path_input: String::new(),
            status_message: "Ready (pick a part from the palette or open an .mpd/.ldr file)".to_owned(),
        }
    }

    fn open_file(&mut self, path: &Path) {
        match fs::read(path) {
            Ok(bytes) => {
                self.load_model_bytes(&bytes, path, CameraFit::FitToModel);
                self.watcher = Some(FileWatcher::new(path.to_path_buf(), Duration::from_millis(200)));
            }
            Err(err) => {
                self.status_message = format!("Failed to read {}: {err}", path.display());
            }
        }
    }

    fn load_model_bytes(&mut self, bytes: &[u8], path: &Path, fit: CameraFit) {
        let name = path.file_name().and_then(|s| s.to_str());
        match open_model_bytes(bytes, name) {
            Ok(model) => {
                self.model = model;
                // Placement IDs restart at 1 in a loaded model, so old undo entries, the
                // selection and any in-progress ghost would refer to unrelated parts.
                self.command_stack.clear();
                self.selection.clear();
                self.ghost = None;
                self.mark_model_changed();
                let bounds = self.rebuild_scene();
                self.ground.follow_model_bounds(bounds);
                if fit == CameraFit::FitToModel
                    && let Some((min, max)) = bounds
                {
                    self.camera.fit_to_bounds(min, max, 16.0 / 10.0);
                }
                self.status_message = format!("Loaded {} ({} placement(s))", path.display(), self.model.len());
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

        // Distinct part keys in mesh-id order; the ghost's part (if any) is appended so moving
        // the ghost never needs a new mesh.
        let mut part_to_mesh: HashMap<String, usize> = HashMap::new();
        let mut mesh_keys: Vec<String> = Vec::new();
        let ghost_key = self.ghost.as_ref().map(|g| g.part_id.to_ascii_lowercase());
        for key in self
            .model
            .placements()
            .iter()
            .map(|p| p.part.as_str().to_ascii_lowercase())
            .chain(ghost_key)
        {
            if !part_to_mesh.contains_key(&key) {
                part_to_mesh.insert(key.clone(), mesh_keys.len());
                mesh_keys.push(key);
            }
        }

        let mesh_vertices = if mesh_keys == self.scene_mesh_keys {
            Arc::clone(&self.scene.mesh_vertices)
        } else {
            self.mesh_version = self.mesh_version.wrapping_add(1);
            let verts: Vec<Vec<MeshVertex>> = mesh_keys
                .iter()
                .map(|key| match self.part_meshes.get(key, self.library.as_ref()) {
                    Some(mesh) => mesh
                        .triangles
                        .iter()
                        .flat_map(|t| {
                            let n = t.normal.to_array();
                            t.vertices.map(|v| MeshVertex {
                                position: v.to_array(),
                                normal: n,
                            })
                        })
                        .collect(),
                    None => Vec::new(),
                })
                .collect();
            self.scene_mesh_keys = mesh_keys;
            Arc::new(verts)
        };

        let mut instances: Vec<RenderInstance> = Vec::with_capacity(self.model.len() + 1);
        let mut edges: Vec<EdgeVertex> = Vec::new();
        let mut conds: Vec<ConditionalLineVertex> = Vec::new();
        let mut model_bounds: Option<(Vec3, Vec3)> = None;

        for placement in self.model.placements() {
            let key = placement.part.as_str().to_ascii_lowercase();
            let flattened = self.part_meshes.get(&key, self.library.as_ref());
            let mesh_id = part_to_mesh.get(&key).copied().unwrap_or(0);

            let rgba = resolve_rgba(&self.colors, placement.color);
            instances.push(RenderInstance {
                mesh_id,
                color_id: placement.color,
                rgba,
                transform: placement.transform,
            });

            if let Some(mesh) = flattened.as_deref() {
                for e in &mesh.edges {
                    let color = line_rgba(&self.colors, e.color, e.main_color, placement.color);
                    let v1 = placement.transform.transform_point3(e.v1);
                    let v2 = placement.transform.transform_point3(e.v2);
                    edges.push(EdgeVertex {
                        position: v1.to_array(),
                        color,
                    });
                    edges.push(EdgeVertex {
                        position: v2.to_array(),
                        color,
                    });
                }
                for c in &mesh.optional_lines {
                    let pair = ConditionalLineVertex::pair(
                        placement.transform.transform_point3(c.v1),
                        placement.transform.transform_point3(c.v2),
                        placement.transform.transform_point3(c.c1),
                        placement.transform.transform_point3(c.c2),
                        line_rgba(&self.colors, c.color, c.main_color, placement.color),
                    );
                    conds.extend_from_slice(&pair);
                }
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

        // Selection wireframe highlight (#26).
        let highlight_color = [0.15, 0.90, 1.0, 1.0];
        for placement in self.model.placements() {
            if !self.selection.contains(placement.id) {
                continue;
            }
            let key = placement.part.as_str().to_ascii_lowercase();
            let mesh = self.part_meshes.get(&key, self.library.as_ref());
            let (bmin, bmax) = mesh
                .as_ref()
                .and_then(|m| m.bounds)
                .unwrap_or((Vec3::new(-40.0, 0.0, -20.0), Vec3::new(40.0, 24.0, 20.0)));
            let obb = Obb::from_local_bounds(bmin, bmax, placement.transform, 0.0);
            edges.extend(build_obb_highlight_edges(&obb, highlight_color));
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
            conds: Arc::new(conds),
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
            conds: Arc::clone(&self.scene.conds),
            model_center_xz: self.scene.model_center_xz,
        };
        self.push_ghost_overlay(&mut scene);
        self.scene = Arc::new(scene);
    }

    /// Append the translucent ghost preview instance and its outline to `scene` (#25).
    fn push_ghost_overlay(&mut self, scene: &mut SceneData) {
        let Some(ghost) = self.ghost.clone() else {
            return;
        };
        let key = ghost.part_id.to_ascii_lowercase();
        let Some(&mesh_id) = self.scene_part_to_mesh.get(&key) else {
            return;
        };
        let flattened = self.part_meshes.get(&key, self.library.as_ref());

        let mut ghost_rgba = if ghost.colliding {
            [0.95, 0.15, 0.15, 0.60]
        } else {
            let mut c = resolve_rgba(&self.colors, self.color_picker.active_color);
            c[3] = 0.55;
            c
        };
        ghost_rgba[3] = ghost_rgba[3].min(0.65);

        scene.instances.push(RenderInstance {
            mesh_id,
            color_id: self.color_picker.active_color,
            rgba: ghost_rgba,
            transform: ghost.transform,
        });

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
    /// colour; refused while it collides.
    fn commit_ghost(&mut self) {
        let Some(ghost) = self.ghost.clone() else {
            return;
        };
        match ghost.commit(&mut self.model, &mut self.command_stack, self.color_picker.active_color) {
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
        if let Some(mesh) = self.part_meshes.get(key, self.library.as_ref()) {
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
    fn pick_hit_at_ndc(&mut self, ndc_x: f32, ndc_y: f32, aspect: f32) -> (Ray, Option<PickHit>) {
        let (origin, dir) = self.camera.screen_ray(ndc_x, ndc_y, aspect);
        let ray = Ray::new(origin, dir);

        let mut owned_tris: Vec<Vec<[Vec3; 3]>> = Vec::with_capacity(self.model.len());
        let mut obbs: Vec<Obb> = Vec::with_capacity(self.model.len());

        for placement in self.model.placements() {
            let key = placement.part.as_str().to_ascii_lowercase();
            let mesh = self.part_meshes.get(&key, self.library.as_ref());
            let (bmin, bmax) = mesh
                .as_ref()
                .and_then(|m| m.bounds)
                .unwrap_or((Vec3::new(-40.0, 0.0, -20.0), Vec3::new(40.0, 24.0, 20.0)));
            obbs.push(Obb::from_local_bounds(bmin, bmax, placement.transform, 0.0));
            let tris = mesh
                .map(|m| m.triangles.iter().map(|t| t.vertices).collect())
                .unwrap_or_default();
            owned_tris.push(tris);
        }

        let targets: Vec<PickTarget<'_>> = self
            .model
            .placements()
            .iter()
            .enumerate()
            .map(|(i, p)| PickTarget {
                placement_id: p.id,
                transform: p.transform,
                obb: obbs[i],
                local_triangles: (!owned_tris[i].is_empty()).then_some(owned_tris[i].as_slice()),
            })
            .collect();

        let hit = pick_ray(&ray, &targets);
        (ray, hit)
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
fn line_rgba(table: &ColorTable, color: ColorId, main_color: ColorId, placement: ColorId) -> [f32; 4] {
    let (color, parent) = line_color_for_placement(color, main_color, placement);
    if let Some(resolved) = table.resolve(color, parent) {
        let [r, g, b] = resolved.rgb;
        [f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0, 1.0]
    } else if color == ColorId::EDGE {
        [0.12, 0.12, 0.12, 1.0]
    } else {
        let [r, g, b, _] = resolve_rgba(table, color);
        [r, g, b, 1.0]
    }
}

impl eframe::App for QuickBrickApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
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
            }
        }

        egui::Panel::top("menu_bar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Path:");
                        ui.text_edit_singleline(&mut self.open_path_input);
                        if ui.button("Open").clicked() {
                            let p = PathBuf::from(self.open_path_input.trim());
                            self.open_file(&p);
                        }
                    });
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
                });
                ui.separator();
                ui.label(&self.status_message);
            });
        });

        egui::Panel::left("parts").show(ui, |ui| {
            if let Some(picked_part) = self.palette.ui(ui, self.library.as_ref(), &mut self.thumbnails) {
                self.ghost = Some(GhostPlacement::new(picked_part.clone(), self.grid_mode));
                self.status_message = format!("Placing {picked_part} (R: rotate 90°, Esc: cancel)");
                self.rebuild_scene();
            }
        });

        egui::Panel::right("properties").show(ui, |ui| {
            self.color_picker.ui(ui, &self.colors);
            ui.separator();
            ui.heading("Selection");
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut self.selection.mode, SelectionMode::Single, "Click");
                ui.selectable_value(&mut self.selection.mode, SelectionMode::ByColour, "Colour");
                ui.selectable_value(&mut self.selection.mode, SelectionMode::ByType, "Type");
                ui.selectable_value(&mut self.selection.mode, SelectionMode::ByConnected, "Connected");
            });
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

        // Keyboard shortcuts: Undo/Redo and ghost placement Rotate/Cancel.
        let typing = ui.ctx().egui_wants_keyboard_input();
        if typing {
            // Let text fields handle Ctrl+Z / Ctrl+Y themselves.
        } else if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Z)) {
            if ui.input(|i| i.modifiers.shift) {
                self.redo();
            } else {
                self.undo();
            }
        } else if ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::Y)) {
            self.redo();
        }
        if self.ghost.is_some() && !typing {
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.ghost = None;
                self.status_message = "Cancelled placement".to_owned();
                self.refresh_ghost();
            } else if ui.input(|i| i.key_pressed(egui::Key::R)) {
                let step = if ui.input(|i| i.modifiers.shift) { 1 } else { 2 };
                if let Some(g) = &mut self.ghost {
                    g.rotate_steps(step);
                }
                self.refresh_ghost();
            }
        }

        egui::CentralPanel::default().show(ui, |ui| {
            let avail = ui.available_size();
            let (rect, response) = ui.allocate_exact_size(avail, egui::Sense::click_and_drag());
            let shift_held = ui.input(|i| i.modifiers.shift);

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

            if response.clicked_by(egui::PointerButton::Primary)
                && let Some(pos) = response.interact_pointer_pos()
                && rect.width() > 0.0
                && rect.height() > 0.0
            {
                if self.ghost.is_some() {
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
                                        self.selection.select_by_colour(&self.model, hit_id, shift_held);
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
                                if let Ok(true) =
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
                                if let Some(col) = self.color_picker.eyedrop_placement(&self.model, hit_id) {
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

            // Shift + primary drag performs window (box) selection (#26); normal primary drag orbits.
            if response.drag_started_by(egui::PointerButton::Primary) && shift_held {
                self.window_select_start = response.interact_pointer_pos();
            }
            if let Some(start) = self.window_select_start {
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
            } else if response.dragged_by(egui::PointerButton::Primary) {
                let d = response.drag_delta();
                self.camera.orbit(-d.x * 0.008, d.y * 0.008);
            }
            if response.dragged_by(egui::PointerButton::Secondary) || response.dragged_by(egui::PointerButton::Middle) {
                let d = response.drag_delta();
                let scale = self.camera.distance * 0.002;
                self.camera.pan(-d.x * scale, d.y * scale);
            }
            if response.hovered() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll.abs() > 0.1 {
                    let factor = (1.0 - scroll * 0.002).clamp(0.5, 2.0);
                    self.camera.zoom(factor);
                }
            }

            let ppp = ui.ctx().pixels_per_point();
            let width = ((rect.width() * ppp).round() as u32).max(1);
            let height = ((rect.height() * ppp).round() as u32).max(1);

            let cb = egui_wgpu::Callback::new_paint_callback(
                rect,
                ViewportCallback {
                    camera: self.camera,
                    ground: self.ground,
                    scene: Arc::clone(&self.scene),
                    width,
                    height,
                },
            );
            ui.painter().add(cb);
        });
    }
}

fn main() -> anyhow::Result<()> {
    let initial_file = std::env::args().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("QuickBrick")
            .with_inner_size([1280.0, 800.0]),
        ..Default::default()
    };
    eframe::run_native(
        "QuickBrick",
        options,
        Box::new(move |cc| Ok(Box::new(QuickBrickApp::new(cc, initial_file)))),
    )
    .map_err(|e| anyhow::anyhow!("failed to run QuickBrick: {e}"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    const ONE_BRICK: &str = "1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n";
    const TWO_BRICKS: &str = "1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n1 4 400 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n";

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
}
