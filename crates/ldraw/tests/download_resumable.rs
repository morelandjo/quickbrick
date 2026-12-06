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
