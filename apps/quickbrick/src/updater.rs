//! In-app update checker and verified self-updater for GitHub Releases.
//!
//! - Checks `https://api.github.com/repos/morelandjo/quickbrick/releases/latest` on a background
//!   thread: on startup when the user has not turned automatic checks off (the preference lives in
//!   `<data dir>/quickbrick/update-check.txt`, and `QUICKBRICK_NO_UPDATE_CHECK=1` disables it), or
//!   explicitly via **Help -> Check for Updates...**.
//! - On Linux x86_64, when the running executable is exactly the binary that `install-user.sh`
//!   installs (`$XDG_BIN_HOME/quickbrick` or `~/.local/bin/quickbrick`), downloads the release
//!   tarball over HTTPS into a fresh private directory, verifies the minisign (Ed25519) signature
//!   on `SHA256SUMS.txt` against the public key embedded from `packaging/minisign.pub`, verifies
//!   the tarball's SHA-256 digest against that signed file, and runs the bundled `install-user.sh`
//!   to update in place.
//! - A build without a valid embedded key, or a release without `SHA256SUMS.txt.minisig`, never
//!   self-updates: it falls back to the release page. There is no unsigned install path.
//! - Everything else (system packages under `/usr`, other locations, macOS, Windows) opens the
//!   GitHub Release page in the default browser.

use eframe::egui;
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_RELEASES_PAGE: &str = "https://github.com/morelandjo/quickbrick/releases";
const LATEST_RELEASE_API: &str = "https://api.github.com/repos/morelandjo/quickbrick/releases/latest";
/// Every downloaded release asset must come from this prefix.
const RELEASE_DOWNLOAD_PREFIX: &str = "https://github.com/morelandjo/quickbrick/releases/download/";
const LINUX_TARBALL_ASSET: &str = "quickbrick-linux-x86_64.tar.gz";
const CHECKSUMS_ASSET: &str = "SHA256SUMS.txt";
/// Detached minisign signature over the exact bytes of [`CHECKSUMS_ASSET`].
const SIGNATURE_ASSET: &str = "SHA256SUMS.txt.minisig";
/// The update signing public key (`minisign.pub` format). Until a maintainer generates the key the
/// file holds only a comment line containing [`PLACEHOLDER_KEY_MARKER`], and self-update is off.
const EMBEDDED_PUBLIC_KEY: &str = include_str!("../../../packaging/minisign.pub");
const PLACEHOLDER_KEY_MARKER: &str = "PLACEHOLDER";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REDIRECTS: u32 = 3;
/// Download timeouts: connecting must be quick and the connection must not stall, but a slow link
/// gets plenty of total time.
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_READ_TIMEOUT: Duration = Duration::from_secs(60);
const DOWNLOAD_GLOBAL_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const MAX_TARBALL_BYTES: u64 = 128 * 1024 * 1024;
const MAX_CHECKSUMS_BYTES: u64 = 64 * 1024;
const MAX_SIGNATURE_BYTES: u64 = 4 * 1024;
/// Preference file (next to `library-path.txt`) holding `on` or `off`.
const AUTO_CHECK_PREF_FILE: &str = "update-check.txt";
/// Environment variable that disables the automatic startup check.
pub const NO_UPDATE_CHECK_ENV: &str = "QUICKBRICK_NO_UPDATE_CHECK";

/// Metadata for a newer GitHub Release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: String,
    pub release_url: String,
    pub notes: String,
    pub linux_tarball_url: Option<String>,
    pub linux_tarball_size: Option<u64>,
    pub checksums_url: Option<String>,
    pub signature_url: Option<String>,
    /// Whether in-place self-update is possible; decided once when the check finishes.
    pub can_self_update: bool,
    /// This build has no valid embedded update signing key, so it can never self-update.
    pub missing_signing_key: bool,
}

/// Progress snapshot emitted while downloading, verifying, and installing a release.
#[derive(Debug, Clone, PartialEq)]
pub struct InstallProgress {
    pub message: String,
    /// Overall progress in `0.0..=1.0`.
    pub fraction: f32,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

/// Current state of the in-app updater.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(AvailableUpdate),
    Installing(InstallProgress),
    InstalledRestartRequired(String),
    Error(String),
}

enum UpdateEvent {
    CheckFinished {
        silent: bool,
        result: Result<Option<AvailableUpdate>, String>,
    },
    InstallProgress(InstallProgress),
    InstallFinished(Result<String, String>),
}

/// Manages background update checks, self-update installation, and the update banner/dialog UI.
#[derive(Default)]
pub struct UpdaterState {
    status: UpdateStatus,
    /// Cached release metadata kept visible in the update popup while downloading and after install.
    latest_release: Option<AvailableUpdate>,
    rx: Option<mpsc::Receiver<UpdateEvent>>,
    banner_dismissed: bool,
    window_open: bool,
    about_open: bool,
    /// Set when the user clicks "Restart Now" after an update finishes installing.
    restart_requested: bool,
    /// User preference "Check for updates automatically" (loaded by [`Self::startup_check`]).
    auto_check: bool,
    /// `QUICKBRICK_NO_UPDATE_CHECK` is set, which overrides the preference.
    auto_check_disabled_by_env: bool,
}

impl UpdaterState {
    pub fn open_window(&mut self, egui_ctx: egui::Context) {
        self.window_open = true;
        if matches!(self.status, UpdateStatus::Idle | UpdateStatus::Error(_)) {
            self.start_check(false, egui_ctx);
        }
    }

