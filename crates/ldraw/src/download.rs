//! Resumable, verified first-run download of the official LDraw library and LDCad Shadow Library (issue #7, D8).

use crate::library::{LibraryError, LibrarySource};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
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
    #[error("could not resume or restart the download: {0}")]
    ResumeFailed(String),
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
/// and verifying every entry (including CRC-32) before renaming into place.
///
/// Resume safety: the response's strong `ETag` (or else `Last-Modified`) is stored in
/// `<dest>.part.validator` and sent back as `If-Range` on resume, so a changed file is served
/// whole (200) instead of being spliced onto stale bytes. A 206 response is accepted only if its
/// `Content-Range` starts exactly at the length of the `.part` file. A server that ignores
/// `Range` (200), answers 416 for a `.part` that does not verify, or returns a mismatched
/// `Content-Range` causes the `.part` file to be discarded and the download restarted from zero
/// (at most once per call).
pub fn download_zip_resumable<F>(url: &str, dest: &Path, mut on_progress: F) -> Result<DownloadResult, DownloadError>
where
    F: FnMut(DownloadProgress),
{
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let paths = PartPaths::new(dest);
    let agent = download_agent();

    // First attempt may resume; if the server's answer is unusable for resuming, discard the
    // partial file and try exactly once more from zero.
    for _ in 0..2 {
        match attempt_download(&agent, url, &paths, &mut on_progress)? {
            Attempt::Done(result) => return Ok(result),
            Attempt::Restart => paths.discard(),
        }
    }
    Err(DownloadError::ResumeFailed(
        "server returned an unusable partial response after restarting from zero".to_owned(),
    ))
}

/// File locations used during a download.
struct PartPaths {
    dest: PathBuf,
    part: PathBuf,
    validator: PathBuf,
}

impl PartPaths {
    fn new(dest: &Path) -> Self {
        Self {
            dest: dest.to_path_buf(),
            part: path_with_suffix(dest, ".part"),
            validator: path_with_suffix(dest, ".part.validator"),
        }
    }

    /// Remove the partial file and its validator (best effort: missing files are fine).
    fn discard(&self) {
        let _ = fs::remove_file(&self.part);
        let _ = fs::remove_file(&self.validator);
    }

    /// Verify the completed `.part` file and move it to `dest`; discard it if it is corrupt.
    fn finish(&self) -> Result<(), DownloadError> {
        if let Err(err) = verify_zip(&self.part) {
            self.discard();
            return Err(err);
        }
        fs::rename(&self.part, &self.dest)?;
        let _ = fs::remove_file(&self.validator);
        Ok(())
    }
}

enum Attempt {
    Done(DownloadResult),
    Restart,
}

fn attempt_download<F>(
    agent: &ureq::Agent,
    url: &str,
    paths: &PartPaths,
    on_progress: &mut F,
) -> Result<Attempt, DownloadError>
where
    F: FnMut(DownloadProgress),
{
    let existing_len = fs::metadata(&paths.part).map(|m| m.len()).unwrap_or(0);

    let mut req = agent.get(url);
    if existing_len > 0 {
        req = req.header("Range", format!("bytes={existing_len}-"));
        if let Some(validator) = read_validator(&paths.validator) {
            req = req.header("If-Range", validator);
        }
    }

    let response = req.call().map_err(|e| DownloadError::Http(e.to_string()))?;
    let status = response.status().as_u16();

    let (resumed, mut downloaded, total_bytes, mut out) = match status {
        206 => {
            let Some(range) = parse_content_range(&response) else {
                return Ok(Attempt::Restart);
            };
            if range.start != existing_len {
                return Ok(Attempt::Restart);
            }
            let total = range
                .total
                .or_else(|| parse_content_length(&response).map(|r| existing_len.saturating_add(r)));
            let file = if existing_len == 0 {
                write_validator(&paths.validator, &response)?;
                File::create(&paths.part)?
            } else {
                OpenOptions::new().append(true).open(&paths.part)?
            };
            (existing_len > 0, existing_len, total, file)
        }
        200 => {
            // Either a fresh download or the server ignored `Range` / `If-Range` failed:
            // start over from byte zero.
            let total = parse_content_length(&response);
            let file = File::create(&paths.part)?;
            write_validator(&paths.validator, &response)?;
            (false, 0, total, file)
        }
        416 if existing_len > 0 => {
            // Possibly already fully downloaded in `.part`; otherwise the stored bytes do not
            // belong to the current file, so restart from zero.
            if verify_zip(&paths.part).is_err() {
                return Ok(Attempt::Restart);
            }
            fs::rename(&paths.part, &paths.dest)?;
            let _ = fs::remove_file(&paths.validator);
            on_progress(DownloadProgress {
                downloaded_bytes: existing_len,
                total_bytes: Some(existing_len),
            });
            return Ok(Attempt::Done(DownloadResult {
                path: paths.dest.clone(),
                bytes: existing_len,
                resumed: true,
            }));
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

    // If the server gave an exact length, verify we received the full byte count
    // (leave `.part` intact on short reads so a subsequent call can resume).
    if let Some(expected) = total_bytes
        && downloaded < expected
    {
        return Err(DownloadError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("incomplete transfer: received {downloaded} of {expected} bytes"),
        )));
    }

    paths.finish()?;

    Ok(Attempt::Done(DownloadResult {
        path: paths.dest.clone(),
        bytes: downloaded,
        resumed,
    }))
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

fn path_with_suffix(dest: &Path, suffix: &str) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn header_str<'a>(response: &'a ureq::http::Response<ureq::Body>, name: &str) -> Option<&'a str> {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
}

