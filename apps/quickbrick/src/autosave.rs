//! Periodic autosave and crash/unsaved-session recovery in the OS user data directory.
//!
//! Each running instance owns one recovery slot, `recovery-<session>.mpd` + `recovery-<session>.json`,
//! where `<session>` is `<pid>-<start millis>`. The instance holds an exclusive OS file lock on
//! `recovery-<session>.lock` for its whole lifetime. The OS releases that lock when the process
//! exits for any reason (including a crash or kill), so at startup a slot whose lock can be taken
//! belongs to a dead process and is offered for recovery; a slot whose lock is held belongs to a
//! live instance and is left alone. Pids are only used to make names unique, never to judge
//! liveness, so pid reuse cannot make a dead slot look alive or a live one look dead.

use quickbrick_core::Model;
use quickbrick_ldraw::{CustomParts, save_model_mpd_with_custom_parts};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SLOT_PREFIX: &str = "recovery-";

/// Metadata stored alongside a slot's `.mpd`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutosaveMeta {
    /// Original file path if the recovered session was opened from disk, or `None` for untitled.
    pub source_path: Option<PathBuf>,
    pub placement_count: usize,
    pub saved_unix_secs: u64,
}

/// File paths of one recovery slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotPaths {
    pub mpd: PathBuf,
    pub meta: PathBuf,
    pub lock: PathBuf,
}

/// Paths of the slot named `session` inside `dir`.
pub fn slot_paths(dir: &Path, session: &str) -> SlotPaths {
    SlotPaths {
        mpd: dir.join(format!("{SLOT_PREFIX}{session}.mpd")),
        meta: dir.join(format!("{SLOT_PREFIX}{session}.json")),
        lock: dir.join(format!("{SLOT_PREFIX}{session}.lock")),
    }
}

/// Session id from a slot file name (`recovery-<session>.mpd` or `.lock`), or `None` if the name
/// is not a slot file. Only plain `[A-Za-z0-9-]` ids are accepted.
pub fn parse_slot_session(file_name: &str) -> Option<&str> {
    let rest = file_name.strip_prefix(SLOT_PREFIX)?;
    let id = rest.strip_suffix(".mpd").or_else(|| rest.strip_suffix(".lock"))?;
    let valid = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid.then_some(id)
}

/// Session ids of other sessions' slots in `file_names` (deduplicated, sorted), excluding `own`.
/// Whether each one's owner is still alive is decided separately by its lock.
pub fn candidate_sessions<'a>(own: &str, file_names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut ids: Vec<String> = file_names
        .into_iter()
        .filter_map(parse_slot_session)
        .filter(|id| *id != own)
        .map(str::to_owned)
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Session id for this process: unique per process and per start.
pub fn new_session_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("{}-{millis}", std::process::id())
}

/// Try to take the exclusive lock on `lock_path` (creating the file if needed). `Ok(Some(file))`
/// means the lock is ours (no live process owns it); `Ok(None)` means a live process holds it.
fn try_take_lock(lock_path: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(err)) => Err(err),
    }
}

/// An unsaved session left behind by a process that is no longer running. Holding this value
/// keeps that slot locked so a second instance started meanwhile cannot offer it too.
#[derive(Debug)]
pub struct RecoverySnapshot {
    pub mpd_bytes: Vec<u8>,
    pub meta: AutosaveMeta,
    paths: SlotPaths,
    _lock: File,
}

impl RecoverySnapshot {
    /// `true` if this snapshot lives in `store`'s own slot (writing there would overwrite it).
    pub fn occupies(&self, store: &AutosaveStore) -> bool {
        self.paths == store.paths
    }

    /// Delete this orphaned slot from disk (after it was recovered into a live session or the user
    /// discarded it).
    pub fn remove(self) {
        let _ = fs::remove_file(&self.paths.mpd);
        let _ = fs::remove_file(&self.paths.meta);
        let lock = self.paths.lock.clone();
        drop(self);
        let _ = fs::remove_file(lock);
    }
}

/// Default per-user autosave directory:
/// - Linux/Unix: `$XDG_DATA_HOME/quickbrick/autosave` or `$HOME/.local/share/quickbrick/autosave`
/// - macOS: `$HOME/Library/Application Support/quickbrick/autosave`
/// - Windows: `%LOCALAPPDATA%\quickbrick\autosave`
pub fn default_autosave_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(home).join("Library/Application Support/quickbrick/autosave"));
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(local).join("quickbrick").join("autosave"));
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Some(
                PathBuf::from(profile)
                    .join("AppData")
                    .join("Local")
                    .join("quickbrick")
                    .join("autosave"),
            );
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("quickbrick/autosave"));
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(home).join(".local/share/quickbrick/autosave"));
        }
    }
    None
}

