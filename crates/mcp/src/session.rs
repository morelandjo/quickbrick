//! Stateful model editing session shared by the MCP server and tests.
//!
//! Every mutating operation maps 1:1 onto [`quickbrick_core::Command`] executed through
//! [`quickbrick_core::CommandStack`].

use quickbrick_connect::{
    CollisionWorld, DEFAULT_INWARD_TOLERANCE, GridMode, Obb, PartConnectivity, SnapSolver, infer_connectivity,
    world_connectors,
};
use quickbrick_core::{
    Affine3A, ColorId, Command, CommandStack, Model, PartId, Placement, PlacementId, Vec3, transform_to_ldraw,
};
use quickbrick_ldraw::{
    CustomParts, LibrarySource, OverlayResolver, PartIndex, flatten_part, locate_library, normalise_part_key,
    open_any_model_with_custom_parts, save_model_mpd_with_custom_parts,
};
use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Summary of a part returned by `part_search`.
#[derive(Debug, Clone, Serialize)]
pub struct PartSummary {
    pub id: String,
    pub description: String,
    pub category: Option<String>,
    pub keywords: Vec<String>,
}

/// Summary of one placement in the active model.
#[derive(Debug, Clone, Serialize)]
pub struct PlacementSummary {
    pub id: u64,
    pub part: String,
    pub color: u32,
    pub position: [f32; 3],
    pub transform: [f32; 12],
}

/// Output of `part_add`.
#[derive(Debug, Clone, Serialize)]
pub struct AddPartOutput {
    pub placement: PlacementSummary,
    pub snapped_to: Option<u64>,
    pub matched_pairs: usize,
    /// Set when the part could not be checked against a library and placeholder geometry was used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Note returned by `part_add` when no LDraw library is loaded.
pub const NO_LIBRARY_NOTE: &str = "no LDraw library is loaded: the part name was not checked against a library, and \
     snapping and collision used placeholder 2x4 brick geometry";

/// Cached per-part geometry: connectivity, collision body bounds, and whether it is the placeholder.
type PartGeometry = (PartConnectivity, (Vec3, Vec3), bool);

/// Output of `model_describe`.
#[derive(Debug, Clone, Serialize)]
pub struct ModelDescription {
    pub file_path: Option<String>,
    pub placement_count: usize,
    pub can_undo: bool,
    pub can_redo: bool,
    pub placements: Vec<PlacementSummary>,
}

/// Single-threaded model editing session backing the MCP tool layer.
pub struct ModelSession {
    model: Model,
    stack: CommandStack,
    file_path: Option<PathBuf>,
    /// `true` when `file_path` may be replaced without `overwrite`: this session opened it,
    /// last wrote it, or was told it may overwrite it.
    may_replace_file: bool,
    /// Canonical directory that every model path must stay inside, if set.
    root: Option<PathBuf>,
    library: Option<PartIndex>,
    /// Custom-part geometry from the opened file (embedded `0 FILE` part blocks), resolved
    /// before the library and written back on save.
    custom_parts: CustomParts,
    part_cache: HashMap<String, PartGeometry>,
}

impl Default for ModelSession {
    fn default() -> Self {
        Self::new(None)
    }
}

impl ModelSession {
    /// Create a new session with an optional pre-indexed LDraw library.
    pub fn new(library: Option<PartIndex>) -> Self {
        Self {
            model: Model::new(),
            stack: CommandStack::new(),
            file_path: None,
            may_replace_file: false,
            root: None,
            library,
            custom_parts: CustomParts::new(),
            part_cache: HashMap::new(),
        }
    }

    /// Confine all model paths (open, new, save) to `dir`, which must exist. Relative paths are
    /// then resolved against `dir`.
    pub fn set_root(&mut self, dir: &Path) -> Result<(), String> {
        let canonical = dir
            .canonicalize()
            .map_err(|e| format!("invalid root {}: {e}", dir.display()))?;
        if !canonical.is_dir() {
            return Err(format!("root {} is not a directory", canonical.display()));
        }
        self.root = Some(canonical);
        Ok(())
    }