    pub fn open_about(&mut self) {
        self.about_open = true;
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.status, UpdateStatus::Checking | UpdateStatus::Installing(_))
    }

    /// Returns `true` once when the user clicks "Restart Now" after an update has installed.
    pub fn take_restart_requested(&mut self) -> bool {
        std::mem::take(&mut self.restart_requested)
    }

    /// Simulate a "Restart Now" click.
    #[cfg(test)]
    pub fn set_restart_requested(&mut self) {
        self.restart_requested = true;
    }

    /// Load the automatic-check preference and, when it is on and not disabled by
    /// `QUICKBRICK_NO_UPDATE_CHECK`, start a silent background check.
    pub fn startup_check(&mut self, egui_ctx: egui::Context) {
        self.auto_check = auto_check_pref_path().is_none_or(|path| read_auto_check_pref(&path));
        self.auto_check_disabled_by_env = env_disables_check(std::env::var_os(NO_UPDATE_CHECK_ENV).as_deref());
        if self.auto_check && !self.auto_check_disabled_by_env {
            self.start_check(true, egui_ctx);
        }
    }

    fn set_auto_check(&mut self, enabled: bool) {
        self.auto_check = enabled;
        if let Some(path) = auto_check_pref_path() {
            // Best effort: a read-only data dir just means the choice lasts for this session.
            let _ = write_auto_check_pref(&path, enabled);
        }
    }

    /// Trigger a background check against GitHub Releases. When `silent` is true (startup check),
    /// network failures and "already up to date" stay hidden.
    pub fn start_check(&mut self, silent: bool, egui_ctx: egui::Context) {
        if self.is_busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        if !silent {
            self.status = UpdateStatus::Checking;
        }
        thread::spawn(move || {
            let result = fetch_latest_release();
            let _ = tx.send(UpdateEvent::CheckFinished { silent, result });
            egui_ctx.request_repaint();
        });
    }

    /// Start downloading, signature and SHA-256 verifying, and installing `update` (user-local Linux
    /// installs). Opens the update popup so progress, release notes, and Restart Now stay together.
    pub fn start_self_update(&mut self, update: AvailableUpdate, egui_ctx: egui::Context) {
        if self.is_busy() || !update.can_self_update {
            return;
        }
        self.latest_release = Some(update.clone());
        self.window_open = true;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.status = UpdateStatus::Installing(InstallProgress {
            message: format!("Preparing update {}...", update.version),
            fraction: 0.02,
            downloaded_bytes: 0,
            total_bytes: update.linux_tarball_size,
        });
        thread::spawn(move || {
            let result = run_linux_self_update(&update, |progress| {
                let _ = tx.send(UpdateEvent::InstallProgress(progress));
                egui_ctx.request_repaint();
            });
            let _ = tx.send(UpdateEvent::InstallFinished(result));
            egui_ctx.request_repaint();
        });
    }

    /// Poll background worker events.
    pub fn poll(&mut self) {
        let mut done = false;
        if let Some(rx) = &self.rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    UpdateEvent::CheckFinished { silent, result } => {
                        done = true;
                        match result {
                            Ok(Some(update)) => {
                                self.banner_dismissed = false;
                                self.latest_release = Some(update.clone());
                                self.status = UpdateStatus::Available(update);
                            }
                            Ok(None) => {
                                self.latest_release = None;
                                self.status = if silent {
                                    UpdateStatus::Idle
                                } else {
                                    UpdateStatus::UpToDate
                                };
                            }
                            Err(err) => {
                                self.status = if silent {
                                    UpdateStatus::Idle
                                } else {
                                    UpdateStatus::Error(err)
                                };
                            }
                        }
                    }
                    UpdateEvent::InstallProgress(progress) => {
                        self.status = UpdateStatus::Installing(progress);
                    }
                    UpdateEvent::InstallFinished(res) => {
                        done = true;
                        self.status = match res {
                            Ok(ver) => UpdateStatus::InstalledRestartRequired(ver),
                            Err(err) => UpdateStatus::Error(err),
                        };
                    }
                }
            }
        }
        if done {
            self.rx = None;
        }
    }

    /// Render a minimal top notification bar when a newer release is available (or if the user
    /// closed the update popup while an update is downloading / ready to restart). Clicking
    /// **Update Now** opens the update popup with release notes, download progress, and restart.
    pub fn ui_banner(&mut self, ui: &mut egui::Ui) {
        if self.banner_dismissed || self.window_open {
            return;
        }
        match self.status.clone() {
            UpdateStatus::Available(update) => {
                egui::Panel::top("update_banner").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(56, 189, 248),
                            format!(
                                "QuickBrick {} is available (you have v{CURRENT_VERSION}).",
                                update.version
                            ),
                        );
                        if ui.button("Update Now").clicked() {
                            self.window_open = true;
                        }
                        if ui.button("Dismiss").clicked() {
                            self.banner_dismissed = true;
                        }
                    });
                });
            }
            UpdateStatus::Installing(progress) => {
                egui::Panel::top("update_banner").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Updating QuickBrick ({:.0}%)...", progress.fraction * 100.0));
                        if ui.button("Show Progress").clicked() {
                            self.window_open = true;
                        }
                    });
                });
            }
            UpdateStatus::InstalledRestartRequired(ver) => {
                egui::Panel::top("update_banner").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(74, 222, 128),
                            format!("QuickBrick {ver} is ready to apply."),
                        );
                        if ui.button("Open Update").clicked() {
                            self.window_open = true;
                        }
                        if ui.button("Dismiss").clicked() {
                            self.banner_dismissed = true;
                        }
                    });
                });
            }
            _ => {}
        }
    }

    /// The "Check for updates automatically" toggle and a note on what it contacts.
    fn ui_auto_check_toggle(&mut self, ui: &mut egui::Ui) {
        let mut enabled = self.auto_check;
        let toggle = ui.add_enabled(
            !self.auto_check_disabled_by_env,
            egui::Checkbox::new(&mut enabled, "Check for updates automatically"),
        );
        if toggle.changed() {
            self.set_auto_check(enabled);
        }
        if self.auto_check_disabled_by_env {
            ui.small(format!("Disabled by the {NO_UPDATE_CHECK_ENV} environment variable."));
        }
        ui.small("Checking contacts GitHub's API (api.github.com) for the latest release.");
    }

    /// Render the **Update QuickBrick** popup (release notes, download progress bar, and Restart
    /// Now) and **About QuickBrick** window when open.
    pub fn ui_windows(&mut self, ctx: &egui::Context) {
        if self.window_open {
            let mut open = self.window_open;
            let status_snapshot = self.status.clone();
            let release_snapshot = self.latest_release.clone();
            let mut close_clicked = false;
            egui::Window::new("Update QuickBrick")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .default_width(480.0)
                .min_width(380.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if let Some(rel) = &release_snapshot {
                            ui.strong(format!("v{CURRENT_VERSION} → {}", rel.version));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.hyperlink_to("View on GitHub", &rel.release_url);
                            });
                        } else {
                            ui.label(format!("Installed version: v{CURRENT_VERSION}"));
                        }
                    });
                    ui.separator();

                    // Show GitHub Release notes whenever we have release metadata (available,
                    // downloading, ready to restart, or retry after error).
                    if let Some(rel) = &release_snapshot {
                        ui.strong(format!("What's new in {}", rel.version));
                        ui.add_space(4.0);
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgb(24, 28, 36))
                            .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(56, 62, 76)))
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                egui::ScrollArea::vertical()
                                    .id_salt("update_release_notes_scroll")
                                    .max_height(240.0)
                                    .show(ui, |ui| {
                                        render_release_notes(ui, &rel.notes);
                                    });
                            });
                        ui.add_space(8.0);
                    }

                    match status_snapshot {
                        UpdateStatus::Idle => {
                            if ui.button("Check Now").clicked() {
                                self.start_check(false, ctx.clone());
                            }
                        }
                        UpdateStatus::Checking => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Checking GitHub Releases...");
                            });
                        }
                        UpdateStatus::UpToDate => {
                            ui.colored_label(
                                egui::Color32::from_rgb(74, 222, 128),
                                "You are running the latest version.",
                            );
                            ui.add_space(4.0);
                            if ui.button("Check Again").clicked() {
                                self.start_check(false, ctx.clone());
                            }
                        }
                        UpdateStatus::Available(update) => {
                            ui.horizontal(|ui| {
                                if update.can_self_update {
                                    let btn = egui::Button::new("Download & Install")
                                        .fill(egui::Color32::from_rgb(37, 99, 235));
                                    if ui.add(btn).clicked() {
                                        self.start_self_update(update.clone(), ctx.clone());
                                    }
                                }
                                if ui.button("Open Release Page").clicked() {
                                    ctx.open_url(egui::OpenUrl::new_tab(&update.release_url));
                                }
                                if ui.button("Later").clicked() {
                                    close_clicked = true;
                                }
                            });
                            if update.missing_signing_key {
                                ui.add_space(4.0);
                                ui.small(
                                    "This build has no update signing key, so it cannot install updates \
                                     itself: download the new version from GitHub Releases.",
                                );
                            } else if !update.can_self_update {
                                ui.add_space(4.0);
                                ui.small(
                                    "In-app install only updates a user install made by install-user.sh on Linux, from a signed \
                                     release: download the new version from GitHub Releases.",
                                );
                            }
                        }
                        UpdateStatus::Installing(progress) => {
                            let bar = egui::ProgressBar::new(progress.fraction.clamp(0.0, 1.0))
                                .show_percentage()
                                .animate(true)
                                .text(&progress.message);
                            ui.add(bar);
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.spinner();
                                if let Some(total) = progress.total_bytes
                                    && progress.downloaded_bytes > 0
                                {
                                    ui.small(format!(
                                        "{} / {}",
                                        format_bytes_mb(progress.downloaded_bytes),
                                        format_bytes_mb(total)
                                    ));
                                } else {
                                    ui.small("Please wait while the update is verified and installed...");
                                }
                            });
                        }
                        UpdateStatus::InstalledRestartRequired(ver) => {
                            let bar = egui::ProgressBar::new(1.0)
                                .fill(egui::Color32::from_rgb(34, 197, 94))
                                .text(format!("Updated to {ver}"));
                            ui.add(bar);
                            ui.add_space(6.0);
                            ui.colored_label(
                                egui::Color32::from_rgb(74, 222, 128),
                                format!("QuickBrick {ver} is installed. Restart to apply the update."),
                            );
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                let restart_btn = egui::Button::new("Restart Now")
                                    .fill(egui::Color32::from_rgb(22, 163, 74));
                                if ui.add(restart_btn).clicked() {
                                    self.restart_requested = true;
                                }
                                if ui.button("Later").clicked() {
                                    close_clicked = true;
                                }
                            });
                        }
                        UpdateStatus::Error(err) => {
                            ui.colored_label(egui::Color32::from_rgb(235, 95, 95), err);
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if let Some(rel) = release_snapshot.clone()
                                    && rel.can_self_update
                                    && ui.button("Retry Download").clicked()
                                {
                                    self.start_self_update(rel, ctx.clone());
                                }
                                if ui.button("Check Again").clicked() {
                                    self.start_check(false, ctx.clone());
                                }
                                if ui.button("Open Releases Page").clicked() {
                                    ctx.open_url(egui::OpenUrl::new_tab(REPO_RELEASES_PAGE));
                                }
                            });
                        }
                    }

                    ui.add_space(4.0);
                    ui.separator();
                    self.ui_auto_check_toggle(ui);
                });
            self.window_open = open && !close_clicked;
        }

        if self.about_open {
            let mut open = self.about_open;
            egui::Window::new("About QuickBrick")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(340.0)
                .show(ctx, |ui| {
                    ui.heading("QuickBrick");
                    ui.label(format!("Version v{CURRENT_VERSION}"));
                    ui.add_space(4.0);
                    ui.label("Open-source brick designer in Rust (wgpu, LDraw, MCP).");
                    ui.label("Licensed under MIT OR Apache-2.0.");
                    ui.add_space(6.0);
                    ui.hyperlink_to("GitHub Repository", "https://github.com/morelandjo/quickbrick");
                    ui.separator();
                    self.ui_auto_check_toggle(ui);
                });
            self.about_open = open;
        }
    }
}

