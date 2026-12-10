//! Blender-style Render Studio mode: 3D Render Camera frustum, left Scene panel, docked right
//! Render Studio panel (lighting rigs, HDRI, brick micro-bevels, background modes, interactive
//! light dome), and viewport camera passepartout + live preview overlay (M11).

use crate::preferences::RenderPreferences;
use crate::video_render::{VideoFrameSink, VideoOutputFormat, ffmpeg_available, format_eta, pick_video_destination};
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Vec2};
use quickbrick_connect::Ray;
use quickbrick_core::Vec3;
use quickbrick_render::{
    BackgroundMode, Camera, EdgeVertex, MAX_PT_POINT_LIGHTS, Projection, PtAnimatedScene, PtConfig, PtEnvMap,
    PtFloorTexture, PtLighting, PtPointLight, PtScene, PtSession, RenderBackend, StudioPreset, VideoAnimationConfig,
    VideoBuildAnimation, VideoBuildOrder, encode_png,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Prefix of the LDraw-compliant meta comment embedded in `.mpd` files to persist
/// QuickBrick's Render Camera pose and Render Studio lighting/environment settings.
pub const QUICKBRICK_RENDER_META_PREFIX: &str = "0 !QUICKBRICK RENDER ";

fn default_render_state_version() -> u32 {
    1
}

fn default_fov_y_radians() -> f32 {
    45.0_f32.to_radians()
}

fn default_ortho_half_height() -> f32 {
    120.0
}

fn default_near() -> f32 {
    1.0
}

fn default_far() -> f32 {
    20_000.0
}

/// Serializable snapshot of a [`Camera`] pose saved inside a model's `.mpd` header.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SavedCamera {
    pub target: [f32; 3],
    pub distance: f32,
    pub yaw: f32,
    pub pitch: f32,
    #[serde(default)]
    pub ortho: bool,
    #[serde(default = "default_fov_y_radians")]
    pub fov_y_radians: f32,
    #[serde(default = "default_ortho_half_height")]
    pub ortho_half_height: f32,
    #[serde(default = "default_near")]
    pub near: f32,
    #[serde(default = "default_far")]
    pub far: f32,
}

impl From<Camera> for SavedCamera {
    fn from(cam: Camera) -> Self {
        let (ortho, fov_y_radians, ortho_half_height) = match cam.projection {
            Projection::Perspective { fov_y_radians } => (false, fov_y_radians, default_ortho_half_height()),
            Projection::Orthographic { half_height } => (true, default_fov_y_radians(), half_height),
        };
        Self {
            target: cam.target.to_array(),
            distance: cam.distance,
            yaw: cam.yaw,
            pitch: cam.pitch,
            ortho,
            fov_y_radians,
            ortho_half_height,
            near: cam.near,
            far: cam.far,
        }
    }
}

impl From<SavedCamera> for Camera {
    fn from(saved: SavedCamera) -> Self {
        let projection = if saved.ortho {
            Projection::Orthographic {
                half_height: saved.ortho_half_height.clamp(1.0, 50_000.0),
            }
        } else {
            Projection::Perspective {
                fov_y_radians: saved.fov_y_radians.clamp(5.0_f32.to_radians(), 150.0_f32.to_radians()),
            }
        };
        Self {
            target: Vec3::from_array(saved.target),
            distance: saved.distance.clamp(1.0, 100_000.0),
            yaw: saved.yaw,
            pitch: saved.pitch.clamp(-1.56, 1.56),
            projection,
            near: saved.near.clamp(0.01, 1000.0),
            far: saved.far.clamp(100.0, 200_000.0),
        }
    }
}

/// User-placed local point light (torch, window glow, lantern) saved inside `.mpd` metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScenePointLight {
    pub name: String,
    pub position: [f32; 3],
    pub color: [u8; 3],
    pub intensity: f32,
    pub radius: f32,
}

impl ScenePointLight {
    #[must_use]
    pub fn to_pt_light(&self) -> PtPointLight {
        PtPointLight {
            position: self.position,
            color: self.color,
            intensity: self.intensity.max(0.0),
            radius: self.radius.clamp(0.5, 100.0),
        }
    }
}

/// Per-model render studio state embedded as `0 !QUICKBRICK RENDER <json>` in `.mpd` files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRenderState {
    #[serde(default = "default_render_state_version")]
    pub version: u32,
    pub camera: SavedCamera,
    #[serde(default)]
    pub settings: RenderPreferences,
    #[serde(default)]
    pub point_lights: Vec<ScenePointLight>,
}

/// True when `line` (already trimmed) is an LDraw `0 FILE <name>` header. Byte-safe for
/// multi-byte UTF-8 comment lines.
fn is_file_header_line(line: &str) -> bool {
    line.strip_prefix("0 ")
        .map(str::trim_start)
        .and_then(|rest| rest.as_bytes().get(..5))
        .is_some_and(|head| head.eq_ignore_ascii_case(b"FILE "))
}

/// True when `line` (already trimmed) belongs to an LDraw file header block after the title:
/// `0 Name:`, `0 Author:`, `0 BFC ...` or an official `0 !META` line (other than our own).
fn is_header_meta_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("0 ").map(str::trim_start) else {
        return false;
    };
    if line.starts_with(QUICKBRICK_RENDER_META_PREFIX) {
        return false;
    }
    let starts_ci = |prefix: &str| {
        rest.as_bytes()
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
    };
    starts_ci("Name:") || starts_ci("Author:") || starts_ci("BFC") || rest.starts_with('!')
}

/// Insert a `0 !QUICKBRICK RENDER <json>` meta comment into `mpd_text` after the main model's
/// header block: the optional first `0 FILE ...` line, the title line, then any `0 Name:`,
/// `0 Author:`, `0 BFC` and `0 !META` lines. The title therefore stays the first line after
/// `0 FILE`, as LDraw readers expect.
#[must_use]
pub fn inject_render_meta(mpd_text: &str, state: &ModelRenderState) -> String {
    let Ok(json) = serde_json::to_string(state) else {
        return mpd_text.to_owned();
    };
    let meta_line = format!("{QUICKBRICK_RENDER_META_PREFIX}{json}");
    let line_ending = if mpd_text.contains("\r\n") { "\r\n" } else { "\n" };

    // Byte offset just past each line (including its '\n'), walking the header block.
    let mut offset = 0usize;
    let next_line = |offset: usize| -> Option<(&str, usize)> {
        if offset >= mpd_text.len() {
            return None;
        }
        let rest = &mpd_text[offset..];
        let end = rest.find('\n').map_or(rest.len(), |i| i + 1);
        Some((rest[..end].trim(), offset + end))
    };
    if let Some((line, after)) = next_line(offset)
        && is_file_header_line(line)
    {
        offset = after;
    }
    // Title: a plain `0 ` comment that is not itself a header meta or a new FILE.
    if let Some((line, after)) = next_line(offset)
        && line.starts_with("0 ")
        && !is_file_header_line(line)
        && !is_header_meta_line(line)
        && !line.starts_with(QUICKBRICK_RENDER_META_PREFIX)
    {
        offset = after;
    }
    while let Some((line, after)) = next_line(offset) {
        if !is_header_meta_line(line) {
            break;
        }
        offset = after;
    }

    let mut out = String::with_capacity(mpd_text.len() + meta_line.len() + 2);
    out.push_str(&mpd_text[..offset]);
    if offset > 0 && !out.ends_with('\n') {
        out.push_str(line_ending);
    }
    out.push_str(&meta_line);
    out.push_str(line_ending);
    out.push_str(&mpd_text[offset..]);
    out
}

/// Extract a `0 !QUICKBRICK RENDER <json>` meta comment from the main model section of an
/// LDraw `.mpd`/`.ldr` file, if present.
#[must_use]
pub fn extract_render_meta(bytes: &[u8]) -> Option<ModelRenderState> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut seen_first_file = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("0 ") {
            let rest = rest.trim_start();
            if is_file_header_line(line) {
                if seen_first_file {
                    break;
                }
                seen_first_file = true;
                continue;
            }
            if rest.eq_ignore_ascii_case("NOFILE") {
                break;
            }
        }
        if let Some(json) = line.strip_prefix(QUICKBRICK_RENDER_META_PREFIX)
            && let Ok(state) = serde_json::from_str::<ModelRenderState>(json.trim())
        {
            return Some(state);
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionPreset {
    Preview800,
    Hd720,
    FullHd1080,
    Square1080,
    Portrait1080,
}

impl ResolutionPreset {
    const ALL: [Self; 5] = [
        Self::Preview800,
        Self::Hd720,
        Self::FullHd1080,
        Self::Square1080,
        Self::Portrait1080,
    ];

    pub const fn dims(self) -> (u32, u32) {
        match self {
            Self::Preview800 => (800, 600),
            Self::Hd720 => (1280, 720),
            Self::FullHd1080 => (1920, 1080),
            Self::Square1080 => (1080, 1080),
            Self::Portrait1080 => (1080, 1920),
        }
    }

    /// Low-resolution preview dimensions preserving the exact aspect ratio (~480 px on the long edge).
    pub const fn preview_dims(self) -> (u32, u32) {
        match self {
            Self::Preview800 => (480, 360),
            Self::Hd720 | Self::FullHd1080 => (480, 270),
            Self::Square1080 => (384, 384),
            Self::Portrait1080 => (270, 480),
        }
    }

    pub const fn aspect(self) -> f32 {
        let (w, h) = self.dims();
        (w as f32) / (h as f32)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Preview800 => "800 × 600 (4:3)",
            Self::Hd720 => "1280 × 720 (16:9 HD)",
            Self::FullHd1080 => "1920 × 1080 (16:9 Full HD)",
            Self::Square1080 => "1080 × 1080 (1:1 Square)",
            Self::Portrait1080 => "1080 × 1920 (9:16 Portrait)",
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preview800 => "800x600",
            Self::Hd720 => "1280x720",
            Self::FullHd1080 => "1920x1080",
            Self::Square1080 => "1080x1080",
            Self::Portrait1080 => "1080x1920",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "800x600" => Self::Preview800,
            "1920x1080" => Self::FullHd1080,
            "1080x1080" => Self::Square1080,
            "1080x1920" => Self::Portrait1080,
            _ => Self::Hd720,
        }
    }
}

/// Which Render Scene object is currently selected in Render mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenderSelection {
    #[default]
    None,
    Camera,
    KeyLight,
    PointLight(usize),
}

/// Actions emitted by the left Render Scene panel.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderLeftAction {
    pub move_view_to_camera: bool,
    pub move_camera_to_view: bool,
    pub started_camera_drag: bool,
    pub selection_changed: bool,
    pub lights_changed: bool,
}

/// Actions emitted by the right Render Studio panel.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderPanelAction {
    pub start_preview: bool,
    pub start_final_render: bool,
    pub start_video_render: bool,
    pub prefs_changed: bool,
    pub lights_changed: bool,
}

enum RenderMsg {
    Prepared {
        scene: Arc<PtScene>,
        floor_y: f32,
        scene_key: u64,
        bvh_ms: f64,
    },
    Frame {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        samples_done: u32,
        samples_target: u32,
        backend_label: String,
        fallback_notice: Option<String>,
        bvh_ms: f64,
        elapsed: Duration,
        is_preview: bool,
    },
    Done {
        samples_done: u32,
        samples_target: u32,
        backend_label: String,
        fallback_notice: Option<String>,
        bvh_ms: f64,
        elapsed: Duration,
        cancelled: bool,
        is_preview: bool,
    },
    VideoFrame {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        frame_done: u32,
        frames_total: u32,
        backend_label: String,
        fallback_notice: Option<String>,
        elapsed: Duration,
    },
    VideoDone {
        message: String,
        frames_done: u32,
        frames_total: u32,
        elapsed: Duration,
        cancelled: bool,
    },
    Error(String),
}

impl RenderMsg {
    const fn is_frame(&self) -> bool {
        matches!(self, Self::Frame { .. } | Self::VideoFrame { .. })
    }

    /// True for the last message of a render.
    const fn is_final(&self) -> bool {
        matches!(self, Self::Done { .. } | Self::VideoDone { .. } | Self::Error(_))
    }
}

/// Connect a render worker to the dialog. The dialog only drains messages while the Render panel
/// is drawn (not in Build mode or minimised), and a frame is megabytes, so only the newest frame
/// is kept. All other messages are queued and always arrive.
fn render_channel() -> (RenderSender, RenderReceiver) {
    let (tx, rx) = mpsc::channel();
    let latest_frame = Arc::new(Mutex::new(None));
    (
        RenderSender {
            tx,
            latest_frame: Arc::clone(&latest_frame),
        },
        RenderReceiver { rx, latest_frame },
    )
}

struct RenderSender {
    tx: mpsc::Sender<RenderMsg>,
    latest_frame: Arc<Mutex<Option<RenderMsg>>>,
}

impl RenderSender {
    fn send(&self, msg: RenderMsg) {
        if msg.is_frame() {
            *self.latest_frame.lock().unwrap_or_else(PoisonError::into_inner) = Some(msg);
        } else {
            // The receiver is gone when this render was superseded.
            let _ = self.tx.send(msg);
        }
    }
}

struct RenderReceiver {
    rx: mpsc::Receiver<RenderMsg>,
    latest_frame: Arc<Mutex<Option<RenderMsg>>>,
}

impl RenderReceiver {
    /// Take all pending messages, with the newest frame placed before a final message.
    fn drain(&self) -> Vec<RenderMsg> {
        // Queue first: a worker stores its last frame before it sends its final message, so once
        // that message is seen here the frame is already in the slot.
        let mut msgs: Vec<RenderMsg> = self.rx.try_iter().collect();
        let frame = self.latest_frame.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(frame) = frame {
            let at = msgs.iter().position(RenderMsg::is_final).unwrap_or(msgs.len());
            msgs.insert(at, frame);
        }
        msgs
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssetKind {
    Hdri,
    FloorTexture,
}

enum LoadedAsset {
    Hdri(PtEnvMap),
    FloorTexture(PtFloorTexture),
}

/// Result of an HDRI / floor-texture decode running on a worker thread.
struct AssetLoadMsg {
    kind: AssetKind,
    token: u64,
    path: PathBuf,
    /// True when the user picked the file in a dialog (applies background tweaks on success and
    /// reports failure as an error); false for paths restored from preferences or a model.
    user_picked: bool,
    result: Result<LoadedAsset, String>,
}

#[derive(Debug, Clone, PartialEq)]
struct RenderSignature {
    scene_key: u64,
    camera: Camera,
    config: PtConfig,
}

/// Active mode tab in the Render Studio panel (still image vs. animated video).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum RenderOutputTab {
    #[default]
    Image,
    Video,
}

pub struct RenderDialog {
    pub render_camera: Camera,
    pub camera_initialised: bool,
    /// The pose `ensure_camera_initialised` copied from the viewport, kept so an untouched
    /// auto-initialised camera is not counted as per-document state. `None` once the camera
    /// came from a saved model or was positioned explicitly.
    camera_auto_pose: Option<Camera>,
    pub selected: RenderSelection,
    /// True after "Move View to Camera" or "Preview" until the user orbits away.
    pub view_locked_to_camera: bool,
    /// True while the user is dragging the Render Camera card from the left panel into the viewport.
    pub dragging_camera_from_panel: bool,
    /// User-placed local point lights (torches, windows, lanterns) in world LDU space.
    pub point_lights: Vec<ScenePointLight>,

