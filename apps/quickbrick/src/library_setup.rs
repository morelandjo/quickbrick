//! First-run LDraw parts library download and path-selection UI.
//!
//! Runs downloads and ZIP indexing on a background thread so the viewport stays responsive,
//! reusing `quickbrick_ldraw::download_zip_resumable_cancellable` (resumable `.part` transfers +
//! CRC check). The last successfully loaded library path is remembered in a small text file
//! (`<data dir>/quickbrick/library-path.txt`) so it is found again on the next start.

use eframe::egui;
use quickbrick_core::ColorTable;
use quickbrick_ldraw::{
    DownloadError, DownloadProgress, LDRAW_COMPLETE_ZIP_URL, LDRAW_UNOFFICIAL_ZIP_URL, LibrarySource, PartIndex,
    default_custom_parts_dir, default_unofficial_library_path, default_user_library_dir, default_user_library_path,
    download_zip_resumable_cancellable,
};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;

/// File name (in the per-user QuickBrick data dir) that remembers the last loaded library path.
const REMEMBERED_PATH_FILE: &str = "library-path.txt";

/// A ready-to-use LDraw library produced by the background setup worker.
pub struct LoadedLibrary {
    pub index: PartIndex,
    pub colors: ColorTable,
    pub source_path: PathBuf,
    /// Non-fatal problem found while loading (for example an unreadable `LDConfig.ldr`).
    pub warning: Option<String>,
}

/// Visible progress/error state of [`LibrarySetup`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LibrarySetupStatus {
    #[default]
    Idle,
    Downloading {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        dest: PathBuf,
    },
    Indexing {
        path: PathBuf,
    },
    /// The user cancelled a download; the `.part` file is kept so the next download resumes.
    Cancelled,
    Failed(String),
}

enum SetupEvent {
    Progress(DownloadProgress),
    Indexing(PathBuf),
    Ready(Box<LoadedLibrary>),
    Cancelled,
    Failed(String),
}

/// Manages background downloading/indexing of the official LDraw parts library and its UI.
#[derive(Default)]
pub struct LibrarySetup {
    status: LibrarySetupStatus,
    path_input: String,
    rx: Option<mpsc::Receiver<SetupEvent>>,
    window_open: bool,
    /// Cancel flag shared with the running download thread (a fresh one per download).
    cancel: Arc<AtomicBool>,
    /// Path of the library currently loaded in the app, if any.
    loaded_path: Option<PathBuf>,
    /// User-added custom part library ZIPs or folders layered behind the official library.
    extra_libraries: Vec<PathBuf>,
    /// Set to `true` when `extra_libraries` changed via the UI and should be persisted.
    extra_libraries_dirty: bool,
    /// The user clicked "Re-download" and has not yet confirmed or backed out.
    confirm_redownload: bool,
    /// The user clicked "Remove" for `ldrawunf.zip` and has not yet confirmed or backed out.
    confirm_remove_unofficial: bool,
    /// Picked `.dat` files waiting for the user to confirm overwriting existing custom parts.
    pending_import: Option<Vec<PathBuf>>,
    /// Outcome of the last part import (replaced files, official-name collisions, failures).
    import_notice: Option<String>,
    /// Lowercase ids of parts in the loaded library that win over a custom part of the same name
    /// (the custom-parts folder's own files are excluded). Snapshot taken when a library loads.
    shadowing_ids: HashSet<String>,
}

impl LibrarySetup {
    pub fn open_window(&mut self) {
        self.window_open = true;
        self.confirm_redownload = false;
        self.confirm_remove_unofficial = false;
        self.pending_import = None;
    }

    /// Record which library the app has loaded, shown in the dialog.
    pub fn set_loaded_path(&mut self, path: Option<PathBuf>) {
        self.loaded_path = path;
    }

    /// Set the list of user-imported custom library ZIPs/folders (loaded from preferences).
    pub fn set_extra_libraries(&mut self, paths: Vec<PathBuf>) {
        self.extra_libraries = paths;
        self.extra_libraries_dirty = false;
    }

