//! Tests for resumable, verified library downloads (issue #7).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_ldraw::{DownloadError, DownloadProgress, LibrarySource, download_zip_resumable, use_existing_library};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = std::env::temp_dir().join(format!("quickbrick_dl_{tag}_{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn make_sample_zip_bytes() -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut cursor);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zw.start_file("ldraw/parts/3001.dat", opts).unwrap();
        // Make it big enough (~4 KiB) to split cleanly across an interrupted transfer.
        let body = "0 Brick 2 x 4\n".repeat(300);
        zw.write_all(body.as_bytes()).unwrap();
        zw.finish().unwrap();
    }
    cursor.into_inner()
}

fn parse_range_start(headers: &[String]) -> Option<usize> {
    for h in headers {
        let lower = h.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("range: bytes=") {
            let start_str = rest.split('-').next()?.trim();
            return start_str.parse::<usize>().ok();
        }
    }
    None
}

#[test]
fn resumes_interrupted_download_and_reports_progress() {
    let payload = Arc::new(make_sample_zip_bytes());
    let cut_at = payload.len() / 2;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let req_counter = Arc::clone(&requests);
    let payload_srv = Arc::clone(&payload);

    let handle = thread::spawn(move || {
        // Handle 2 connections: first truncates mid-body, second serves 206 Partial Content.
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let req_num = req_counter.fetch_add(1, Ordering::SeqCst);
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = Vec::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                headers.push(line.trim().to_owned());
            }

            if req_num == 0 {
                // Advertise full Content-Length but drop connection halfway!
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_srv.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(&payload_srv[..cut_at]).unwrap();
                stream.flush().unwrap();
            } else {
                let start = parse_range_start(&headers).unwrap_or(0);
                let slice = &payload_srv[start..];
                let header = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                    slice.len(),
                    start,
                    payload_srv.len() - 1,
                    payload_srv.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(slice).unwrap();
                stream.flush().unwrap();
            }
        }
    });

    let dir = temp_dir("resume");
    let dest = dir.join("complete.zip");
    let url = format!("http://{addr}/complete.zip");

    // First attempt fails mid-stream, leaving `.part` on disk.
    let first_err = download_zip_resumable(&url, &dest, |_| {});
    assert!(first_err.is_err());
    assert!(!dest.exists());

    // Second attempt resumes from `.part` via HTTP 206 and succeeds.
    let mut progress_events: Vec<DownloadProgress> = Vec::new();
    let res = download_zip_resumable(&url, &dest, |p| progress_events.push(p)).unwrap();
    assert!(res.resumed);
    assert_eq!(res.bytes, payload.len() as u64);
    assert!(dest.exists());
    assert!(!progress_events.is_empty());
    assert_eq!(progress_events.last().unwrap().downloaded_bytes, payload.len() as u64);

    handle.join().unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_corrupt_archive_and_cleans_part_file() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }
        let body = b"this is definitely not a zip archive";
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(header.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
        stream.flush().unwrap();
    });

    let dir = temp_dir("corrupt");
    let dest = dir.join("complete.zip");
    let url = format!("http://{addr}/complete.zip");

    let err = download_zip_resumable(&url, &dest, |_| {}).unwrap_err();
    assert!(matches!(err, DownloadError::CorruptArchive(_)));
    assert!(!dest.exists());
    assert!(!dir.join("complete.zip.part").exists());

    handle.join().unwrap();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn accepts_existing_library_folder_without_network() {
    let dir = temp_dir("existing");
    fs::create_dir_all(dir.join("parts")).unwrap();
    let _ = File::create(dir.join("parts/3001.dat")).unwrap();

    let src = use_existing_library(&dir).unwrap();
    assert!(matches!(src, LibrarySource::Folder(_)));

    let _ = fs::remove_dir_all(&dir);
}

/// One canned HTTP response: status line, extra headers, and body.
struct Reply {
    status: &'static str,
    headers: Vec<String>,
    body: Vec<u8>,
}