    resolution: ResolutionPreset,
    samples: u32,
    max_bounces: u32,
    backend: RenderBackend,
    studio: StudioPreset,
    background: BackgroundMode,
    background_color: [u8; 3],
    floor_color: [u8; 3],
    show_floor: bool,
    lighting: PtLighting,
    hdri_path: Option<PathBuf>,
    hdri_map: Option<Arc<PtEnvMap>>,
    hdri_generation: u64,
    floor_texture_path: Option<PathBuf>,
    floor_texture: Option<Arc<PtFloorTexture>>,
    floor_tex_generation: u64,
    /// Background HDRI / floor-texture decoding. Each load gets a token; a result whose token no
    /// longer matches the pending one (superseded, cleared, or model switched) is dropped.
    asset_tx: mpsc::Sender<AssetLoadMsg>,
    asset_rx: mpsc::Receiver<AssetLoadMsg>,
    asset_token: u64,
    hdri_pending: Option<u64>,
    floor_pending: Option<u64>,
    /// Non-fatal warning when a saved HDRI / floor-texture path could not be loaded. The path is
    /// kept so the next save does not erase it.
    hdri_warning: Option<String>,
    floor_warning: Option<String>,
    /// Set when an asset arrives during a render, so the render restarts with it.
    restart_after_asset: bool,

    /// Cached `(scene_key, Arc<PtScene>, floor_y)` so Preview/Render reuses the BVH when only
    /// camera or lighting changed.
    cached_scene: Option<(u64, Arc<PtScene>, f32)>,
    /// Signature of the in-flight render and of the last completed render so clicking Render or
    /// Preview again with nothing changed instantly redisplays the cached image.
    pending_signature: Option<RenderSignature>,
    completed_signature: Option<RenderSignature>,

    in_progress: bool,
    is_preview_run: bool,
    is_video_run: bool,
    cancel: Arc<AtomicBool>,
    preparing: bool,
    rx: Option<RenderReceiver>,
    /// Video worker threads, joined on quit so they can delete their partial output.
    video_workers: Vec<thread::JoinHandle<()>>,
    save_rx: Option<mpsc::Receiver<Result<String, String>>>,

    output_tab: RenderOutputTab,
    video_anim: VideoAnimationConfig,
    video_custom_orbit: bool,
    video_format: VideoOutputFormat,
    video_dest: Option<PathBuf>,
    video_frame_done: u32,
    video_frames_total: u32,

    samples_done: u32,
    samples_target: u32,
    backend_label: String,
    fallback_notice: Option<String>,
    bvh_ms: f64,
    elapsed: Duration,
    latest_rgba: Option<(u32, u32, Vec<u8>)>,
    preview_tex: Option<egui::TextureHandle>,
    show_viewport_overlay_image: bool,
    status: String,
    error: Option<String>,
}

impl Default for RenderDialog {
    fn default() -> Self {
        let (asset_tx, asset_rx) = mpsc::channel();
        Self {
            render_camera: Camera::default(),
            camera_initialised: false,
            camera_auto_pose: None,
            selected: RenderSelection::None,
            view_locked_to_camera: false,
            dragging_camera_from_panel: false,
            point_lights: Vec::new(),
            resolution: ResolutionPreset::Hd720,
            samples: 128,
            max_bounces: 5,
            backend: RenderBackend::Auto,
            studio: StudioPreset::StudioLight,
            background: BackgroundMode::Cyclorama,
            background_color: StudioPreset::StudioLight.default_background_color(),
            floor_color: StudioPreset::StudioLight.default_background_color(),
            show_floor: true,
            lighting: PtLighting::default(),
            hdri_path: None,
            hdri_map: None,
            hdri_generation: 0,
            floor_texture_path: None,
            floor_texture: None,
            floor_tex_generation: 0,
            asset_tx,
            asset_rx,
            asset_token: 0,
            hdri_pending: None,
            floor_pending: None,
            hdri_warning: None,
            floor_warning: None,
            restart_after_asset: false,
            cached_scene: None,
            pending_signature: None,
            completed_signature: None,
            in_progress: false,
            is_preview_run: false,
            is_video_run: false,
            cancel: Arc::new(AtomicBool::new(false)),
            preparing: false,
            rx: None,
            video_workers: Vec::new(),
            save_rx: None,
            output_tab: RenderOutputTab::Image,
            video_anim: VideoAnimationConfig::default(),
            video_custom_orbit: false,
            video_format: if ffmpeg_available() {
                VideoOutputFormat::Mp4
            } else {
                VideoOutputFormat::PngSequence
            },
            video_dest: None,
            video_frame_done: 0,
            video_frames_total: 0,
            samples_done: 0,
            samples_target: 0,
            backend_label: String::new(),
            fallback_notice: None,
            bvh_ms: 0.0,
            elapsed: Duration::ZERO,
            latest_rgba: None,
            preview_tex: None,
            show_viewport_overlay_image: false,
            status: "Ready — position the Render Camera or click Preview.".to_owned(),
            error: None,
        }
    }
}

fn format_session_backend(session: &PtSession) -> String {
    match (session.backend_used(), session.adapter_name()) {
        ("igpu", Some(name)) => format!("Integrated GPU ({name})"),
        (_, Some(name)) => format!("GPU ({name})"),
        _ => "CPU (multi-core)".to_owned(),
    }
}

struct TracedVideoFrame {
    rgba: Vec<u8>,
    backend_label: String,
    fallback_notice: Option<String>,
}

/// Trace `target_samples` on `session` for one video frame, checking `cancel` between batches
/// and falling back to a lower backend tier on GPU error. Returns `Ok(None)` if cancelled.
fn trace_video_frame(
    scene: &PtScene,
    session: &mut PtSession,
    target_samples: u32,
    cancel: &AtomicBool,
) -> Result<Option<TracedVideoFrame>, String> {
    let target = target_samples.max(1);
    loop {
        let batch_size = if session.is_gpu() { 4 } else { 1 };
        let mut remaining = target;
        while remaining > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let step = batch_size.min(remaining);
            let _ = session.step_samples(scene, step, Some(cancel));
            remaining -= step;
        }
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        match session.readback_rgba8() {
            Ok(rgba) => {
                return Ok(Some(TracedVideoFrame {
                    rgba,
                    backend_label: format_session_backend(session),
                    fallback_notice: session.fallback_reason().map(str::to_owned),
                }));
            }
            Err(err) if session.fallback_on_error(scene, &err) => {
                // Retry frame on the lower tier (integrated GPU -> CPU).
            }
            Err(err) => return Err(err.to_string()),
        }
    }
}

impl RenderDialog {
    pub fn apply_preferences(&mut self, prefs: &RenderPreferences, legacy_backend: &str) {
        let backend_str = if !prefs.backend.is_empty() && prefs.backend != "auto" {
            prefs.backend.as_str()
        } else if !legacy_backend.is_empty() {
            legacy_backend
        } else {
            prefs.backend.as_str()
        };
        self.backend = RenderBackend::from_str_lossy(backend_str);
        self.resolution = ResolutionPreset::from_str_lossy(&prefs.resolution);
        self.samples = prefs.samples.clamp(16, 512);
        self.studio = StudioPreset::from_str_lossy(&prefs.studio);
        self.background = BackgroundMode::from_str_lossy(&prefs.background);
        self.background_color = prefs.background_color;
        // Saved before the floor had its own colour: it used the background colour.
        self.floor_color = prefs.floor_color.unwrap_or(prefs.background_color);
        self.show_floor = prefs.show_floor;
        self.lighting = PtLighting {
            exposure_ev: prefs.exposure_ev.clamp(-2.5, 2.5),
            key_intensity: prefs.key_intensity.clamp(0.0, 8.0),
            key_azimuth_deg: prefs.key_azimuth_deg.rem_euclid(360.0),
            key_elevation_deg: prefs.key_elevation_deg.clamp(0.0, 89.0),
            shadow_softness: prefs.shadow_softness.clamp(0.0, 0.45),
            shadow_contrast: prefs.shadow_contrast.clamp(0.0, 1.0),
            env_intensity: prefs.env_intensity.clamp(0.0, 2.0),
            brick_seams: prefs.brick_seams.clamp(0.0, 1.0),
            hdri_rotation_deg: prefs.hdri_rotation_deg.rem_euclid(360.0),
            hdri_horizon_tilt_deg: if prefs.hdri_horizon_tilt_deg.is_finite() {
                prefs.hdri_horizon_tilt_deg.clamp(-45.0, 45.0)
            } else {
                0.0
            },
            hdri_bg_brightness: if prefs.hdri_bg_brightness.is_finite() {
                prefs.hdri_bg_brightness.clamp(0.1, 3.0)
            } else {
                1.0
            },
            floor_tile_ldu: prefs.floor_tile_ldu.clamp(20.0, 2000.0),
            floor_distance_ldu: if prefs.floor_distance_ldu.is_finite() {
                prefs.floor_distance_ldu.max(0.0)
            } else {
                0.0
            },
        };
        // Decode on worker threads; the path is kept even if the file turns out to be missing so
        // the next save does not silently erase it.
        if let Some(path) = &prefs.hdri_path {
            self.hdri_path = Some(path.clone());
            self.spawn_asset_load(AssetKind::Hdri, path.clone(), false);
        }
        if let Some(path) = &prefs.floor_texture_path {
            self.floor_texture_path = Some(path.clone());
            self.spawn_asset_load(AssetKind::FloorTexture, path.clone(), false);
        }
    }

    /// Start decoding an HDRI or floor texture on a worker thread. Any earlier pending load of
    /// the same kind is superseded.
    fn spawn_asset_load(&mut self, kind: AssetKind, path: PathBuf, user_picked: bool) {
        self.asset_token = self.asset_token.wrapping_add(1);
        let token = self.asset_token;
        match kind {
            AssetKind::Hdri => {
                self.hdri_pending = Some(token);
                self.hdri_warning = None;
            }
            AssetKind::FloorTexture => {
                self.floor_pending = Some(token);
                self.floor_warning = None;
            }
        }
        let tx = self.asset_tx.clone();
        thread::spawn(move || {
            let result = match kind {
                AssetKind::Hdri => PtEnvMap::load_hdr_file(&path).map(LoadedAsset::Hdri),
                AssetKind::FloorTexture => PtFloorTexture::load_file(&path).map(LoadedAsset::FloorTexture),
            }
            .map_err(|err| err.to_string());
            let _ = tx.send(AssetLoadMsg {
                kind,
                token,
                path,
                user_picked,
                result,
            });
        });
    }

    /// True while an HDRI or floor texture is still decoding.
    #[must_use]
    pub const fn assets_loading(&self) -> bool {
        self.hdri_pending.is_some() || self.floor_pending.is_some()
    }

    /// Whether a newly loaded HDRI or floor texture should restart the current render. Never a
    /// video: that would throw away its finished frames and start a still image instead.
    const fn should_restart_for_asset(&self) -> bool {
        self.in_progress && !self.is_video_run
    }

    /// Apply finished background asset loads. Sets `restart_after_asset` if one arrived while a
    /// still render was running, so the render restarts (samples reset) with the new map/texture.
    fn poll_assets(&mut self) {
        while let Ok(msg) = self.asset_rx.try_recv() {
            let pending = match msg.kind {
                AssetKind::Hdri => &mut self.hdri_pending,
                AssetKind::FloorTexture => &mut self.floor_pending,
            };
            if *pending != Some(msg.token) {
                continue;
            }
            *pending = None;
            let name = msg.path.display().to_string();
            match msg.result {
                Ok(LoadedAsset::Hdri(env)) => {
                    self.status = format!("Loaded HDRI ({}×{})", env.width, env.height);
                    self.hdri_path = Some(msg.path);
                    self.hdri_map = Some(Arc::new(env));
                    self.hdri_generation = self.hdri_generation.wrapping_add(1);
                    self.hdri_warning = None;
                    if msg.user_picked {
                        self.background = BackgroundMode::Environment;
                        if self.lighting.env_intensity < 0.4 {
                            self.lighting.env_intensity = 0.85;
                        }
                        self.error = None;
                    }
                    self.restart_after_asset |= self.should_restart_for_asset();
                }
                Ok(LoadedAsset::FloorTexture(tex)) => {
                    self.status = format!("Loaded floor texture ({}×{})", tex.width, tex.height);
                    self.floor_texture_path = Some(msg.path);
                    self.floor_texture = Some(Arc::new(tex));
                    self.floor_tex_generation = self.floor_tex_generation.wrapping_add(1);
                    self.floor_warning = None;
                    if msg.user_picked {
                        self.show_floor = true;
                        if self.background == BackgroundMode::SolidColor {
                            self.background = BackgroundMode::Cyclorama;
                        }
                        self.error = None;
                    }
                    self.restart_after_asset |= self.should_restart_for_asset();
                }
                Err(err) if msg.user_picked => {
                    self.error = Some(format!("Could not load {name}: {err}"));
                }
                Err(err) => {
                    let warning = format!("Could not load {name}: {err}. The path is kept.");
                    match msg.kind {
                        AssetKind::Hdri => self.hdri_warning = Some(warning),
                        AssetKind::FloorTexture => self.floor_warning = Some(warning),
                    }
                }
            }
        }
    }

    /// True if this document has per-document Render Studio state that saving to plain LDraw
    /// `.mpd`/`.ldr` instead of `.qbk` would lose: point lights, or a Render Camera that was
    /// positioned (or loaded from the file) rather than auto-initialised from the viewport.
    ///
    /// Lighting, HDRI and floor-texture settings are not counted: they are global preferences
    /// that persist across sessions whatever format the model is saved in.
    #[must_use]
    pub fn has_lossy_render_state(&self) -> bool {
        !self.point_lights.is_empty() || self.camera_positioned()
    }

    /// True once the Render Camera holds a pose that belongs to this document.
    fn camera_positioned(&self) -> bool {
        self.camera_initialised && self.camera_auto_pose != Some(self.render_camera)
    }

    /// True if there is any Render Studio state worth embedding in a `.qbk` or autosave.
    fn has_render_state(&self) -> bool {
        self.camera_initialised
            || !self.point_lights.is_empty()
            || self.hdri_path.is_some()
            || self.floor_texture_path.is_some()
    }

    /// Snapshot the current Render Camera pose and Render Studio settings for embedding in a
    /// saved `.qbk` project (or legacy `.mpd` autosave). Returns `None` if Render mode has never
    /// been initialised for this model.
    #[must_use]
    pub fn export_model_render_state(&self) -> Option<ModelRenderState> {
        if !self.has_render_state() {
            return None;
        }
        Some(ModelRenderState {
            version: default_render_state_version(),
            camera: SavedCamera::from(self.render_camera),
            settings: self.to_preferences(),
            point_lights: self.point_lights.clone(),
        })
    }

    /// Restore a saved Render Camera pose and Render Studio settings embedded in a loaded model.
    /// Returns a warning if the saved state had to be adjusted (too many point lights).
    pub fn apply_model_render_state(&mut self, state: &ModelRenderState) -> Option<String> {
        self.cancel_active_render();
        self.render_camera = Camera::from(state.camera);
        self.camera_initialised = true;
        self.camera_auto_pose = None;
        self.selected = RenderSelection::None;
        self.view_locked_to_camera = false;
        self.show_viewport_overlay_image = false;
        self.completed_signature = None;
        self.pending_signature = None;
        self.latest_rgba = None;
        self.preview_tex = None;
        self.cached_scene = None;
        let warning = (state.point_lights.len() > MAX_PT_POINT_LIGHTS).then(|| {
            format!(
                "Saved model has {} point lights; only the first {MAX_PT_POINT_LIGHTS} were loaded",
                state.point_lights.len()
            )
        });
        self.point_lights = state.point_lights.iter().take(MAX_PT_POINT_LIGHTS).cloned().collect();

        // Clear any previous model's HDRI and floor texture before applying the loaded model's settings.
        self.hdri_path = None;
        self.hdri_map = None;
        self.hdri_pending = None;
        self.hdri_warning = None;
        self.floor_texture_path = None;
        self.floor_texture = None;
        self.floor_pending = None;
        self.floor_warning = None;
        self.apply_preferences(&state.settings, "");
        self.hdri_generation = self.hdri_generation.wrapping_add(1);
        self.floor_tex_generation = self.floor_tex_generation.wrapping_add(1);
        self.status = "Loaded saved Render Camera & lighting from model.".to_owned();
        self.error = None;
        warning
    }