    /// Return the updated `extra_libraries` list once when modified through the UI.
    pub fn take_extra_libraries_changed(&mut self) -> Option<Vec<PathBuf>> {
        if self.extra_libraries_dirty {
            self.extra_libraries_dirty = false;
            Some(self.extra_libraries.clone())
        } else {
            None
        }
    }

    /// Destination path for the optional LDraw Unofficial Parts archive (`ldrawunf.zip`).
    pub fn default_unofficial_path() -> PathBuf {
        default_unofficial_library_path().unwrap_or_else(|| PathBuf::from("ldraw/ldrawunf.zip"))
    }

    /// Default folder for standalone user custom `.dat` parts.
    pub fn default_custom_dir() -> PathBuf {
        default_custom_parts_dir().unwrap_or_else(|| PathBuf::from("custom-parts"))
    }

    /// Ask the running download to stop. It stops between reads and keeps the `.part` file.
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    fn cancel_requested(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// True when a download would replace a library the user already has.
    fn library_exists(&self) -> bool {
        self.loaded_path.is_some() || Self::default_download_path().exists()
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.status,
            LibrarySetupStatus::Downloading { .. } | LibrarySetupStatus::Indexing { .. }
        )
    }

    /// Destination path used by the one-click download button.
    pub fn default_download_path() -> PathBuf {
        default_user_library_path().unwrap_or_else(|| PathBuf::from("ldraw/complete.zip"))
    }

