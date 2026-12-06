//! Resumable, verified first-run download of the official LDraw library and LDCad Shadow Library (issue #7, D8).

use crate::library::{LibraryError, LibrarySource};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use thiserror::Error;

/// Limit for DNS resolution of the download host.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(30);
/// Limit for establishing the connection, including the TLS handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Limit for receiving the complete response headers after the request is sent.
const RESPONSE_HEADERS_TIMEOUT: Duration = Duration::from_secs(60);
/// Limit for each individual socket read. A stalled transfer fails after this long with no
/// data; the overall transfer time is deliberately unbounded because `complete.zip` is ~130 MB.
const PER_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Official LDraw `complete.zip` download URL.
pub const LDRAW_COMPLETE_ZIP_URL: &str = "https://library.ldraw.org/library/updates/complete.zip";

/// Official LDCad Shadow Library archive URL (CC BY-SA 4.0).
pub const LDCAD_SHADOW_ZIP_URL: &str =
    "https://github.com/RolandMelkert/LDCadShadowLibrary/archive/refs/heads/main.zip";

/// Progress snapshot passed to download progress callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

/// Errors returned while downloading or verifying a library archive.
#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("unexpected HTTP status {0}")]
    HttpStatus(u16),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("downloaded archive is corrupt or not a valid ZIP: {0}")]
    CorruptArchive(String),
    #[error("library error: {0}")]
    Library(#[from] LibraryError),
}

/// Outcome of a completed download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadResult {
    pub path: PathBuf,
    pub bytes: u64,
    pub resumed: bool,
}

/// Download a ZIP archive from `url` to `dest`, resuming from `<dest>.part` if present
/// and verifying ZIP central-directory integrity before renaming into place.
pub fn download_zip_resumable<F>(url: &str, dest: &Path, mut on_progress: F) -> Result<DownloadResult, DownloadError>
where
    F: FnMut(DownloadProgress),
{
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let part_path = part_file_path(dest);
    let existing_len = match fs::metadata(&part_path) {
        Ok(meta) => meta.len(),
        Err(_) => 0,
    };

    let agent = download_agent();

    let mut req = agent.get(url);
    if existing_len > 0 {
        req = req.header("Range", format!("bytes={existing_len}-"));
    }

    let response = req.call().map_err(|e| DownloadError::Http(e.to_string()))?;
    let status = response.status().as_u16();

    let (resumed, mut downloaded, total_bytes, mut out) = match status {
        206 => {
            let remaining = parse_content_length(&response);
            let total = remaining.map(|r| existing_len.saturating_add(r));
            let file = OpenOptions::new().append(true).open(&part_path)?;
            (true, existing_len, total, file)
        }
        200 => {
            let total = parse_content_length(&response);
            let file = File::create(&part_path)?;
            (false, 0, total, file)
        }
        416 if existing_len > 0 => {
            // Possibly already fully downloaded in `.part`; verify it before failing.
            if verify_zip(&part_path).is_ok() {
                fs::rename(&part_path, dest)?;
                on_progress(DownloadProgress {
                    downloaded_bytes: existing_len,
                    total_bytes: Some(existing_len),
                });
                return Ok(DownloadResult {
                    path: dest.to_path_buf(),
                    bytes: existing_len,
                    resumed: true,
                });
            }
            let _ = fs::remove_file(&part_path);
            return Err(DownloadError::HttpStatus(416));
        }
        other => return Err(DownloadError::HttpStatus(other)),
    };

    let mut reader = response.into_body().into_reader();
    let mut buf = [0u8; 64 * 1024];

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        downloaded = downloaded.saturating_add(n as u64);
        on_progress(DownloadProgress {
            downloaded_bytes: downloaded,
            total_bytes,
        });
    }
    out.flush()?;
    drop(out);

    // If the server gave an exact Content-Length, verify we received the full byte count
    // (leave `.part` intact on short reads so a subsequent call can resume!).
    if let Some(expected) = total_bytes
        && downloaded < expected
    {
        return Err(DownloadError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("incomplete transfer: received {downloaded} of {expected} bytes"),
        )));
    }

    // Verify ZIP structure; if corrupt, remove the bad `.part` file.
    if let Err(err) = verify_zip(&part_path) {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    fs::rename(&part_path, dest)?;

    Ok(DownloadResult {
        path: dest.to_path_buf(),
        bytes: downloaded,
        resumed,
    })
}

/// Download the official LDraw `complete.zip` into `dest_dir/complete.zip`.
pub fn download_ldraw_library<F>(dest_dir: &Path, on_progress: F) -> Result<DownloadResult, DownloadError>
where
    F: FnMut(DownloadProgress),
{
    download_zip_resumable(LDRAW_COMPLETE_ZIP_URL, &dest_dir.join("complete.zip"), on_progress)
}

/// Download the official LDCad Shadow Library archive into `dest_dir/shadow.zip`.
pub fn download_shadow_library<F>(dest_dir: &Path, on_progress: F) -> Result<DownloadResult, DownloadError>
where
    F: FnMut(DownloadProgress),
{
    download_zip_resumable(LDCAD_SHADOW_ZIP_URL, &dest_dir.join("shadow.zip"), on_progress)
}

/// Validate an existing LDraw folder or ZIP path (offline / existing-install option).
pub fn use_existing_library(path: &Path) -> Result<LibrarySource, DownloadError> {
    let source = LibrarySource::from_path(path)?;
    if let LibrarySource::Zip(zip_path) = &source {
        verify_zip(zip_path)?;
    }
    Ok(source)
}

/// HTTP agent with connect and per-read timeouts but no overall (global or body) limit.
fn download_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_resolve(Some(RESOLVE_TIMEOUT))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(RESPONSE_HEADERS_TIMEOUT))
        .timeout_per_read(Some(PER_READ_TIMEOUT))
        .timeout_global(None)
        .timeout_recv_body(None)
        .build();
    ureq::Agent::new_with_config(config)
}

fn part_file_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

fn parse_content_length(response: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
}

fn verify_zip(path: &Path) -> Result<(), DownloadError> {
    let file = File::open(path)?;
    let archive = zip::ZipArchive::new(file).map_err(|e| DownloadError::CorruptArchive(e.to_string()))?;
    if archive.is_empty() {
        return Err(DownloadError::CorruptArchive("archive contains no entries".to_owned()));
    }
    Ok(())
}