/// `<data dir>/quickbrick/update-check.txt`, next to `library-path.txt`.
fn auto_check_pref_path() -> Option<PathBuf> {
    let library_dir = quickbrick_ldraw::default_user_library_dir()?;
    Some(library_dir.parent()?.join(AUTO_CHECK_PREF_FILE))
}

/// Read the automatic-check preference. Missing or unreadable files mean the default (on); only
/// an explicit `off` turns it off.
fn read_auto_check_pref(path: &Path) -> bool {
    fs::read_to_string(path).map_or(true, |text| parse_auto_check_pref(&text))
}

fn parse_auto_check_pref(text: &str) -> bool {
    !text.trim().eq_ignore_ascii_case("off")
}

fn write_auto_check_pref(path: &Path, enabled: bool) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, if enabled { "on\n" } else { "off\n" })
}

/// `QUICKBRICK_NO_UPDATE_CHECK` disables the startup check when set to `1`, `true` or `yes`.
fn env_disables_check(value: Option<&OsStr>) -> bool {
    value
        .and_then(OsStr::to_str)
        .map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes"))
}

/// The binary path `install-user.sh` writes: `$XDG_BIN_HOME/quickbrick` when `XDG_BIN_HOME` is
/// absolute, else `$HOME/.local/bin/quickbrick` (only when `HOME` is absolute).
fn install_target_path(xdg_bin_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    let absolute = |v: Option<&OsStr>| v.map(Path::new).filter(|p| p.is_absolute()).map(Path::to_path_buf);
    let bin_dir = absolute(xdg_bin_home).or_else(|| absolute(home).map(|h| h.join(".local").join("bin")))?;
    Some(bin_dir.join("quickbrick"))
}

/// Resolve the executable path to spawn when restarting after an in-app update.
///
/// On Linux, replacing the running binary via atomic rename causes `/proc/self/exe` (and
/// `std::env::current_exe()`) to carry a trailing `" (deleted)"` suffix. We therefore prefer the
/// user install target path (`~/.local/bin/quickbrick` or `$XDG_BIN_HOME/quickbrick`) when it
/// exists on disk, and strip any `" (deleted)"` suffix as a fallback.
#[must_use]
pub fn relaunch_executable_path() -> Option<PathBuf> {
    let xdg_bin_home = std::env::var_os("XDG_BIN_HOME");
    let home = std::env::var_os("HOME");
    let current = std::env::current_exe().ok();
    resolve_relaunch_path(xdg_bin_home.as_deref(), home.as_deref(), current.as_deref(), |p| {
        p.is_file()
    })
}

fn resolve_relaunch_path(
    xdg_bin_home: Option<&OsStr>,
    home: Option<&OsStr>,
    current_exe: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(target) = install_target_path(xdg_bin_home, home)
        && exists(&target)
    {
        return Some(target);
    }
    let exe = current_exe?;
    if let Some(s) = exe.to_str()
        && let Some(stripped) = s.strip_suffix(" (deleted)")
    {
        return Some(PathBuf::from(stripped));
    }
    Some(exe.to_path_buf())
}