    /// Drain background worker events and return a [`LoadedLibrary`] once ready.
    pub fn poll(&mut self) -> Option<LoadedLibrary> {
        let mut ready = None;
        let mut finished = false;

        if let Some(rx) = &self.rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    SetupEvent::Progress(p) => {
                        if let LibrarySetupStatus::Downloading { dest, .. } = &self.status {
                            let dest = dest.clone();
                            self.status = LibrarySetupStatus::Downloading {
                                downloaded_bytes: p.downloaded_bytes,
                                total_bytes: p.total_bytes,
                                dest,
                            };
                        }
                    }
                    SetupEvent::Indexing(path) => {
                        self.status = LibrarySetupStatus::Indexing { path };
                    }
                    SetupEvent::Ready(loaded) => {
                        self.status = LibrarySetupStatus::Idle;
                        self.window_open = false;
                        self.shadowing_ids = snapshot_shadowing_ids(&loaded.index, &Self::default_custom_dir());
                        ready = Some(*loaded);
                        finished = true;
                    }
                    SetupEvent::Cancelled => {
                        self.status = LibrarySetupStatus::Cancelled;
                        finished = true;
                    }
                    SetupEvent::Failed(msg) => {
                        self.status = LibrarySetupStatus::Failed(msg);
                        finished = true;
                    }
                }
            }
        }

        if finished {
            self.rx = None;
        }
        ready
    }

    /// Start a resumable background download of the official LDraw `complete.zip` and index it.
    pub fn start_download(&mut self, egui_ctx: egui::Context) {
        if self.is_busy() {
            return;
        }
        let dest = Self::default_download_path();
        let extras = self.extra_libraries.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.confirm_redownload = false;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Arc::clone(&cancel);
        self.status = LibrarySetupStatus::Downloading {
            downloaded_bytes: 0,
            total_bytes: None,
            dest: dest.clone(),
        };

        thread::spawn(move || {
            let progress_tx = tx.clone();
            let progress_ctx = egui_ctx.clone();
            let result = download_zip_resumable_cancellable(LDRAW_COMPLETE_ZIP_URL, &dest, &cancel, move |p| {
                let _ = progress_tx.send(SetupEvent::Progress(p));
                progress_ctx.request_repaint();
            });
            match result {
                Ok(dl) => {
                    let _ = tx.send(SetupEvent::Indexing(dl.path.clone()));
                    egui_ctx.request_repaint();
                    index_and_send(LibrarySource::Zip(dl.path), &extras, &tx, &egui_ctx);
                }
                Err(DownloadError::Cancelled) => {
                    let _ = tx.send(SetupEvent::Cancelled);
                    egui_ctx.request_repaint();
                }
                Err(err) => {
                    let _ = tx.send(SetupEvent::Failed(format!(
                        "Download failed: {err}. Click Retry Download to resume."
                    )));
                    egui_ctx.request_repaint();
                }
            }
        });
    }

    /// Download the optional LDraw Unofficial Parts archive (`ldrawunf.zip`, CC BY 4.0) and
    /// re-index the loaded library with it merged as an overlay.
    pub fn start_download_unofficial(&mut self, egui_ctx: egui::Context) {
        if self.is_busy() {
            return;
        }
        let Some(primary_path) = self.loaded_path.clone() else {
            self.status = LibrarySetupStatus::Failed(
                "Load or download the official LDraw library before adding Unofficial Parts.".to_owned(),
            );
            return;
        };
        let dest = Self::default_unofficial_path();
        let extras = self.extra_libraries.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Arc::clone(&cancel);
        self.status = LibrarySetupStatus::Downloading {
            downloaded_bytes: 0,
            total_bytes: None,
            dest: dest.clone(),
        };

        thread::spawn(move || {
            let progress_tx = tx.clone();
            let progress_ctx = egui_ctx.clone();
            let result = download_zip_resumable_cancellable(LDRAW_UNOFFICIAL_ZIP_URL, &dest, &cancel, move |p| {
                let _ = progress_tx.send(SetupEvent::Progress(p));
                progress_ctx.request_repaint();
            });
            match result {
                Ok(_) => {
                    let _ = tx.send(SetupEvent::Indexing(primary_path.clone()));
                    egui_ctx.request_repaint();
                    match LibrarySource::from_path(&primary_path) {
                        Ok(source) => index_and_send(source, &extras, &tx, &egui_ctx),
                        Err(err) => {
                            let _ = tx.send(SetupEvent::Failed(format!("Failed to reload primary library ({err})")));
                            egui_ctx.request_repaint();
                        }
                    }
                }
                Err(DownloadError::Cancelled) => {
                    let _ = tx.send(SetupEvent::Cancelled);
                    egui_ctx.request_repaint();
                }
                Err(err) => {
                    let _ = tx.send(SetupEvent::Failed(format!("Unofficial parts download failed: {err}.")));
                    egui_ctx.request_repaint();
                }
            }
        });
    }

    /// Load and index an existing local `complete.zip` or unpacked LDraw folder in the background.
    pub fn start_load_path(&mut self, path: PathBuf, egui_ctx: egui::Context) {
        if self.is_busy() {
            return;
        }
        let extras = self.extra_libraries.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.status = LibrarySetupStatus::Indexing { path: path.clone() };

        thread::spawn(move || match LibrarySource::from_path(&path) {
            Ok(source) => index_and_send(source, &extras, &tx, &egui_ctx),
            Err(err) => {
                let _ = tx.send(SetupEvent::Failed(format!("Not a valid LDraw zip or folder ({err})")));
                egui_ctx.request_repaint();
            }
        });
    }

    /// Re-index the currently loaded primary library with all overlays (unofficial + custom).
    fn reload_current_library(&mut self, egui_ctx: egui::Context) {
        if let Some(primary) = self.loaded_path.clone() {
            self.start_load_path(primary, egui_ctx);
        }
    }

    /// Copy `files` into the custom parts folder, record a notice for replaced files, official-name
    /// collisions and failures, and reload the library if anything was copied.
    fn run_import(&mut self, files: &[PathBuf], custom_dir: &Path, egui_ctx: &egui::Context) {
        let outcome = import_dat_files(files, custom_dir);
        let collisions = official_collisions(&self.shadowing_ids, &outcome.copied);
        self.import_notice = outcome.notice(&collisions);
        if !outcome.copied.is_empty() {
            self.reload_current_library(egui_ctx.clone());
        }
    }

    /// Render the inline library setup controls (used in the empty Parts panel and setup dialog).
    pub fn ui_contents(&mut self, ui: &mut egui::Ui) {
        let egui_ctx = ui.ctx().clone();
        ui.heading("LDraw Parts Library");
        ui.add_space(4.0);
        ui.label(
            "QuickBrick uses the official LDraw parts library (~130 MB, CC BY 4.0 / CC BY 2.0 (older parts)) \
             for parts and meshes.",
        );
        ui.add_space(4.0);
        match &self.loaded_path {
            Some(path) => ui.small(format!("Current library: {}", path.display())),
            None => ui.small("No library loaded"),
        };
        ui.add_space(6.0);

        match &self.status {
            LibrarySetupStatus::Idle => {
                self.ui_download_button(ui, &egui_ctx);
                self.ui_existing_path(ui, &egui_ctx);
                if self.loaded_path.is_some() {
                    self.ui_additional_libraries(ui, &egui_ctx);
                }
            }
            LibrarySetupStatus::Cancelled => {
                ui.label("Download cancelled");
                ui.add_space(4.0);
                if ui.button("Resume Download").clicked() {
                    self.start_download(egui_ctx.clone());
                }
                self.ui_existing_path(ui, &egui_ctx);
            }
            LibrarySetupStatus::Downloading {
                downloaded_bytes,
                total_bytes,
                dest,
            } => {
                let dl_mib = bytes_to_mib(*downloaded_bytes);
                if let Some(total) = *total_bytes
                    && total > 0
                {
                    let frac = (*downloaded_bytes as f32 / total as f32).clamp(0.0, 1.0);
                    let total_mib = bytes_to_mib(total);
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .text(format!("Downloading: {dl_mib:.1} / {total_mib:.1} MiB"))
                            .animate(true),
                    );
                } else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Downloading: {dl_mib:.1} MiB..."));
                    });
                }
                ui.small(format!("Destination: {}", dest.display()));
                ui.add_space(4.0);
                if self.cancel_requested() {
                    ui.add_enabled(false, egui::Button::new("Cancelling..."));
                } else if ui.button("Cancel").clicked() {
                    self.request_cancel();
                }
            }
            LibrarySetupStatus::Indexing { path } => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Indexing LDraw parts library...");
                });
                ui.small(path.display().to_string());
            }
            LibrarySetupStatus::Failed(err) => {
                ui.colored_label(egui::Color32::from_rgb(235, 95, 95), err);
                ui.add_space(4.0);
                if ui.button("Retry Download").clicked() {
                    self.start_download(egui_ctx.clone());
                }
                self.ui_existing_path(ui, &egui_ctx);
            }
        }
    }

    /// Render the floating **LDraw Parts Library** dialog when opened from the File menu.
    pub fn ui_window(&mut self, ctx: &egui::Context) {
        if !self.window_open {
            return;
        }
        let mut open = self.window_open;
        egui::Window::new("LDraw Parts Library")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(360.0)
            .show(ctx, |ui| {
                self.ui_contents(ui);
            });
        self.window_open = open;
    }

    /// One-click download on first run; a confirm step when a library already exists.
    fn ui_download_button(&mut self, ui: &mut egui::Ui, egui_ctx: &egui::Context) {
        let dest = Self::default_download_path();
        if !self.library_exists() {
            if ui.button("Download Official LDraw Library").clicked() {
                self.start_download(egui_ctx.clone());
            }
        } else if !self.confirm_redownload {
            if ui.button("Re-download Official LDraw Library").clicked() {
                self.confirm_redownload = true;
            }
        } else {
            ui.label(format!(
                "This downloads ~130 MB again and replaces {} when it finishes.",
                dest.display()
            ));
            ui.horizontal(|ui| {
                if ui.button("Confirm re-download").clicked() {
                    self.start_download(egui_ctx.clone());
                }
                if ui.button("Keep current library").clicked() {
                    self.confirm_redownload = false;
                }
            });
        }
        ui.small(format!("Saves to {}", dest.display()));
    }

    fn ui_existing_path(&mut self, ui: &mut egui::Ui, egui_ctx: &egui::Context) {
        ui.add_space(8.0);
        ui.separator();
        ui.label("Or load an existing complete.zip / ldraw folder:");
        ui.horizontal(|ui| {
            let enter = ui
                .add(
                    egui::TextEdit::singleline(&mut self.path_input)
                        .hint_text("/path/to/complete.zip or ldraw/")
                        .desired_width(170.0),
                )
                .lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (ui.button("Load").clicked() || enter) && !self.path_input.trim().is_empty() {
                let p = PathBuf::from(self.path_input.trim());
                self.start_load_path(p, egui_ctx.clone());
            }
        });
    }

    fn ui_additional_libraries(&mut self, ui: &mut egui::Ui, egui_ctx: &egui::Context) {
        ui.add_space(8.0);
        ui.separator();
        ui.strong("Unofficial & Custom Parts");
        ui.add_space(4.0);

        // 1. Official LDraw Unofficial Parts archive (ldrawunf.zip, CC BY 4.0)
        let unf_path = Self::default_unofficial_path();
        let unf_installed = unf_path.is_file();
        ui.horizontal(|ui| {
            let label = if unf_installed {
                "Update Unofficial Parts (ldrawunf.zip)"
            } else {
                "Download Unofficial Parts (ldrawunf.zip)"
            };
            if ui
                .button(label)
                .on_hover_text("Optional LDraw Unofficial Parts archive (CC BY 4.0) with newer in-review parts.")
                .clicked()
            {
                self.start_download_unofficial(egui_ctx.clone());
            }
            if unf_installed
                && !self.confirm_remove_unofficial
                && ui
                    .small_button("Remove")
                    .on_hover_text("Delete local ldrawunf.zip and reload")
                    .clicked()
            {
                self.confirm_remove_unofficial = true;
            }
        });
        if !unf_installed {
            self.confirm_remove_unofficial = false;
        } else if self.confirm_remove_unofficial {
            ui.label(format!("This deletes {} and reloads the library.", unf_path.display()));
            ui.horizontal(|ui| {
                if ui.button("Confirm remove").clicked() {
                    let _ = fs::remove_file(&unf_path);
                    self.confirm_remove_unofficial = false;
                    self.reload_current_library(egui_ctx.clone());
                }
                if ui.button("Keep").clicked() {
                    self.confirm_remove_unofficial = false;
                }
            });
        }
        ui.small(if unf_installed {
            format!("Unofficial parts installed at {}", unf_path.display())
        } else {
            "Adds thousands of newer LDraw parts not yet in complete.zip (CC BY 4.0).".to_owned()
        });

        ui.add_space(6.0);

        // 2. Local custom-parts folder + custom library ZIP/folder imports
        let custom_dir = Self::default_custom_dir();
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Import .dat Part...")
                .on_hover_text(format!("Copy custom .dat part file(s) into {}", custom_dir.display()))
                .clicked()
                && let Some(files) = rfd::FileDialog::new()
                    .set_title("Import Custom LDraw Parts")
                    .add_filter("LDraw Part (*.dat)", &["dat"])
                    .pick_files()
                && !files.is_empty()
            {
                if existing_destinations(&files, &custom_dir).is_empty() {
                    self.run_import(&files, &custom_dir, egui_ctx);
                } else {
                    self.pending_import = Some(files);
                }
            }
            if ui
                .button("Add Library ZIP...")
                .on_hover_text("Layer a custom part library .zip behind the official LDraw library")
                .clicked()
                && let Some(zip_path) = rfd::FileDialog::new()
                    .set_title("Add Custom Part Library ZIP")
                    .add_filter("ZIP Archive (*.zip)", &["zip"])
                    .pick_file()
            {
                if !self.extra_libraries.contains(&zip_path) {
                    self.extra_libraries.push(zip_path);
                    self.extra_libraries_dirty = true;
                }
                self.reload_current_library(egui_ctx.clone());
            }
            if ui
                .button("Add Library Folder...")
                .on_hover_text("Layer a folder of custom .dat parts behind the official LDraw library")
                .clicked()
                && let Some(dir_path) = rfd::FileDialog::new()
                    .set_title("Add Custom Part Library Folder")
                    .pick_folder()
            {
                if !self.extra_libraries.contains(&dir_path) {
                    self.extra_libraries.push(dir_path);
                    self.extra_libraries_dirty = true;
                }
                self.reload_current_library(egui_ctx.clone());
            }
        });
        if let Some(files) = self.pending_import.clone() {
            let names = existing_destinations(&files, &custom_dir).join(", ");
            ui.colored_label(
                egui::Color32::from_rgb(235, 180, 80),
                format!("{names} already exists in the custom parts folder and will be replaced."),
            );
            ui.horizontal(|ui| {
                if ui.button("Confirm overwrite").clicked() {
                    self.pending_import = None;
                    self.run_import(&files, &custom_dir, egui_ctx);
                }
                if ui.button("Cancel import").clicked() {
                    self.pending_import = None;
                }
            });
        }
        if let Some(notice) = self.import_notice.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(egui::Color32::from_rgb(235, 180, 80), notice);
                if ui.small_button("Dismiss").clicked() {
                    self.import_notice = None;
                }
            });
        }
        ui.small(format!("Custom parts folder: {}", custom_dir.display()));

        if !self.extra_libraries.is_empty() {
            ui.add_space(4.0);
            let mut remove_idx: Option<usize> = None;
            for (i, path) in self.extra_libraries.iter().enumerate() {
                let label = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| path.display().to_string());
                ui.horizontal(|ui| {
                    if ui.small_button("x").on_hover_text("Remove custom library").clicked() {
                        remove_idx = Some(i);
                    }
                    ui.add(egui::Label::new(egui::RichText::new(&label).small()).truncate())
                        .on_hover_text(path.display().to_string());
                });
            }
            if let Some(i) = remove_idx {
                self.extra_libraries.remove(i);
                self.extra_libraries_dirty = true;
                self.reload_current_library(egui_ctx.clone());
            }
        }
    }
}

