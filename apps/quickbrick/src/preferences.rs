//! Persistent per-user UI preferences stored as JSON alongside other QuickBrick user data
//! (`<data dir>/quickbrick/preferences.json`).

use quickbrick_ldraw::default_user_library_dir;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const PREFERENCES_FILE: &str = "preferences.json";

/// Maximum number of recently opened/saved model paths kept in `File -> Open Recent`.
pub const MAX_RECENT_FILES: usize = 10;

/// Persisted settings for the offline/photoreal Render Studio dialog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderPreferences {
    /// Preferred path-tracer backend (`"auto"`, `"gpu"`, `"igpu"`, or `"cpu"`).
    pub backend: String,
    /// Output resolution preset (`"800x600"`, `"1280x720"`, `"1920x1080"`, `"1080x1080"`, `"1080x1920"`).
    pub resolution: String,
    /// Final render sample count per pixel.
    pub samples: u32,
    /// Studio lighting rig (`"light"`, `"dark"`, `"warm"`, `"three_point"`, `"daylight"`).
    pub studio: String,
    /// Backdrop mode (`"cyclorama"`, `"solid"`, `"environment"`).
    pub background: String,
    /// Custom sRGB background / cyclorama colour.
    pub background_color: [u8; 3],
    /// Custom sRGB studio floor colour. `None` in settings saved before the floor had its own
    /// colour, when it used `background_color`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floor_color: Option<[u8; 3]>,
    /// Show the studio floor plane (when not in `Static Color` mode).
    pub show_floor: bool,
    /// Exposure compensation in stops (EV).
    pub exposure_ev: f32,
    /// Key light intensity multiplier.
    pub key_intensity: f32,
    /// Key light horizontal azimuth in degrees.
    pub key_azimuth_deg: f32,
    /// Key light vertical elevation in degrees.
    pub key_elevation_deg: f32,
    /// Key light angular softness radius.
    pub shadow_softness: f32,
    /// Artistic shadow darkness/contrast (`0.0` = pure physical, `1.0` = deep dark shadows).
    pub shadow_contrast: f32,
    /// Surrounding dome / HDRI environment multiplier.
    pub env_intensity: f32,
    /// Procedural brick micro-bevel & seam darkening strength (`0.0..=1.0`).
    pub brick_seams: f32,
    /// Optional path to an equirectangular environment map (`.hdr`, `.exr`, `.png`, `.jpg`).
    pub hdri_path: Option<PathBuf>,
    /// Horizontal HDRI rotation in degrees.
    pub hdri_rotation_deg: f32,
    /// Vertical HDRI horizon tilt in degrees (`-45..=45`). Positive values pull the upper sky and
    /// clouds downward into frame behind a downward-pitched camera.
    pub hdri_horizon_tilt_deg: f32,
    /// Visible HDRI background brightness multiplier (`0.1..=3.0`, default `1.0`), independent of
    /// `env_intensity` (ambient/indirect brick lighting).
    pub hdri_bg_brightness: f32,
    /// Optional path to a tiled studio floor albedo texture (`.png`, `.jpg`, `.exr`, `.hdr`).
    pub floor_texture_path: Option<PathBuf>,
    /// World-space tile size in LDU for the floor texture (`20..=2000`, default `240`).
    pub floor_tile_ldu: f32,
    /// Horizontal radius in LDU of the studio floor around the model center (`0.0` = infinite).
    pub floor_distance_ldu: f32,
    /// Auto-update low-res live preview while adjusting camera or lighting.
    pub live_preview: bool,
}

impl Default for RenderPreferences {
    fn default() -> Self {
        Self {
            backend: "auto".to_owned(),
            resolution: "1280x720".to_owned(),
            samples: 128,
            studio: "light".to_owned(),
            background: "cyclorama".to_owned(),
            background_color: [225, 228, 233],
            floor_color: None,
            show_floor: true,
            exposure_ev: 0.0,
            key_intensity: 1.0,
            key_azimuth_deg: 38.0,
            key_elevation_deg: 50.0,
            shadow_softness: 0.08,
            shadow_contrast: 0.0,
            env_intensity: 0.85,
            brick_seams: 0.45,
            hdri_path: None,
            hdri_rotation_deg: 0.0,
            hdri_horizon_tilt_deg: 0.0,
            hdri_bg_brightness: 1.0,
            floor_texture_path: None,
            floor_tile_ldu: 240.0,
            floor_distance_ldu: 0.0,
            live_preview: true,
        }
    }
}

/// User preferences persisted across QuickBrick launches.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserPreferences {
    /// Remember the "Limit colors to real world pieces" filter toggle in the colour picker.
    pub official_colors_only: bool,
    /// Additional user-imported custom part library ZIP archives or folders layered behind the
    /// official LDraw library.
    pub extra_libraries: Vec<PathBuf>,
    /// Most-recently-first list of opened or saved model paths for `File -> Open Recent`.
    pub recent_files: Vec<PathBuf>,
    /// Legacy top-level render backend field (migrated into `render.backend` when present).
    pub render_backend: String,
    /// Persisted Render Studio settings.
    pub render: RenderPreferences,
}

/// Insert `path` at the front of `recent`, deduplicating any earlier occurrence and capping
/// the list at [`MAX_RECENT_FILES`].
pub fn record_recent_file(recent: &mut Vec<PathBuf>, path: &Path) {
    recent.retain(|existing| existing != path);
    recent.insert(0, path.to_path_buf());
    recent.truncate(MAX_RECENT_FILES);
}

/// `path` in a form that still opens after a start from another working directory.
#[must_use]
pub fn resolve_recent_path(path: &Path) -> PathBuf {
    // `fs::canonicalize` gives `\\?\` paths on Windows, where `absolute` already removes `..`.
    let resolved = if cfg!(windows) {
        std::path::absolute(path)
    } else {
        fs::canonicalize(path).or_else(|_| std::path::absolute(path))
    };
    resolved.unwrap_or_else(|_| path.to_path_buf())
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
            recent_files: vec![PathBuf::from("/tmp/castle.qbk"), PathBuf::from("/tmp/tree.mpd")],
            render_backend: "gpu".to_owned(),
            render: RenderPreferences {
                backend: "gpu".to_owned(),
                studio: "three_point".to_owned(),
                background: "solid".to_owned(),
                background_color: [30, 41, 59],
                brick_seams: 0.7,
                hdri_path: Some(PathBuf::from("/tmp/studio.hdr")),
                ..RenderPreferences::default()
            },
        };
        save_preferences(&path, &prefs).unwrap();
        assert_eq!(load_preferences(&path), prefs);

        let cleared = UserPreferences::default();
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

    #[test]
    fn record_recent_file_deduplicates_moves_to_front_and_caps_length() {
        let mut recent = Vec::new();
        for i in 0..(MAX_RECENT_FILES + 3) {
            record_recent_file(&mut recent, Path::new(&format!("/models/m{i}.qbk")));
        }
        assert_eq!(recent.len(), MAX_RECENT_FILES);
        assert_eq!(
            recent[0],
            PathBuf::from(format!("/models/m{}.qbk", MAX_RECENT_FILES + 2))
        );

        // Re-opening an older entry moves it to the front without duplicating it.
        let target = PathBuf::from("/models/m5.qbk");
        record_recent_file(&mut recent, &target);
        assert_eq!(recent.len(), MAX_RECENT_FILES);
        assert_eq!(recent[0], target);
        assert_eq!(recent.iter().filter(|p| *p == &target).count(), 1);
    }
}