/// Whether the running executable `exe` is the binary `install-user.sh` would overwrite.
/// `canonicalize` resolves symlinks (`fs::canonicalize` in production); both sides are compared
/// after it. System locations (`/usr`, `/bin`, `/opt`) are always refused.
fn exe_is_install_target(
    exe: &Path,
    xdg_bin_home: Option<&OsStr>,
    home: Option<&OsStr>,
    canonicalize: impl Fn(&Path) -> Option<PathBuf>,
) -> bool {
    let Some(target) = install_target_path(xdg_bin_home, home) else {
        return false;
    };
    let (Some(exe), Some(target)) = (canonicalize(exe), canonicalize(&target)) else {
        return false;
    };
    let system = |p: &Path| p.starts_with("/usr") || p.starts_with("/bin") || p.starts_with("/opt");
    if system(&exe) || system(&target) {
        return false;
    }
    exe == target
}

/// Parse an update signing public key in `minisign.pub` format. A placeholder file (any line
/// containing [`PLACEHOLDER_KEY_MARKER`]), an empty file or an invalid key all mean "no key".
fn parse_update_public_key(text: &str) -> Option<PublicKey> {
    if text.lines().any(|line| line.contains(PLACEHOLDER_KEY_MARKER)) {
        return None;
    }
    PublicKey::decode(text.trim()).ok()
}

/// The update signing key embedded in this build, if it is configured and valid.
fn embedded_public_key() -> Option<PublicKey> {
    parse_update_public_key(EMBEDDED_PUBLIC_KEY)
}

/// Verify the minisign signature `minisig` over the exact bytes `checksums` with `key`. Only
/// pre-hashed (current minisign) signatures are accepted; legacy ones are refused.
fn verify_checksums_signature(key: &PublicKey, checksums: &[u8], minisig: &str) -> Result<(), String> {
    let signature = Signature::decode(minisig).map_err(|e| format!("Invalid {SIGNATURE_ASSET}: {e}"))?;
    key.verify(checksums, &signature, false)
        .map_err(|e| format!("Signature check of {CHECKSUMS_ASSET} failed: {e}"))
}

/// Whether the build and release have everything a signed self-update needs: an embedded signing
/// key, and the tarball, sums file and signature all from the trusted release-download prefix.
fn release_allows_self_update(
    has_signing_key: bool,
    linux_tarball_url: Option<&str>,
    checksums_url: Option<&str>,
    signature_url: Option<&str>,
) -> bool {
    has_signing_key
        && [linux_tarball_url, checksums_url, signature_url]
            .into_iter()
            .all(|url| url.is_some_and(is_trusted_asset_url))
}

/// In-place self-update is possible only on Linux x86_64, with a signing key and signed HTTPS
/// release assets, when the running executable is exactly the binary `install-user.sh` installs.
fn compute_can_self_update(
    has_signing_key: bool,
    linux_tarball_url: Option<&str>,
    checksums_url: Option<&str>,
    signature_url: Option<&str>,
) -> bool {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return false;
    }
    if !release_allows_self_update(has_signing_key, linux_tarball_url, checksums_url, signature_url) {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let xdg_bin_home = std::env::var_os("XDG_BIN_HOME");
    let home = std::env::var_os("HOME");
    exe_is_install_target(&exe, xdg_bin_home.as_deref(), home.as_deref(), |p| {
        fs::canonicalize(p).ok()
    })
}

fn is_trusted_asset_url(url: &str) -> bool {
    url.starts_with(RELEASE_DOWNLOAD_PREFIX) && url.len() > RELEASE_DOWNLOAD_PREFIX.len()
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

fn user_agent() -> String {
    format!("QuickBrick/{CURRENT_VERSION}")
}

fn fetch_latest_release() -> Result<Option<AvailableUpdate>, String> {
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(MAX_REDIRECTS)
        .timeout_global(Some(REQUEST_TIMEOUT))
        .http_status_as_error(false)
        .build();
    let agent = ureq::Agent::new_with_config(config);

    let mut resp = agent
        .get(LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", &user_agent())
        .call()
        .map_err(|e| format!("Could not reach GitHub: {e}"))?;

    let status = resp.status().as_u16();
    if status == 404 {
        // Repository has no published GitHub Release yet.
        return Ok(None);
    }
    if status != 200 {
        return Err(format!("GitHub API returned HTTP {status}"));
    }

    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Failed to read release metadata: {e}"))?;
    let rel: GhRelease = serde_json::from_str(&body).map_err(|e| format!("Invalid GitHub release JSON: {e}"))?;

    if !is_newer_version(CURRENT_VERSION, &rel.tag_name) {
        return Ok(None);
    }

    let trusted_asset = |name: &str| {
        rel.assets
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.browser_download_url.clone())
            .filter(|url| is_trusted_asset_url(url))
    };
    let linux_tarball_asset = rel
        .assets
        .iter()
        .find(|a| a.name == LINUX_TARBALL_ASSET && is_trusted_asset_url(&a.browser_download_url));
    let linux_tarball_url = linux_tarball_asset.map(|a| a.browser_download_url.clone());
    let linux_tarball_size = linux_tarball_asset.and_then(|a| a.size);
    let checksums_url = trusted_asset(CHECKSUMS_ASSET);
    let signature_url = trusted_asset(SIGNATURE_ASSET);
    let has_signing_key = embedded_public_key().is_some();
    let can_self_update = compute_can_self_update(
        has_signing_key,
        linux_tarball_url.as_deref(),
        checksums_url.as_deref(),
        signature_url.as_deref(),
    );
    // Only open GitHub pages in the browser.
    let release_url = if rel.html_url.starts_with("https://github.com/") {
        rel.html_url
    } else {
        REPO_RELEASES_PAGE.to_owned()
    };

    Ok(Some(AvailableUpdate {
        version: rel.tag_name,
        release_url,
        notes: rel.body,
        linux_tarball_url,
        linux_tarball_size,
        checksums_url,
        signature_url,
        can_self_update,
        // The note only matters where self-update could otherwise run.
        missing_signing_key: !has_signing_key && cfg!(all(target_os = "linux", target_arch = "x86_64")),
    }))
}

/// A freshly created private directory, removed (with its contents) on drop.
struct PrivateDir(PathBuf);

impl PrivateDir {
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Base directory for the private staging dir: the user cache dir (`$XDG_CACHE_HOME` or
/// `$HOME/.cache`) on disk, else `$XDG_RUNTIME_DIR`, else the system temp dir. The runtime dir is
/// usually a small RAM-backed tmpfs, so it is only a fallback for the tarball plus its extraction.
fn staging_base_dir() -> PathBuf {
    let absolute = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|p| p.is_absolute());
    let cache = absolute("XDG_CACHE_HOME").or_else(|| absolute("HOME").map(|h| h.join(".cache")));
    if let Some(cache) = cache.filter(|c| fs::create_dir_all(c).is_ok()) {
        return cache;
    }
    if let Some(runtime) = absolute("XDG_RUNTIME_DIR").filter(|p| p.is_dir()) {
        return runtime;
    }
    std::env::temp_dir()
}

/// Create a new directory with mode 0700 under `base`. The name has a time, pid and counter
/// suffix; an existing path is never reused (`create_dir` fails on it and we try another name).
#[cfg(unix)]
fn create_private_dir(base: &Path) -> Result<PrivateDir, String> {
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    let mut last_err = None;
    for _ in 0..32 {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("quickbrick-update-{nanos:x}-{pid}-{n}"));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(PrivateDir(dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last_err = Some(e),
            Err(e) => return Err(format!("Failed to create staging dir in {}: {e}", base.display())),
        }
    }
    Err(format!(
        "Failed to create a unique staging dir in {}: {}",
        base.display(),
        last_err.map_or_else(|| "unknown error".to_owned(), |e| e.to_string())
    ))
}

#[cfg(not(unix))]
fn create_private_dir(_base: &Path) -> Result<PrivateDir, String> {
    Err("In-app self-update is only supported on Linux".to_owned())
}

/// Create `path` exclusively (mode 0600 on Unix), refusing to open an existing file.
fn create_new_private_file(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// Render GitHub Release markdown notes cleanly inside the update popup.
fn render_release_notes(ui: &mut egui::Ui, notes: &str) {
    let trimmed = notes.trim();
    if trimmed.is_empty() {
        ui.weak("No release notes were included for this release.");
        return;
    }
    for raw_line in trimmed.lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() {
            ui.add_space(4.0);
        } else if let Some(heading) = line
            .strip_prefix("### ")
            .or_else(|| line.strip_prefix("## "))
            .or_else(|| line.strip_prefix("# "))
        {
            ui.add_space(2.0);
            ui.strong(heading.trim());
        } else if let Some(bullet) = line
            .trim_start()
            .strip_prefix("- ")
            .or_else(|| line.trim_start().strip_prefix("* "))
        {
            ui.horizontal_wrapped(|ui| {
                ui.label("•");
                ui.label(bullet.trim());
            });
        } else {
            ui.label(line);
        }
    }
}

fn format_bytes_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// Copy `reader` into `writer`, hashing as it goes, and return the lowercase SHA-256 hex digest.
#[cfg(test)]
fn copy_and_hash(reader: &mut impl Read, writer: &mut impl Write) -> std::io::Result<String> {
    copy_and_hash_with_progress(reader, writer, |_| {})
}

/// Same as [`copy_and_hash`], invoking `on_bytes(total_copied)` as chunks arrive.
fn copy_and_hash_with_progress(
    reader: &mut impl Read,
    writer: &mut impl Write,
    mut on_bytes: impl FnMut(u64),
) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut copied = 0u64;
    let mut last_reported = 0u64;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let chunk = buf.get(..n).unwrap_or_default();
        hasher.update(chunk);
        writer.write_all(chunk)?;
        copied = copied.saturating_add(n as u64);
        if copied.saturating_sub(last_reported) >= 128 * 1024 {
            last_reported = copied;
            on_bytes(copied);
        }
    }
    if copied != last_reported {
        on_bytes(copied);
    }
    writer.flush()?;
    Ok(hasher.finalize_hex())
}