impl Reply {
    fn new(status: &'static str, body: &[u8]) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.to_vec(),
        }
    }

    fn header(mut self, h: impl Into<String>) -> Self {
        self.headers.push(h.into());
        self
    }
}

/// Serve one connection per entry of `handler` calls, recording each request's header lines.
fn serve<H>(connections: usize, handler: H) -> (String, thread::JoinHandle<Vec<Vec<String>>>)
where
    H: Fn(usize, &[String]) -> Reply + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let mut seen = Vec::new();
        for n in 0..connections {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = Vec::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                headers.push(line.trim().to_owned());
            }
            let reply = handler(n, &headers);
            let mut head = format!(
                "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                reply.status,
                reply.body.len()
            );
            for h in &reply.headers {
                head.push_str(h);
                head.push_str("\r\n");
            }
            head.push_str("\r\n");
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&reply.body).unwrap();
            stream.flush().unwrap();
            seen.push(headers);
        }
        seen
    });
    (format!("http://{addr}/complete.zip"), handle)
}

fn has_header(headers: &[String], name: &str) -> bool {
    let prefix = format!("{}:", name.to_ascii_lowercase());
    headers.iter().any(|h| h.to_ascii_lowercase().starts_with(&prefix))
}

fn header_value<'a>(headers: &'a [String], name: &str) -> Option<&'a str> {
    let prefix = format!("{}:", name.to_ascii_lowercase());
    headers
        .iter()
        .find(|h| h.to_ascii_lowercase().starts_with(&prefix))
        .map(|h| h[prefix.len()..].trim())
}