/// Merge all configured overlay sources (optional `ldrawunf.zip`, user `custom-parts/` folder,
/// and user-added custom library ZIPs/folders) behind `index`.
pub fn merge_all_overlays(index: &mut PartIndex, extra_libraries: &[PathBuf]) {
    if let Some(unf) = default_unofficial_library_path()
        && unf.is_file()
    {
        let _ = index.merge_overlay_path(&unf);
    }
    if let Some(custom_dir) = default_custom_parts_dir()
        && custom_dir.is_dir()
    {
        let _ = index.merge_overlay_path(&custom_dir);
    }
    for extra in extra_libraries {
        if extra.exists() {
            let _ = index.merge_overlay_path(extra);
        }
    }
}

fn index_and_send(
    source: LibrarySource,
    extra_libraries: &[PathBuf],
    tx: &mpsc::Sender<SetupEvent>,
    egui_ctx: &egui::Context,
) {
    let source_path = source.path().to_path_buf();
    match PartIndex::build(source) {
        Ok(mut index) => {
            merge_all_overlays(&mut index, extra_libraries);
            let (colors, warning) = match index.load_color_table() {
                Ok(colors) => (colors, None),
                Err(err) => (
                    ColorTable::default(),
                    Some(format!(
                        "could not read LDConfig.ldr colours ({err}); using default colours"
                    )),
                ),
            };
            let _ = tx.send(SetupEvent::Ready(Box::new(LoadedLibrary {
                index,
                colors,
                source_path,
                warning,
            })));
        }
        Err(err) => {
            let _ = tx.send(SetupEvent::Failed(format!("Failed to index library: {err}")));
        }
    }
    egui_ctx.request_repaint();
}

