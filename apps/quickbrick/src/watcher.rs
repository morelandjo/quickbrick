//! Lightweight polling file watcher for live MCP reload (issue #36, decision D9).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Watches an open `.ldr`/`.mpd` file and reports when its contents change on disk.
#[derive(Debug)]
pub struct FileWatcher {
    path: PathBuf,
    last_mtime: Option<SystemTime>,
    last_len: u64,
    last_hash: u64,
    poll_interval: Duration,
    last_poll: Instant,
}

impl FileWatcher {
    /// Start watching `path` with the given polling interval (e.g. 200 ms so external MCP
    /// edits appear in the app well within a second).
    pub fn new(path: PathBuf, poll_interval: Duration) -> Self {
        let (last_mtime, last_len, last_hash) = snapshot_file(&path);
        Self {
            path,
            last_mtime,
            last_len,
            last_hash,
            poll_interval,
            last_poll: Instant::now(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Force an immediate check (ignoring `poll_interval`), returning the new file bytes if changed.
    pub fn check_now(&mut self) -> Option<Vec<u8>> {
        self.last_poll = Instant::now();
        let meta = fs::metadata(&self.path).ok()?;
        let mtime = meta.modified().ok();
        let len = meta.len();

        // Fast-path skip only if both mtime and length match AND we still re-hash when mtime is None.
        let bytes = fs::read(&self.path).ok()?;
        let hash = fnv1a64(&bytes);
        if hash == self.last_hash && len == self.last_len && mtime == self.last_mtime {
            return None;
        }
        self.last_mtime = mtime;
        self.last_len = len;
        self.last_hash = hash;
        Some(bytes)
    }

    /// Record that the app itself just wrote `bytes` to the watched file, so the next poll does
    /// not report our own save as an external edit (which would reload and wipe undo history).
    /// A later external write still differs in content or mtime and is reported.
    pub fn acknowledge_write(&mut self, bytes: &[u8]) {
        self.last_mtime = fs::metadata(&self.path).ok().and_then(|m| m.modified().ok());
        self.last_len = bytes.len() as u64;
        self.last_hash = fnv1a64(bytes);
    }

    /// Poll if `poll_interval` has elapsed since the last check.
    pub fn poll_changed(&mut self) -> Option<Vec<u8>> {
        if self.last_poll.elapsed() < self.poll_interval {
            return None;
        }
        self.check_now()
    }
}

fn snapshot_file(path: &Path) -> (Option<SystemTime>, u64, u64) {
    let mtime = fs::metadata(path).ok().and_then(|m| m.modified().ok());
    match fs::read(path) {
        Ok(bytes) => (mtime, bytes.len() as u64, fnv1a64(&bytes)),
        Err(_) => (mtime, 0, 0),
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn detects_external_file_edits_immediately() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("quickbrick_watch_{nanos}.mpd"));
        fs::write(&path, "0 FILE a.ldr\n1 4 0 0 0 1 0 0 0 1 0 0 0 1 3001.dat\n0 NOFILE\n").unwrap();

        let mut watcher = FileWatcher::new(path.clone(), Duration::from_millis(50));
        assert!(watcher.check_now().is_none());

        // External edit (e.g. MCP save) changes file content -> detected immediately.
        let updated = "0 FILE a.ldr\n1 14 0 -24 0 1 0 0 0 1 0 0 0 1 3001.dat\n0 NOFILE\n";
        fs::write(&path, updated).unwrap();
        let changed = watcher.check_now().unwrap();
        assert_eq!(String::from_utf8(changed).unwrap(), updated);

        // Subsequent check with no further edit returns None.
        assert!(watcher.check_now().is_none());

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn acknowledged_own_write_is_not_reported_but_later_edits_are() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("quickbrick_watch_ack_{nanos}.mpd"));
        fs::write(&path, "0 a\n").unwrap();
        let mut watcher = FileWatcher::new(path.clone(), Duration::from_millis(50));

        let own = b"0 saved by app\n";
        fs::write(&path, own).unwrap();
        watcher.acknowledge_write(own);
        assert!(watcher.check_now().is_none(), "our own save must not trigger a reload");

        fs::write(&path, "0 external edit\n").unwrap();
        assert!(watcher.check_now().is_some());

        let _ = fs::remove_file(&path);
    }
}