    /// The canonical root directory set with [`ModelSession::set_root`], if any.
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// Create a session, attempting to auto-locate an LDraw library if `library_path` is given or present.
    ///
    /// If `root` is given, model paths (including `initial_model`) are confined to it.
    pub fn from_paths(
        library_path: Option<&Path>,
        initial_model: Option<&Path>,
        root: Option<&Path>,
    ) -> Result<Self, String> {
        let library = match library_path {
            Some(p) => {
                let src = LibrarySource::from_path(p).map_err(|e| e.to_string())?;
                Some(PartIndex::build(src).map_err(|e| e.to_string())?)
            }
            None => locate_library(None).and_then(|src| PartIndex::build(src).ok()),
        };

        let mut session = Self::new(library);
        if let Some(dir) = root {
            session.set_root(dir)?;
        }
        if let Some(model_path) = initial_model {
            session.open_model(model_path)?;
        }
        Ok(session)
    }

    pub fn model(&self) -> &Model {
        &self.model
    }

    /// Start an empty model, optionally associated with `file_path` for later saves.
    ///
    /// Fails if `file_path` lacks a `.ldr`/`.mpd` extension, lies outside the root, or names an
    /// existing file and `overwrite` is `false`.
    pub fn new_model(&mut self, file_path: Option<&Path>, overwrite: bool) -> Result<ModelDescription, String> {
        let resolved = match file_path {
            Some(p) => {
                let target = self.resolve_model_path(p)?;
                if target.exists() && !overwrite {
                    return Err(format!(
                        "{} already exists; pass overwrite: true to replace it on save",
                        target.display()
                    ));
                }
                Some(target)
            }
            None => None,
        };
        self.model = Model::new();
        self.stack.clear();
        self.set_custom_parts(CustomParts::new());
        self.file_path = resolved;
        self.may_replace_file = overwrite;
        Ok(self.describe_model())
    }

    /// Open an existing `.ldr`/`.mpd` file (inside the root, if one is set).
    pub fn open_model(&mut self, path: &Path) -> Result<ModelDescription, String> {
        let path = self.resolve_model_path(path)?;
        let bytes = fs::read(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let name = path.file_name().and_then(|s| s.to_str());
        let library = self.library.as_ref();
        let (model, _, custom_parts) =
            open_any_model_with_custom_parts(&bytes, name, |key| library.is_some_and(|lib| lib.get(key).is_some()))
                .map_err(|e| e.to_string())?;
        self.model = model;
        self.stack.clear();
        self.set_custom_parts(custom_parts);
        self.file_path = Some(path);
        self.may_replace_file = true;
        Ok(self.describe_model())
    }

    /// Replace the custom-part overlay, dropping cached geometry it may shadow.
    fn set_custom_parts(&mut self, custom_parts: CustomParts) {
        if !self.custom_parts.is_empty() || !custom_parts.is_empty() {
            self.part_cache.clear();
        }
        self.custom_parts = custom_parts;
    }

    /// Validate a model path: require a `.ldr`/`.mpd` extension and, with a root set, resolve
    /// relative paths against it and require the canonicalised result to stay inside it.
    fn resolve_model_path(&self, path: &Path) -> Result<PathBuf, String> {
        let ext_ok = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("ldr") || e.eq_ignore_ascii_case("mpd"));
        if !ext_ok {
            return Err(format!("{} must have a .ldr or .mpd extension", path.display()));
        }
        let Some(root) = &self.root else {
            return Ok(path.to_path_buf());
        };
        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        let canonical = canonicalize_allowing_missing(&joined)?;
        if !canonical.starts_with(root) {
            return Err(format!("{} is outside the root {}", path.display(), root.display()));
        }
        Ok(canonical)
    }

    /// Search the loaded library. Fails if no library is loaded.
    pub fn search_parts(&self, query: &str, limit: usize) -> Result<Vec<PartSummary>, String> {
        let Some(index) = &self.library else {
            return Err(
                "no LDraw library is loaded; start the server with --library PATH or install the \
                 library with `quickbrick-cli library fetch`"
                    .to_owned(),
            );
        };
        Ok(index
            .search(query, limit.clamp(1, 100))
            .into_iter()
            .map(|e| PartSummary {
                id: e.id.as_str().to_owned(),
                description: e.description.clone(),
                category: e.category.clone(),
                keywords: e.keywords.clone(),
            })
            .collect())
    }