#[test]
fn resume_sends_if_range_with_stored_etag() {
    let payload = make_sample_zip_bytes();
    let cut_at = payload.len() / 2;
    let dir = temp_dir("ifrange");
    let dest = dir.join("complete.zip");
    fs::write(dir.join("complete.zip.part"), &payload[..cut_at]).unwrap();
    fs::write(dir.join("complete.zip.part.validator"), "\"v1\"").unwrap();

    let srv_payload = payload.clone();
    let (url, handle) = serve(1, move |_, headers| {
        let start = parse_range_start(headers).unwrap();
        Reply::new("206 Partial Content", &srv_payload[start..]).header(format!(
            "Content-Range: bytes {start}-{}/{}",
            srv_payload.len() - 1,
            srv_payload.len()
        ))
    });

    let res = download_zip_resumable(&url, &dest, |_| {}).unwrap();
    assert!(res.resumed);
    assert_eq!(fs::read(&dest).unwrap(), payload);
    assert!(!dir.join("complete.zip.part.validator").exists());

    let seen = handle.join().unwrap();
    assert_eq!(header_value(&seen[0], "if-range"), Some("\"v1\""));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persists_etag_from_interrupted_download() {
    let payload = make_sample_zip_bytes();
    let cut_at = payload.len() / 2;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let srv_payload = payload.clone();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
        }
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"abc\"\r\nConnection: close\r\n\r\n",
            srv_payload.len()
        );
        stream.write_all(header.as_bytes()).unwrap();
        stream.write_all(&srv_payload[..cut_at]).unwrap();
        stream.flush().unwrap();
    });

    let dir = temp_dir("etag");
    let dest = dir.join("complete.zip");
    assert!(download_zip_resumable(&format!("http://{addr}/complete.zip"), &dest, |_| {}).is_err());
    handle.join().unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("complete.zip.part.validator")).unwrap(),
        "\"abc\""
    );
    assert!(dir.join("complete.zip.part").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn server_ignoring_range_restarts_from_zero() {
    let payload = make_sample_zip_bytes();
    let dir = temp_dir("norange");
    let dest = dir.join("complete.zip");
    // Stale partial bytes that do not match the payload.
    fs::write(dir.join("complete.zip.part"), vec![0xAAu8; 1000]).unwrap();

    let srv_payload = payload.clone();
    let (url, handle) = serve(1, move |_, _| Reply::new("200 OK", &srv_payload));

    let res = download_zip_resumable(&url, &dest, |_| {}).unwrap();
    assert!(!res.resumed);
    assert_eq!(res.bytes, payload.len() as u64);
    assert_eq!(fs::read(&dest).unwrap(), payload);
    assert!(!dir.join("complete.zip.part").exists());

    let seen = handle.join().unwrap();
    assert!(has_header(&seen[0], "range"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn range_not_satisfiable_with_complete_part_finishes_without_download() {
    let payload = make_sample_zip_bytes();
    let dir = temp_dir("416ok");
    let dest = dir.join("complete.zip");
    fs::write(dir.join("complete.zip.part"), &payload).unwrap();

    let (url, handle) = serve(1, |_, _| Reply::new("416 Range Not Satisfiable", b""));
    let res = download_zip_resumable(&url, &dest, |_| {}).unwrap();
    assert!(res.resumed);
    assert_eq!(fs::read(&dest).unwrap(), payload);
    assert_eq!(handle.join().unwrap().len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn range_not_satisfiable_with_bad_part_restarts_from_zero() {
    let payload = make_sample_zip_bytes();
    let dir = temp_dir("416bad");
    let dest = dir.join("complete.zip");
    // Longer than the real file and not a ZIP.
    fs::write(dir.join("complete.zip.part"), vec![0x55u8; payload.len() + 100]).unwrap();

    let srv_payload = payload.clone();
    let (url, handle) = serve(2, move |n, _| {
        if n == 0 {
            Reply::new("416 Range Not Satisfiable", b"")
        } else {
            Reply::new("200 OK", &srv_payload)
        }
    });
    let res = download_zip_resumable(&url, &dest, |_| {}).unwrap();
    assert!(!res.resumed);
    assert_eq!(fs::read(&dest).unwrap(), payload);

    let seen = handle.join().unwrap();
    assert!(has_header(&seen[0], "range"));
    assert!(!has_header(&seen[1], "range"), "restart must not send Range");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mismatched_content_range_discards_part_and_restarts() {
    let payload = make_sample_zip_bytes();
    let cut_at = payload.len() / 2;
    let dir = temp_dir("badrange");
    let dest = dir.join("complete.zip");
    fs::write(dir.join("complete.zip.part"), &payload[..cut_at]).unwrap();

    let srv_payload = payload.clone();
    let (url, handle) = serve(2, move |n, _| {
        if n == 0 {
            // Claims to start 10 bytes later than requested; appending would corrupt the file.
            let start = cut_at + 10;
            Reply::new("206 Partial Content", &srv_payload[start..]).header(format!(
                "Content-Range: bytes {start}-{}/{}",
                srv_payload.len() - 1,
                srv_payload.len()
            ))
        } else {
            Reply::new("200 OK", &srv_payload)
        }
    });

    let res = download_zip_resumable(&url, &dest, |_| {}).unwrap();
    assert!(!res.resumed);
    assert_eq!(fs::read(&dest).unwrap(), payload);

    let seen = handle.join().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(!has_header(&seen[1], "range"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_crc_corrupt_archive_and_cleans_part_file() {
    let mut payload = make_sample_zip_bytes();
    // Entries are stored uncompressed, so flip one byte of file data: the central directory
    // stays valid and only the CRC-32 check can catch it.
    let pos = payload.windows(5).position(|w| w == b"Brick").unwrap();
    payload[pos] = b'X';

    let dir = temp_dir("crc");
    let dest = dir.join("complete.zip");
    let (url, handle) = serve(1, move |_, _| Reply::new("200 OK", &payload));

    let err = download_zip_resumable(&url, &dest, |_| {}).unwrap_err();
    assert!(
        matches!(err, DownloadError::CorruptArchive(_)),
        "unexpected error: {err}"
    );
    assert!(!dest.exists());
    assert!(!dir.join("complete.zip.part").exists());
    handle.join().unwrap();
    let _ = fs::remove_dir_all(&dir);
}
