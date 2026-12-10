//! Video render output sink: streams raw RGBA8 path-traced frames directly to `ffmpeg` (H.264
//! MP4, zero intermediate PNG files) or writes a numbered PNG image sequence (`frame_0001.png`...).

use quickbrick_render::encode_png;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How much of the end of ffmpeg's stderr is kept for error messages.
const STDERR_TAIL_BYTES: usize = 2048;
/// How long ffmpeg gets to exit by itself after its input pipe broke, before it is killed.
const BROKEN_PIPE_GRACE: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// A command that does not flash a console window on Windows.
fn background_command(program: &str) -> Command {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Output container for a video render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoOutputFormat {
    /// H.264 `.mp4` encoded directly via `ffmpeg` on `PATH`.
    Mp4,
    /// Numbered PNG files (`frame_0001.png`, ...) written into a folder.
    PngSequence,
}

impl VideoOutputFormat {
    pub const ALL: [Self; 2] = [Self::Mp4, Self::PngSequence];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4 Video (ffmpeg)",
            Self::PngSequence => "PNG Image Sequence",
        }
    }
}

/// Check once whether `ffmpeg` is available on `PATH`.
#[must_use]
pub fn ffmpeg_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        background_command("ffmpeg")
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// ffmpeg arguments that read raw RGBA frames from stdin and write an H.264 MP4 to `output`.
fn ffmpeg_args(width: u32, height: u32, fps: u32, output: &Path) -> Vec<OsString> {
    let size = format!("{width}x{height}");
    let fps = fps.clamp(1, 120).to_string();
    let mut args: Vec<OsString> = ["-y", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "rgba"]
        .map(OsString::from)
        .to_vec();
    args.extend(["-s", &size, "-r", &fps, "-i", "pipe:0"].map(OsString::from));
    // H.264 yuv420p requires even dimensions; pad 1px if ever odd.
    args.extend(["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2", "-c:v", "libx264"].map(OsString::from));
    args.extend(["-pix_fmt", "yuv420p", "-crf", "18", "-movflags", "+faststart"].map(OsString::from));
    // Name the container explicitly: the user may have typed any file extension.
    args.extend(["-f", "mp4"].map(OsString::from));
    args.push(output.as_os_str().to_owned());
    args
}

/// A running encoder process that writes to a temporary file next to the final destination.
///
/// The destination is only touched by [`Self::finish`], once the encoder has succeeded. Dropping
/// an unfinished encode kills the process and deletes the temporary file.
pub struct Mp4Encode {
    dest: PathBuf,
    temp: PathBuf,
    child: Child,
    stdin: Option<ChildStdin>,
    stderr: Option<JoinHandle<String>>,
    /// Set when `temp` was renamed over `dest`, or must outlive this value.
    keep_temp: bool,
}

impl Mp4Encode {
    /// Reserve a temporary file beside `dest` and start the encoder command that `command` builds
    /// for that temporary path.
    fn start(dest: PathBuf, command: impl FnOnce(&Path) -> Command) -> Result<Self, String> {
        let temp = reserve_temp_file(&dest)?;
        let spawned = command(&temp)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(err) => {
                let _ = fs::remove_file(&temp);
                return Err(format!("Failed to launch ffmpeg: {err}"));
            }
        };
        let stdin = child.stdin.take();
        // Read stderr as it comes: a full pipe would block ffmpeg, and so the render.
        let stderr = child.stderr.take().map(|pipe| thread::spawn(move || read_tail(pipe)));
        Ok(Self {
            dest,
            temp,
            child,
            stdin,
            stderr,
            keep_temp: false,
        })
    }

    fn write_frame(&mut self, rgba: &[u8]) -> Result<(), String> {
        let Some(pipe) = self.stdin.as_mut() else {
            return Err("ffmpeg input pipe is already closed".to_owned());
        };
        let Err(err) = pipe.write_all(rgba) else {
            return Ok(());
        };
        // ffmpeg closed its input early; its exit status and stderr say why.
        drop(self.stdin.take());
        let deadline = Instant::now() + BROKEN_PIPE_GRACE;
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
                _ => {
                    let _ = self.child.kill();
                    break self.child.wait().ok();
                }
            }
        };
        Err(match status {
            Some(status) => self.failure_message(status),
            None => format!("Failed writing frame to ffmpeg: {err}"),
        })
    }

    /// Error text for an encoder that exited with `status`, including the end of its stderr.
    fn failure_message(&mut self, status: ExitStatus) -> String {
        let detail = self.stderr.take().and_then(|reader| reader.join().ok());
        let detail = detail.as_deref().map_or("", str::trim);
        let message = format!("ffmpeg failed ({status}) while encoding {}", self.dest.display());
        if detail.is_empty() {
            message
        } else {
            format!("{message}: {detail}")
        }
    }

    /// Close the input, wait for the encoder and move the finished file over the destination.
    /// Returns `Ok(false)` if `cancel` was set first; the destination is then untouched.
    fn finish(mut self, cancel: &AtomicBool) -> Result<bool, String> {
        // Closing stdin signals EOF to ffmpeg so it finalises the MP4 container.
        drop(self.stdin.take());
        let status = loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            match self.child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => thread::sleep(POLL_INTERVAL),
                Err(err) => return Err(format!("Failed waiting for ffmpeg: {err}")),
            }
        };
        if !status.success() {
            return Err(self.failure_message(status));
        }
        // Past this point the encode is complete. If only the move fails (for example the old
        // video is open in a player), keep the new one instead of throwing the render away.
        self.keep_temp = true;
        fs::rename(&self.temp, &self.dest).map_err(|err| {
            format!(
                "Could not replace {}: {err}. The finished video was kept as {}",
                self.dest.display(),
                self.temp.display()
            )
        })?;
        Ok(true)
    }
}