/// Location of the file that remembers the last loaded library path, next to the default
/// library dir (`<data dir>/quickbrick/library-path.txt`).
pub fn remembered_path_file() -> Option<PathBuf> {
    let library_dir = default_user_library_dir()?;
    Some(library_dir.parent()?.join(REMEMBERED_PATH_FILE))
}

/// Read a remembered library path. Returns `None` when the file is missing, empty or unreadable,
/// or when the remembered path no longer exists, so the caller falls back silently.
pub fn read_remembered_path(file: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(file).ok()?;
    let line = text.lines().next()?.trim();
    if line.is_empty() {
        return None;
    }
    let path = PathBuf::from(line);
    path.exists().then_some(path)
}

/// Remember `path` (made absolute) in `file`, creating the parent directory if needed.
pub fn write_remembered_path(file: &Path, path: &Path) -> io::Result<()> {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let Some(text) = absolute.to_str() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "library path is not valid UTF-8",
        ));
    };
    if let Some(parent) = file.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(file, format!("{text}\n"))
}

/// Result of copying `.dat` files into the custom parts folder.
#[derive(Debug, Default, PartialEq, Eq)]
struct ImportOutcome {
    /// File names copied (including ones that replaced an existing file).
    copied: Vec<String>,
    /// File names that replaced an existing file.
    replaced: Vec<String>,
    /// File names that could not be copied.
    failed: Vec<String>,
}