    pub fn add_part(
        &mut self,
        part: &str,
        color: u32,
        position: [f32; 3],
        rotation_y_deg: f32,
        snap: bool,
        check_collision: bool,
    ) -> Result<AddPartOutput, String> {
        ensure_finite("position", &position)?;
        ensure_finite("rotation_y_deg", &[rotation_y_deg])?;
        validate_part_name(part)?;
        let target = Affine3A::from_translation(Vec3::from_array(position))
            * Affine3A::from_rotation_y(rotation_y_deg.to_radians());

        let (incoming_conn, incoming_bounds, placeholder) = self.part_geometry(part)?;
        let note = placeholder.then(|| NO_LIBRARY_NOTE.to_owned());

        let (final_transform, snapped_to, matched_pairs) = if snap {
            let scene = self.scene_world_connectors(None);
            let res = SnapSolver::solve(&incoming_conn, target, &scene, 24.0, GridMode::MediumPlate);
            (res.transform, res.snapped_to.map(PlacementId::raw), res.matched_pairs)
        } else {
            (target, None, 0)
        };

        if check_collision {
            let world = self.collision_world(None);
            let obb = Obb::from_local_bounds(
                incoming_bounds.0,
                incoming_bounds.1,
                final_transform,
                DEFAULT_INWARD_TOLERANCE,
            );
            let hits = world.query_colliding(&obb, None);
            if !hits.is_empty() {
                let ids: Vec<u64> = hits.into_iter().map(PlacementId::raw).collect();
                return Err(format!("placement collides with existing part(s): {ids:?}"));
            }
        }

        let id = self.model.allocate_id().map_err(|e| e.to_string())?;
        let placement = Placement {
            id,
            part: PartId::from(part),
            color: ColorId(color),
            transform: final_transform,
            step: self.model.last_step(),
        };
        let summary = summarize_placement(&placement);
        self.stack
            .execute(&mut self.model, Command::add(placement))
            .map_err(|e| e.to_string())?;

        Ok(AddPartOutput {
            placement: summary,
            snapped_to,
            matched_pairs,
            note,
        })
    }

    pub fn move_part(
        &mut self,
        id_raw: u64,
        position: [f32; 3],
        snap: bool,
        check_collision: bool,
    ) -> Result<PlacementSummary, String> {
        ensure_finite("position", &position)?;
        let id = PlacementId::from_raw(id_raw);
        let existing = self
            .model
            .get(id)
            .cloned()
            .ok_or_else(|| format!("placement {id_raw} not found"))?;

        let target = Affine3A {
            matrix3: existing.transform.matrix3,
            translation: Vec3::from_array(position).into(),
        };
        let (conn, bounds) = self.connectivity_and_bounds(existing.part.as_str());

        let new_transform = if snap {
            let scene = self.scene_world_connectors(Some(id));
            SnapSolver::solve(&conn, target, &scene, 24.0, GridMode::MediumPlate).transform
        } else {
            target
        };

        if check_collision {
            let world = self.collision_world(Some(id));
            let obb = Obb::from_local_bounds(bounds.0, bounds.1, new_transform, DEFAULT_INWARD_TOLERANCE);
            let hits = world.query_colliding(&obb, Some(id));
            if !hits.is_empty() {
                let ids: Vec<u64> = hits.into_iter().map(PlacementId::raw).collect();
                return Err(format!("move collides with existing part(s): {ids:?}"));
            }
        }

        self.stack
            .execute(
                &mut self.model,
                Command::Transform {
                    id,
                    from: existing.transform,
                    to: new_transform,
                },
            )
            .map_err(|e| e.to_string())?;

        let updated = self
            .model
            .get(id)
            .ok_or_else(|| format!("placement {id_raw} missing after move"))?;
        Ok(summarize_placement(updated))
    }