    /// Reset per-model render camera and cached preview when opening a model that has no saved
    /// render metadata or starting a new blank document.
    pub fn reset_for_new_model(&mut self) {
        self.cancel_active_render();
        self.camera_initialised = false;
        self.camera_auto_pose = None;
        self.selected = RenderSelection::None;
        self.view_locked_to_camera = false;
        self.show_viewport_overlay_image = false;
        self.completed_signature = None;
        self.pending_signature = None;
        self.latest_rgba = None;
        self.preview_tex = None;
        self.cached_scene = None;
        self.point_lights.clear();
        self.status = "Ready — position the Render Camera or click Preview.".to_owned();
        self.error = None;
    }

    #[must_use]
    pub fn to_preferences(&self) -> RenderPreferences {
        RenderPreferences {
            backend: self.backend.as_str().to_owned(),
            resolution: self.resolution.as_str().to_owned(),
            samples: self.samples,
            studio: self.studio.as_str().to_owned(),
            background: self.background.as_str().to_owned(),
            background_color: self.background_color,
            floor_color: Some(self.floor_color),
            show_floor: self.show_floor,
            exposure_ev: self.lighting.exposure_ev,
            key_intensity: self.lighting.key_intensity,
            key_azimuth_deg: self.lighting.key_azimuth_deg,
            key_elevation_deg: self.lighting.key_elevation_deg,
            shadow_softness: self.lighting.shadow_softness,
            shadow_contrast: self.lighting.shadow_contrast,
            env_intensity: self.lighting.env_intensity,
            brick_seams: self.lighting.brick_seams,
            hdri_path: self.hdri_path.clone(),
            hdri_rotation_deg: self.lighting.hdri_rotation_deg,
            hdri_horizon_tilt_deg: self.lighting.hdri_horizon_tilt_deg,
            hdri_bg_brightness: self.lighting.hdri_bg_brightness,
            floor_texture_path: self.floor_texture_path.clone(),
            floor_tile_ldu: self.lighting.floor_tile_ldu,
            floor_distance_ldu: self.lighting.floor_distance_ldu,
            live_preview: true,
        }
    }

    #[must_use]
    pub const fn backend(&self) -> RenderBackend {
        self.backend
    }

    #[must_use]
    pub const fn is_showing_overlay_image(&self) -> bool {
        self.show_viewport_overlay_image && (self.preview_tex.is_some() || self.in_progress)
    }

    pub fn dismiss_overlay_image(&mut self) {
        self.show_viewport_overlay_image = false;
    }