impl ImportOutcome {
    /// Message for the user, or `None` when nothing needs their attention.
    fn notice(&self, collisions: &[String]) -> Option<String> {
        let mut parts = Vec::new();
        if !self.replaced.is_empty() {
            parts.push(format!("Replaced existing custom part: {}.", self.replaced.join(", ")));
        }
        if !collisions.is_empty() {
            parts.push(format!(
                "Warning: {} already exists in the loaded library, and the library part takes precedence \
                 over a custom part of the same name, so your file will be ignored. Rename the file to use it.",
                collisions.join(", ")
            ));
        }
        if !self.failed.is_empty() {
            parts.push(format!("Could not import: {}.", self.failed.join(", ")));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

/// File names among `files` that already exist in `custom_dir` (so importing would replace them).
fn existing_destinations(files: &[PathBuf], custom_dir: &Path) -> Vec<String> {
    files
        .iter()
        .filter_map(|f| f.file_name())
        .filter(|name| custom_dir.join(name).exists())
        .map(|name| name.to_string_lossy().into_owned())
        .collect()
}

/// Copy `files` into `custom_dir` (created if missing), overwriting same-named files.
fn import_dat_files(files: &[PathBuf], custom_dir: &Path) -> ImportOutcome {
    let mut outcome = ImportOutcome::default();
    if fs::create_dir_all(custom_dir).is_err() {
        outcome.failed = files
            .iter()
            .filter_map(|f| f.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        return outcome;
    }
    for src in files {
        let Some(name) = src.file_name() else { continue };
        let label = name.to_string_lossy().into_owned();
        let dest = custom_dir.join(name);
        let existed = dest.exists();
        if fs::copy(src, &dest).is_ok() {
            if existed {
                outcome.replaced.push(label.clone());
            }
            outcome.copied.push(label);
        } else {
            outcome.failed.push(label);
        }
    }
    outcome
}

/// Ids of loaded parts that would shadow a custom part of the same name: every indexed id except
/// those that are the custom parts folder's own files.
fn snapshot_shadowing_ids(index: &PartIndex, custom_dir: &Path) -> HashSet<String> {
    let own: HashSet<String> = fs::read_dir(custom_dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();
    index
        .entries()
        .iter()
        .map(|e| e.id.as_str().to_owned())
        .filter(|id| !own.contains(id))
        .collect()
}

/// Imported file names that match an id in `shadowing_ids` (case-insensitive), so the library
/// part wins and the imported file is ignored.
fn official_collisions(shadowing_ids: &HashSet<String>, names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|n| shadowing_ids.contains(&n.to_ascii_lowercase()))
        .cloned()
        .collect()
}

fn bytes_to_mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use std::fs;
    use std::time::{Duration, Instant};

    #[test]
    fn start_load_path_indexes_local_ldraw_folder_in_background() {
        let dir = std::env::temp_dir().join(format!("quickbrick-lib-setup-{}", std::process::id()));
        let parts_dir = dir.join("parts");
        fs::create_dir_all(&parts_dir).unwrap();
        fs::write(
            dir.join("LDConfig.ldr"),
            "0 !COLOUR Red CODE 4 VALUE #C91A09 EDGE #333333\n",
        )
        .unwrap();
        fs::write(
            parts_dir.join("3001.dat"),
            "0 Brick 2 x 4\n0 !CATEGORY Brick\n3 16 0 0 0 1 0 0 0 1 0\n",
        )
        .unwrap();

        let mut setup = LibrarySetup::default();
        setup.start_load_path(dir.clone(), egui::Context::default());
        assert!(setup.is_busy());

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut loaded = None;
        while Instant::now() < deadline {
            if let Some(lib) = setup.poll() {
                loaded = Some(lib);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        let loaded = loaded.expect("background loader should finish within 5s");
        assert_eq!(loaded.index.len(), 1);
        assert!(loaded.warning.is_none());
        assert!(!setup.is_busy());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remembered_path_round_trips_and_ignores_missing_targets() {
        let dir = std::env::temp_dir().join(format!("quickbrick-remember-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("nested").join(REMEMBERED_PATH_FILE);
        let library = dir.join("complete.zip");

        // No file yet: nothing remembered.
        assert_eq!(read_remembered_path(&file), None);

        fs::create_dir_all(&dir).unwrap();
        fs::write(&library, b"zip").unwrap();
        write_remembered_path(&file, &library).unwrap();
        assert_eq!(read_remembered_path(&file), Some(library.clone()));

        // A remembered path that no longer exists falls back to None.
        fs::remove_file(&library).unwrap();
        assert_eq!(read_remembered_path(&file), None);

        // Empty file: nothing remembered.
        fs::write(&file, "  \n").unwrap();
        assert_eq!(read_remembered_path(&file), None);

        fs::remove_dir_all(&dir).unwrap();
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("quickbrick-libsetup-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn official_collisions_match_case_insensitively() {
        let ids: HashSet<String> = ["3001.dat".to_owned()].into();
        let names = vec!["3001.DAT".to_owned(), "mine.dat".to_owned()];
        assert_eq!(official_collisions(&ids, &names), vec!["3001.DAT".to_owned()]);
        assert!(official_collisions(&ids, &["mine.dat".to_owned()]).is_empty());
    }

    #[test]
    fn import_reports_replaced_files_and_collision_warning() {
        let dir = scratch("import");
        let src = dir.join("src");
        let custom = dir.join("custom");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&custom).unwrap();
        fs::write(src.join("a.dat"), "0 A\n").unwrap();
        fs::write(src.join("3001.dat"), "0 B\n").unwrap();
        fs::write(custom.join("a.dat"), "0 old\n").unwrap();
        let files = vec![src.join("a.dat"), src.join("3001.dat")];

        assert_eq!(existing_destinations(&files, &custom), vec!["a.dat".to_owned()]);
        let outcome = import_dat_files(&files, &custom);
        assert_eq!(outcome.replaced, vec!["a.dat".to_owned()]);
        assert_eq!(fs::read_to_string(custom.join("a.dat")).unwrap(), "0 A\n");

        let ids: HashSet<String> = ["3001.dat".to_owned()].into();
        let collisions = official_collisions(&ids, &outcome.copied);
        let notice = outcome.notice(&collisions).unwrap();
        assert!(notice.contains("Replaced existing custom part: a.dat"));
        assert!(notice.contains("3001.dat") && notice.contains("takes precedence"));
        assert!(ImportOutcome::default().notice(&[]).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn snapshot_excludes_custom_folders_own_files() {
        let dir = scratch("snapshot");
        let lib = dir.join("lib");
        let custom = dir.join("custom");
        fs::create_dir_all(lib.join("parts")).unwrap();
        fs::create_dir_all(&custom).unwrap();
        fs::write(lib.join("parts/3001.dat"), "0 Brick\n").unwrap();
        fs::write(lib.join("parts/3002.dat"), "0 Brick\n").unwrap();
        fs::write(custom.join("3002.dat"), "0 mine\n").unwrap();
        let index = PartIndex::build(LibrarySource::Folder(lib)).unwrap();
        let ids = snapshot_shadowing_ids(&index, &custom);
        assert!(ids.contains("3001.dat"));
        assert!(!ids.contains("3002.dat"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancel_request_sets_shared_flag() {
        let setup = LibrarySetup::default();
        assert!(!setup.cancel_requested());
        setup.request_cancel();
        assert!(setup.cancel_requested());
    }
}
