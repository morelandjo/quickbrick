//! In-app update checker and verified self-updater for GitHub Releases.
//!
//! - Checks `https://api.github.com/repos/morelandjo/quickbrick/releases/latest` on a background
//!   thread (silently on startup, or explicitly via **Help -> Check for Updates...**).
//! - For user-local Linux installs (where the running executable directory is writable, such as
//!   `~/.local/bin`), downloads the release tarball, verifies its SHA-256 digest against
//!   `SHA256SUMS.txt`, and runs the bundled `install-user.sh` to update in place.
//! - For system-managed installs (e.g. `/usr/bin` from `.deb`) and macOS/Windows, opens the
//!   GitHub Release page in the default browser.

use eframe::egui;
use serde::Deserialize;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_RELEASES_PAGE: &str = "https://github.com/morelandjo/quickbrick/releases";
const LATEST_RELEASE_API: &str = "https://api.github.com/repos/morelandjo/quickbrick/releases/latest";
const LINUX_TARBALL_ASSET: &str = "quickbrick-linux-x86_64.tar.gz";
const CHECKSUMS_ASSET: &str = "SHA256SUMS.txt";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_TARBALL_BYTES: u64 = 128 * 1024 * 1024;

/// Metadata for a newer GitHub Release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: String,
    pub release_url: String,
    pub notes: String,
    pub linux_tarball_url: Option<String>,
    pub checksums_url: Option<String>,
}

/// Current state of the in-app updater.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(AvailableUpdate),
    Installing(String),
    InstalledRestartRequired(String),
    Error(String),
}

enum UpdateEvent {
    CheckFinished {
        silent: bool,
        result: Result<Option<AvailableUpdate>, String>,
    },
    InstallProgress(String),
    InstallFinished(Result<String, String>),
}

/// Manages background update checks, self-update installation, and the update banner/dialog UI.
#[derive(Default)]
pub struct UpdaterState {
    status: UpdateStatus,
    rx: Option<mpsc::Receiver<UpdateEvent>>,
    banner_dismissed: bool,
    window_open: bool,
    about_open: bool,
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

