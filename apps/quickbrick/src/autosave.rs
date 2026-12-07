//! Periodic autosave and crash/unsaved-session recovery in the OS user data directory.
//!
//! Writes an atomic `recovery.mpd` + `recovery.json` snapshot whenever the open model has
//! unsaved changes, and clears it on explicit Save or File -> New.

use quickbrick_core::Model;
use quickbrick_ldraw::save_model_mpd;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const RECOVERY_MPD: &str = "recovery.mpd";
const RECOVERY_META: &str = "recovery.json";

/// Metadata stored alongside `recovery.mpd`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutosaveMeta {
    /// Original file path if the recovered session was opened from disk, or `None` for untitled.
    pub source_path: Option<PathBuf>,
    pub placement_count: usize,
    pub saved_unix_secs: u64,
}

/// An unsaved session found on disk at startup.
#[derive(Debug, Clone)]
pub struct RecoverySnapshot {
    pub mpd_bytes: Vec<u8>,
    pub meta: AutosaveMeta,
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

/// Manages atomic autosave snapshots inside a single directory.
#[derive(Debug, Clone)]
pub struct AutosaveStore {
    dir: PathBuf,
}

impl AutosaveStore {
    pub fn default_user() -> Option<Self> {
        default_autosave_dir().map(Self::in_dir)
    }

    pub fn in_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Atomically persist `model` and optional `source_path` to the recovery slot.
    pub fn write(&self, model: &Model, source_path: Option<&Path>) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let model_name = source_path
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("untitled.mpd");
        let mpd_text = save_model_mpd(model, model_name);
        let saved_unix_secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let meta = AutosaveMeta {
            source_path: source_path.map(Path::to_path_buf),
            placement_count: model.len(),
            saved_unix_secs,
        };
        let meta_json = serde_json::to_string_pretty(&meta).map_err(io::Error::other)?;

        write_atomic(&self.dir.join(RECOVERY_MPD), mpd_text.as_bytes())?;
        write_atomic(&self.dir.join(RECOVERY_META), meta_json.as_bytes())?;
        Ok(())
    }

    /// Load a pending recovery snapshot if one exists on disk.
    pub fn load_recovery(&self) -> Option<RecoverySnapshot> {
        let mpd_bytes = fs::read(self.dir.join(RECOVERY_MPD)).ok()?;
        if mpd_bytes.is_empty() {
            return None;
        }
        let meta = fs::read_to_string(self.dir.join(RECOVERY_META))
            .ok()
            .and_then(|s| serde_json::from_str::<AutosaveMeta>(&s).ok())
            .unwrap_or_default();
        Some(RecoverySnapshot { mpd_bytes, meta })
    }

    /// Remove any pending recovery files (called after an explicit save or File -> New).
    pub fn clear(&self) {
        let _ = fs::remove_file(self.dir.join(RECOVERY_MPD));
        let _ = fs::remove_file(self.dir.join(RECOVERY_META));
    }
}

fn write_atomic(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = target.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use quickbrick_core::{Affine3A, ColorId, PartId, Vec3};

    #[test]
    fn autosave_round_trips_and_clears() {
        let dir = std::env::temp_dir().join(format!("quickbrick-autosave-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = AutosaveStore::in_dir(dir.clone());
        assert!(store.load_recovery().is_none());

        let mut model = Model::new();
        model.insert(
            PartId::new("3001.dat"),
            ColorId(4),
            Affine3A::from_translation(Vec3::new(20.0, 0.0, 0.0)),
        );
        store.write(&model, Some(Path::new("/tmp/ship.mpd"))).unwrap();

        let snap = store.load_recovery().expect("recovery snapshot should exist");
        assert_eq!(snap.meta.placement_count, 1);
        assert_eq!(snap.meta.source_path, Some(PathBuf::from("/tmp/ship.mpd")));
        assert!(String::from_utf8_lossy(&snap.mpd_bytes).contains("3001.dat"));

        store.clear();
        assert!(store.load_recovery().is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
