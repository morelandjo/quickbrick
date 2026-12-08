//! Persistent per-user UI preferences stored as JSON alongside other QuickBrick user data
//! (`<data dir>/quickbrick/preferences.json`).

use quickbrick_ldraw::default_user_library_dir;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const PREFERENCES_FILE: &str = "preferences.json";

/// User preferences persisted across QuickBrick launches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserPreferences {
    /// Remember the "Limit colors to real world pieces" filter toggle in the colour picker.
    pub official_colors_only: bool,
    /// Additional user-imported custom part library ZIP archives or folders layered behind the
    /// official LDraw library.
    pub extra_libraries: Vec<PathBuf>,
    /// Preferred offline path-tracer backend (`"auto"`, `"gpu"`, `"igpu"`, or `"cpu"`).
    pub render_backend: String,
}

/// Default location of the preferences file (`<data dir>/quickbrick/preferences.json`).
#[must_use]
pub fn default_preferences_path() -> Option<PathBuf> {
    let library_dir = default_user_library_dir()?;
    Some(library_dir.parent()?.join(PREFERENCES_FILE))
}

/// Load preferences from `path`, falling back to defaults if the file is missing, unreadable, or
/// malformed.
#[must_use]
pub fn load_preferences(path: &Path) -> UserPreferences {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Save `prefs` to `path`, creating parent directories if needed and writing via a temporary file
/// so a crash mid-write cannot leave a truncated file behind.
pub fn save_preferences(path: &Path, prefs: &UserPreferences) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(prefs).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, format!("{json}\n"))?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_prefs_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("quickbrick-prefs-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join(PREFERENCES_FILE)
    }

    #[test]
    fn missing_and_malformed_files_fall_back_to_defaults() {
        let path = temp_prefs_path("missing");
        assert_eq!(load_preferences(&path), UserPreferences::default());

        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{not valid json").unwrap();
        assert_eq!(load_preferences(&path), UserPreferences::default());

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn round_trip_save_and_load() {
        let path = temp_prefs_path("roundtrip");
        let prefs = UserPreferences {
            official_colors_only: true,
            extra_libraries: vec![PathBuf::from("/tmp/custom-pack.zip")],
            render_backend: "gpu".to_owned(),
        };
        save_preferences(&path, &prefs).unwrap();
        assert_eq!(load_preferences(&path), prefs);

        let cleared = UserPreferences {
            official_colors_only: false,
            extra_libraries: Vec::new(),
            render_backend: String::new(),
        };
        save_preferences(&path, &cleared).unwrap();
        assert_eq!(load_preferences(&path), cleared);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn partial_or_future_json_loads_cleanly() {
        let path = temp_prefs_path("compat");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"future_setting": 42}"#).unwrap();
        assert_eq!(load_preferences(&path), UserPreferences::default());

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