    /// Start downloading, SHA-256 verifying, and installing `update` (user-local Linux installs).
    pub fn start_self_update(&mut self, update: AvailableUpdate, egui_ctx: egui::Context) {
        if self.is_busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.status = UpdateStatus::Installing(format!("Downloading {}...", update.version));
        thread::spawn(move || {
            let result = run_linux_self_update(&update, |msg| {
                let _ = tx.send(UpdateEvent::InstallProgress(msg));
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
                                self.status = UpdateStatus::Available(update);
                            }
                            Ok(None) => {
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
                    UpdateEvent::InstallProgress(msg) => {
                        self.status = UpdateStatus::Installing(msg);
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

    /// Render a non-intrusive top banner when a newer release is available or finished installing.
    pub fn ui_banner(&mut self, ui: &mut egui::Ui) {
        if self.banner_dismissed {
            return;
        }
        match self.status.clone() {
            UpdateStatus::Available(update) => {
                let can_self = can_self_update(&update);
                egui::Panel::top("update_banner").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(56, 189, 248),
                            format!(
                                "QuickBrick {} is available (you have v{CURRENT_VERSION}).",
                                update.version
                            ),
                        );
                        if can_self && ui.button("Update Now").clicked() {
                            self.start_self_update(update.clone(), ui.ctx().clone());
                        }
                        if ui.button("Download Page").clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(&update.release_url));
                        }
                        if ui.button("Dismiss").clicked() {
                            self.banner_dismissed = true;
                        }
                    });
                });
            }
            UpdateStatus::Installing(msg) => {
                egui::Panel::top("update_banner").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(msg);
                    });
                });
            }
            UpdateStatus::InstalledRestartRequired(ver) => {
                egui::Panel::top("update_banner").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            egui::Color32::from_rgb(74, 222, 128),
                            format!("Updated to {ver}! Restart QuickBrick to use the new version."),
                        );
                        if ui.button("Dismiss").clicked() {
                            self.banner_dismissed = true;
                        }
                    });
                });
            }
            _ => {}
        }
    }

    /// Render the **Check for Updates** and **About QuickBrick** windows when open.
    pub fn ui_windows(&mut self, ctx: &egui::Context) {
        if self.window_open {
            let mut open = self.window_open;
            let status_snapshot = self.status.clone();
            egui::Window::new("Software Updates")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(380.0)
                .show(ctx, |ui| {
                    ui.label(format!("Installed version: v{CURRENT_VERSION}"));
                    ui.separator();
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
                            ui.strong(format!("New version available: {}", update.version));
                            if !update.notes.trim().is_empty() {
                                ui.add_space(4.0);
                                egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                                    ui.label(&update.notes);
                                });
                            }
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if can_self_update(&update) && ui.button("Download & Install Update").clicked() {
                                    self.start_self_update(update.clone(), ctx.clone());
                                }
                                if ui.button("Open Release Page").clicked() {
                                    ctx.open_url(egui::OpenUrl::new_tab(&update.release_url));
                                }
                            });
                            if !can_self_update(&update) {
                                ui.small(
                                    "System-managed or non-Linux install: download the installer from GitHub Releases.",
                                );
                            }
                        }
                        UpdateStatus::Installing(msg) => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(msg);
                            });
                        }
                        UpdateStatus::InstalledRestartRequired(ver) => {
                            ui.colored_label(
                                egui::Color32::from_rgb(74, 222, 128),
                                format!("Updated to {ver}. Close and relaunch QuickBrick to apply."),
                            );
                        }
                        UpdateStatus::Error(err) => {
                            ui.colored_label(egui::Color32::from_rgb(235, 95, 95), err);
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                if ui.button("Retry").clicked() {
                                    self.start_check(false, ctx.clone());
                                }
                                if ui.button("Open Releases Page").clicked() {
                                    ctx.open_url(egui::OpenUrl::new_tab(REPO_RELEASES_PAGE));
                                }
                            });
                        }
                    }
                });
            self.window_open = open;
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
                    ui.label("Open-source LEGO-compatible brick designer in Rust (wgpu, LDraw, MCP).");
                    ui.label("Licensed under MIT OR Apache-2.0.");
                    ui.add_space(6.0);
                    ui.hyperlink_to("GitHub Repository", "https://github.com/morelandjo/quickbrick");
                });
            self.about_open = open;
        }
    }
}

/// Returns `true` when in-place self-update is supported for the current platform and install dir.
fn can_self_update(update: &AvailableUpdate) -> bool {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return false;
    }
    if update.linux_tarball_url.is_none() || update.checksums_url.is_none() {
        return false;
    }
    is_current_exe_user_writable()
}

fn is_current_exe_user_writable() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let Some(dir) = exe.parent() else {
        return false;
    };
    // Avoid touching system package-manager directories like /usr/bin.
    if dir.starts_with("/usr") || dir.starts_with("/bin") || dir.starts_with("/opt") {
        return false;
    }
    let probe = dir.join(format!(".quickbrick-write-probe-{}", std::process::id()));
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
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
}

fn fetch_latest_release() -> Result<Option<AvailableUpdate>, String> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .http_status_as_error(false)
        .build();
    let agent = ureq::Agent::new_with_config(config);

    let mut resp = agent
        .get(LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", &format!("QuickBrick/{CURRENT_VERSION}"))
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

    let linux_tarball_url = rel
        .assets
        .iter()
        .find(|a| a.name == LINUX_TARBALL_ASSET)
        .map(|a| a.browser_download_url.clone());
    let checksums_url = rel
        .assets
        .iter()
        .find(|a| a.name == CHECKSUMS_ASSET)
        .map(|a| a.browser_download_url.clone());

    Ok(Some(AvailableUpdate {
        version: rel.tag_name,
        release_url: rel.html_url,
        notes: rel.body,
        linux_tarball_url,
        checksums_url,
    }))
}