fn run_linux_self_update(
    update: &AvailableUpdate,
    mut on_progress: impl FnMut(InstallProgress),
) -> Result<String, String> {
    let tarball_url = update
        .linux_tarball_url
        .as_deref()
        .ok_or_else(|| "Release has no Linux x86_64 tarball".to_owned())?;
    let checksums_url = update
        .checksums_url
        .as_deref()
        .ok_or_else(|| "Release has no SHA256SUMS.txt for verification".to_owned())?;
    let signature_url = update
        .signature_url
        .as_deref()
        .ok_or_else(|| format!("Release has no {SIGNATURE_ASSET}: it is unsigned"))?;
    for url in [tarball_url, checksums_url, signature_url] {
        if !is_trusted_asset_url(url) {
            return Err(format!("Refusing to download from an unexpected URL: {url}"));
        }
    }
    // Never install without a valid embedded key: there is no unsigned fallback.
    let public_key =
        embedded_public_key().ok_or_else(|| "This build has no update signing key configured".to_owned())?;

    let config = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(MAX_REDIRECTS)
        .timeout_connect(Some(DOWNLOAD_CONNECT_TIMEOUT))
        .timeout_per_read(Some(DOWNLOAD_READ_TIMEOUT))
        .timeout_global(Some(DOWNLOAD_GLOBAL_TIMEOUT))
        .build();
    let agent = ureq::Agent::new_with_config(config);

    let known_total = update.linux_tarball_size;
    on_progress(InstallProgress {
        message: format!("Downloading {CHECKSUMS_ASSET}..."),
        fraction: 0.04,
        downloaded_bytes: 0,
        total_bytes: known_total,
    });
    let checksums_bytes = agent
        .get(checksums_url)
        .header("User-Agent", &user_agent())
        .call()
        .map_err(|e| format!("Failed to download checksums: {e}"))?
        .body_mut()
        .with_config()
        .limit(MAX_CHECKSUMS_BYTES)
        .read_to_vec()
        .map_err(|e| format!("Failed to read checksums: {e}"))?;

    on_progress(InstallProgress {
        message: format!("Downloading {SIGNATURE_ASSET}..."),
        fraction: 0.07,
        downloaded_bytes: 0,
        total_bytes: known_total,
    });
    let signature_text = agent
        .get(signature_url)
        .header("User-Agent", &user_agent())
        .call()
        .map_err(|e| format!("Failed to download {SIGNATURE_ASSET}: {e}"))?
        .body_mut()
        .with_config()
        .limit(MAX_SIGNATURE_BYTES)
        .read_to_string()
        .map_err(|e| format!("Failed to read {SIGNATURE_ASSET}: {e}"))?;

    // Verify the signature over the exact downloaded bytes before trusting any hash in them.
    on_progress(InstallProgress {
        message: format!("Verifying signature on {CHECKSUMS_ASSET}..."),
        fraction: 0.10,
        downloaded_bytes: 0,
        total_bytes: known_total,
    });
    verify_checksums_signature(&public_key, &checksums_bytes, &signature_text)?;
    let checksums_text =
        String::from_utf8(checksums_bytes).map_err(|_| format!("{CHECKSUMS_ASSET} is not valid UTF-8"))?;

    let expected_hash = parse_sha256_for_file(&checksums_text, LINUX_TARBALL_ASSET)
        .ok_or_else(|| format!("{LINUX_TARBALL_ASSET} not listed in {CHECKSUMS_ASSET}"))?;

    // Everything from here on lives in a fresh private dir, removed when `staging` drops.
    let staging = create_private_dir(&staging_base_dir())?;
    let archive_path = staging.path().join(LINUX_TARBALL_ASSET);

    on_progress(InstallProgress {
        message: format!("Downloading {LINUX_TARBALL_ASSET}..."),
        fraction: 0.12,
        downloaded_bytes: 0,
        total_bytes: known_total,
    });
    let resp = agent
        .get(tarball_url)
        .header("User-Agent", &user_agent())
        .call()
        .map_err(|e| format!("Failed to download release tarball: {e}"))?;
    let content_len = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or(known_total);
    let mut reader = resp.into_body().into_with_config().limit(MAX_TARBALL_BYTES).reader();
    let mut file = create_new_private_file(&archive_path).map_err(|e| format!("Failed to stage tarball: {e}"))?;
    let actual_hash = copy_and_hash_with_progress(&mut reader, &mut file, |downloaded| {
        let dl_frac = content_len.map_or(0.5, |tot| (downloaded as f32 / tot.max(1) as f32).clamp(0.0, 1.0));
        on_progress(InstallProgress {
            message: format!("Downloading {LINUX_TARBALL_ASSET}..."),
            fraction: 0.12 + dl_frac * 0.76,
            downloaded_bytes: downloaded,
            total_bytes: content_len,
        });
    })
    .map_err(|e| format!("Failed while downloading tarball: {e}"))?;
    drop(file);

    on_progress(InstallProgress {
        message: "Verifying SHA-256 checksum...".to_owned(),
        fraction: 0.90,
        downloaded_bytes: content_len.unwrap_or(0),
        total_bytes: content_len,
    });
    if !actual_hash.eq_ignore_ascii_case(&expected_hash) {
        return Err(format!(
            "Checksum mismatch for {LINUX_TARBALL_ASSET}: expected {expected_hash}, got {actual_hash}"
        ));
    }

    on_progress(InstallProgress {
        message: "Extracting and installing update...".to_owned(),
        fraction: 0.95,
        downloaded_bytes: content_len.unwrap_or(0),
        total_bytes: content_len,
    });
    let extract_dir = staging.path().join("extract");
    fs::create_dir(&extract_dir).map_err(|e| format!("Failed to create extract dir: {e}"))?;
    let status = std::process::Command::new("tar")
        .arg("--no-same-owner")
        .arg("-xzf")
        .arg(&archive_path)
        .arg("-C")
        .arg(&extract_dir)
        .status()
        .map_err(|e| format!("Failed to run tar: {e}"))?;
    if !status.success() {
        return Err("Failed to extract update archive".to_owned());
    }

    let installer = extract_dir.join("quickbrick-linux-x86_64").join("install-user.sh");
    if !installer.is_file() {
        return Err("Update archive is missing install-user.sh".to_owned());
    }
    let install_status = std::process::Command::new("bash")
        .arg(&installer)
        .status()
        .map_err(|e| format!("Failed to run install-user.sh: {e}"))?;
    drop(staging);
    if !install_status.success() {
        return Err("install-user.sh exited with an error".to_owned());
    }

    Ok(update.version.clone())
}