/// This session's recovery slot, locked for the lifetime of the value.
#[derive(Debug)]
pub struct AutosaveStore {
    dir: PathBuf,
    session: String,
    paths: SlotPaths,
    _lock: File,
}

impl AutosaveStore {
    /// This process's slot in the default user directory, or `None` if it cannot be locked (then
    /// autosave is off rather than unprotected against other instances).
    pub fn default_user() -> Option<Self> {
        default_autosave_dir().and_then(|dir| Self::open(dir, &new_session_id()).ok())
    }

    /// Create and lock the slot `session` in `dir`. Fails if the directory cannot be created or
    /// another live process already holds that slot.
    pub fn open(dir: PathBuf, session: &str) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let paths = slot_paths(&dir, session);
        let lock = try_take_lock(&paths.lock)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "autosave slot is in use"))?;
        Ok(Self {
            dir,
            session: session.to_owned(),
            paths,
            _lock: lock,
        })
    }

    /// Atomically persist `model` and optional `source_path` to this session's slot.
    ///
    /// Custom parts that `model` places (and their nested sub-files) are embedded from
    /// `custom_parts` as `0 FILE` blocks, so recovering the slot restores their geometry.
    pub fn write(&self, model: &Model, custom_parts: &CustomParts, source_path: Option<&Path>) -> io::Result<()> {
        self.write_with_render_state(model, custom_parts, source_path, None)
    }

    /// Same as [`Self::write`], optionally embedding a `0 !QUICKBRICK RENDER` header so crash
    /// recovery also restores the Render Camera pose and lighting settings.
    pub fn write_with_render_state(
        &self,
        model: &Model,
        custom_parts: &CustomParts,
        source_path: Option<&Path>,
        render_state: Option<&crate::render_dialog::ModelRenderState>,
    ) -> io::Result<()> {
        let model_name = source_path
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("untitled.mpd");
        let mut mpd_text =
            save_model_mpd_with_custom_parts(model, model_name, custom_parts).map_err(io::Error::other)?;
        if let Some(state) = render_state {
            mpd_text = crate::render_dialog::inject_render_meta(&mpd_text, state);
        }
        let saved_unix_secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let meta = AutosaveMeta {
            source_path: source_path.map(Path::to_path_buf),
            placement_count: model.len(),
            saved_unix_secs,
        };
        let meta_json = serde_json::to_string_pretty(&meta).map_err(io::Error::other)?;

        write_atomic(&self.paths.mpd, mpd_text.as_bytes())?;
        write_atomic(&self.paths.meta, meta_json.as_bytes())?;
        Ok(())
    }

    /// Unsaved sessions left by processes that are no longer running, newest first. Each
    /// returned snapshot keeps its slot locked until it is dropped or removed. Lock files of dead
    /// sessions with nothing to recover are cleaned up.
    pub fn find_orphans(&self) -> Vec<RecoverySnapshot> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        let mut found = Vec::new();
        for session in candidate_sessions(&self.session, names.iter().map(String::as_str)) {
            let paths = slot_paths(&self.dir, &session);
            let Ok(Some(lock)) = try_take_lock(&paths.lock) else {
                continue; // Owner alive (or lock unreadable): never touch it.
            };
            match fs::read(&paths.mpd) {
                Ok(mpd_bytes) if !mpd_bytes.is_empty() => {
                    let meta = fs::read_to_string(&paths.meta)
                        .ok()
                        .and_then(|s| serde_json::from_str::<AutosaveMeta>(&s).ok())
                        .unwrap_or_default();
                    found.push(RecoverySnapshot {
                        mpd_bytes,
                        meta,
                        paths,
                        _lock: lock,
                    });
                }
                _ => {
                    // A dead session with nothing to recover: drop its leftovers.
                    let _ = fs::remove_file(&paths.mpd);
                    let _ = fs::remove_file(&paths.meta);
                    drop(lock);
                    let _ = fs::remove_file(&paths.lock);
                }
            }
        }
        found.sort_by_key(|snap| std::cmp::Reverse(snap.meta.saved_unix_secs));
        found
    }

    /// Remove this session's recovery copy (after an explicit save or a "Don't Save" choice).
    /// Never touches other sessions' slots.
    pub fn clear(&self) {
        let _ = fs::remove_file(&self.paths.mpd);
        let _ = fs::remove_file(&self.paths.meta);
    }

    /// End the session cleanly: remove the recovery copy, release the lock and delete the lock file.
    pub fn close_clean(self) {
        self.clear();
        let lock = self.paths.lock.clone();
        drop(self);
        let _ = fs::remove_file(lock);
    }
}

