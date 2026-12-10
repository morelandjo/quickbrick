//! Video render output sink: streams raw RGBA8 path-traced frames directly to `ffmpeg` (H.264
//! MP4, zero intermediate PNG files) or writes a numbered PNG image sequence (`frame_0001.png`...).

use quickbrick_render::encode_png;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::OnceLock;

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
        Command::new("ffmpeg")
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// Destination for rendered video frames.
pub enum VideoFrameSink {
    Mp4 {
        path: PathBuf,
        child: Child,
        stdin: Option<ChildStdin>,
    },
    PngSequence {
        dir: PathBuf,
        next_index: u32,
    },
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
                // H.264 yuv420p requires even dimensions; crop 1px if ever odd.
                let size_arg = format!("{width}x{height}");
                let fps_arg = fps.clamp(1, 120).to_string();
                let mut child = Command::new("ffmpeg")
                    .arg("-y")
                    .arg("-loglevel")
                    .arg("error")
                    .arg("-f")
                    .arg("rawvideo")
                    .arg("-pix_fmt")
                    .arg("rgba")
                    .arg("-s")
                    .arg(&size_arg)
                    .arg("-r")
                    .arg(&fps_arg)
                    .arg("-i")
                    .arg("pipe:0")
                    .arg("-vf")
                    .arg("pad=ceil(iw/2)*2:ceil(ih/2)*2")
                    .arg("-c:v")
                    .arg("libx264")
                    .arg("-pix_fmt")
                    .arg("yuv420p")
                    .arg("-crf")
                    .arg("18")
                    .arg("-movflags")
                    .arg("+faststart")
                    .arg(&dest)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("Failed to launch ffmpeg: {e}"))?;
                let stdin = child.stdin.take();
                Ok(Self::Mp4 {
                    path: dest,
                    child,
                    stdin,
                })
            }
            VideoOutputFormat::PngSequence => {
                fs::create_dir_all(&dest)
                    .map_err(|e| format!("Failed to create frame directory {}: {e}", dest.display()))?;
                Ok(Self::PngSequence {
                    dir: dest,
                    next_index: 1,
                })
            }
        }
    }

    /// Write one rendered RGBA8 frame (`width * height * 4` bytes).
    pub fn write_frame(&mut self, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
        match self {
            Self::Mp4 { stdin, .. } => {
                let Some(pipe) = stdin.as_mut() else {
                    return Err("ffmpeg input pipe is already closed".to_owned());
                };
                pipe.write_all(rgba)
                    .map_err(|e| format!("Failed writing frame to ffmpeg: {e}"))
            }
            Self::PngSequence { dir, next_index } => {
                let filename = format!("frame_{:04}.png", *next_index);
                *next_index = next_index.saturating_add(1);
                let png = encode_png(width, height, rgba).map_err(|e| format!("Failed to encode PNG: {e}"))?;
                let path = dir.join(filename);
                fs::write(&path, png).map_err(|e| format!("Failed to write {}: {e}", path.display()))
            }
        }
    }

    /// Flush and close the output cleanly, returning a human-readable completion message.
    pub fn finish(mut self, frames: u32) -> Result<String, String> {
        match self {
            Self::Mp4 {
                ref path,
                ref mut child,
                ref mut stdin,
            } => {
                // Closing stdin signals EOF to ffmpeg so it finalises the MP4 container.
                drop(stdin.take());
                let output = child.wait().map_err(|e| format!("Failed waiting for ffmpeg: {e}"))?;
                if !output.success() {
                    return Err(format!(
                        "ffmpeg exited with status {output} while encoding {}",
                        path.display()
                    ));
                }
                Ok(format!("Saved video {} ({frames} frames)", path.display()))
            }
            Self::PngSequence { dir, .. } => Ok(format!("Saved {frames} PNG frames to {}", dir.display())),
        }
    }

    /// Abort an in-progress video export and clean up partial `.mp4` files.
    pub fn cancel(mut self) {
        if let Self::Mp4 {
            ref path,
            ref mut child,
            ref mut stdin,
        } = self
        {
            drop(stdin.take());
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(path);
        }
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

/// Pick a default destination path for `VideoOutputFormat` using `stem` and optional `dir`.
#[must_use]
pub fn pick_video_destination(
    format: VideoOutputFormat,
    default_stem: &str,
    default_dir: Option<&Path>,
) -> Option<PathBuf> {
    match format {
        VideoOutputFormat::Mp4 => {
            let mut dialog = rfd::FileDialog::new()
                .set_title("Save Rendered Video (MP4)")
                .set_file_name(format!("{default_stem}.mp4"))
                .add_filter("MP4 Video (*.mp4)", &["mp4"]);
            if let Some(dir) = default_dir {
                dialog = dialog.set_directory(dir);
            }
            let mut path = dialog.save_file()?;
            if path.extension().is_none() {
                path.set_extension("mp4");
            }
            Some(path)
        }
        VideoOutputFormat::PngSequence => {
            let mut dialog = rfd::FileDialog::new().set_title("Choose Folder for PNG Frame Sequence");
            if let Some(dir) = default_dir {
                dialog = dialog.set_directory(dir);
            }
            dialog.pick_folder()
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
        let msg = sink.finish(2).unwrap();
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
}