/// Parse a `major.minor.patch` tuple (ignoring leading `v` and any `-prerelease` / `+build`).
pub fn parse_semver_core(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().strip_prefix(['v', 'V']).unwrap_or(raw.trim());
    // Build metadata comes last and may itself contain '-', so strip it first.
    let without_build = trimmed.split_once('+').map_or(trimmed, |(c, _)| c);
    let (core, is_prerelease) = match without_build.split_once('-') {
        Some((c, _)) => (c, true),
        None => (without_build, false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch, is_prerelease))
}

/// Returns `true` when `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some((cmaj, cmin, cpat, cpre)), Some((nmaj, nmin, npat, npre))) =
        (parse_semver_core(current), parse_semver_core(candidate))
    else {
        return false;
    };
    match (nmaj, nmin, npat).cmp(&(cmaj, cmin, cpat)) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        // Stable release (npre == false) is newer than a pre-release of the same core version.
        std::cmp::Ordering::Equal => cpre && !npre,
    }
}

/// Extract the lowercase SHA-256 hex digest for `filename` from a `sha256sum`-format file.
pub fn parse_sha256_for_file(checksums_text: &str, filename: &str) -> Option<String> {
    for line in checksums_text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let name = name.trim_start_matches('*');
        if Path::new(name).file_name().and_then(|s| s.to_str()) == Some(filename)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Pure-Rust FIPS 180-4 SHA-256 returning a 64-character lowercase hex string (one-shot helper
/// for tests; downloads use the streaming [`Sha256`]).
#[cfg(test)]
fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize_hex()
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
    0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
    0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
    0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
    0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
    0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

/// Incremental SHA-256, so large downloads can be hashed while streaming to disk.
struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            let (head, rest) = data.split_at(take);
            if let Some(dst) = self.buf.get_mut(self.buf_len..self.buf_len + take) {
                dst.copy_from_slice(head);
            }
            self.buf_len += take;
            data = rest;
            if self.buf_len < 64 {
                return;
            }
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        let (blocks, tail) = data.as_chunks::<64>();
        for block in blocks {
            self.compress(block);
        }
        if let Some(dst) = self.buf.get_mut(..tail.len()) {
            dst.copy_from_slice(tail);
        }
        self.buf_len = tail.len();
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        let mut pad = [0u8; 72];
        pad[0] = 0x80;
        // Pad so that buf_len + pad_len ≡ 56 (mod 64), then append the 64-bit length.
        let pad_len = if self.buf_len < 56 {
            56 - self.buf_len
        } else {
            120 - self.buf_len
        };
        let total = self.total_len;
        self.update(pad.get(..pad_len).unwrap_or_default());
        self.update(&bit_len.to_be_bytes());
        self.total_len = total;

        let mut out = String::with_capacity(64);
        for word in self.h {
            use std::fmt::Write;
            let _ = write!(&mut out, "{word:08x}");
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (slot, chunk) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = self.h;
        for (k, wi) in SHA256_K.iter().zip(w) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(*k).wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in self.h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_prereleases() {
        assert!(is_newer_version("0.0.1", "v0.0.2"));
        assert!(is_newer_version("0.0.1", "v0.1.0"));
        assert!(is_newer_version("0.1.0-alpha.1", "v0.1.0"));
        assert!(!is_newer_version("0.1.0", "v0.1.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.1.0", "v0.1.0-rc.1"));
    }

    #[test]
    fn semver_strips_build_metadata_before_prerelease() {
        assert_eq!(parse_semver_core("1.0.0+build-5"), Some((1, 0, 0, false)));
        assert_eq!(parse_semver_core("v1.2.3-rc.1+build-5"), Some((1, 2, 3, true)));
        assert_eq!(parse_semver_core("1.2.3+meta"), Some((1, 2, 3, false)));
        assert!(!is_newer_version("1.0.0", "1.0.0+build-5"));
    }

    #[test]
    fn sha256_matches_nist_test_vectors_and_parses_sums_file() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let sums = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  quickbrick-linux-x86_64.tar.gz\n";
        assert_eq!(
            parse_sha256_for_file(sums, "quickbrick-linux-x86_64.tar.gz").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert!(parse_sha256_for_file(sums, "other.zip").is_none());
    }

    #[test]
    fn sha256_multi_block_vectors() {
        // 56 bytes: padding spills into a second block.
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // One million 'a', fed in uneven chunks to exercise the streaming buffer.
        let data = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_hex(&data),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        let mut hasher = Sha256::new();
        for chunk in data.chunks(1000 - 7) {
            hasher.update(chunk);
        }
        assert_eq!(
            hasher.finalize_hex(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn copy_and_hash_streams_and_hashes() {
        let data = vec![b'a'; 1_000_000];
        let mut out = Vec::new();
        let hash = copy_and_hash(&mut data.as_slice(), &mut out).unwrap();
        assert_eq!(out, data);
        assert_eq!(hash, "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
    }

    #[test]
    fn sums_file_skips_blank_and_short_lines() {
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums = format!("\nlonelytoken\n   \n{hash} *dist/quickbrick-linux-x86_64.tar.gz\n");
        assert_eq!(
            parse_sha256_for_file(&sums, "quickbrick-linux-x86_64.tar.gz").as_deref(),
            Some(hash)
        );
    }

    fn identity(p: &Path) -> Option<PathBuf> {
        Some(p.to_path_buf())
    }

    // Unix paths: self-update is Linux-only, and "/home/..." is not absolute on Windows.
    #[cfg(unix)]
    #[test]
    fn self_update_target_path_decision() {
        let home = Some(OsStr::new("/home/u"));
        // Default target is ~/.local/bin/quickbrick.
        assert!(exe_is_install_target(
            Path::new("/home/u/.local/bin/quickbrick"),
            None,
            home,
            identity
        ));
        // A relative XDG_BIN_HOME is ignored (as install-user.sh does), so ~/.local/bin wins.
        assert!(exe_is_install_target(
            Path::new("/home/u/.local/bin/quickbrick"),
            Some(OsStr::new("bin")),
            home,
            identity
        ));
        assert!(!exe_is_install_target(
            Path::new("bin/quickbrick"),
            Some(OsStr::new("bin")),
            home,
            identity
        ));
        // An absolute XDG_BIN_HOME is the target.
        assert!(exe_is_install_target(
            Path::new("/home/u/bin/quickbrick"),
            Some(OsStr::new("/home/u/bin")),
            home,
            identity
        ));
        // Running from somewhere else (e.g. a build tree) would install elsewhere: refuse.
        assert!(!exe_is_install_target(
            Path::new("/home/u/src/quickbrick/target/release/quickbrick"),
            None,
            home,
            identity
        ));
        assert!(!exe_is_install_target(
            Path::new("/home/u/.local/bin/quickbrick"),
            Some(OsStr::new("/home/u/bin")),
            home,
            identity
        ));
        // System locations are refused even if they match.
        assert!(!exe_is_install_target(
            Path::new("/usr/bin/quickbrick"),
            Some(OsStr::new("/usr/bin")),
            home,
            identity
        ));
        // No usable HOME and no XDG_BIN_HOME: no target.
        assert!(!exe_is_install_target(
            Path::new("/home/u/.local/bin/quickbrick"),
            None,
            Some(OsStr::new("relative")),
            identity
        ));
        assert!(!exe_is_install_target(
            Path::new("/home/u/.local/bin/quickbrick"),
            None,
            None,
            identity
        ));
    }

    #[test]
    fn asset_urls_must_come_from_the_release_download_prefix() {
        assert!(is_trusted_asset_url(
            "https://github.com/morelandjo/quickbrick/releases/download/v0.1.0/SHA256SUMS.txt"
        ));
        assert!(!is_trusted_asset_url(
            "http://github.com/morelandjo/quickbrick/releases/download/v0.1.0/SHA256SUMS.txt"
        ));
        assert!(!is_trusted_asset_url(
            "https://github.com/evil/quickbrick/releases/download/v0.1.0/SHA256SUMS.txt"
        ));
        assert!(!is_trusted_asset_url(
            "https://github.com.evil.example/morelandjo/quickbrick/releases/download/x"
        ));
        assert!(!is_trusted_asset_url(RELEASE_DOWNLOAD_PREFIX));
    }

    #[test]
    fn auto_check_preference_and_env() {
        assert!(parse_auto_check_pref("on\n"));
        assert!(parse_auto_check_pref(""));
        assert!(!parse_auto_check_pref("off\n"));
        assert!(!parse_auto_check_pref(" OFF "));
        assert!(read_auto_check_pref(Path::new(
            "/nonexistent/quickbrick/update-check.txt"
        )));

        assert!(env_disables_check(Some(OsStr::new("1"))));
        assert!(env_disables_check(Some(OsStr::new("true"))));
        assert!(!env_disables_check(Some(OsStr::new("0"))));
        assert!(!env_disables_check(Some(OsStr::new(""))));
        assert!(!env_disables_check(None));
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_is_fresh_0700_and_removed_on_drop() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir();
        let a = create_private_dir(&base).unwrap();
        let b = create_private_dir(&base).unwrap();
        assert_ne!(a.path(), b.path());
        let mode = fs::metadata(a.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let file = a.path().join("f");
        create_new_private_file(&file).unwrap();
        // An existing file is never reopened.
        assert!(create_new_private_file(&file).is_err());
        let path = a.path().to_path_buf();
        drop(a);
        assert!(!path.exists());
    }

    // Test vectors for the signature checks. Throwaway Ed25519 test keys, never used for releases:
    // generated offline with `openssl genpkey -algorithm ed25519` and signed with
    // `openssl pkeyutl -sign -rawin`, assembled into minisign's format with Python's hashlib:
    // public key = base64("Ed" || key id || pk); signature line = base64("ED" || key id ||
    // Ed25519(BLAKE2b-512(message))); global signature = Ed25519(signature || trusted comment).
    // The private keys were deleted after signing.
    const TEST_SUMS: &[u8] =
        b"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  quickbrick-linux-x86_64.tar.gz\n";
    /// Key id 0102030405060708; signed [`TEST_SUMS`].
    const TEST_PUB_A: &str = "untrusted comment: minisign public key 0807060504030201\n\
        RWQBAgMEBQYHCJnmUBHeLWu7P3HvtH9QDsZOyqpJAuPEm9nJ/tQPqPbM\n";
    /// A different key, key id 1112131415161718.
    const TEST_PUB_B: &str = "untrusted comment: minisign public key 1817161514131211\n\
        RWQREhMUFRYXGHUPkg1N13Kt24eCtaNMJfXDH/FqICz8t9lwZ5hX+L3O\n";
    /// Key B's public key under key A's id, so the key id check passes and the Ed25519 check fails.
    const TEST_PUB_B_WITH_A_ID: &str = "untrusted comment: minisign public key 0807060504030201\n\
        RWQBAgMEBQYHCHUPkg1N13Kt24eCtaNMJfXDH/FqICz8t9lwZ5hX+L3O\n";
    const TEST_MINISIG: &str = "untrusted comment: signature from minisign secret key\n\
        RUQBAgMEBQYHCItZ3HvBIbacErLuEupG0rCLqr/TYeBHaZU4L1J5Xun6ajhoMSXNrdGm8rXxdoaaOVvt41umDYUeK1jh/pw0Tgw=\n\
        trusted comment: timestamp:1765000000\tfile:SHA256SUMS.txt\thashed\n\
        FuPzed45mElFSHE9gs4gmZfHg/XEr6+vOZfzaTJW8ElRvvKchLNN7Ru+zKze+1KtLZum1RyDh+0dk2sZ/isAAQ==\n";

    fn test_key(text: &str) -> PublicKey {
        parse_update_public_key(text).unwrap()
    }

    #[test]
    fn updater_signature_valid_passes() {
        verify_checksums_signature(&test_key(TEST_PUB_A), TEST_SUMS, TEST_MINISIG).unwrap();
    }

    /// A signature made by the real minisign 0.12 CLI with a throwaway `-G -W` key (secret key
    /// discarded), exactly as the release workflow signs: `minisign -S -s key -m SHA256SUMS.txt`.
    #[test]
    fn updater_signature_from_minisign_cli_passes() {
        const CLI_PUB: &str = "untrusted comment: minisign public key 4EA34049C2D0619C\n\
            RWScYdDCSUCjTkE/0Z9ywG0Fh5EkGOrZ7X7J4dpo0EBfKiKH37CmxUWt\n";
        const CLI_MSG: &[u8] = b"abc  file\n";
        const CLI_MINISIG: &str = "untrusted comment: signature from minisign secret key\n\
            RUScYdDCSUCjThHzlHovkldovHKHjl/5vHxW7au0Idj+6WJxqfidC1CHkoR3x30aRzmYgiuMs9iM6G7akYJEkVWJnmpcvxShug4=\n\
            trusted comment: timestamp:1796682028\tfile:SHA256SUMS.txt\thashed\n\
            Na/T8XRhY+abgWOT/GuITri9ez5y+GRwY/LCTnh/JVA+XMBW+lkyzkGy4I6p7sTi/tldfBu4zUHD4er8JNKgAA==\n";
        verify_checksums_signature(&test_key(CLI_PUB), CLI_MSG, CLI_MINISIG).unwrap();
        assert!(verify_checksums_signature(&test_key(CLI_PUB), b"abd  file\n", CLI_MINISIG).is_err());
    }

    #[test]
    fn updater_embedded_key_is_configured() {
        assert!(
            embedded_public_key().is_some(),
            "packaging/minisign.pub must hold a valid key"
        );
    }

    #[test]
    fn updater_signature_rejects_tampered_sums() {
        let mut tampered = TEST_SUMS.to_vec();
        tampered[0] = b'c';
        assert!(verify_checksums_signature(&test_key(TEST_PUB_A), &tampered, TEST_MINISIG).is_err());
        let mut extended = TEST_SUMS.to_vec();
        extended.extend_from_slice(b"0000  evil.tar.gz\n");
        assert!(verify_checksums_signature(&test_key(TEST_PUB_A), &extended, TEST_MINISIG).is_err());
    }

    #[test]
    fn updater_signature_rejects_wrong_key() {
        assert!(verify_checksums_signature(&test_key(TEST_PUB_B), TEST_SUMS, TEST_MINISIG).is_err());
        assert!(verify_checksums_signature(&test_key(TEST_PUB_B_WITH_A_ID), TEST_SUMS, TEST_MINISIG).is_err());
    }

    #[test]
    fn updater_signature_rejects_malformed_minisig() {
        let key = test_key(TEST_PUB_A);
        let edited_comment = TEST_MINISIG.replace("timestamp:1765000000", "timestamp:1765000001");
        let no_global = TEST_MINISIG.lines().take(3).collect::<Vec<_>>().join("\n");
        let legacy = TEST_MINISIG.replacen("RUQB", "RWQB", 1);
        for bad in [
            "",
            "untrusted comment: only one line\n",
            "untrusted comment: x\nnot base64!!\ntrusted comment: y\nAAAA\n",
            // Valid lines but the trusted comment edited: the global signature no longer matches.
            edited_comment.as_str(),
            // Global signature line dropped.
            no_global.as_str(),
            // Legacy (non-prehashed) algorithm id "Ed" is refused.
            legacy.as_str(),
        ] {
            assert!(
                verify_checksums_signature(&key, TEST_SUMS, bad).is_err(),
                "accepted: {bad:?}"
            );
        }
    }

    #[test]
    fn updater_placeholder_or_missing_key_disables_self_update() {
        let placeholder = "untrusted comment: PLACEHOLDER: no QuickBrick update signing key is configured yet; see docs/book/src/installing.md\n";
        assert!(parse_update_public_key(placeholder).is_none());
        assert!(parse_update_public_key("").is_none());
        assert!(parse_update_public_key("untrusted comment: minisign public key\nnot-a-key\n").is_none());
        // A real key carrying the marker is still treated as a placeholder.
        assert!(parse_update_public_key(&format!("{TEST_PUB_A}# {PLACEHOLDER_KEY_MARKER}\n")).is_none());
        assert!(parse_update_public_key(TEST_PUB_A).is_some());
        // The committed file: while it is the placeholder, this build has no key.
        if EMBEDDED_PUBLIC_KEY.contains(PLACEHOLDER_KEY_MARKER) {
            assert!(embedded_public_key().is_none());
        } else {
            assert!(
                embedded_public_key().is_some(),
                "packaging/minisign.pub is not a valid key"
            );
        }

        let base = "https://github.com/morelandjo/quickbrick/releases/download/v9.0.0/";
        let tarball = format!("{base}quickbrick-linux-x86_64.tar.gz");
        let sums = format!("{base}SHA256SUMS.txt");
        let sig = format!("{base}SHA256SUMS.txt.minisig");
        let (tarball, sums, sig) = (Some(tarball.as_str()), Some(sums.as_str()), Some(sig.as_str()));
        assert!(release_allows_self_update(true, tarball, sums, sig));
        // No key: never self-update, even for a fully signed release.
        assert!(!release_allows_self_update(false, tarball, sums, sig));
        assert!(!compute_can_self_update(false, tarball, sums, sig));
        // Release without a .minisig (or one from an untrusted URL): fall back to the release page.
        assert!(!release_allows_self_update(true, tarball, sums, None));
        assert!(!release_allows_self_update(
            true,
            tarball,
            sums,
            Some("https://evil.example/SHA256SUMS.txt.minisig")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn relaunch_path_prefers_install_target_and_strips_linux_deleted_suffix() {
        let home = Some(OsStr::new("/home/u"));
        let target = PathBuf::from("/home/u/.local/bin/quickbrick");
        // When the updated install target exists, launch it even if current_exe says "(deleted)".
        assert_eq!(
            resolve_relaunch_path(
                None,
                home,
                Some(Path::new("/home/u/.local/bin/quickbrick (deleted)")),
                |p| p == target,
            ),
            Some(target.clone())
        );
        // When no user install exists, strip Linux's " (deleted)" suffix from current_exe.
        assert_eq!(
            resolve_relaunch_path(None, home, Some(Path::new("/tmp/quickbrick (deleted)")), |_| false,),
            Some(PathBuf::from("/tmp/quickbrick"))
        );
    }

    #[test]
    fn copy_and_hash_with_progress_reports_bytes() {
        let data = vec![b'b'; 300_000];
        let mut out = Vec::new();
        let mut updates = Vec::new();
        let hash = copy_and_hash_with_progress(&mut data.as_slice(), &mut out, |n| updates.push(n)).unwrap();
        assert_eq!(out.len(), data.len());
        assert_eq!(hash, sha256_hex(&data));
        assert!(updates.len() >= 2);
        assert_eq!(updates.last().copied(), Some(300_000));
        assert_eq!(format_bytes_mb(5 * 1024 * 1024), "5.0 MB");
    }
}