fn run_linux_self_update(update: &AvailableUpdate, mut on_progress: impl FnMut(String)) -> Result<String, String> {
    let tarball_url = update
        .linux_tarball_url
        .as_deref()
        .ok_or_else(|| "Release has no Linux x86_64 tarball".to_owned())?;
    let checksums_url = update
        .checksums_url
        .as_deref()
        .ok_or_else(|| "Release has no SHA256SUMS.txt for verification".to_owned())?;

    let config = ureq::Agent::config_builder()
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .build();
    let agent = ureq::Agent::new_with_config(config);

    on_progress("Downloading SHA256SUMS.txt...".to_owned());
    let checksums_text = agent
        .get(checksums_url)
        .header("User-Agent", &format!("QuickBrick/{CURRENT_VERSION}"))
        .call()
        .map_err(|e| format!("Failed to download checksums: {e}"))?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Failed to read checksums: {e}"))?;

    let expected_hash = parse_sha256_for_file(&checksums_text, LINUX_TARBALL_ASSET)
        .ok_or_else(|| format!("{LINUX_TARBALL_ASSET} not listed in {CHECKSUMS_ASSET}"))?;

    on_progress(format!("Downloading {LINUX_TARBALL_ASSET}..."));
    let resp = agent
        .get(tarball_url)
        .header("User-Agent", &format!("QuickBrick/{CURRENT_VERSION}"))
        .call()
        .map_err(|e| format!("Failed to download release tarball: {e}"))?;
    let mut reader = resp.into_body().into_reader().take(MAX_TARBALL_BYTES);
    let mut tarball_bytes = Vec::new();
    reader
        .read_to_end(&mut tarball_bytes)
        .map_err(|e| format!("Failed while reading tarball: {e}"))?;

    on_progress("Verifying SHA-256 checksum...".to_owned());
    let actual_hash = sha256_hex(&tarball_bytes);
    if !actual_hash.eq_ignore_ascii_case(&expected_hash) {
        return Err(format!(
            "Checksum mismatch for {LINUX_TARBALL_ASSET}: expected {expected_hash}, got {actual_hash}"
        ));
    }

    let tmp_dir = std::env::temp_dir().join(format!("quickbrick-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("Failed to create temp dir: {e}"))?;
    let archive_path = tmp_dir.join(LINUX_TARBALL_ASSET);
    fs::write(&archive_path, &tarball_bytes).map_err(|e| format!("Failed to stage tarball: {e}"))?;

    on_progress("Extracting and installing update...".to_owned());
    let status = std::process::Command::new("tar")
        .args([
            "-xzf",
            &archive_path.to_string_lossy(),
            "-C",
            &tmp_dir.to_string_lossy(),
        ])
        .status()
        .map_err(|e| format!("Failed to run tar: {e}"))?;
    if !status.success() {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err("Failed to extract update archive".to_owned());
    }

    let installer = tmp_dir.join("quickbrick-linux-x86_64/install-user.sh");
    if !installer.is_file() {
        let _ = fs::remove_dir_all(&tmp_dir);
        return Err("Update archive is missing install-user.sh".to_owned());
    }
    let install_status = std::process::Command::new("bash")
        .arg(&installer)
        .status()
        .map_err(|e| format!("Failed to run install-user.sh: {e}"))?;
    let _ = fs::remove_dir_all(&tmp_dir);
    if !install_status.success() {
        return Err("install-user.sh exited with an error".to_owned());
    }

    Ok(update.version.clone())
}

/// Parse a `major.minor.patch` tuple (ignoring leading `v` and any `-prerelease` / `+build`).
pub fn parse_semver_core(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().strip_prefix(['v', 'V']).unwrap_or(raw.trim());
    let (core, is_prerelease) = match trimmed.split_once('-') {
        Some((c, _)) => (c, true),
        None => (trimmed.split_once('+').map_or(trimmed, |(c, _)| c), false),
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
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        if Path::new(name).file_name().and_then(|s| s.to_str()) == Some(filename) && hash.len() == 64 {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Pure-Rust FIPS 180-4 SHA-256 returning a 64-character lowercase hex string.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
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
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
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
}