    pub fn cancel_active_render(&mut self) {
        if self.in_progress {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Cancel any render and give video workers a moment to stop ffmpeg and delete their partial
    /// output. Called when the app quits.
    pub fn shut_down(&mut self) {
        const TIMEOUT: Duration = Duration::from_secs(5);
        self.cancel.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + TIMEOUT;
        while self.video_workers.iter().any(|worker| !worker.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn ensure_camera_initialised(&mut self, viewport_camera: Camera) {
        if !self.camera_initialised {
            self.render_camera = viewport_camera;
            self.camera_initialised = true;
            self.camera_auto_pose = Some(viewport_camera);
        }
    }

    pub fn move_camera_to_view(&mut self, viewport_camera: Camera) {
        self.render_camera = viewport_camera;
        self.camera_initialised = true;
        self.camera_auto_pose = None;
        self.view_locked_to_camera = true;
        self.show_viewport_overlay_image = false;
    }

    /// World-space position of the 3D Key Light gizmo around `model_bounds`.
    #[must_use]
    pub fn key_light_world_pos(&self, model_bounds: Option<(Vec3, Vec3)>) -> Vec3 {
        let (center, span) = match model_bounds {
            Some((min, max)) => ((min + max) * 0.5, (max - min).length().max(80.0)),
            None => (Vec3::ZERO, 120.0),
        };
        center + self.lighting.key_direction() * (span * 0.85)
    }

    /// Add a new local point light at `pos` (up to [`MAX_PT_POINT_LIGHTS`]) and select it.
    pub fn add_point_light(&mut self, pos: Vec3) -> bool {
        if self.point_lights.len() >= MAX_PT_POINT_LIGHTS {
            return false;
        }
        let idx = self.point_lights.len();
        let name = self.unused_light_name("Point Light", 1);
        self.point_lights.push(ScenePointLight {
            name,
            position: pos.to_array(),
            color: [255, 198, 122],
            intensity: 8.0,
            radius: 6.0,
        });
        self.selected = RenderSelection::PointLight(idx);
        self.show_viewport_overlay_image = false;
        true
    }

    /// First `"{base} N"` (N counting up from `start`) that no existing point light uses.
    fn unused_light_name(&self, base: &str, start: usize) -> String {
        (start..=start + self.point_lights.len())
            .map(|n| format!("{base} {n}"))
            .find(|name| self.point_lights.iter().all(|l| &l.name != name))
            .unwrap_or_else(|| format!("{base} {start}"))
    }

    /// Delete the point light at `idx` and keep `self.selected` valid.
    pub fn delete_point_light(&mut self, idx: usize) -> bool {
        if idx >= self.point_lights.len() {
            return false;
        }
        self.point_lights.remove(idx);
        self.selected = match self.selected {
            RenderSelection::PointLight(sel) if sel == idx => RenderSelection::None,
            RenderSelection::PointLight(sel) if sel > idx => RenderSelection::PointLight(sel - 1),
            other => other,
        };
        self.show_viewport_overlay_image = false;
        true
    }

    /// Delete the currently selected point light, if one is selected.
    pub fn delete_selected_point_light(&mut self) -> bool {
        if let RenderSelection::PointLight(idx) = self.selected {
            self.delete_point_light(idx)
        } else {
            false
        }
    }

    /// Duplicate the point light at `idx` **in place** (same position, color, intensity, radius)
    /// and select the new copy so it can immediately be moved along an axis.
    pub fn duplicate_point_light(&mut self, idx: usize) -> bool {
        if self.point_lights.len() >= MAX_PT_POINT_LIGHTS || idx >= self.point_lights.len() {
            return false;
        }
        let mut copy = self.point_lights[idx].clone();
        let base = copy.name.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end();
        let base = if base.is_empty() { "Point Light" } else { base }.to_owned();
        copy.name = self.unused_light_name(&base, 2);
        let new_idx = self.point_lights.len();
        self.point_lights.push(copy);
        self.selected = RenderSelection::PointLight(new_idx);
        self.show_viewport_overlay_image = false;
        true
    }

    /// Duplicate the currently selected point light in place, if one is selected.
    pub fn duplicate_selected_point_light(&mut self) -> bool {
        if let RenderSelection::PointLight(idx) = self.selected {
            self.duplicate_point_light(idx)
        } else {
            false
        }
    }

    /// World-space gizmo origin for whichever Render Scene object is currently selected.
    #[must_use]
    pub fn selected_gizmo_center(&self, model_bounds: Option<(Vec3, Vec3)>) -> Option<Vec3> {
        match self.selected {
            RenderSelection::None => None,
            RenderSelection::Camera => (!self.view_locked_to_camera).then(|| self.render_camera.eye()),
            RenderSelection::KeyLight => Some(self.key_light_world_pos(model_bounds)),
            RenderSelection::PointLight(idx) => self.point_lights.get(idx).map(|l| Vec3::from_array(l.position)),
        }
    }

    /// Translate the currently selected Render Scene object (Camera, Key Light, or Point Light) freely in 3D.
    pub fn translate_selected(&mut self, delta: Vec3, model_bounds: Option<(Vec3, Vec3)>) {
        match self.selected {
            RenderSelection::None => {}
            RenderSelection::Camera => self.translate_camera(delta),
            RenderSelection::KeyLight => self.translate_key_light(delta, model_bounds),
            RenderSelection::PointLight(idx) => {
                if let Some(light) = self.point_lights.get_mut(idx) {
                    light.position[0] += delta.x;
                    light.position[1] += delta.y;
                    light.position[2] += delta.z;
                    self.show_viewport_overlay_image = false;
                }
            }
        }
    }

    /// Rotate the currently selected Render Scene object (Camera or Key Light) around `axis`.
    pub fn rotate_selected(&mut self, axis: Vec3, angle_rad: f32) {
        match self.selected {
            RenderSelection::None | RenderSelection::PointLight(_) => {}
            RenderSelection::Camera => self.rotate_camera_around_eye(axis, angle_rad),
            RenderSelection::KeyLight => self.rotate_key_light(axis, angle_rad),
        }
    }

    /// Translate the Key Light along a gizmo axis without cross-axis drift:
    /// horizontal (X/Z) drags preserve `key_elevation_deg`, and vertical (Y) drags preserve
    /// `key_azimuth_deg`.
    pub fn translate_key_light(&mut self, delta: Vec3, model_bounds: Option<(Vec3, Vec3)>) {
        let (center, span) = match model_bounds {
            Some((min, max)) => ((min + max) * 0.5, (max - min).length().max(80.0)),
            None => (Vec3::ZERO, 120.0),
        };
        let radius = span * 0.85;
        let new_rel = (self.key_light_world_pos(model_bounds) + delta) - center;

        let horiz_drag = delta.x.abs() + delta.z.abs() > 1e-6;
        let vert_drag = delta.y.abs() > 1e-6;

        if horiz_drag && !vert_drag {
            // Keep elevation locked; only update azimuth from the XZ projection.
            let horiz_len2 = new_rel.x * new_rel.x + new_rel.z * new_rel.z;
            if horiz_len2 > 1e-4 {
                self.lighting.key_azimuth_deg = new_rel.x.atan2(-new_rel.z).to_degrees().rem_euclid(360.0);
                self.show_viewport_overlay_image = false;
            }
        } else if vert_drag && !horiz_drag {
            // Keep azimuth locked; only update elevation from the vertical offset.
            let sin_el = (-new_rel.y / radius.max(1.0)).clamp(0.0, 0.99985);
            self.lighting.key_elevation_deg = sin_el.asin().to_degrees().clamp(0.0, 89.0);
            self.show_viewport_overlay_image = false;
        } else {
            let dir = new_rel.normalize_or_zero();
            if dir.length_squared() > 1e-6 {
                self.set_key_direction(dir);
            }
        }
    }

    /// Rotate the Key Light direction around `axis` by `angle_rad`.
    pub fn rotate_key_light(&mut self, axis: Vec3, angle_rad: f32) {
        let dir = self.lighting.key_direction();
        let k = axis.normalize_or_zero();
        let (sin_a, cos_a) = angle_rad.sin_cos();
        let new_dir = (dir * cos_a + k.cross(dir) * sin_a + k * k.dot(dir) * (1.0 - cos_a)).normalize_or_zero();
        if new_dir.length_squared() > 1e-6 {
            self.set_key_direction(new_dir);
        }
    }

    fn set_key_direction(&mut self, dir: Vec3) {
        // Key direction is (sin(az)*cos(el), -sin(el), -cos(az)*cos(el)) in LDraw (-Y up).
        let el_deg = (-dir.y).clamp(0.0, 0.99985).asin().to_degrees().clamp(0.0, 89.0);
        let az_deg = dir.x.atan2(-dir.z).to_degrees().rem_euclid(360.0);
        self.lighting.key_elevation_deg = el_deg;
        self.lighting.key_azimuth_deg = az_deg;
        self.show_viewport_overlay_image = false;
    }

    /// Translate the Render Camera freely in 3D space (moves both eye and target).
    pub fn translate_camera(&mut self, delta: Vec3) {
        self.render_camera.target += delta;
        self.view_locked_to_camera = false;
        self.show_viewport_overlay_image = false;
    }

    /// Rotate the Render Camera freely around its eye position by `angle_rad` around `axis`.
    pub fn rotate_camera_around_eye(&mut self, axis: Vec3, angle_rad: f32) {
        let eye = self.render_camera.eye();
        let fwd = (self.render_camera.target - eye).normalize_or_zero();
        let k = axis.normalize_or_zero();
        let (sin_a, cos_a) = angle_rad.sin_cos();
        // Rodrigues' rotation formula: v' = v cos(a) + (k x v) sin(a) + k (k . v) (1 - cos(a))
        let new_fwd = (fwd * cos_a + k.cross(fwd) * sin_a + k * k.dot(fwd) * (1.0 - cos_a)).normalize_or_zero();
        // Recover yaw & pitch from `-new_fwd` (since eye = target + dir(yaw, pitch) * distance).
        let back = -new_fwd;
        let new_pitch = (-back.y).clamp(-0.98, 0.98).asin();
        let new_yaw = back.x.atan2(back.z);
        self.render_camera.yaw = new_yaw;
        self.render_camera.pitch = new_pitch;
        self.render_camera.target = eye + new_fwd * self.render_camera.distance;
        self.view_locked_to_camera = false;
        self.show_viewport_overlay_image = false;
    }

    /// Build Blender-style 3D camera frustum wireframe edges (central eye apex -> 4 aspect-ratio
    /// rectangle corners + up-pointing indicator triangle) for rendering in the viewport.
    #[must_use]
    pub fn build_camera_frustum_edges(&self) -> Vec<EdgeVertex> {
        let eye = self.render_camera.eye();
        let fwd = (self.render_camera.target - eye).normalize_or_zero();
        let world_up = Vec3::NEG_Y;
        let right = {
            let r = fwd.cross(world_up);
            if r.length_squared() > 1e-6 {
                r.normalize()
            } else {
                Vec3::X
            }
        };
        let up = right.cross(fwd).normalize_or_zero();

        let len = (self.render_camera.distance * 0.18).clamp(28.0, 180.0);
        let half_h = match self.render_camera.projection {
            Projection::Perspective { fov_y_radians } => len * (fov_y_radians * 0.5).tan(),
            Projection::Orthographic { half_height } => half_height.clamp(16.0, 180.0),
        };
        let half_w = half_h * self.resolution.aspect();

        let center = eye + fwd * len;
        let tl = center - right * half_w + up * half_h;
        let tr = center + right * half_w + up * half_h;
        let br = center + right * half_w - up * half_h;
        let bl = center - right * half_w - up * half_h;

        // Blender-style "up" triangle sitting just above the top edge of the camera frame.
        let tri_base_l = center - right * (half_w * 0.45) + up * (half_h * 1.12);
        let tri_base_r = center + right * (half_w * 0.45) + up * (half_h * 1.12);
        let tri_tip = center + up * (half_h * 1.55);

        let cam_selected = self.selected == RenderSelection::Camera;
        let color = if cam_selected {
            [0.22, 0.78, 1.0, 1.0]
        } else {
            [0.98, 0.74, 0.25, 0.95]
        };
        let dim = if cam_selected {
            [0.22, 0.78, 1.0, 0.55]
        } else {
            [0.98, 0.74, 0.25, 0.45]
        };

        let mut edges = Vec::with_capacity(28);
        let mut seg = |a: Vec3, b: Vec3, c: [f32; 4]| {
            edges.push(EdgeVertex {
                position: a.to_array(),
                color: c,
            });
            edges.push(EdgeVertex {
                position: b.to_array(),
                color: c,
            });
        };

        // 4 rays from camera eye apex to the 4 frustum rectangle corners.
        seg(eye, tl, color);
        seg(eye, tr, color);
        seg(eye, br, color);
        seg(eye, bl, color);
        // Frustum rectangle.
        seg(tl, tr, color);
        seg(tr, br, color);
        seg(br, bl, color);
        seg(bl, tl, color);
        // Up-indicator triangle.
        seg(tri_base_l, tri_base_r, color);
        seg(tri_base_r, tri_tip, color);
        seg(tri_tip, tri_base_l, color);
        // Subtle sight-line from rectangle center toward target when selected.
        if cam_selected {
            seg(center, self.render_camera.target, dim);
        }

        edges
    }

    /// Build 3D wireframe edges for the Key Light (octahedron sun marker + ray to model center).
    #[must_use]
    pub fn build_key_light_edges(&self, model_bounds: Option<(Vec3, Vec3)>) -> Vec<EdgeVertex> {
        let (center, span) = match model_bounds {
            Some((min, max)) => ((min + max) * 0.5, (max - min).length().max(80.0)),
            None => (Vec3::ZERO, 120.0),
        };
        let pos = self.key_light_world_pos(model_bounds);
        let r = (span * 0.045).clamp(8.0, 28.0);
        let color = if self.selected == RenderSelection::KeyLight {
            [0.22, 0.78, 1.0, 1.0]
        } else {
            [1.0, 0.85, 0.35, 0.95]
        };
        let ray_col = if self.selected == RenderSelection::KeyLight {
            [0.22, 0.78, 1.0, 0.55]
        } else {
            [1.0, 0.85, 0.35, 0.45]
        };

        let mut edges = Vec::with_capacity(28);
        let mut seg = |a: Vec3, b: Vec3, c: [f32; 4]| {
            edges.push(EdgeVertex {
                position: a.to_array(),
                color: c,
            });
            edges.push(EdgeVertex {
                position: b.to_array(),
                color: c,
            });
        };

        let px = pos + Vec3::X * r;
        let nx = pos - Vec3::X * r;
        let py = pos + Vec3::Y * r;
        let ny = pos - Vec3::Y * r;
        let pz = pos + Vec3::Z * r;
        let nz = pos - Vec3::Z * r;
        // 3D octahedron diamond at the light position.
        for pole in [py, ny] {
            seg(pole, px, color);
            seg(pole, nx, color);
            seg(pole, pz, color);
            seg(pole, nz, color);
        }
        seg(px, pz, color);
        seg(pz, nx, color);
        seg(nx, nz, color);
        seg(nz, px, color);
        // Light direction ray toward model center.
        seg(pos, center, ray_col);
        edges
    }

    /// Build 3D wireframe bulb markers (octahedron + 6 starburst rays) for all user-placed point lights.
    #[must_use]
    pub fn build_point_light_edges(&self) -> Vec<EdgeVertex> {
        if self.point_lights.is_empty() {
            return Vec::new();
        }
        let mut edges = Vec::with_capacity(self.point_lights.len() * 36);
        let mut seg = |a: Vec3, b: Vec3, c: [f32; 4]| {
            edges.push(EdgeVertex {
                position: a.to_array(),
                color: c,
            });
            edges.push(EdgeVertex {
                position: b.to_array(),
                color: c,
            });
        };

        for (idx, light) in self.point_lights.iter().enumerate() {
            let pos = Vec3::from_array(light.position);
            let r = light.radius.clamp(4.0, 20.0);
            let is_sel = self.selected == RenderSelection::PointLight(idx);
            let color = if is_sel {
                [0.22, 0.85, 1.0, 1.0]
            } else {
                [
                    f32::from(light.color[0]) / 255.0,
                    f32::from(light.color[1]) / 255.0,
                    f32::from(light.color[2]) / 255.0,
                    0.95,
                ]
            };
            let ray_col = [color[0], color[1], color[2], 0.55];

            let px = pos + Vec3::X * r;
            let nx = pos - Vec3::X * r;
            let py = pos + Vec3::Y * r;
            let ny = pos - Vec3::Y * r;
            let pz = pos + Vec3::Z * r;
            let nz = pos - Vec3::Z * r;
            for pole in [py, ny] {
                seg(pole, px, color);
                seg(pole, nx, color);
                seg(pole, pz, color);
                seg(pole, nz, color);
            }
            seg(px, pz, color);
            seg(pz, nx, color);
            seg(nx, nz, color);
            seg(nz, px, color);

            // Short starburst rays extending from the octahedron corners.
            let outer = r * 1.65;
            for dir in [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y, Vec3::Z, Vec3::NEG_Z] {
                seg(pos + dir * (r * 1.15), pos + dir * outer, ray_col);
            }
        }
        edges
    }

    /// Hit-test a world-space pick ray against all Point Lights, the Key Light, and the Render
    /// Camera frustum, returning whichever was hit nearest to the ray origin.
    #[must_use]
    pub fn pick_render_item(&self, ray: &Ray, model_bounds: Option<(Vec3, Vec3)>) -> RenderSelection {
        let mut best: Option<(f32, RenderSelection)> = None;

        // 1. User-placed Point Lights.
        for (idx, light) in self.point_lights.iter().enumerate() {
            let pos = Vec3::from_array(light.position);
            let pick_r = (light.radius * 1.8).clamp(12.0, 40.0);
            if let Some(t) = ray_sphere_hit(ray, pos, pick_r)
                && best.is_none_or(|(bt, _)| t < bt)
            {
                best = Some((t, RenderSelection::PointLight(idx)));
            }
        }

        // 2. Key Light sphere hit test.
        let span = model_bounds.map_or(120.0, |(min, max)| (max - min).length().max(80.0));
        let light_pos = self.key_light_world_pos(model_bounds);
        let light_r = (span * 0.11).clamp(20.0, 85.0);
        if let Some(t) = ray_sphere_hit(ray, light_pos, light_r)
            && best.is_none_or(|(bt, _)| t < bt)
        {
            best = Some((t, RenderSelection::KeyLight));
        }

        // 3. Render Camera frustum hit test (when not locked straight inside the camera eye).
        if !self.view_locked_to_camera {
            let eye = self.render_camera.eye();
            let fwd = (self.render_camera.target - eye).normalize_or_zero();
            let len = (self.render_camera.distance * 0.18).clamp(28.0, 180.0);
            let sphere_center = eye + fwd * (len * 0.55);
            let cam_r = (len * 0.75).max(24.0);
            if let Some(t) = ray_sphere_hit(ray, sphere_center, cam_r)
                && best.is_none_or(|(bt, _)| t < bt)
            {
                best = Some((t, RenderSelection::Camera));
            }
        }

        best.map_or(RenderSelection::None, |(_, sel)| sel)
    }

    /// Start either a fast low-res **Preview** (`is_preview = true`, ~480px wide, 24 spp) or a
    /// full-resolution **Final Render** (`is_preview = false`). Reuses the cached `PtScene` BVH
    /// when `scene_key` matches so lighting/camera tweaks start tracing immediately.
    pub fn start_render<F>(&mut self, scene_key: u64, build_scene: F, is_preview: bool, ctx: egui::Context)
    where
        F: FnOnce() -> (PtScene, f32) + Send + 'static,
    {
        self.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Arc::clone(&cancel);

        let full_key = scene_key ^ self.hdri_generation.rotate_left(17) ^ self.floor_tex_generation.rotate_left(31);
        let (width, height) = if is_preview {
            self.resolution.preview_dims()
        } else {
            self.resolution.dims()
        };
        let samples = if is_preview { 24 } else { self.samples };
        let base_config = PtConfig {
            width,
            height,
            samples,
            max_bounces: self.max_bounces,
            studio: self.studio,
            background: self.background,
            background_color: self.background_color,
            floor_color: self.floor_color,
            show_floor: self.show_floor,
            floor_y: 0.0,
            backend: self.backend,
            lighting: self.lighting,
            point_lights: self.point_lights.iter().map(ScenePointLight::to_pt_light).collect(),
        };
        let camera = self.render_camera;
        let sig = RenderSignature {
            scene_key: full_key,
            camera,
            config: base_config.clone(),
        };
        if !self.in_progress && self.preview_tex.is_some() && self.completed_signature.as_ref() == Some(&sig) {
            self.show_viewport_overlay_image = true;
            return;
        }
        self.completed_signature = None;
        self.pending_signature = Some(sig);

        let hdri_map = self.hdri_map.clone();
        let floor_texture = self.floor_texture.clone();
        let cached = self
            .cached_scene
            .as_ref()
            .filter(|(k, _, _)| *k == full_key)
            .map(|(_, s, fy)| (Arc::clone(s), *fy));

        self.in_progress = true;
        self.is_preview_run = is_preview;
        self.is_video_run = false;
        self.preparing = cached.is_none();
        self.show_viewport_overlay_image = true;
        self.samples_done = 0;
        self.samples_target = base_config.samples;
        self.backend_label.clear();
        self.fallback_notice = None;
        self.elapsed = Duration::ZERO;
        self.error = None;
        self.status = if cached.is_some() {
            if is_preview {
                "Starting preview...".to_owned()
            } else {
                "Starting final render...".to_owned()
            }
        } else {
            "Preparing scene BVH...".to_owned()
        };

        let (tx, rx) = render_channel();
        self.rx = Some(rx);

        thread::spawn(move || {
            let (scene, floor_y) = match cached {
                Some((s, fy)) => (s, fy),
                None => {
                    let (mut built, fy) = build_scene();
                    if cancel.load(Ordering::Relaxed) {
                        tx.send(RenderMsg::Done {
                            samples_done: 0,
                            samples_target: base_config.samples,
                            backend_label: String::new(),
                            fallback_notice: None,
                            bvh_ms: 0.0,
                            elapsed: Duration::ZERO,
                            cancelled: true,
                            is_preview,
                        });
                        ctx.request_repaint();
                        return;
                    }
                    built.env_map = hdri_map;
                    built.floor_texture = floor_texture;
                    let arc_scene = Arc::new(built);
                    let bvh_ms = arc_scene.bvh_build_time.as_secs_f64() * 1000.0;
                    tx.send(RenderMsg::Prepared {
                        scene: Arc::clone(&arc_scene),
                        floor_y: fy,
                        scene_key: full_key,
                        bvh_ms,
                    });
                    ctx.request_repaint();
                    (arc_scene, fy)
                }
            };

            let bvh_ms = scene.bvh_build_time.as_secs_f64() * 1000.0;
            let (cfg_width, cfg_height, cfg_samples) = (base_config.width, base_config.height, base_config.samples);
            let config = PtConfig { floor_y, ..base_config };
            let mut session = match PtSession::new(&scene, &camera, config) {
                Ok(s) => s,
                Err(err) => {
                    tx.send(RenderMsg::Error(err.to_string()));
                    ctx.request_repaint();
                    return;
                }
            };

            let start = Instant::now();
            let mut done = 0u32;

            while done < cfg_samples {
                if cancel.load(Ordering::Relaxed) {
                    tx.send(RenderMsg::Done {
                        samples_done: done,
                        samples_target: cfg_samples,
                        backend_label: format_session_backend(&session),
                        fallback_notice: session.fallback_reason().map(str::to_owned),
                        bvh_ms,
                        elapsed: start.elapsed(),
                        cancelled: true,
                        is_preview,
                    });
                    ctx.request_repaint();
                    return;
                }
                let batch_size = if session.is_gpu() { 4 } else { 1 };
                let step = batch_size.min(cfg_samples - done);
                let _ = session.step_samples(&scene, step, Some(&cancel));
                if cancel.load(Ordering::Relaxed) {
                    continue;
                }
                match session.readback_rgba8() {
                    Ok(rgba) => {
                        done = session.samples_done();
                        tx.send(RenderMsg::Frame {
                            width: cfg_width,
                            height: cfg_height,
                            rgba,
                            samples_done: done,
                            samples_target: cfg_samples,
                            backend_label: format_session_backend(&session),
                            fallback_notice: session.fallback_reason().map(str::to_owned),
                            bvh_ms,
                            elapsed: start.elapsed(),
                            is_preview,
                        });
                        ctx.request_repaint();
                    }
                    Err(err) if session.fallback_on_error(&scene, &err) => {
                        done = 0;
                    }
                    Err(err) => {
                        tx.send(RenderMsg::Error(err.to_string()));
                        ctx.request_repaint();
                        return;
                    }
                }
            }

            tx.send(RenderMsg::Done {
                samples_done: done,
                samples_target: cfg_samples,
                backend_label: format_session_backend(&session),
                fallback_notice: session.fallback_reason().map(str::to_owned),
                bvh_ms,
                elapsed: start.elapsed(),
                cancelled: false,
                is_preview,
            });
            ctx.request_repaint();
        });
    }

    /// Render a multi-frame video (Turntable, Fall from Sky, or Grow into Place) on a background
    /// thread, streaming frames directly into `ffmpeg` (MP4) or a PNG image sequence.
    pub fn start_video_render<F>(&mut self, build_animated: F, ctx: egui::Context)
    where
        F: FnOnce(Option<Arc<PtEnvMap>>, Option<Arc<PtFloorTexture>>) -> (PtAnimatedScene, f32) + Send + 'static,
    {
        let Some(dest) = self.video_dest.take() else {
            return;
        };
        self.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Arc::clone(&cancel);

        let (width, height) = self.resolution.dims();
        let video_anim = self.video_anim;
        let total_frames = video_anim.total_frames();
        let format = self.video_format;
        let base_camera = self.render_camera;
        let base_config = PtConfig {
            width,
            height,
            samples: self.samples,
            max_bounces: self.max_bounces,
            studio: self.studio,
            background: self.background,
            background_color: self.background_color,
            floor_color: self.floor_color,
            show_floor: self.show_floor,
            floor_y: 0.0,
            backend: self.backend,
            lighting: self.lighting,
            point_lights: self.point_lights.iter().map(ScenePointLight::to_pt_light).collect(),
        };
        let hdri_map = self.hdri_map.clone();
        let floor_texture = self.floor_texture.clone();

        self.completed_signature = None;
        self.pending_signature = None;
        self.in_progress = true;
        self.is_preview_run = false;
        self.is_video_run = true;
        self.preparing = true;
        self.show_viewport_overlay_image = true;
        self.video_frame_done = 0;
        self.video_frames_total = total_frames;
        self.backend_label.clear();
        self.fallback_notice = None;
        self.elapsed = Duration::ZERO;
        self.error = None;
        self.status = format!("Preparing video ({total_frames} frames)...");

        let (tx, rx) = render_channel();
        self.rx = Some(rx);

        self.video_workers.retain(|worker| !worker.is_finished());
        self.video_workers.push(thread::spawn(move || {
            let (anim_scene, floor_y) = build_animated(hdri_map, floor_texture);
            let cancelled_at = |frame: u32, elapsed: Duration| RenderMsg::VideoDone {
                message: format!("Video cancelled at frame {frame}/{total_frames}."),
                frames_done: frame,
                frames_total: total_frames,
                elapsed,
                cancelled: true,
            };
            if cancel.load(Ordering::Relaxed) {
                tx.send(cancelled_at(0, Duration::ZERO));
                ctx.request_repaint();
                return;
            }
            let mut sink = match VideoFrameSink::open(format, dest, width, height, video_anim.fps) {
                Ok(s) => s,
                Err(err) => {
                    tx.send(RenderMsg::Error(err));
                    ctx.request_repaint();
                    return;
                }
            };
            let start = Instant::now();
            // Reuse a single PtSession across standalone Turntable and final hold frames.
            let mut static_session: Option<(PtScene, PtSession)> = None;

            for frame in 0..total_frames {
                if cancel.load(Ordering::Relaxed) {
                    sink.cancel();
                    tx.send(cancelled_at(frame, start.elapsed()));
                    ctx.request_repaint();
                    return;
                }

                let frame_camera = video_anim.camera_for_frame(base_camera, frame, total_frames);
                let frame_cfg = PtConfig {
                    floor_y,
                    ..base_config.clone()
                };

                let TracedVideoFrame {
                    rgba,
                    backend_label,
                    fallback_notice,
                } = if video_anim.build_mode == VideoBuildAnimation::None {
                    if static_session.is_none() {
                        let scene = anim_scene.build_full_scene();
                        match PtSession::new(&scene, &frame_camera, frame_cfg.clone()) {
                            Ok(sess) => static_session = Some((scene, sess)),
                            Err(err) => {
                                sink.cancel();
                                tx.send(RenderMsg::Error(err.to_string()));
                                ctx.request_repaint();
                                return;
                            }
                        }
                    } else if let Some((_, ref mut sess)) = static_session {
                        sess.reset_view_and_config(&frame_camera, frame_cfg.clone());
                    }
                    let Some((ref scene, ref mut sess)) = static_session else {
                        return;
                    };
                    match trace_video_frame(scene, sess, frame_cfg.samples, &cancel) {
                        Ok(Some(res)) => res,
                        Ok(None) => {
                            sink.cancel();
                            tx.send(cancelled_at(frame, start.elapsed()));
                            ctx.request_repaint();
                            return;
                        }
                        Err(err) => {
                            sink.cancel();
                            tx.send(RenderMsg::Error(err));
                            ctx.request_repaint();
                            return;
                        }
                    }
                } else {
                    let (frame_scene, is_static_full) = anim_scene.build_frame_scene(&video_anim, frame, total_frames);
                    if is_static_full {
                        if static_session.is_none() {
                            match PtSession::new(&frame_scene, &frame_camera, frame_cfg.clone()) {
                                Ok(sess) => static_session = Some((frame_scene, sess)),
                                Err(err) => {
                                    sink.cancel();
                                    tx.send(RenderMsg::Error(err.to_string()));
                                    ctx.request_repaint();
                                    return;
                                }
                            }
                        } else if let Some((_, ref mut sess)) = static_session {
                            sess.reset_view_and_config(&frame_camera, frame_cfg.clone());
                        }
                        let Some((ref scene, ref mut sess)) = static_session else {
                            return;
                        };
                        match trace_video_frame(scene, sess, frame_cfg.samples, &cancel) {
                            Ok(Some(res)) => res,
                            Ok(None) => {
                                sink.cancel();
                                tx.send(cancelled_at(frame, start.elapsed()));
                                ctx.request_repaint();
                                return;
                            }
                            Err(err) => {
                                sink.cancel();
                                tx.send(RenderMsg::Error(err));
                                ctx.request_repaint();
                                return;
                            }
                        }
                    } else {
                        let mut sess = match PtSession::new(&frame_scene, &frame_camera, frame_cfg.clone()) {
                            Ok(s) => s,
                            Err(err) => {
                                sink.cancel();
                                tx.send(RenderMsg::Error(err.to_string()));
                                ctx.request_repaint();
                                return;
                            }
                        };
                        match trace_video_frame(&frame_scene, &mut sess, frame_cfg.samples, &cancel) {
                            Ok(Some(res)) => res,
                            Ok(None) => {
                                sink.cancel();
                                tx.send(cancelled_at(frame, start.elapsed()));
                                ctx.request_repaint();
                                return;
                            }
                            Err(err) => {
                                sink.cancel();
                                tx.send(RenderMsg::Error(err));
                                ctx.request_repaint();
                                return;
                            }
                        }
                    }
                };

                if let Err(err) = sink.write_frame(width, height, &rgba) {
                    sink.cancel();
                    tx.send(RenderMsg::Error(err));
                    ctx.request_repaint();
                    return;
                }

                tx.send(RenderMsg::VideoFrame {
                    width,
                    height,
                    rgba,
                    frame_done: frame + 1,
                    frames_total: total_frames,
                    backend_label,
                    fallback_notice,
                    elapsed: start.elapsed(),
                });
                ctx.request_repaint();
            }

            match sink.finish(total_frames, &cancel) {
                Ok(None) => tx.send(cancelled_at(total_frames, start.elapsed())),
                Ok(Some(message)) => {
                    tx.send(RenderMsg::VideoDone {
                        message,
                        frames_done: total_frames,
                        frames_total: total_frames,
                        elapsed: start.elapsed(),
                        cancelled: false,
                    });
                }
                Err(err) => {
                    tx.send(RenderMsg::Error(err));
                }
            }
            ctx.request_repaint();
        }));
    }

    pub fn poll_worker(&mut self, ctx: &egui::Context) {
        self.poll_assets();
        if self.assets_loading() {
            // Workers have no egui context; keep polling while a decode is pending.
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(save_rx) = &self.save_rx
            && let Ok(result) = save_rx.try_recv()
        {
            self.save_rx = None;
            match result {
                Ok(msg) => {
                    self.status = msg;
                    self.error = None;
                }
                Err(err) => {
                    self.error = Some(err);
                }
            }
        }

        let mut finished = false;
        let mut latest_frame: Option<(u32, u32, Vec<u8>)> = None;

        if let Some(rx) = &self.rx {
            for msg in rx.drain() {
                match msg {
                    RenderMsg::Prepared {
                        scene,
                        floor_y,
                        scene_key,
                        bvh_ms,
                    } => {
                        self.cached_scene = Some((scene_key, scene, floor_y));
                        self.preparing = false;
                        self.bvh_ms = bvh_ms;
                        self.status = "Initialising path tracer...".to_owned();
                    }
                    RenderMsg::Frame {
                        width,
                        height,
                        rgba,
                        samples_done,
                        samples_target,
                        backend_label,
                        fallback_notice,
                        bvh_ms,
                        elapsed,
                        is_preview,
                    } => {
                        self.preparing = false;
                        self.samples_done = samples_done;
                        self.samples_target = samples_target;
                        self.backend_label = backend_label;
                        self.fallback_notice = fallback_notice;
                        self.bvh_ms = bvh_ms;
                        self.elapsed = elapsed;
                        let tag = if is_preview { "Preview" } else { "Rendering" };
                        let spp_s = if elapsed.as_secs_f64() > 0.0 {
                            f64::from(samples_done) / elapsed.as_secs_f64()
                        } else {
                            0.0
                        };
                        self.status = format!(
                            "{tag} {samples_done}/{samples_target} spp · {:.1}s ({spp_s:.1} spp/s)",
                            elapsed.as_secs_f64()
                        );
                        latest_frame = Some((width, height, rgba));
                    }
                    RenderMsg::Done {
                        samples_done,
                        samples_target,
                        backend_label,
                        fallback_notice,
                        bvh_ms,
                        elapsed,
                        cancelled,
                        is_preview,
                    } => {
                        self.preparing = false;
                        self.samples_done = samples_done;
                        self.samples_target = samples_target;
                        self.backend_label = backend_label;
                        self.fallback_notice = fallback_notice;
                        self.bvh_ms = bvh_ms;
                        self.elapsed = elapsed;
                        self.in_progress = false;
                        finished = true;
                        if cancelled {
                            self.pending_signature = None;
                        } else {
                            self.completed_signature = self.pending_signature.take();
                        }
                        let tag = if is_preview { "Preview" } else { "Render" };
                        self.status = if cancelled {
                            format!(
                                "{tag} cancelled at {samples_done}/{samples_target} spp ({:.2}s).",
                                elapsed.as_secs_f64()
                            )
                        } else {
                            format!(
                                "{tag} done — {samples_done} spp in {:.2}s (BVH {:.0} ms).",
                                elapsed.as_secs_f64(),
                                bvh_ms
                            )
                        };
                    }
                    RenderMsg::VideoFrame {
                        width,
                        height,
                        rgba,
                        frame_done,
                        frames_total,
                        backend_label,
                        fallback_notice,
                        elapsed,
                    } => {
                        self.preparing = false;
                        self.video_frame_done = frame_done;
                        self.video_frames_total = frames_total;
                        self.backend_label = backend_label;
                        self.fallback_notice = fallback_notice;
                        self.elapsed = elapsed;
                        let eta = if frame_done > 0 && frames_total > frame_done {
                            let per_frame = elapsed.as_secs_f64() / f64::from(frame_done);
                            format!(
                                " · ETA {}",
                                format_eta(per_frame * f64::from(frames_total - frame_done))
                            )
                        } else {
                            String::new()
                        };
                        self.status = format!("Video frame {frame_done}/{frames_total}{eta}");
                        latest_frame = Some((width, height, rgba));
                    }
                    RenderMsg::VideoDone {
                        message,
                        frames_done,
                        frames_total,
                        elapsed,
                        cancelled,
                    } => {
                        self.preparing = false;
                        self.video_frame_done = frames_done;
                        self.video_frames_total = frames_total;
                        self.elapsed = elapsed;
                        self.in_progress = false;
                        self.is_video_run = false;
                        finished = true;
                        self.status = if cancelled {
                            message
                        } else {
                            format!("{message} in {:.1}s", elapsed.as_secs_f64())
                        };
                    }
                    RenderMsg::Error(err) => {
                        self.preparing = false;
                        self.in_progress = false;
                        self.is_video_run = false;
                        self.pending_signature = None;
                        finished = true;
                        self.error = Some(err);
                        self.status = "Render failed.".to_owned();
                    }
                }
            }
        }

        if let Some((w, h, rgba)) = latest_frame {
            let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
            match &mut self.preview_tex {
                Some(tex) => tex.set(image, egui::TextureOptions::LINEAR),
                None => {
                    self.preview_tex = Some(ctx.load_texture("render_preview", image, egui::TextureOptions::LINEAR));
                }
            }
            self.latest_rgba = Some((w, h, rgba));
        }

        if finished {
            self.rx = None;
        }
    }

    /// Left panel in Render mode (replaces the Parts Palette): shows the Render Camera, Key
    /// Light, and Point Lights scene objects plus camera placement buttons.
    pub fn ui_left_panel(&mut self, ui: &mut egui::Ui, default_light_spawn: Vec3) -> RenderLeftAction {
        let mut action = RenderLeftAction::default();
        let prev_selected = self.selected;
        ui.heading("Render Scene");
        ui.separator();

        // 1. Render Camera item card.
        let (w, h) = self.resolution.dims();
        let cam_selected = self.selected == RenderSelection::Camera;
        let cam_card = egui::Frame::NONE
            .fill(if cam_selected {
                Color32::from_rgb(30, 58, 82)
            } else {
                Color32::from_rgb(34, 38, 46)
            })
            .stroke(if cam_selected {
                Stroke::new(1.5, Color32::from_rgb(56, 189, 248))
            } else {
                Stroke::new(1.0, Color32::from_rgb(72, 78, 92))
            })
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(10));

        let resp = cam_card
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.strong("Render Camera");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.weak(format!("{w}×{h}"));
                    });
                });
                ui.add_space(2.0);
                ui.small("Click to select (Move/Rotate), or drag into viewport to place.");
            })
            .response
            .interact(Sense::click_and_drag());

        if resp.clicked() {
            self.selected = RenderSelection::Camera;
        }
        if resp.drag_started() {
            self.selected = RenderSelection::Camera;
            self.dragging_camera_from_panel = true;
            action.started_camera_drag = true;
        }

        ui.add_space(6.0);

        // 2. Key Light item card.
        let light_selected = self.selected == RenderSelection::KeyLight;
        let light_card = egui::Frame::NONE
            .fill(if light_selected {
                Color32::from_rgb(66, 54, 24)
            } else {
                Color32::from_rgb(34, 38, 46)
            })
            .stroke(if light_selected {
                Stroke::new(1.5, Color32::from_rgb(255, 210, 90))
            } else {
                Stroke::new(1.0, Color32::from_rgb(72, 78, 92))
            })
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::same(10));

        let light_resp = light_card
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.strong("Key Light");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.weak(format!(
                            "{:.0}° / {:.0}°",
                            self.lighting.key_azimuth_deg, self.lighting.key_elevation_deg
                        ));
                    });
                });
                ui.add_space(2.0);
                ui.small("Click here or on the 3D sun icon to Move (G) or Rotate (R) the light.");
            })
            .response
            .interact(Sense::click());

        if light_resp.clicked() {
            self.selected = RenderSelection::KeyLight;
        }

        ui.add_space(10.0);
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong(format!(
                "Point Lights ({}/{})",
                self.point_lights.len(),
                MAX_PT_POINT_LIGHTS
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can_add = self.point_lights.len() < MAX_PT_POINT_LIGHTS;
                if ui
                    .add_enabled(can_add, egui::Button::new("+ Add").small())
                    .on_hover_text("Add a local point light (for windows, torches, lanterns)")
                    .clicked()
                    && self.add_point_light(default_light_spawn)
                {
                    action.lights_changed = true;
                }
            });
        });

        if self.point_lights.is_empty() {
            ui.small("No point lights yet. Click + Add to place a torch or window light.");
        } else {
            let mut remove_idx: Option<usize> = None;
            egui::ScrollArea::vertical()
                .id_salt("render_point_lights_scroll")
                .max_height(180.0)
                .show(ui, |ui| {
                    for (idx, light) in self.point_lights.iter().enumerate() {
                        let is_sel = self.selected == RenderSelection::PointLight(idx);
                        let row_frame = egui::Frame::NONE
                            .fill(if is_sel {
                                Color32::from_rgb(38, 66, 98)
                            } else {
                                Color32::from_rgb(34, 38, 46)
                            })
                            .stroke(if is_sel {
                                Stroke::new(1.5, Color32::from_rgb(80, 195, 255))
                            } else {
                                Stroke::new(1.0, Color32::from_rgb(62, 68, 82))
                            })
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(8, 5));

                        let row_resp = row_frame
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let (swatch_rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
                                    ui.painter().circle_filled(
                                        swatch_rect.center(),
                                        5.5,
                                        Color32::from_rgb(light.color[0], light.color[1], light.color[2]),
                                    );
                                    ui.label(&light.name);
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if ui.small_button("×").on_hover_text("Delete point light (Del)").clicked() {
                                            remove_idx = Some(idx);
                                        }
                                        ui.weak(format!("{:.1}", light.intensity));
                                    });
                                });
                            })
                            .response
                            .interact(Sense::click());

                        if row_resp.clicked() && remove_idx.is_none() {
                            self.selected = RenderSelection::PointLight(idx);
                        }
                        ui.add_space(3.0);
                    }
                });
            if let Some(idx) = remove_idx
                && self.delete_point_light(idx)
            {
                action.lights_changed = true;
            }
        }

        ui.add_space(8.0);
        if ui
            .add_sized([ui.available_width(), 30.0], egui::Button::new("Move View to Camera"))
            .on_hover_text("Snap the viewport camera to the Render Camera so you see its exact framing")
            .clicked()
        {
            self.view_locked_to_camera = true;
            action.move_view_to_camera = true;
        }

        ui.add_space(4.0);
        if ui
            .add_sized([ui.available_width(), 30.0], egui::Button::new("Move Camera to View"))
            .on_hover_text("Move the Render Camera to your current viewport position and viewing angle")
            .clicked()
        {
            action.move_camera_to_view = true;
        }

        ui.add_space(10.0);
        ui.separator();
        ui.small("Render Mode locks all bricks so Select, Move (G), and Rotate (R) only transform Render items.");
        action.selection_changed = self.selected != prev_selected;
        action
    }

    /// Docked right panel in Render mode (replaces the Colour/Inspector panel): contains all
    /// output, lighting, background, HDRI, micro-bevel, and Preview/Render controls.
    pub fn ui_right_panel(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        default_save_stem: &str,
        default_dir: Option<&Path>,
        manual_step_count: usize,
    ) -> RenderPanelAction {
        // Snapshot before polling so a user-picked HDRI/texture arriving this frame counts as a
        // preferences change (path, background) and is saved.
        let snapshot = self.to_preferences();
        self.poll_worker(ctx);
        let mut action = RenderPanelAction::default();
        if std::mem::take(&mut self.restart_after_asset) && !self.is_video_run {
            if self.is_preview_run {
                action.start_preview = true;
            } else {
                action.start_final_render = true;
            }
        }

        ui.heading("Render Studio");
        ui.separator();

        // Primary action bar: Preview, Final Render, Cancel, Save PNG.
        ui.horizontal(|ui| {
            if self.in_progress {
                if ui.button("Cancel").clicked() {
                    self.cancel.store(true, Ordering::Relaxed);
                }
            } else {
                if ui
                    .button("Preview")
                    .on_hover_text("Snap view to Render Camera and render a fast low-res preview")
                    .clicked()
                {
                    action.start_preview = true;
                }
                let (render_label, render_tooltip) = match self.output_tab {
                    RenderOutputTab::Image => (
                        "Render Image",
                        "Render at full selected resolution and sample count".to_owned(),
                    ),
                    RenderOutputTab::Video => (
                        "Render Video",
                        format!(
                            "Render {} frames using the current Render Camera and lighting",
                            self.video_anim.total_frames()
                        ),
                    ),
                };
                if ui.button(render_label).on_hover_text(render_tooltip).clicked() {
                    match self.output_tab {
                        RenderOutputTab::Image => action.start_final_render = true,
                        RenderOutputTab::Video => {
                            match pick_video_destination(self.video_format, default_save_stem, default_dir) {
                                Ok(Some(dest)) => {
                                    self.video_dest = Some(dest);
                                    action.start_video_render = true;
                                }
                                Ok(None) => {}
                                Err(err) => self.error = Some(err),
                            }
                        }
                    }
                }
            }

            let can_save = self.latest_rgba.is_some() && self.save_rx.is_none();
            if ui.add_enabled(can_save, egui::Button::new("Save PNG...")).clicked() {
                self.save_png_dialog(ctx, default_save_stem, default_dir);
            }
        });

        if self.in_progress {
            ui.add_space(4.0);
            if self.preparing {
                ui.add(egui::ProgressBar::new(0.0).text("Preparing BVH..."));
            } else if self.is_video_run {
                let frac = if self.video_frames_total > 0 {
                    self.video_frame_done as f32 / self.video_frames_total as f32
                } else {
                    0.0
                };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .show_percentage()
                        .animate(true)
                        .text(format!("Frame {}/{}", self.video_frame_done, self.video_frames_total)),
                );
            } else if self.samples_target > 0 {
                let frac = (self.samples_done as f32) / (self.samples_target as f32);
                let label = format!("{}/{} spp", self.samples_done, self.samples_target);
                ui.add(egui::ProgressBar::new(frac).text(label).show_percentage());
            }
        }

        if self.show_viewport_overlay_image && self.preview_tex.is_some() && !self.in_progress {
            ui.add_space(2.0);
            if ui.small_button("Back to 3D View").clicked() {
                self.show_viewport_overlay_image = false;
            }
        }

        if !self.backend_label.is_empty() {
            ui.small(format!("Backend: {}", self.backend_label));
        }
        ui.small(&self.status);
        if let Some(note) = &self.fallback_notice {
            ui.colored_label(Color32::from_rgb(240, 185, 70), note);
        }
        if let Some(err) = &self.error {
            ui.colored_label(Color32::from_rgb(235, 95, 95), err);
        }

        ui.separator();

        // Image / Video mode toggle (switches the primary Render button and shows/hides Video Settings).
        ui.columns(2, |cols| {
            let img_selected = self.output_tab == RenderOutputTab::Image;
            if cols[0]
                .add_sized(
                    [cols[0].available_width(), 24.0],
                    egui::Button::new("Image").selected(img_selected),
                )
                .clicked()
            {
                self.output_tab = RenderOutputTab::Image;
            }
            let vid_selected = self.output_tab == RenderOutputTab::Video;
            if cols[1]
                .add_sized(
                    [cols[1].available_width(), 24.0],
                    egui::Button::new("Video").selected(vid_selected),
                )
                .clicked()
            {
                self.output_tab = RenderOutputTab::Video;
            }
        });
        ui.add_space(4.0);

        egui::ScrollArea::vertical().show(ui, |ui| {
            // Selected Point Light inspector (shown when a local point light is selected).
            if let RenderSelection::PointLight(idx) = self.selected
                && idx < self.point_lights.len()
            {
                let before_light = self.point_lights[idx].clone();
                let mut dup_light = false;
                let mut del_light = false;

                egui::Frame::NONE
                    .fill(Color32::from_rgb(30, 40, 54))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(76, 150, 210)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.strong("Selected Point Light");
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("Delete").clicked() {
                                    del_light = true;
                                }
                                if self.point_lights.len() < MAX_PT_POINT_LIGHTS
                                    && ui
                                        .small_button("Dup")
                                        .on_hover_text("Duplicate in place (Ctrl+D)")
                                        .clicked()
                                {
                                    dup_light = true;
                                }
                            });
                        });
                        ui.add_space(4.0);
                        let light = &mut self.point_lights[idx];
                        egui::Grid::new("selected_point_light_grid")
                            .num_columns(2)
                            .spacing([8.0, 4.0])
                            .show(ui, |ui| {
                                ui.label("Name:");
                                ui.add(egui::TextEdit::singleline(&mut light.name).desired_width(145.0));
                                ui.end_row();

                                ui.label("Color:");
                                ui.horizontal(|ui| {
                                    ui.color_edit_button_srgb(&mut light.color);
                                    for (label, rgb) in [
                                        ("Torch", [255, 168, 72]),
                                        ("Warm", [255, 214, 150]),
                                        ("Cool", [210, 232, 255]),
                                    ] {
                                        if ui.small_button(label).clicked() {
                                            light.color = rgb;
                                        }
                                    }
                                });
                                ui.end_row();

                                ui.label("Intensity:");
                                ui.add(egui::Slider::new(&mut light.intensity, 0.0..=50.0).fixed_decimals(1));
                                ui.end_row();

                                ui.label("Radius:");
                                ui.add(
                                    egui::Slider::new(&mut light.radius, 1.0..=40.0)
                                        .suffix(" LDU")
                                        .fixed_decimals(1),
                                );
                                ui.end_row();

                                ui.label("Position:");
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::DragValue::new(&mut light.position[0])
                                            .speed(1.0)
                                            .prefix("X:")
                                            .fixed_decimals(0),
                                    );
                                    ui.add(
                                        egui::DragValue::new(&mut light.position[1])
                                            .speed(1.0)
                                            .prefix("Y:")
                                            .fixed_decimals(0),
                                    );
                                    ui.add(
                                        egui::DragValue::new(&mut light.position[2])
                                            .speed(1.0)
                                            .prefix("Z:")
                                            .fixed_decimals(0),
                                    );
                                });
                                ui.end_row();
                            });
                    });

                if del_light {
                    if self.delete_point_light(idx) {
                        action.lights_changed = true;
                    }
                } else if dup_light {
                    if self.duplicate_point_light(idx) {
                        action.lights_changed = true;
                    }
                } else if self.point_lights[idx] != before_light {
                    self.show_viewport_overlay_image = false;
                    action.lights_changed = true;
                }

                ui.add_space(6.0);
                ui.separator();
            }

            // Output & Backend
            ui.strong("Output");
            egui::Grid::new("render_output_grid")
                .num_columns(2)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    ui.label("Resolution:");
                    egui::ComboBox::from_id_salt("render_res")
                        .selected_text(self.resolution.label())
                        .width(155.0)
                        .show_ui(ui, |ui| {
                            for preset in ResolutionPreset::ALL {
                                ui.selectable_value(&mut self.resolution, preset, preset.label());
                            }
                        });
                    ui.end_row();

                    ui.label("Samples:");
                    egui::ComboBox::from_id_salt("render_samples")
                        .selected_text(format!("{} spp", self.samples))
                        .width(155.0)
                        .show_ui(ui, |ui| {
                            for n in [8u32, 16, 32, 64, 128, 256, 512] {
                                ui.selectable_value(&mut self.samples, n, format!("{n} spp"));
                            }
                        });
                    ui.end_row();

                    ui.label("Backend:");
                    egui::ComboBox::from_id_salt("render_backend")
                        .selected_text(self.backend.label())
                        .width(155.0)
                        .show_ui(ui, |ui| {
                            for b in RenderBackend::ALL {
                                ui.selectable_value(&mut self.backend, b, b.label());
                            }
                        });
                    ui.end_row();
                });

            if self.output_tab == RenderOutputTab::Video {
                ui.add_space(6.0);
                ui.separator();
                ui.strong("Video Settings");
                egui::Grid::new("render_video_grid")
                    .num_columns(2)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("Animation:");
                        egui::ComboBox::from_id_salt("render_video_mode")
                            .selected_text(self.video_anim.build_mode.label())
                            .width(155.0)
                            .show_ui(ui, |ui| {
                                for mode in VideoBuildAnimation::ALL {
                                    ui.selectable_value(&mut self.video_anim.build_mode, mode, mode.label());
                                }
                            });
                        ui.end_row();

                        if self.video_anim.build_mode != VideoBuildAnimation::None {
                            ui.label("Build Order:");
                            ui.horizontal(|ui| {
                                for order in VideoBuildOrder::ALL {
                                    ui.selectable_value(&mut self.video_anim.build_order, order, order.label());
                                }
                            });
                            ui.end_row();

                            if self.video_anim.build_order == VideoBuildOrder::ManualSteps {
                                ui.label("");
                                if manual_step_count > 1 {
                                    ui.small(
                                        egui::RichText::new(format!(
                                            "Using {manual_step_count} steps from model (0 STEP)"
                                        ))
                                        .weak(),
                                    );
                                } else {
                                    ui.small(
                                        egui::RichText::new("No 0 STEP markers in model — falling back to Auto").weak(),
                                    );
                                }
                                ui.end_row();
                            }

                            ui.label("Turntable:");
                            ui.checkbox(&mut self.video_anim.turntable, "Orbit while building");
                            ui.end_row();
                        }

                        if self.video_anim.orbits_camera() {
                            ui.label("Orbit:");
                            ui.horizontal(|ui| {
                                let is_1x =
                                    !self.video_custom_orbit && (self.video_anim.revolutions - 1.0).abs() < 0.01;
                                if ui.selectable_label(is_1x, "1×").clicked() {
                                    self.video_custom_orbit = false;
                                    self.video_anim.revolutions = 1.0;
                                }
                                let is_2x =
                                    !self.video_custom_orbit && (self.video_anim.revolutions - 2.0).abs() < 0.01;
                                if ui.selectable_label(is_2x, "2×").clicked() {
                                    self.video_custom_orbit = false;
                                    self.video_anim.revolutions = 2.0;
                                }
                                if ui.selectable_label(self.video_custom_orbit, "Custom").clicked() {
                                    self.video_custom_orbit = true;
                                }
                                if self.video_custom_orbit {
                                    ui.add(
                                        egui::DragValue::new(&mut self.video_anim.revolutions)
                                            .speed(0.1)
                                            .range(0.1..=1000.0)
                                            .suffix("×")
                                            .fixed_decimals(1),
                                    );
                                }
                            });
                            ui.end_row();

                            ui.label("Rotation:");
                            ui.horizontal(|ui| {
                                ui.selectable_value(&mut self.video_anim.clockwise, true, "CW");
                                ui.selectable_value(&mut self.video_anim.clockwise, false, "CCW");
                            });
                            ui.end_row();
                        }

                        ui.label("Duration:");
                        ui.add(
                            egui::Slider::new(&mut self.video_anim.duration_secs, 1.0..=30.0)
                                .clamping(egui::SliderClamping::Never)
                                .suffix("s")
                                .fixed_decimals(1),
                        );
                        if !self.video_anim.duration_secs.is_finite() || self.video_anim.duration_secs < 0.1 {
                            self.video_anim.duration_secs = 0.1;
                        }
                        ui.end_row();

                        ui.label("Frame Rate:");
                        ui.horizontal(|ui| {
                            for fps in [24u32, 30, 60] {
                                ui.selectable_value(&mut self.video_anim.fps, fps, format!("{fps} fps"));
                            }
                        });
                        ui.end_row();

                        ui.label("Format:");
                        egui::ComboBox::from_id_salt("render_video_format")
                            .selected_text(self.video_format.label())
                            .width(155.0)
                            .show_ui(ui, |ui| {
                                for fmt in VideoOutputFormat::ALL {
                                    ui.selectable_value(&mut self.video_format, fmt, fmt.label());
                                }
                            });
                        ui.end_row();
                    });

                ui.small(format!(
                    "Total: {} frames ({:.1}s @ {} fps)",
                    self.video_anim.total_frames(),
                    self.video_anim.duration_secs,
                    self.video_anim.fps
                ));
                if self.video_format == VideoOutputFormat::Mp4 && !ffmpeg_available() {
                    ui.small("ffmpeg not found on PATH — install ffmpeg or select PNG Image Sequence.");
                }
            }

            ui.add_space(6.0);
            ui.separator();
            ui.strong("Background & Studio Rig");
            egui::Grid::new("render_bg_grid")
                .num_columns(2)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    ui.label("Lighting Rig:");
                    let prev_studio = self.studio;
                    egui::ComboBox::from_id_salt("render_studio")
                        .selected_text(self.studio.label())
                        .width(155.0)
                        .show_ui(ui, |ui| {
                            for preset in StudioPreset::ALL {
                                ui.selectable_value(&mut self.studio, preset, preset.label());
                            }
                        });
                    if self.studio != prev_studio {
                        let def = self.studio.default_background_color();
                        self.background_color = def;
                        self.floor_color = def;
                    }
                    ui.end_row();

                    ui.label("Background:");
                    egui::ComboBox::from_id_salt("render_background")
                        .selected_text(self.background.label())
                        .width(155.0)
                        .show_ui(ui, |ui| {
                            for mode in BackgroundMode::ALL {
                                ui.selectable_value(&mut self.background, mode, mode.label());
                            }
                        });
                    ui.end_row();

                    if self.background != BackgroundMode::Environment {
                        ui.label("Bg Color:");
                        ui.color_edit_button_srgb(&mut self.background_color);
                        ui.end_row();
                    }

                    if self.background != BackgroundMode::SolidColor {
                        ui.label("Floor:");
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.show_floor, "Show");
                            if self.show_floor {
                                ui.color_edit_button_srgb(&mut self.floor_color);
                            }
                        });
                        ui.end_row();
                    }

                    if self.show_floor && self.background != BackgroundMode::SolidColor {
                        ui.label("Floor Distance:");
                        ui.add(
                            egui::Slider::new(&mut self.lighting.floor_distance_ldu, 0.0..=5000.0)
                                .clamping(egui::SliderClamping::Never)
                                .custom_formatter(|v, _| {
                                    if v <= 0.0 {
                                        "Infinite".to_owned()
                                    } else {
                                        format!("{v:.0} LDU")
                                    }
                                })
                                .custom_parser(|s| {
                                    let t = s.trim();
                                    if t.eq_ignore_ascii_case("inf") || t.eq_ignore_ascii_case("infinite") {
                                        Some(0.0)
                                    } else {
                                        t.trim_end_matches("LDU")
                                            .trim_end_matches("ldu")
                                            .trim()
                                            .parse::<f64>()
                                            .ok()
                                            .map(|v| v.max(0.0))
                                    }
                                }),
                        )
                        .on_hover_text(
                            "How far the studio floor extends from the model center before revealing the background (0 = Infinite)",
                        );
                        if !self.lighting.floor_distance_ldu.is_finite() || self.lighting.floor_distance_ldu < 0.0 {
                            self.lighting.floor_distance_ldu = 0.0;
                        }
                        ui.end_row();
                    }
                });

            // HDRI Environment loader (.hdr, .exr, .png, .jpg)
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.small_button("Load HDRI (.hdr/.exr)...").clicked() {
                    self.load_hdri_dialog();
                }
                if (self.hdri_map.is_some() || self.hdri_path.is_some()) && ui.small_button("Clear").clicked() {
                    self.hdri_path = None;
                    self.hdri_map = None;
                    self.hdri_pending = None;
                    self.hdri_warning = None;
                    self.hdri_generation = self.hdri_generation.wrapping_add(1);
                }
                if self.hdri_pending.is_some() {
                    ui.spinner();
                    ui.small("Loading HDRI...");
                }
            });
            if let Some(warning) = &self.hdri_warning {
                ui.colored_label(ui.visuals().warn_fg_color, warning);
            }
            if let Some(path) = &self.hdri_path {
                let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("HDRI");
                ui.small(format!("HDRI: {name}"));
                egui::Grid::new("render_hdri_grid")
                    .num_columns(2)
                    .spacing([8.0, 4.0])
                    .show(ui, |ui| {
                        ui.label("HDRI Rotation:");
                        ui.add(
                            egui::Slider::new(&mut self.lighting.hdri_rotation_deg, 0.0..=360.0)
                                .suffix("°")
                                .fixed_decimals(0),
                        );
                        ui.end_row();

                        ui.label("Horizon Tilt:")
                            .on_hover_text("Positive values pull the upper sky/clouds down into frame");
                        ui.add(
                            egui::Slider::new(&mut self.lighting.hdri_horizon_tilt_deg, -45.0..=45.0)
                                .suffix("°")
                                .fixed_decimals(0),
                        );
                        ui.end_row();

                        ui.label("Sky Brightness:")
                            .on_hover_text("Adjusts visible HDRI background brightness without changing brick lighting");
                        ui.add(
                            egui::Slider::new(&mut self.lighting.hdri_bg_brightness, 0.1..=3.0)
                                .suffix("×")
                                .fixed_decimals(2),
                        );
                        ui.end_row();
                    });
            }

            // Custom Floor Texture loader (.png, .jpg, .exr, .hdr)
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.small_button("Load Floor Texture...").clicked() {
                    self.load_floor_texture_dialog();
                }
                if (self.floor_texture.is_some() || self.floor_texture_path.is_some())
                    && ui.small_button("Clear").clicked()
                {
                    self.floor_texture_path = None;
                    self.floor_texture = None;
                    self.floor_pending = None;
                    self.floor_warning = None;
                    self.floor_tex_generation = self.floor_tex_generation.wrapping_add(1);
                }
                if self.floor_pending.is_some() {
                    ui.spinner();
                    ui.small("Loading texture...");
                }
            });
            if let Some(warning) = &self.floor_warning {
                ui.colored_label(ui.visuals().warn_fg_color, warning);
            }
            if let Some(path) = &self.floor_texture_path {
                let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("Texture");
                ui.small(format!("Floor: {name}"));
                ui.horizontal(|ui| {
                    ui.label("Tile Size:");
                    ui.add(
                        egui::Slider::new(&mut self.lighting.floor_tile_ldu, 40.0..=1000.0)
                            .suffix(" LDU")
                            .fixed_decimals(0),
                    );
                });
            }

            ui.add_space(6.0);
            ui.separator();
            ui.strong("Key Light & Material");

            // Interactive 2D Light Dome pad (click/drag sun to set Angle + Height visually).
            ui.horizontal(|ui| {
                self.ui_light_dome_pad(ui);
                ui.vertical(|ui| {
                    ui.small("Drag sun to aim");
                    ui.small(format!("Angle: {:.0}°", self.lighting.key_azimuth_deg));
                    ui.small(format!("Height: {:.0}°", self.lighting.key_elevation_deg));
                    if ui.small_button("Reset Lighting").clicked() {
                        self.lighting = PtLighting::default();
                    }
                });
            });

            ui.add_space(4.0);
            egui::Grid::new("render_lighting_grid")
                .num_columns(2)
                .spacing([8.0, 4.0])
                .show(ui, |ui| {
                    ui.label("Exposure (EV):");
                    ui.add(egui::Slider::new(&mut self.lighting.exposure_ev, -2.0..=2.0).fixed_decimals(2));
                    ui.end_row();

                    ui.label("Key Strength:");
                    ui.add(egui::Slider::new(&mut self.lighting.key_intensity, 0.0..=8.0).fixed_decimals(2));
                    ui.end_row();

                    ui.label("Light Angle:");
                    ui.add(
                        egui::Slider::new(&mut self.lighting.key_azimuth_deg, 0.0..=360.0)
                            .suffix("°")
                            .fixed_decimals(0),
                    );
                    ui.end_row();

                    ui.label("Light Height:");
                    ui.add(
                        egui::Slider::new(&mut self.lighting.key_elevation_deg, 0.0..=89.0)
                            .suffix("°")
                            .fixed_decimals(0),
                    );
                    ui.end_row();

                    ui.label("Softness:");
                    ui.add(egui::Slider::new(&mut self.lighting.shadow_softness, 0.0..=0.45).fixed_decimals(2));
                    ui.end_row();

                    ui.label("Shadow Contrast:");
                    ui.add(egui::Slider::new(&mut self.lighting.shadow_contrast, 0.0..=1.0).fixed_decimals(2));
                    ui.end_row();

                    ui.label("Ambient / Fill:");
                    ui.add(egui::Slider::new(&mut self.lighting.env_intensity, 0.0..=2.0).fixed_decimals(2));
                    ui.end_row();

                    ui.label("Brick Seams:");
                    ui.add(egui::Slider::new(&mut self.lighting.brick_seams, 0.0..=1.0).fixed_decimals(2));
                    ui.end_row();
                });
        });

        action.prefs_changed = self.to_preferences() != snapshot;
        action
    }

    /// Interactive circular Light Dome widget: outer rim = 10° elevation, center = 85° zenith.
    fn ui_light_dome_pad(&mut self, ui: &mut egui::Ui) {
        let size = Vec2::splat(96.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let center = rect.center();
        let radius = rect.width() * 0.44;

        if (resp.clicked() || resp.dragged())
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let delta = pos - center;
            let dist = delta.length().min(radius);
            let frac = (dist / radius).clamp(0.0, 1.0);
            self.lighting.key_elevation_deg = (89.0 - frac * 89.0).clamp(0.0, 89.0);
            if dist > 2.0 {
                // Up on pad = -Z (0°), right = +X (90°).
                let az = delta.x.atan2(-delta.y).to_degrees().rem_euclid(360.0);
                self.lighting.key_azimuth_deg = az;
            }
        }

        let p = ui.painter();
        p.circle_filled(center, radius + 3.0, Color32::from_rgb(24, 28, 36));
        p.circle_stroke(center, radius, Stroke::new(1.0, Color32::from_rgb(80, 90, 108)));
        p.circle_stroke(center, radius * 0.5, Stroke::new(0.8, Color32::from_rgb(52, 58, 72)));
        p.line_segment(
            [
                Pos2::new(center.x - radius, center.y),
                Pos2::new(center.x + radius, center.y),
            ],
            Stroke::new(0.6, Color32::from_rgb(52, 58, 72)),
        );
        p.line_segment(
            [
                Pos2::new(center.x, center.y - radius),
                Pos2::new(center.x, center.y + radius),
            ],
            Stroke::new(0.6, Color32::from_rgb(52, 58, 72)),
        );

        let az_rad = self.lighting.key_azimuth_deg.to_radians();
        let r_frac = ((89.0 - self.lighting.key_elevation_deg) / 89.0).clamp(0.0, 1.0);
        let sun_pos = center + Vec2::new(az_rad.sin() * r_frac * radius, -az_rad.cos() * r_frac * radius);
        p.line_segment([center, sun_pos], Stroke::new(1.5, Color32::from_rgb(250, 200, 80)));
        let halo_r = 5.0 + self.lighting.shadow_softness * 16.0;
        p.circle_filled(sun_pos, halo_r, Color32::from_rgba_unmultiplied(255, 210, 90, 55));
        p.circle_filled(sun_pos, 4.5, Color32::from_rgb(255, 220, 105));
    }

    /// Exact centered target-aspect-ratio rectangle inside `viewport_rect`.
    #[must_use]
    pub fn camera_frame_rect(&self, viewport_rect: Rect) -> Rect {
        fit_aspect_rect(viewport_rect.shrink(24.0), self.resolution.aspect())
    }

    /// Adjust `camera`'s vertical FOV (or orthographic half-height) so the Render Camera's exact
    /// vertical & horizontal framing lands pixel-for-pixel inside [`Self::camera_frame_rect`].
    #[must_use]
    pub fn viewport_camera_for_frame(&self, camera: Camera, viewport_rect: Rect) -> Camera {
        if !self.view_locked_to_camera {
            return camera;
        }
        let frame = self.camera_frame_rect(viewport_rect);
        let scale = (viewport_rect.height() / frame.height().max(1.0)).max(1.0);
        let mut adjusted = camera;
        adjusted.projection = match camera.projection {
            Projection::Perspective { fov_y_radians } => {
                let half_tan = (fov_y_radians * 0.5).tan() * scale;
                Projection::Perspective {
                    fov_y_radians: (2.0 * half_tan.atan()).min(std::f32::consts::PI - 0.05),
                }
            }
            Projection::Orthographic { half_height } => Projection::Orthographic {
                half_height: half_height * scale,
            },
        };
        adjusted
    }

    /// Draw the Render Mode viewport overlays inside `viewport_rect`:
    /// - Blender-style aspect-ratio passepartout when viewing through the Render Camera or previewing.
    /// - Live path-traced Preview/Render image inside the exact camera frame when active.
    /// - 3D Key Light direction indicator projected from `model_bounds` into the viewport.
    pub fn draw_viewport_overlay(
        &mut self,
        ctx: &egui::Context,
        viewport_rect: Rect,
        viewport_camera: &Camera,
        model_bounds: Option<(Vec3, Vec3)>,
    ) {
        let frame_rect = self.camera_frame_rect(viewport_rect);

        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::unique("render_viewport_overlay"),
        ));

        // 1. 3D Key Light direction ray & sun gizmo when in live 3D view.
        if !self.is_showing_overlay_image() {
            let (center, span) = match model_bounds {
                Some((min, max)) => ((min + max) * 0.5, (max - min).length().max(80.0)),
                None => (Vec3::ZERO, 120.0),
            };
            let key_dir = self.lighting.key_direction();
            let light_pos = center + key_dir * (span * 0.85);
            let ground_proj = Vec3::new(light_pos.x, model_bounds.map_or(0.0, |(_, max)| max.y), light_pos.z);

            let vp_aspect = viewport_rect.width() / viewport_rect.height().max(1.0);
            let vp = viewport_camera.view_proj(vp_aspect);
            if let (Some(p_center), Some(p_light)) = (
                project_to_viewport(vp, center, viewport_rect),
                project_to_viewport(vp, light_pos, viewport_rect),
            ) {
                painter.line_segment(
                    [p_center, p_light],
                    Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 210, 90, 170)),
                );
                if let Some(p_ground) = project_to_viewport(vp, ground_proj, viewport_rect) {
                    painter.line_segment(
                        [p_light, p_ground],
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 210, 90, 95)),
                    );
                    painter.circle_filled(p_ground, 3.0, Color32::from_rgba_unmultiplied(255, 210, 90, 140));
                }
                painter.circle_filled(p_light, 11.0, Color32::from_rgba_unmultiplied(255, 215, 100, 60));
                painter.circle_filled(p_light, 6.0, Color32::from_rgb(255, 220, 105));
                painter.circle_stroke(p_light, 6.0, Stroke::new(1.2, Color32::from_rgb(40, 30, 10)));
            }
        }

        // 2. Darkened passepartout + camera frame when viewing through the Render Camera or previewing.
        if self.view_locked_to_camera || self.is_showing_overlay_image() {
            let mask = Color32::from_rgba_unmultiplied(10, 12, 16, 175);
            // Top, bottom, left, right darkened bars outside `frame_rect`.
            painter.rect_filled(
                Rect::from_min_max(viewport_rect.min, Pos2::new(viewport_rect.max.x, frame_rect.min.y)),
                0.0,
                mask,
            );
            painter.rect_filled(
                Rect::from_min_max(Pos2::new(viewport_rect.min.x, frame_rect.max.y), viewport_rect.max),
                0.0,
                mask,
            );
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(viewport_rect.min.x, frame_rect.min.y),
                    Pos2::new(frame_rect.min.x, frame_rect.max.y),
                ),
                0.0,
                mask,
            );
            painter.rect_filled(
                Rect::from_min_max(
                    Pos2::new(frame_rect.max.x, frame_rect.min.y),
                    Pos2::new(viewport_rect.max.x, frame_rect.max.y),
                ),
                0.0,
                mask,
            );

            // 3. Render the path-traced Preview / Final image right inside `frame_rect`.
            if self.show_viewport_overlay_image
                && let Some(tex) = &self.preview_tex
            {
                let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                painter.image(tex.id(), frame_rect, uv, Color32::WHITE);
            }

            // Crisp camera frame border + label badge.
            painter.rect_stroke(
                frame_rect,
                0.0,
                Stroke::new(1.5, Color32::from_rgb(250, 185, 65)),
                egui::StrokeKind::Outside,
            );
            let (w, h) = self.resolution.dims();
            let badge = if self.show_viewport_overlay_image && self.in_progress && self.is_video_run {
                format!(
                    "Video · Frame {}/{} · {w}×{h}",
                    self.video_frame_done, self.video_frames_total
                )
            } else if self.show_viewport_overlay_image && self.in_progress {
                let kind = if self.is_preview_run { "Preview" } else { "Render" };
                format!("{kind} · {}/{} spp", self.samples_done, self.samples_target)
            } else if self.show_viewport_overlay_image && self.preview_tex.is_some() {
                format!("{} · {w}×{h}", self.status)
            } else {
                format!("Render Camera · {w}×{h}")
            };
            let galley = painter.layout_no_wrap(badge, egui::FontId::proportional(12.0), Color32::WHITE);
            let badge_rect = Rect::from_min_size(
                Pos2::new(frame_rect.left() + 6.0, frame_rect.top() - galley.size().y - 10.0),
                galley.size() + Vec2::new(10.0, 4.0),
            );
            painter.rect_filled(
                badge_rect,
                CornerRadius::same(4),
                Color32::from_rgba_unmultiplied(20, 24, 32, 220),
            );
            painter.galley(badge_rect.min + Vec2::new(5.0, 2.0), galley, Color32::WHITE);
        }
    }

    fn load_hdri_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Load HDRI / Environment Map")
            .add_filter(
                "Environment Images (*.hdr, *.exr, *.png, *.jpg, *.jpeg)",
                &["hdr", "HDR", "exr", "EXR", "png", "PNG", "jpg", "JPG", "jpeg", "JPEG"],
            )
            .pick_file()
        else {
            return;
        };
        self.status = format!("Loading HDRI {}...", path.display());
        self.spawn_asset_load(AssetKind::Hdri, path, true);
    }

    fn load_floor_texture_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Load Studio Floor Texture")
            .add_filter(
                "Image Textures (*.png, *.jpg, *.jpeg, *.exr, *.hdr)",
                &["png", "PNG", "jpg", "JPG", "jpeg", "JPEG", "exr", "EXR", "hdr", "HDR"],
            )
            .pick_file()
        else {
            return;
        };
        self.status = format!("Loading floor texture {}...", path.display());
        self.spawn_asset_load(AssetKind::FloorTexture, path, true);
    }

    fn save_png_dialog(&mut self, ctx: &egui::Context, default_save_stem: &str, default_dir: Option<&Path>) {
        let Some((w, h, ref rgba)) = self.latest_rgba else {
            return;
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save Rendered PNG")
            .set_file_name(format!("{default_save_stem}.png"))
            .add_filter("PNG Image (*.png)", &["png"]);
        if let Some(dir) = default_dir {
            dialog = dialog.set_directory(dir);
        }
        let Some(mut path) = dialog.save_file() else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("png");
        }
        let rgba = rgba.clone();
        let (tx, rx) = mpsc::channel();
        self.save_rx = Some(rx);
        self.status = format!("Saving {}...", path.display());
        let ctx = ctx.clone();
        thread::spawn(move || {
            let result = match encode_png(w, h, &rgba) {
                Ok(bytes) => fs::write(&path, bytes)
                    .map(|()| format!("Saved {}", path.display()))
                    .map_err(|err| format!("Failed to write {}: {err}", path.display())),
                Err(err) => Err(format!("Failed to encode PNG: {err}")),
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
}

fn ray_sphere_hit(ray: &Ray, center: Vec3, radius: f32) -> Option<f32> {
    let oc = ray.origin - center;
    let b = oc.dot(ray.direction);
    let c = oc.dot(oc) - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let sqrt_d = disc.sqrt();
    let t = -b - sqrt_d;
    if t > 0.0 {
        Some(t)
    } else {
        let t2 = -b + sqrt_d;
        (t2 > 0.0).then_some(t2)
    }
}

fn fit_aspect_rect(bounds: Rect, aspect: f32) -> Rect {
    let bw = bounds.width().max(1.0);
    let bh = bounds.height().max(1.0);
    let (w, h) = if bw / bh > aspect {
        (bh * aspect, bh)
    } else {
        (bw, bw / aspect)
    };
    Rect::from_center_size(bounds.center(), Vec2::new(w, h))
}

fn project_to_viewport(view_proj: quickbrick_core::Mat4, world: Vec3, viewport: Rect) -> Option<Pos2> {
    let clip = view_proj * world.extend(1.0);
    if clip.w <= 1e-4 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    let x = viewport.left() + (ndc.x * 0.5 + 0.5) * viewport.width();
    let y = viewport.top() + (0.5 - ndc.y * 0.5) * viewport.height();
    Some(Pos2::new(x, y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickbrick_core::Model;
    use quickbrick_ldraw::{CustomParts, open_any_model_bytes, save_model_mpd_with_custom_parts};

    #[test]
    fn global_hdri_and_auto_camera_are_not_lossy_but_point_lights_and_moved_camera_are() {
        let mut dialog = RenderDialog::default();
        let prefs = RenderPreferences {
            hdri_path: Some(PathBuf::from("/nonexistent/qb-test-studio.hdr")),
            floor_texture_path: Some(PathBuf::from("/nonexistent/qb-test-floor.jpg")),
            ..RenderPreferences::default()
        };
        dialog.apply_preferences(&prefs, "");
        // Entering Render mode auto-initialises the camera from the viewport.
        dialog.ensure_camera_initialised(Camera::default());
        assert!(
            !dialog.has_lossy_render_state(),
            "fresh doc with global HDRI is not lossy"
        );

        let mut with_light = RenderDialog::default();
        assert!(with_light.add_point_light(Vec3::new(0.0, -40.0, 0.0)));
        assert!(with_light.has_lossy_render_state());

        dialog.translate_camera(Vec3::new(10.0, 0.0, 0.0));
        assert!(
            dialog.has_lossy_render_state(),
            "a moved Render Camera is per-document state"
        );
        dialog.reset_for_new_model();
        assert!(!dialog.has_lossy_render_state());
    }

    #[test]
    fn duplicate_light_names_skip_names_in_use() {
        let mut dialog = RenderDialog::default();
        for _ in 0..3 {
            assert!(dialog.add_point_light(Vec3::ZERO));
        }
        // Lights 1, 2, 3; delete "Point Light 2", then duplicate light 1 twice.
        assert!(dialog.delete_point_light(1));
        assert!(dialog.duplicate_point_light(0));
        assert!(dialog.duplicate_point_light(0));
        let names: Vec<&str> = dialog.point_lights.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            names,
            ["Point Light 1", "Point Light 3", "Point Light 2", "Point Light 4"]
        );
    }

    #[test]
    fn loading_too_many_point_lights_truncates_with_a_warning() {
        let light = ScenePointLight {
            name: "L".to_owned(),
            position: [0.0; 3],
            color: [255, 255, 255],
            intensity: 1.0,
            radius: 1.0,
        };
        let state = ModelRenderState {
            version: default_render_state_version(),
            camera: SavedCamera::from(Camera::default()),
            settings: RenderPreferences::default(),
            point_lights: vec![light; MAX_PT_POINT_LIGHTS + 3],
        };
        let mut dialog = RenderDialog::default();
        let warning = dialog.apply_model_render_state(&state);
        assert_eq!(dialog.point_lights.len(), MAX_PT_POINT_LIGHTS);
        assert!(warning.is_some());
    }

    #[test]
    fn model_render_meta_round_trips_in_mpd() {
        let dialog = RenderDialog {
            render_camera: Camera {
                target: Vec3::new(12.5, -40.0, 8.25),
                distance: 420.0,
                yaw: 1.15,
                pitch: 0.42,
                projection: Projection::Perspective {
                    fov_y_radians: 38.0_f32.to_radians(),
                },
                near: 1.0,
                far: 20_000.0,
            },
            camera_initialised: true,
            resolution: ResolutionPreset::FullHd1080,
            samples: 256,
            studio: StudioPreset::OutdoorDaylight,
            background: BackgroundMode::Environment,
            show_floor: false,
            lighting: PtLighting {
                exposure_ev: -0.35,
                key_intensity: 4.2,
                key_azimuth_deg: 123.5,
                key_elevation_deg: 48.0,
                shadow_softness: 0.05,
                shadow_contrast: 0.65,
                env_intensity: 0.85,
                brick_seams: 0.75,
                hdri_rotation_deg: 90.0,
                hdri_horizon_tilt_deg: 18.0,
                hdri_bg_brightness: 0.55,
                floor_tile_ldu: 320.0,
                floor_distance_ldu: 900.0,
            },
            hdri_path: Some(PathBuf::from("/tmp/studio_test.hdr")),
            floor_texture_path: Some(PathBuf::from("/tmp/cobblestone.jpg")),
            point_lights: vec![ScenePointLight {
                name: "Bell Window".to_owned(),
                position: [10.0, -80.0, 20.0],
                color: [255, 170, 75],
                intensity: 14.5,
                radius: 8.0,
            }],
            ..Default::default()
        };

        let state = dialog
            .export_model_render_state()
            .expect("initialised camera exports state");
        let base_mpd =
            save_model_mpd_with_custom_parts(&Model::new(), "bell_tower.mpd", &CustomParts::default()).unwrap();
        let saved_mpd = inject_render_meta(&base_mpd, &state);

        // Must remain a valid LDraw MPD readable by quickbrick-ldraw.
        let (_model, _fmt) = open_any_model_bytes(saved_mpd.as_bytes(), Some("bell_tower.mpd")).expect("valid MPD");

        let parsed = extract_render_meta(saved_mpd.as_bytes()).expect("meta line extracted");
        assert_eq!(parsed, state);

        let mut restored = RenderDialog::default();
        restored.apply_model_render_state(&parsed);
        assert!(restored.camera_initialised);
        assert_eq!(restored.render_camera.target, dialog.render_camera.target);
        assert!((restored.render_camera.distance - dialog.render_camera.distance).abs() < 1e-4);
        assert!((restored.render_camera.yaw - dialog.render_camera.yaw).abs() < 1e-4);
        assert!((restored.render_camera.pitch - dialog.render_camera.pitch).abs() < 1e-4);
        assert_eq!(restored.resolution, ResolutionPreset::FullHd1080);
        assert_eq!(restored.samples, 256);
        assert_eq!(restored.studio, StudioPreset::OutdoorDaylight);
        assert_eq!(restored.background, BackgroundMode::Environment);
        assert!(!restored.show_floor);
        assert!((restored.lighting.key_intensity - 4.2).abs() < 1e-4);
        assert!((restored.lighting.key_azimuth_deg - 123.5).abs() < 1e-4);
        assert!((restored.lighting.key_elevation_deg - 48.0).abs() < 1e-4);
        assert!((restored.lighting.shadow_softness - 0.05).abs() < 1e-4);
        assert!((restored.lighting.shadow_contrast - 0.65).abs() < 1e-4);
        assert!((restored.lighting.hdri_rotation_deg - 90.0).abs() < 1e-4);
        assert!((restored.lighting.hdri_horizon_tilt_deg - 18.0).abs() < 1e-4);
        assert!((restored.lighting.hdri_bg_brightness - 0.55).abs() < 1e-4);
        assert!((restored.lighting.floor_tile_ldu - 320.0).abs() < 1e-4);
        assert!((restored.lighting.floor_distance_ldu - 900.0).abs() < 1e-4);
        assert_eq!(restored.point_lights, dialog.point_lights);
    }

    fn sample_state() -> ModelRenderState {
        ModelRenderState {
            version: 1,
            camera: SavedCamera::from(Camera::default()),
            settings: RenderPreferences::default(),
            point_lights: Vec::new(),
        }
    }

    #[test]
    fn extract_render_meta_handles_multibyte_comment_lines() {
        // Multi-byte comments shorter than / straddling 5 bytes must not panic on slicing.
        let mpd = "0 FILE main.mpd\n0 Автор\n0 日本語\n0 é\n0 Name: main.mpd\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n";
        assert!(extract_render_meta(mpd.as_bytes()).is_none());
        let state = sample_state();
        let saved = inject_render_meta(mpd, &state);
        assert_eq!(extract_render_meta(saved.as_bytes()), Some(state));
    }

    #[test]
    fn inject_render_meta_keeps_title_first_after_file_header() {
        let base_mpd = save_model_mpd_with_custom_parts(&Model::new(), "tower.mpd", &CustomParts::default()).unwrap();
        let state = sample_state();
        let saved = inject_render_meta(&base_mpd, &state);
        let lines: Vec<&str> = saved.lines().collect();
        assert_eq!(lines[0], "0 FILE tower.mpd");
        assert_eq!(lines[1], "0 tower.mpd");
        let meta_idx = lines
            .iter()
            .position(|l| l.starts_with(QUICKBRICK_RENDER_META_PREFIX))
            .expect("meta line present");
        // Every line between the title and the meta line is a header meta line.
        assert!(meta_idx >= 2);
        assert!(lines[2..meta_idx].iter().all(|l| is_header_meta_line(l)), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("0 Author:")));
        assert!(
            lines[..meta_idx].iter().any(|l| l.starts_with("0 Author:")),
            "meta must follow the header block: {lines:?}"
        );
        let (_model, _fmt) = open_any_model_bytes(saved.as_bytes(), Some("tower.mpd")).expect("valid MPD");
        assert_eq!(extract_render_meta(saved.as_bytes()), Some(state));
    }

    #[test]
    fn inject_render_meta_crlf_and_no_file_header() {
        let ldr = "0 Title\r\n0 Name: a.ldr\r\n1 16 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\r\n";
        let state = sample_state();
        let saved = inject_render_meta(ldr, &state);
        let lines: Vec<&str> = saved.split("\r\n").collect();
        assert_eq!(lines[0], "0 Title");
        assert_eq!(lines[1], "0 Name: a.ldr");
        assert!(lines[2].starts_with(QUICKBRICK_RENDER_META_PREFIX));
        assert!(lines[3].starts_with("1 16"));
        assert_eq!(extract_render_meta(saved.as_bytes()), Some(state));
    }

    #[test]
    fn extract_render_meta_reads_legacy_placement_and_missing_meta() {
        let state = sample_state();
        let json = serde_json::to_string(&state).expect("serialise");
        // Older builds put the meta directly after `0 FILE`.
        let legacy = format!("0 FILE m.mpd\n{QUICKBRICK_RENDER_META_PREFIX}{json}\n0 m.mpd\n0 Name: m.mpd\n");
        assert_eq!(extract_render_meta(legacy.as_bytes()), Some(state));
        assert!(extract_render_meta(b"0 FILE m.mpd\n0 m.mpd\n0 Name: m.mpd\n").is_none());
    }

    fn wait_for_assets(dialog: &mut RenderDialog) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while dialog.assets_loading() && Instant::now() < deadline {
            dialog.poll_assets();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!dialog.assets_loading(), "asset load did not finish");
    }

    #[test]
    fn missing_saved_asset_paths_are_kept_with_warning() {
        let missing_hdri = PathBuf::from("/nonexistent/qb-test/missing.hdr");
        let missing_floor = PathBuf::from("/nonexistent/qb-test/missing.png");
        let prefs = RenderPreferences {
            hdri_path: Some(missing_hdri.clone()),
            floor_texture_path: Some(missing_floor.clone()),
            ..RenderPreferences::default()
        };
        let mut dialog = RenderDialog::default();
        dialog.apply_preferences(&prefs, "");
        // Path is kept immediately (load runs off the UI thread) and after the failure.
        assert_eq!(dialog.to_preferences().hdri_path, Some(missing_hdri.clone()));
        wait_for_assets(&mut dialog);
        assert!(dialog.hdri_map.is_none() && dialog.floor_texture.is_none());
        assert!(dialog.hdri_warning.is_some() && dialog.floor_warning.is_some());
        assert!(dialog.error.is_none(), "missing saved asset is a warning, not an error");
        let saved = dialog.to_preferences();
        assert_eq!(saved.hdri_path, Some(missing_hdri));
        assert_eq!(saved.floor_texture_path, Some(missing_floor));
    }

    #[test]
    fn saved_asset_loads_on_worker_and_restarts_running_render() {
        let dir = std::env::temp_dir().join(format!("qb-render-dialog-asset-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let png_path = dir.join("env.png");
        let png = encode_png(2, 2, &[200u8; 16]).expect("encode png");
        fs::write(&png_path, png).expect("write png");

        let prefs = RenderPreferences {
            hdri_path: Some(png_path.clone()),
            ..RenderPreferences::default()
        };
        let mut dialog = RenderDialog::default();
        let generation = dialog.hdri_generation;
        dialog.in_progress = true; // pretend a render is running when the map arrives
        dialog.apply_preferences(&prefs, "");
        wait_for_assets(&mut dialog);
        assert!(dialog.hdri_map.is_some());
        assert_ne!(
            dialog.hdri_generation, generation,
            "scene key changes so the BVH/env rebuilds"
        );
        assert!(dialog.restart_after_asset, "running render restarts with the new map");
        assert!(dialog.hdri_warning.is_none());

        // A load superseded by Clear is dropped.
        dialog.spawn_asset_load(AssetKind::Hdri, png_path, false);
        dialog.hdri_pending = None;
        dialog.hdri_map = None;
        thread::sleep(Duration::from_millis(200));
        dialog.poll_assets();
        assert!(dialog.hdri_map.is_none());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn asset_arriving_during_a_video_does_not_restart_it() {
        let dir = std::env::temp_dir().join(format!("qb-render-dialog-video-asset-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let png_path = dir.join("tex.png");
        fs::write(&png_path, encode_png(2, 2, &[200u8; 16]).expect("encode png")).expect("write png");

        let mut dialog = RenderDialog {
            in_progress: true,
            is_video_run: true,
            ..RenderDialog::default()
        };
        dialog.spawn_asset_load(AssetKind::Hdri, png_path.clone(), true);
        dialog.spawn_asset_load(AssetKind::FloorTexture, png_path, true);
        wait_for_assets(&mut dialog);
        assert!(dialog.hdri_map.is_some() && dialog.floor_texture.is_some());
        assert!(!dialog.restart_after_asset);
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    fn video_frame(frame_done: u32) -> RenderMsg {
        RenderMsg::VideoFrame {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
            frame_done,
            frames_total: 100,
            backend_label: String::new(),
            fallback_notice: None,
            elapsed: Duration::ZERO,
        }
    }

    #[test]
    fn undrained_frames_do_not_pile_up_and_the_final_message_arrives_last() {
        let (tx, rx) = render_channel();
        for frame in 1..=100 {
            tx.send(video_frame(frame));
        }
        tx.send(RenderMsg::VideoDone {
            message: "saved".to_owned(),
            frames_done: 100,
            frames_total: 100,
            elapsed: Duration::ZERO,
            cancelled: false,
        });
        let msgs = rx.drain();
        assert_eq!(msgs.len(), 2, "one frame and the final message");
        assert!(matches!(msgs[0], RenderMsg::VideoFrame { frame_done: 100, .. }));
        assert!(matches!(msgs[1], RenderMsg::VideoDone { .. }));
        assert!(rx.drain().is_empty());

        tx.send(video_frame(1));
        tx.send(RenderMsg::Error("boom".to_owned()));
        assert!(matches!(
            rx.drain()[..],
            [RenderMsg::VideoFrame { .. }, RenderMsg::Error(_)]
        ));
    }

    #[test]
    fn settings_without_a_floor_colour_use_the_background_colour() {
        let prefs: RenderPreferences =
            serde_json::from_str(r#"{"background_color": [10, 20, 30]}"#).expect("old settings");
        let mut dialog = RenderDialog::default();
        dialog.apply_preferences(&prefs, "");
        assert_eq!(dialog.floor_color, [10, 20, 30]);

        // A saved floor colour survives the round trip.
        dialog.floor_color = [1, 2, 3];
        let json = serde_json::to_string(&dialog.to_preferences()).expect("serialise");
        let mut restored = RenderDialog::default();
        restored.apply_preferences(&serde_json::from_str(&json).expect("parse"), "");
        assert_eq!(restored.floor_color, [1, 2, 3]);
        assert_eq!(restored.background_color, [10, 20, 30]);
    }

    #[test]
    fn extract_render_meta_ignores_subfile_headers() {
        let mpd = "0 FILE main.mpd\n0 Name: main.mpd\n0 FILE sub.ldr\n0 !QUICKBRICK RENDER {\"version\":1,\"camera\":{\"target\":[0,0,0],\"distance\":100,\"yaw\":0,\"pitch\":0}}\n";
        assert!(extract_render_meta(mpd.as_bytes()).is_none());
    }
}