/// The value to send as `If-Range` on resume: a strong `ETag`, else `Last-Modified`.
/// Weak ETags (`W/"..."`) are not allowed in `If-Range` (RFC 9110 section 13.1.5).
fn resume_validator(response: &ureq::http::Response<ureq::Body>) -> Option<String> {
    if let Some(etag) = header_str(response, "etag")
        && !etag.is_empty()
        && !etag.starts_with("W/")
    {
        return Some(etag.to_owned());
    }
    header_str(response, "last-modified")
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// Persist the response's resume validator beside the `.part` file, or remove a stale one.
fn write_validator(path: &Path, response: &ureq::http::Response<ureq::Body>) -> Result<(), DownloadError> {
    match resume_validator(response) {
        Some(value) => fs::write(path, value)?,
        None => match fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        },
    }
    Ok(())
}

fn read_validator(path: &Path) -> Option<String> {
    let value = fs::read_to_string(path).ok()?;
    let value = value.trim();
    // Header values must be visible ASCII; ignore a damaged file rather than send garbage.
    (!value.is_empty() && value.bytes().all(|b| (0x20..0x7f).contains(&b))).then(|| value.to_owned())
}

/// A parsed `Content-Range: bytes <start>-<end>/<total|*>` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContentRange {
    start: u64,
    total: Option<u64>,
}

fn parse_content_range(response: &ureq::http::Response<ureq::Body>) -> Option<ContentRange> {
    parse_content_range_value(header_str(response, "content-range")?)
}

fn parse_content_range_value(value: &str) -> Option<ContentRange> {
    let rest = value.strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.trim().split_once('-')?;
    let start = start.trim().parse::<u64>().ok()?;
    let end = end.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    let total = match total.trim() {
        "*" => None,
        t => {
            let t = t.parse::<u64>().ok()?;
            if end >= t {
                return None;
            }
            Some(t)
        }
    };
    Some(ContentRange { start, total })
}

fn parse_content_length(response: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
}

/// Check the central directory and read every entry to the end, which makes the `zip` crate
/// verify each entry's CRC-32.
fn verify_zip(path: &Path) -> Result<(), DownloadError> {
    let file = BufReader::new(File::open(path)?);
    let mut archive = zip::ZipArchive::new(file).map_err(|e| DownloadError::CorruptArchive(e.to_string()))?;
    if archive.is_empty() {
        return Err(DownloadError::CorruptArchive("archive contains no entries".to_owned()));
    }
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| DownloadError::CorruptArchive(format!("entry {i}: {e}")))?;
        io::copy(&mut entry, &mut io::sink()).map_err(|e| DownloadError::CorruptArchive(format!("entry {i}: {e}")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_range() {
        assert_eq!(
            parse_content_range_value("bytes 100-199/200"),
            Some(ContentRange {
                start: 100,
                total: Some(200)
            })
        );
        assert_eq!(
            parse_content_range_value("bytes 5-9/*"),
            Some(ContentRange { start: 5, total: None })
        );
        assert_eq!(parse_content_range_value("bytes */200"), None);
        assert_eq!(parse_content_range_value("bytes 9-5/200"), None);
        assert_eq!(parse_content_range_value("bytes 0-200/200"), None);
        assert_eq!(parse_content_range_value("items 0-1/2"), None);
    }
}
