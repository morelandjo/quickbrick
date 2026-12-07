//! First-run LDraw parts library download and path-selection UI.
//!
//! Runs downloads and ZIP indexing on a background thread so the viewport stays responsive,
//! reusing `quickbrick_ldraw::download_zip_resumable` (resumable `.part` transfers + CRC check).

use eframe::egui;
use quickbrick_core::ColorTable;
use quickbrick_ldraw::{
    DownloadProgress, LDRAW_COMPLETE_ZIP_URL, LibrarySource, PartIndex, default_user_library_path,
    download_zip_resumable,
};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;

/// A ready-to-use LDraw library produced by the background setup worker.
pub struct LoadedLibrary {
    pub index: PartIndex,
    pub colors: ColorTable,
    pub source_path: PathBuf,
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
    Failed(String),
}

enum SetupEvent {
    Progress(DownloadProgress),
    Indexing(PathBuf),
    Ready(Box<LoadedLibrary>),
    Failed(String),
}

/// Manages background downloading/indexing of the official LDraw parts library and its UI.
#[derive(Default)]
pub struct LibrarySetup {
    status: LibrarySetupStatus,
    path_input: String,
    rx: Option<mpsc::Receiver<SetupEvent>>,
    window_open: bool,
}

impl LibrarySetup {
    pub fn open_window(&mut self) {
        self.window_open = true;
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
        self.status = LibrarySetupStatus::Downloading {
            downloaded_bytes: 0,
            total_bytes: None,
            dest: dest.clone(),
        };

        thread::spawn(move || {
            let progress_tx = tx.clone();
            let progress_ctx = egui_ctx.clone();
            let result = download_zip_resumable(LDRAW_COMPLETE_ZIP_URL, &dest, move |p| {
                let _ = progress_tx.send(SetupEvent::Progress(p));
                progress_ctx.request_repaint();
            });
            match result {
                Ok(dl) => {
                    let _ = tx.send(SetupEvent::Indexing(dl.path.clone()));
                    egui_ctx.request_repaint();
                    index_and_send(LibrarySource::Zip(dl.path), &tx, &egui_ctx);
                }
                Err(err) => {
                    let _ = tx.send(SetupEvent::Failed(format!(
                        "Download failed: {err}. Click Download again to resume."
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
        ui.label("QuickBrick uses the official LDraw parts library (~130 MB, CC BY 4.0) for parts and meshes.");
        ui.add_space(6.0);

        match &self.status {
            LibrarySetupStatus::Idle => {
                let dest = Self::default_download_path();
                if ui.button("Download Official LDraw Library").clicked() {
                    self.start_download(egui_ctx.clone());
                }
                ui.small(format!("Saves to {}", dest.display()));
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
            let colors = index.load_color_table().unwrap_or_default();
            let _ = tx.send(SetupEvent::Ready(Box::new(LoadedLibrary {
                index,
                colors,
                source_path,
            })));
        }
        Err(err) => {
            let _ = tx.send(SetupEvent::Failed(format!("Failed to index library: {err}")));
        }
    }
    egui_ctx.request_repaint();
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
        assert!(!setup.is_busy());

        fs::remove_dir_all(&dir).unwrap();
    }
}