/// What the periodic autosave should do this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutosaveDecision {
    /// Nothing to write (clean, empty, or already written); no wake-up needed.
    Idle,
    /// Write the snapshot now.
    WriteNow,
    /// Something is unsaved; check again after this long.
    WaitFor(Duration),
}

/// Inputs to [`decide_autosave`].
#[derive(Debug, Clone, Copy)]
pub struct AutosaveInputs {
    pub dirty: bool,
    pub model_empty: bool,
    /// Edit generation of the current model.
    pub generation: u64,
    /// Generation last written to this session's slot, if any.
    pub written_generation: Option<u64>,
    /// Time since the last autosave write (or since startup).
    pub since_last_write: Duration,
    pub interval: Duration,
    /// `true` if the write would land on a recovery copy the user has not yet recovered or
    /// discarded. Slots are per session so this should never happen; it is a guard.
    pub target_is_unresolved_recovery: bool,
}

/// Pure autosave policy: write only unsaved, non-empty, changed models, at most once per
/// interval, and never over an unresolved recovery copy.
pub fn decide_autosave(inputs: AutosaveInputs) -> AutosaveDecision {
    let changed = inputs.written_generation != Some(inputs.generation);
    if !inputs.dirty || inputs.model_empty || !changed || inputs.target_is_unresolved_recovery {
        return AutosaveDecision::Idle;
    }
    match inputs.interval.checked_sub(inputs.since_last_write) {
        Some(remaining) if !remaining.is_zero() => AutosaveDecision::WaitFor(remaining),
        _ => AutosaveDecision::WriteNow,
    }
}

/// Temp file name next to `target`, unique per target, per process and per call.
fn temp_path_for(target: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = target.file_name().and_then(|s| s.to_str()).unwrap_or("autosave");
    target.with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()))
}

