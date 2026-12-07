//! First-run LDraw parts library download and path-selection UI.
//!
//! Runs downloads and ZIP indexing on a background thread so the viewport stays responsive,
//! reusing `quickbrick_ldraw::download_zip_resumable_cancellable` (resumable `.part` transfers +
//! CRC check). The last successfully loaded library path is remembered in a small text file
//! (`<data dir>/quickbrick/library-path.txt`) so it is found again on the next start.

use eframe::egui;
use quickbrick_core::ColorTable;
use quickbrick_ldraw::{
    DownloadError, DownloadProgress, LDRAW_COMPLETE_ZIP_URL, LibrarySource, PartIndex, default_user_library_dir,
    default_user_library_path, download_zip_resumable_cancellable,
};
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
    /// The user clicked "Re-download" and has not yet confirmed or backed out.
    confirm_redownload: bool,
}

impl LibrarySetup {
    pub fn open_window(&mut self) {
        self.window_open = true;
        self.confirm_redownload = false;
    }

    /// Record which library the app has loaded, shown in the dialog.
    pub fn set_loaded_path(&mut self, path: Option<PathBuf>) {
        self.loaded_path = path;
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
                    index_and_send(LibrarySource::Zip(dl.path), &tx, &egui_ctx);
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

    /// Load and index an existing local `complete.zip` or unpacked LDraw folder in the background.
    pub fn start_load_path(&mut self, path: PathBuf, egui_ctx: egui::Context) {
        if self.is_busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.status = LibrarySetupStatus::Indexing { path: path.clone() };

        thread::spawn(move || match LibrarySource::from_path(&path) {
            Ok(source) => index_and_send(source, &tx, &egui_ctx),
            Err(err) => {
                let _ = tx.send(SetupEvent::Failed(format!("Not a valid LDraw zip or folder ({err})")));
                egui_ctx.request_repaint();
            }
        });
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
}

fn index_and_send(source: LibrarySource, tx: &mpsc::Sender<SetupEvent>, egui_ctx: &egui::Context) {
    let source_path = source.path().to_path_buf();
    match PartIndex::build(source) {
        Ok(index) => {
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

    #[test]
    fn cancel_request_sets_shared_flag() {
        let setup = LibrarySetup::default();
        assert!(!setup.cancel_requested());
        setup.request_cancel();
        assert!(setup.cancel_requested());
    }
}