    pub fn rotate_part(
        &mut self,
        id_raw: u64,
        delta_y_deg: f32,
        check_collision: bool,
    ) -> Result<PlacementSummary, String> {
        ensure_finite("delta_y_deg", &[delta_y_deg])?;
        let id = PlacementId::from_raw(id_raw);
        let existing = self
            .model
            .get(id)
            .cloned()
            .ok_or_else(|| format!("placement {id_raw} not found"))?;

        let rot = Affine3A::from_rotation_y(delta_y_deg.to_radians());
        let new_transform = Affine3A {
            matrix3: existing.transform.matrix3 * rot.matrix3,
            translation: existing.transform.translation,
        };

        if check_collision {
            let (_, bounds) = self.connectivity_and_bounds(existing.part.as_str());
            let world = self.collision_world(Some(id));
            let obb = Obb::from_local_bounds(bounds.0, bounds.1, new_transform, DEFAULT_INWARD_TOLERANCE);
            let hits = world.query_colliding(&obb, Some(id));
            if !hits.is_empty() {
                let ids: Vec<u64> = hits.into_iter().map(PlacementId::raw).collect();
                return Err(format!("rotation collides with existing part(s): {ids:?}"));
            }
        }

        self.stack
            .execute(
                &mut self.model,
                Command::Transform {
                    id,
                    from: existing.transform,
                    to: new_transform,
                },
            )
            .map_err(|e| e.to_string())?;

        let updated = self
            .model
            .get(id)
            .ok_or_else(|| format!("placement {id_raw} missing after rotate"))?;
        Ok(summarize_placement(updated))
    }

    pub fn recolour_part(&mut self, id_raw: u64, color: u32) -> Result<PlacementSummary, String> {
        let id = PlacementId::from_raw(id_raw);
        let existing = self
            .model
            .get(id)
            .cloned()
            .ok_or_else(|| format!("placement {id_raw} not found"))?;

        self.stack
            .execute(
                &mut self.model,
                Command::Recolour {
                    id,
                    from: existing.color,
                    to: ColorId(color),
                },
            )
            .map_err(|e| e.to_string())?;

        let updated = self
            .model
            .get(id)
            .ok_or_else(|| format!("placement {id_raw} missing after recolour"))?;
        Ok(summarize_placement(updated))
    }

    pub fn remove_part(&mut self, id_raw: u64) -> Result<u64, String> {
        let id = PlacementId::from_raw(id_raw);
        self.stack
            .execute(&mut self.model, Command::Remove(id))
            .map_err(|e| e.to_string())?;
        Ok(id_raw)
    }

    pub fn undo(&mut self) -> Result<bool, String> {
        self.stack.undo(&mut self.model).map_err(|e| e.to_string())
    }

    pub fn redo(&mut self) -> Result<bool, String> {
        self.stack.redo(&mut self.model).map_err(|e| e.to_string())
    }

    pub fn describe_model(&self) -> ModelDescription {
        ModelDescription {
            file_path: self.file_path.as_ref().map(|p| p.display().to_string()),
            placement_count: self.model.len(),
            can_undo: self.stack.can_undo(),
            can_redo: self.stack.can_redo(),
            placements: self.model.placements().iter().map(summarize_placement).collect(),
        }
    }

    /// Save the model as `.mpd` text to `path`, or to the associated file if `path` is `None`.
    ///
    /// An existing file is replaced only if `overwrite` is `true` or it is the file this session
    /// opened, last saved, or created with `overwrite: true`.
    pub fn save_model(&mut self, path: Option<&Path>, overwrite: bool) -> Result<PathBuf, String> {
        let target = match path {
            Some(p) => self.resolve_model_path(p)?,
            None => {
                let current = self
                    .file_path
                    .clone()
                    .ok_or_else(|| "no target path provided and no file currently open".to_owned())?;
                self.resolve_model_path(&current)?
            }
        };
        let own_file = self.may_replace_file && self.file_path.as_deref() == Some(target.as_path());
        if target.exists() && !overwrite && !own_file {
            return Err(format!(
                "{} already exists; pass overwrite: true to replace it",
                target.display()
            ));
        }
        let file_name = target.file_name().and_then(|s| s.to_str()).unwrap_or("model.mpd");
        let text = save_model_mpd_with_custom_parts(&self.model, file_name, &self.custom_parts)
            .map_err(|e| format!("failed to save {}: {e}", target.display()))?;
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        write_atomically(&target, text.as_bytes()).map_err(|e| format!("failed to write {}: {e}", target.display()))?;
        self.file_path = Some(target.clone());
        self.may_replace_file = true;
        Ok(target)
    }