/// Write `bytes` to a unique temp file in `target`'s directory, fsync it, then rename it over
/// `target`, so a crash or full disk never leaves `target` truncated. An existing `target`'s
/// permissions are carried over to the new file. Used for autosaves and all user saves.
pub(crate) fn write_atomic(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = temp_path_for(target);
    let result = (|| {
        let mut file = File::create(&tmp)?;
        file.write_all(bytes)?;
        if let Ok(meta) = fs::metadata(target) {
            file.set_permissions(meta.permissions())?;
        }
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use quickbrick_core::{Affine3A, ColorId, PartId, Vec3};

    fn test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("quickbrick-autosave-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn one_brick() -> Model {
        let mut model = Model::new();
        model
            .insert(
                PartId::new("3001.dat"),
                ColorId(4),
                Affine3A::from_translation(Vec3::new(20.0, 0.0, 0.0)),
            )
            .unwrap();
        model
    }

    #[test]
    fn autosave_rejects_non_finite_transform_and_writes_nothing() {
        let dir = test_dir("nan");
        let store = AutosaveStore::open(dir.clone(), "nan").unwrap();
        let mut model = one_brick();
        model
            .insert(
                PartId::new("3001.dat"),
                ColorId(4),
                Affine3A::from_translation(Vec3::new(f32::NAN, 0.0, 0.0)),
            )
            .unwrap();
        assert!(store.write(&model, &CustomParts::new(), None).is_err());
        assert!(!dir.join("recovery-nan.mpd").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn slot_names_round_trip_and_reject_foreign_files() {
        let paths = slot_paths(Path::new("/d"), "123-456");
        assert_eq!(paths.mpd, PathBuf::from("/d/recovery-123-456.mpd"));
        assert_eq!(paths.meta, PathBuf::from("/d/recovery-123-456.json"));
        assert_eq!(paths.lock, PathBuf::from("/d/recovery-123-456.lock"));
        assert_eq!(parse_slot_session("recovery-123-456.mpd"), Some("123-456"));
        assert_eq!(parse_slot_session("recovery-123-456.lock"), Some("123-456"));
        assert_eq!(parse_slot_session("recovery-123-456.json"), None);
        assert_eq!(parse_slot_session("recovery.mpd"), None);
        assert_eq!(parse_slot_session("recovery-.mpd"), None);
        assert_eq!(parse_slot_session("recovery-../x.mpd"), None);
        assert_eq!(parse_slot_session(".recovery-1.mpd.9.0.tmp"), None);
    }

    #[test]
    fn candidates_exclude_own_session_and_deduplicate() {
        let names = [
            "recovery-1-1.mpd",
            "recovery-1-1.lock",
            "recovery-1-1.json",
            "recovery-2-2.lock",
            "recovery-me.mpd",
            "recovery-me.lock",
            "notes.txt",
        ];
        assert_eq!(
            candidate_sessions("me", names),
            vec!["1-1".to_owned(), "2-2".to_owned()]
        );
    }

    #[test]
    fn session_ids_are_unique_per_process_and_valid_slot_names() {
        let id = new_session_id();
        assert!(id.starts_with(&format!("{}-", std::process::id())));
        let file = format!("recovery-{id}.mpd");
        assert_eq!(parse_slot_session(&file), Some(id.as_str()));
    }

    #[test]
    fn live_sessions_are_never_offered_and_dead_ones_are() {
        let dir = test_dir("liveness");
        let alive = AutosaveStore::open(dir.clone(), "alive").unwrap();
        alive.write(&one_brick(), &CustomParts::new(), None).unwrap();
        let dead = AutosaveStore::open(dir.clone(), "dead").unwrap();
        dead.write(&one_brick(), &CustomParts::new(), Some(Path::new("/tmp/ship.mpd")))
            .unwrap();
        drop(dead); // Lock released as if the process had crashed; files stay.

        // The same slot cannot be opened twice while held.
        assert!(AutosaveStore::open(dir.clone(), "alive").is_err());

        let me = AutosaveStore::open(dir.clone(), "me").unwrap();
        me.write(&one_brick(), &CustomParts::new(), None).unwrap();
        let orphans = me.find_orphans();
        assert_eq!(orphans.len(), 1, "only the dead session is recoverable");
        assert_eq!(orphans[0].meta.source_path, Some(PathBuf::from("/tmp/ship.mpd")));
        assert_eq!(orphans[0].meta.placement_count, 1);

        // While this session holds the orphan, another instance does not see it.
        let other = AutosaveStore::open(dir.clone(), "other").unwrap();
        assert!(other.find_orphans().is_empty());

        // Removing it deletes only that slot.
        for snap in orphans {
            snap.remove();
        }
        assert!(!slot_paths(&dir, "dead").mpd.exists());
        assert!(slot_paths(&dir, "alive").mpd.exists());
        assert!(slot_paths(&dir, "me").mpd.exists());

        // Clearing our own slot leaves other sessions alone.
        me.clear();
        assert!(!slot_paths(&dir, "me").mpd.exists());
        assert!(slot_paths(&dir, "alive").mpd.exists());

        // A clean close leaves nothing to recover.
        alive.close_clean();
        assert!(other.find_orphans().is_empty());
        assert!(!slot_paths(&dir, "alive").lock.exists());

        drop((me, other));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dead_lock_without_snapshot_is_cleaned_up() {
        let dir = test_dir("stale-lock");
        let stale = AutosaveStore::open(dir.clone(), "stale").unwrap();
        drop(stale);
        assert!(slot_paths(&dir, "stale").lock.exists());
        let me = AutosaveStore::open(dir.clone(), "me").unwrap();
        assert!(me.find_orphans().is_empty());
        assert!(!slot_paths(&dir, "stale").lock.exists());
        drop(me);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_writes_use_unique_temp_names_and_leave_no_temp_files() {
        let a = temp_path_for(Path::new("/d/recovery-1.mpd"));
        let b = temp_path_for(Path::new("/d/recovery-1.mpd"));
        let c = temp_path_for(Path::new("/d/recovery-1.json"));
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert!(a.to_string_lossy().contains(&std::process::id().to_string()));

        let dir = test_dir("atomic");
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("out.mpd");
        write_atomic(&target, b"one").unwrap();
        write_atomic(&target, b"two").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"two");
        let leftovers = fs::read_dir(&dir).unwrap().count();
        assert_eq!(leftovers, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    fn inputs() -> AutosaveInputs {
        AutosaveInputs {
            dirty: true,
            model_empty: false,
            generation: 3,
            written_generation: None,
            since_last_write: Duration::from_secs(20),
            interval: Duration::from_secs(15),
            target_is_unresolved_recovery: false,
        }
    }

    #[test]
    fn autosave_writes_only_changed_unsaved_models_after_the_interval() {
        assert_eq!(decide_autosave(inputs()), AutosaveDecision::WriteNow);
        assert_eq!(
            decide_autosave(AutosaveInputs {
                since_last_write: Duration::from_secs(5),
                ..inputs()
            }),
            AutosaveDecision::WaitFor(Duration::from_secs(10))
        );
        // Unchanged since the last write: skip, and no wake-up needed.
        assert_eq!(
            decide_autosave(AutosaveInputs {
                written_generation: Some(3),
                ..inputs()
            }),
            AutosaveDecision::Idle
        );
        assert_eq!(
            decide_autosave(AutosaveInputs {
                written_generation: Some(2),
                ..inputs()
            }),
            AutosaveDecision::WriteNow
        );
        assert_eq!(
            decide_autosave(AutosaveInputs {
                dirty: false,
                ..inputs()
            }),
            AutosaveDecision::Idle
        );
        assert_eq!(
            decide_autosave(AutosaveInputs {
                model_empty: true,
                ..inputs()
            }),
            AutosaveDecision::Idle
        );
    }

    #[test]
    fn autosave_never_writes_over_an_unresolved_recovery_copy() {
        assert_eq!(
            decide_autosave(AutosaveInputs {
                target_is_unresolved_recovery: true,
                ..inputs()
            }),
            AutosaveDecision::Idle
        );
    }

    #[test]
    fn autosave_round_trips_and_clears() {
        let dir = test_dir("roundtrip");
        let store = AutosaveStore::open(dir.clone(), "writer").unwrap();
        store
            .write(&one_brick(), &CustomParts::new(), Some(Path::new("/tmp/ship.mpd")))
            .unwrap();
        drop(store);

        let reader = AutosaveStore::open(dir.clone(), "reader").unwrap();
        let snap = reader.find_orphans().pop().expect("recovery snapshot should exist");
        assert_eq!(snap.meta.placement_count, 1);
        assert_eq!(snap.meta.source_path, Some(PathBuf::from("/tmp/ship.mpd")));
        assert!(String::from_utf8_lossy(&snap.mpd_bytes).contains("3001.dat"));
        snap.remove();
        assert!(reader.find_orphans().is_empty());

        drop(reader);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn autosave_round_trips_custom_part_geometry() {
        use quickbrick_ldraw::{open_any_model_with_custom_parts, parse_str};

        let dir = test_dir("custom");
        let mut model = one_brick();
        model
            .insert(PartId::new("bl_5850.dat"), ColorId(1), Affine3A::IDENTITY)
            .unwrap();
        let mut custom = CustomParts::new();
        custom.insert(
            "bl_5850.dat".to_owned(),
            parse_str(
                "0 FILE bl_5850.dat\n3 16 0 0 0 1 0 0 0 0 1\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 s/bl_5850s01.dat\n",
                None,
            )
            .unwrap(),
        );
        custom.insert(
            "s/bl_5850s01.dat".to_owned(),
            parse_str("0 FILE s/bl_5850s01.dat\n3 16 0 0 0 2 0 0 0 0 2\n", None).unwrap(),
        );

        let store = AutosaveStore::open(dir.clone(), "writer").unwrap();
        store.write(&model, &custom, Some(Path::new("/tmp/ship.mpd"))).unwrap();
        drop(store);

        let reader = AutosaveStore::open(dir.clone(), "reader").unwrap();
        let snap = reader.find_orphans().pop().expect("recovery snapshot should exist");
        // Recovery opens the slot like any other file; nothing here is in a library.
        let (recovered, _, parts) =
            open_any_model_with_custom_parts(&snap.mpd_bytes, Some("ship.mpd"), |_| false).unwrap();
        assert_eq!(recovered.len(), 2);
        assert!(recovered.placements().iter().any(|p| p.part.as_str() == "bl_5850.dat"));
        assert!(parts.contains_key("bl_5850.dat"));
        assert!(
            parts.contains_key("s/bl_5850s01.dat"),
            "nested custom sub-file survives recovery"
        );
        snap.remove();

        drop(reader);
        let _ = fs::remove_dir_all(&dir);
    }
}