impl Drop for Mp4Encode {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !self.keep_temp {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

/// Read `pipe` to its end, returning the last [`STDERR_TAIL_BYTES`] of it.
fn read_tail(mut pipe: impl Read) -> String {
    let mut tail: Vec<u8> = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                tail.extend_from_slice(&buf[..n]);
                let excess = tail.len().saturating_sub(STDERR_TAIL_BYTES);
                tail.drain(..excess);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&tail).into_owned()
}

/// Create a new, uniquely named empty file in the same directory as `dest`.
fn reserve_temp_file(dest: &Path) -> Result<PathBuf, String> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let stem = dest.file_stem().unwrap_or_default().to_string_lossy();
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = dest.with_file_name(format!("{stem}.partial-{}-{n}.mp4", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(_) => return Ok(temp),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(format!("Cannot write to {}: {err}", temp.display())),
        }
    }
}

/// True for the file names the PNG sequence sink writes (`frame_0001.png`).
fn is_frame_file_name(name: &str) -> bool {
    name.strip_prefix("frame_")
        .and_then(|rest| rest.strip_suffix(".png"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Create the folder a PNG sequence goes into: `dir` itself, or a new `sequence_002`-style
/// subfolder when `dir` already holds frames, so renders never overwrite each other or mix.
fn prepare_sequence_dir(dir: &Path) -> Result<PathBuf, String> {
    let describe = |path: &Path, err: io::Error| format!("Failed to create frame directory {}: {err}", path.display());
    fs::create_dir_all(dir).map_err(|err| describe(dir, err))?;
    let entries = fs::read_dir(dir).map_err(|err| format!("Failed to read {}: {err}", dir.display()))?;
    let has_frames = entries
        .filter_map(Result::ok)
        .any(|entry| entry.file_name().to_str().is_some_and(is_frame_file_name));
    if !has_frames {
        return Ok(dir.to_path_buf());
    }
    for n in 2u32.. {
        let sub = dir.join(format!("sequence_{n:03}"));
        match fs::create_dir(&sub) {
            Ok(()) => return Ok(sub),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(describe(&sub, err)),
        }
    }
    Err(format!("No free frame folder name in {}", dir.display()))
}

/// Destination for rendered video frames.
pub enum VideoFrameSink {
    Mp4(Box<Mp4Encode>),
    PngSequence { dir: PathBuf, next_index: u32 },
}

impl VideoFrameSink {
    /// Open a video sink for `format` at `dest` (an `.mp4` file path or a folder for PNG frames).
    pub fn open(format: VideoOutputFormat, dest: PathBuf, width: u32, height: u32, fps: u32) -> Result<Self, String> {
        match format {
            VideoOutputFormat::Mp4 => {
                if !ffmpeg_available() {
                    return Err(
                        "ffmpeg was not found on PATH. Install ffmpeg or choose PNG Image Sequence.".to_owned(),
                    );
                }
                if let Some(parent) = dest.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("Failed to create output directory {}: {e}", parent.display()))?;
                }
                let encode = Mp4Encode::start(dest, |temp| {
                    let mut cmd = background_command("ffmpeg");
                    cmd.args(ffmpeg_args(width, height, fps, temp));
                    cmd
                })?;
                Ok(Self::Mp4(Box::new(encode)))
            }
            VideoOutputFormat::PngSequence => Ok(Self::PngSequence {
                dir: prepare_sequence_dir(&dest)?,
                next_index: 1,
            }),
        }
    }

    /// Write one rendered RGBA8 frame (`width * height * 4` bytes).
    pub fn write_frame(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
        match self {
            Self::Mp4(encode) => encode.write_frame(rgba),
            Self::PngSequence { dir, next_index } => {
                let filename = format!("frame_{:04}.png", *next_index);
                *next_index = next_index.saturating_add(1);
                let png = encode_png(width, height, rgba).map_err(|e| format!("Failed to encode PNG: {e}"))?;
                let path = dir.join(filename);
                // `create_new`: never replace a file that appeared since the folder was checked.
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .and_then(|mut file| file.write_all(&png))
                    .map_err(|e| format!("Failed to write {}: {e}", path.display()))
            }
        }
    }

    /// Flush and close the output, returning a human-readable completion message, or `None` if
    /// `cancel` was set before the output was complete.
    pub fn finish(self, frames: u32, cancel: &AtomicBool) -> Result<Option<String>, String> {
        match self {
            Self::Mp4(encode) => {
                let message = format!("Saved video {} ({frames} frames)", encode.dest.display());
                Ok(encode.finish(cancel)?.then_some(message))
            }
            Self::PngSequence { dir, .. } => Ok(Some(format!("Saved {frames} PNG frames to {}", dir.display()))),
        }
    }

    /// Abort an in-progress video export, deleting the partial video. The file the user chose to
    /// replace is untouched. (Dropping the sink does the same.)
    pub fn cancel(self) {
        drop(self);
    }
}

/// Format an ETA in seconds as `12s` or `1m 24s`.
#[must_use]
pub fn format_eta(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    if total < 60 {
        format!("{total}s")
    } else {
        format!("{}m {:02}s", total / 60, total % 60)
    }
}

/// Add the missing `.mp4` extension to a path from the save dialog. The dialog only asked about
/// replacing the name as typed, so an existing file under the extended name is refused.
fn with_mp4_extension(path: PathBuf) -> Result<PathBuf, String> {
    if path.extension().is_some() {
        return Ok(path);
    }
    let path = path.with_extension("mp4");
    if path.exists() {
        return Err(format!(
            "{} already exists. Choose it by its full name to replace it.",
            path.display()
        ));
    }
    Ok(path)
}

/// Ask for a destination for `format`, suggesting `default_stem` and `default_dir`. `Ok(None)`
/// means the dialog was cancelled.
pub fn pick_video_destination(
    format: VideoOutputFormat,
    default_stem: &str,
    default_dir: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    match format {
        VideoOutputFormat::Mp4 => {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Save Rendered Video (MP4)")
                .set_file_name(format!("{default_stem}.mp4"))
                .add_filter("MP4 Video (*.mp4)", &["mp4"]);
            if let Some(dir) = default_dir {
                dialog = dialog.set_directory(dir);
            }
            dialog.save_file().map(with_mp4_extension).transpose()
        }
        VideoOutputFormat::PngSequence => {
            let mut dialog = rfd::FileDialog::new().set_title("Choose Folder for PNG Frame Sequence");
            if let Some(dir) = default_dir {
                dialog = dialog.set_directory(dir);
            }
            Ok(dialog.pick_folder())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_sequence_sink_writes_numbered_frames() {
        let dir = std::env::temp_dir().join(format!("qb_vid_seq_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut sink = VideoFrameSink::open(VideoOutputFormat::PngSequence, dir.clone(), 2, 2, 30).unwrap();
        let rgba = [255u8, 0, 0, 255].repeat(4);
        sink.write_frame(2, 2, &rgba).unwrap();
        sink.write_frame(2, 2, &rgba).unwrap();
        let msg = sink.finish(2, &AtomicBool::new(false)).unwrap().unwrap();
        assert!(msg.contains("2 PNG frames"));
        assert!(dir.join("frame_0001.png").is_file());
        assert!(dir.join("frame_0002.png").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_eta_formats_seconds_and_minutes() {
        assert_eq!(format_eta(12.4), "12s");
        assert_eq!(format_eta(84.0), "1m 24s");
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("qb_video_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Start an encode to `dest` with a shell script in ffmpeg's place (`$1` is the output path).
    #[cfg(unix)]
    fn fake_encode(dest: &Path, script: &str) -> Mp4Encode {
        Mp4Encode::start(dest.to_path_buf(), |temp| {
            let mut cmd = Command::new("sh");
            cmd.arg("-c").arg(script).arg("sh").arg(temp);
            cmd
        })
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn mp4_replaces_the_target_only_when_the_encode_succeeds() {
        let dir = temp_dir("replace");
        let dest = dir.join("out.mp4");
        fs::write(&dest, "original").unwrap();

        // Cancelled mid-way.
        let mut encode = fake_encode(&dest, "cat > \"$1\"");
        encode.write_frame(b"partial").unwrap();
        VideoFrameSink::Mp4(Box::new(encode)).cancel();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "original");
        assert_eq!(file_names(&dir), ["out.mp4"]);

        // Cancelled while the encoder is finalising.
        let encode = fake_encode(&dest, "exec sleep 30");
        assert!(!encode.finish(&AtomicBool::new(true)).unwrap());
        assert_eq!(file_names(&dir), ["out.mp4"]);

        // Encoder failure.
        let encode = fake_encode(&dest, "cat > \"$1\"; exit 1");
        assert!(encode.finish(&AtomicBool::new(false)).is_err());
        assert_eq!(fs::read_to_string(&dest).unwrap(), "original");
        assert_eq!(file_names(&dir), ["out.mp4"]);

        // Success.
        let mut encode = fake_encode(&dest, "cat > \"$1\"");
        encode.write_frame(b"new video").unwrap();
        assert!(encode.finish(&AtomicBool::new(false)).unwrap());
        assert_eq!(fs::read_to_string(&dest).unwrap(), "new video");
        assert_eq!(file_names(&dir), ["out.mp4"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn encoder_errors_include_the_end_of_stderr() {
        let dir = temp_dir("stderr");
        let dest = dir.join("out.mp4");

        // Far more stderr than a pipe holds: undrained, the encoder would never exit.
        let noisy = "yes noise | head -c 300000 >&2; echo 'Unknown encoder libx264' >&2; exit 3";
        let err = fake_encode(&dest, noisy).finish(&AtomicBool::new(false)).unwrap_err();
        assert!(err.contains("Unknown encoder libx264"), "{err}");
        assert!(err.len() < STDERR_TAIL_BYTES + 500);

        // The same when the failure shows up as a broken pipe during a write.
        let mut encode = fake_encode(&dest, "echo 'No space left' >&2; exit 1");
        let frame = vec![0u8; 1 << 20];
        let err = (0..4).find_map(|_| encode.write_frame(&frame).err()).unwrap();
        assert!(err.contains("No space left"), "{err}");
        drop(encode);
        assert!(file_names(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ffmpeg_args_name_the_container() {
        let args = ffmpeg_args(64, 48, 30, Path::new("clip.weird"));
        let out = args.iter().position(|a| a == "clip.weird").unwrap();
        assert_eq!(out, args.len() - 1);
        assert_eq!(args[out - 2..out], ["-f", "mp4"]);
    }

    #[test]
    fn extension_fix_up_refuses_to_land_on_an_existing_file() {
        let dir = temp_dir("extension");
        assert_eq!(with_mp4_extension(dir.join("a")), Ok(dir.join("a.mp4")));
        fs::write(dir.join("a.mp4"), "original").unwrap();
        assert!(with_mp4_extension(dir.join("a")).is_err());
        // Typed in full: the dialog itself asked about replacing it.
        assert_eq!(with_mp4_extension(dir.join("a.mp4")), Ok(dir.join("a.mp4")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_sequence_does_not_touch_an_earlier_sequence() {
        let dir = temp_dir("sequence");
        fs::write(dir.join("notes.txt"), "x").unwrap();
        assert_eq!(prepare_sequence_dir(&dir), Ok(dir.clone()));
        fs::write(dir.join("frame_0007.png"), "old").unwrap();
        let sub = prepare_sequence_dir(&dir).unwrap();
        assert_eq!(sub, dir.join("sequence_002"));
        assert_eq!(prepare_sequence_dir(&dir), Ok(dir.join("sequence_003")));
        assert_eq!(fs::read_to_string(dir.join("frame_0007.png")).unwrap(), "old");
        let _ = fs::remove_dir_all(&dir);
    }
}