    /// Geometry for a part being added.
    ///
    /// With a library loaded, a part that is not in it (or fails to load) is an error. Without
    /// one, placeholder 2x4 brick geometry is returned with the placeholder flag set.
    fn part_geometry(&mut self, part: &str) -> Result<PartGeometry, String> {
        let key = normalise_part_key(part);
        if let Some(cached) = self.part_cache.get(&key) {
            return Ok(cached.clone());
        }

        let computed = match &self.library {
            Some(index) => {
                let is_custom = self.custom_parts.contains_key(&key);
                if !is_custom && index.get(&key).is_none() {
                    return Err(format!("part {part:?} is not in the loaded LDraw library"));
                }
                let resolver = OverlayResolver {
                    overlay: &self.custom_parts,
                    base: index,
                };
                let mesh = flatten_part(&key, ColorId::MAIN, &resolver)
                    .map_err(|e| format!("failed to load part {part:?} from the LDraw library: {e}"))?;
                let refs: Vec<(PartId, Affine3A)> = mesh
                    .subfile_refs
                    .iter()
                    .map(|r| (r.part.clone(), r.transform))
                    .collect();
                let conn = infer_connectivity(PartId::new(key.clone()), &refs, mesh.bounds);
                let bounds = body_bounds_from_mesh(mesh.bounds, conn.studs().next().is_some());
                (conn, bounds, false)
            }
            None => placeholder_geometry(&key),
        };

        self.part_cache.insert(key, computed.clone());
        Ok(computed)
    }

    /// Geometry for a part already in the model (for example loaded from a file). Parts the
    /// library cannot provide fall back to the placeholder so existing models stay editable.
    fn connectivity_and_bounds(&mut self, part: &str) -> (PartConnectivity, (Vec3, Vec3)) {
        let (conn, bounds, _) = self
            .part_geometry(part)
            .unwrap_or_else(|_| placeholder_geometry(&normalise_part_key(part)));
        (conn, bounds)
    }

    fn scene_world_connectors(&mut self, ignore: Option<PlacementId>) -> Vec<quickbrick_connect::WorldConnector> {
        let placements: Vec<Placement> = self.model.placements().to_vec();
        let mut out = Vec::new();
        for p in placements {
            if Some(p.id) == ignore {
                continue;
            }
            let (conn, _) = self.connectivity_and_bounds(p.part.as_str());
            out.extend(world_connectors(p.id, &conn, p.transform));
        }
        out
    }

    /// Pairs of placement ids `(a, b)` with `a < b` whose collision bodies overlap, using the same
    /// geometry and tolerance as the collision checks on add, move and rotate.
    pub fn colliding_pairs(&mut self) -> Vec<(u64, u64)> {
        let placements: Vec<Placement> = self.model.placements().to_vec();
        let world = self.collision_world(None);
        let mut pairs = Vec::new();
        for p in placements {
            let (_, bounds) = self.connectivity_and_bounds(p.part.as_str());
            let obb = Obb::from_local_bounds(bounds.0, bounds.1, p.transform, DEFAULT_INWARD_TOLERANCE);
            for hit in world.query_colliding(&obb, Some(p.id)) {
                let (a, b) = (p.id.raw(), hit.raw());
                if a < b {
                    pairs.push((a, b));
                }
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        pairs
    }

    fn collision_world(&mut self, ignore: Option<PlacementId>) -> CollisionWorld {
        let placements: Vec<Placement> = self.model.placements().to_vec();
        let mut world = CollisionWorld::new();
        for p in placements {
            if Some(p.id) == ignore {
                continue;
            }
            let (_, bounds) = self.connectivity_and_bounds(p.part.as_str());
            let obb = Obb::from_local_bounds(bounds.0, bounds.1, p.transform, DEFAULT_INWARD_TOLERANCE);
            world.insert(p.id, obb);
        }
        world
    }
}

/// Canonicalise `path`, allowing trailing components that do not exist yet.
///
/// The longest existing ancestor is canonicalised (resolving symlinks) and the missing
/// components are appended; those may not be `.` or `..`, so they cannot climb back out.
fn canonicalize_allowing_missing(path: &Path) -> Result<PathBuf, String> {
    let mut existing = path;
    let mut missing: Vec<&std::ffi::OsStr> = Vec::new();
    loop {
        if existing.exists() {
            break;
        }
        let Some(parent) = existing.parent() else {
            return Err(format!("{} has no existing ancestor", path.display()));
        };
        match existing.components().next_back() {
            Some(Component::Normal(name)) => missing.push(name),
            _ => {
                return Err(format!(
                    "{} contains '.' or '..' in a missing component",
                    path.display()
                ));
            }
        }
        existing = parent;
    }
    let mut out = existing
        .canonicalize()
        .map_err(|e| format!("failed to resolve {}: {e}", existing.display()))?;
    for name in missing.into_iter().rev() {
        out.push(name);
    }
    Ok(out)
}

/// Placeholder geometry (a 2x4 brick: 80x24x40 LDU body with 8 top studs) used without a library.
fn placeholder_geometry(key: &str) -> PartGeometry {
    let default_bounds = (Vec3::new(-40.0, 0.0, -20.0), Vec3::new(40.0, 24.0, 20.0));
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
    let conn = infer_connectivity(PartId::new(key.to_owned()), &stud_refs, Some(default_bounds));
    (conn, default_bounds, true)
}

/// Reject part names that would corrupt the saved file: empty names, names with leading or
/// trailing whitespace (which do not survive a save and reopen), and names containing control
/// characters such as newlines (which would inject extra LDraw lines).
fn validate_part_name(part: &str) -> Result<(), String> {
    if part.trim().is_empty() {
        return Err("part name must not be empty".to_owned());
    }
    if part.chars().any(char::is_control) {
        return Err(format!("part name {part:?} contains control characters or newlines"));
    }
    if part.trim() != part {
        return Err(format!("part name {part:?} has leading or trailing whitespace"));
    }
    Ok(())
}

/// Reject NaN or infinite numeric tool input (JSON numbers beyond `f32` range parse as infinity).
fn ensure_finite(name: &str, values: &[f32]) -> Result<(), String> {
    if values.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(format!("{name} must be finite numbers, got {values:?}"))
    }
}

/// Trim the 4 LDU top stud protrusion from the collision body bounds when a part has top studs
/// at `y = 0`, so flush stacked bricks do not false-collide.
fn body_bounds_from_mesh(bounds: Option<(Vec3, Vec3)>, has_studs: bool) -> (Vec3, Vec3) {
    let (mut min, max) = bounds.unwrap_or((Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 24.0, 20.0)));
    if has_studs && min.y < 0.0 && min.y >= -4.5 && max.y > 0.0 {
        min.y = 0.0;
    }
    (min, max)
}

fn summarize_placement(p: &Placement) -> PlacementSummary {
    let pos = Vec3::from(p.transform.translation);
    PlacementSummary {
        id: p.id.raw(),
        part: p.part.as_str().to_owned(),
        color: p.color.0,
        position: [pos.x, pos.y, pos.z],
        transform: transform_to_ldraw(p.transform),
    }
}

/// Distinguishes temporary save files written by this process.
static SAVE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Write `bytes` to `target` by writing a temporary file in the same directory and renaming it
/// over `target`, so a reader (such as the app's file watcher) sees either the old or the new
/// file, never a half-written one.
fn write_atomically(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let dir = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("model");
    let n = SAVE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{n}.tmp", std::process::id()));

    let result = fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, target)
    });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
