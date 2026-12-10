//! Equirectangular HDRI environment map loader (`.hdr`, `.exr`, `.png`, `.jpg`) and tiled studio
//! floor texture loader (`PtFloorTexture`).
//!
//! Radiance `.hdr` (RGBE) files are decoded with a fast pure-Rust reader; OpenEXR (`.exr`), PNG,
//! and JPEG files are decoded via the pure-Rust `image` crate (`exr`, `png`, `jpeg` features).

use super::bvh::{linear_to_srgb, srgb_to_linear};
use quickbrick_core::Vec3;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::Path;

/// Largest environment-map file [`PtEnvMap::load_hdr_file`] will read (512 MiB). Paths can come
/// from untrusted `.mpd` metadata, so reads are capped and only regular files are accepted.
pub const MAX_HDRI_FILE_BYTES: u64 = 512 * 1024 * 1024;

/// Largest floor-texture file [`PtFloorTexture::load_file`] will read (128 MiB).
pub const MAX_FLOOR_TEXTURE_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// Largest side kept after decoding; larger maps are halved until both sides fit, so a kept
/// environment map is at most 2048 x 2048 linear `[f32; 4]` pixels (64 MiB).
const MAX_KEPT_SIDE: u32 = 2048;

/// Read at most `limit` bytes from a regular file. Rejects directories, FIFOs, devices
/// (`/dev/zero`) and files larger than `limit` without blocking or allocating past the cap.
fn read_capped_regular_file(path: &Path, limit: u64) -> Result<Vec<u8>, HdriError> {
    let meta = fs::metadata(path).map_err(|err| HdriError::Io(err.to_string()))?;
    if !meta.is_file() {
        return Err(HdriError::NotRegularFile);
    }
    if meta.len() > limit {
        return Err(HdriError::FileTooLarge { limit });
    }
    let file = fs::File::open(path).map_err(|err| HdriError::Io(err.to_string()))?;
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| HdriError::Io(err.to_string()))?;
    if bytes.len() as u64 > limit {
        return Err(HdriError::FileTooLarge { limit });
    }
    Ok(bytes)
}

/// Decoded equirectangular HDR environment map stored as linear `[r, g, b, 1.0]` pixels.
#[derive(Debug, Clone)]
pub struct PtEnvMap {
    pub width: u32,
    pub height: u32,
    /// Row-major top-to-bottom linear RGB values (padded to `[f32; 4]` for WGSL storage buffers).
    pub pixels: Vec<[f32; 4]>,
}

/// Errors produced when loading a Radiance `.hdr` environment map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HdriError {
    Io(String),
    InvalidHeader(&'static str),
    UnsupportedFormat(String),
    InvalidDimensions,
    UnexpectedEof,
    /// The path is not a regular file (directory, FIFO, device, ...).
    NotRegularFile,
    /// The file exceeds the read cap (`limit` bytes).
    FileTooLarge {
        limit: u64,
    },
}

impl fmt::Display for HdriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "failed to read HDRI file: {msg}"),
            Self::InvalidHeader(msg) => write!(f, "invalid Radiance .hdr header: {msg}"),
            Self::UnsupportedFormat(fmt_str) => write!(f, "unsupported .hdr format '{fmt_str}'"),
            Self::InvalidDimensions => write!(f, "invalid or unsupported .hdr dimensions"),
            Self::UnexpectedEof => write!(f, "unexpected end of .hdr pixel data"),
            Self::NotRegularFile => write!(f, "not a regular file"),
            Self::FileTooLarge { limit } => {
                write!(f, "file is larger than the {} MiB limit", limit / (1024 * 1024))
            }
        }
    }
}

impl std::error::Error for HdriError {}

impl PtEnvMap {
    /// Load and decode an equirectangular environment map (`.hdr`, `.exr`, `.png`, `.jpg`, `.jpeg`)
    /// from disk, halving images until both sides are at most 2048 px so GPU uploads stay compact.
    ///
    /// Only regular files up to [`MAX_HDRI_FILE_BYTES`] are read. Radiance `.hdr` files above
    /// 33,554,432 pixels (for example 16K x 8K) are rejected; other formats are bounded by the
    /// `image` crate's default decode allocation limit.
    pub fn load_hdr_file(path: &Path) -> Result<Self, HdriError> {
        let bytes = read_capped_regular_file(path, MAX_HDRI_FILE_BYTES)?;
        Self::from_any_bytes(&bytes)
    }

    /// Decode an environment map from raw bytes (supports Radiance `.hdr`, OpenEXR `.exr`, `.png`,
    /// and `.jpg`/`.jpeg`).
    pub fn from_any_bytes(data: &[u8]) -> Result<Self, HdriError> {
        if data.starts_with(b"#?RADIANCE") || data.starts_with(b"#?RGBE") {
            return Self::from_hdr_bytes(data);
        }
        let format = image::guess_format(data).map_err(|err| HdriError::UnsupportedFormat(err.to_string()))?;
        let img = image::load_from_memory_with_format(data, format)
            .map_err(|err| HdriError::UnsupportedFormat(err.to_string()))?;
        let (width, height) = (img.width(), img.height());
        if width == 0 || height == 0 {
            return Err(HdriError::InvalidDimensions);
        }
        let pixels: Vec<[f32; 4]> = if format == image::ImageFormat::OpenExr {
            // OpenEXR stores linear scene-referred HDR floats directly; clamp extreme solar spikes.
            let rgb32 = img.into_rgb32f();
            rgb32
                .pixels()
                .map(|p| {
                    [
                        if p.0[0].is_finite() {
                            p.0[0].clamp(0.0, 40.0)
                        } else {
                            0.0
                        },
                        if p.0[1].is_finite() {
                            p.0[1].clamp(0.0, 40.0)
                        } else {
                            0.0
                        },
                        if p.0[2].is_finite() {
                            p.0[2].clamp(0.0, 40.0)
                        } else {
                            0.0
                        },
                        1.0,
                    ]
                })
                .collect()
        } else {
            // 8-bit LDR images (PNG/JPEG): convert sRGB -> linear.
            let rgb8 = img.into_rgb8();
            rgb8.pixels()
                .map(|p| {
                    [
                        srgb_to_linear(f32::from(p.0[0]) / 255.0),
                        srgb_to_linear(f32::from(p.0[1]) / 255.0),
                        srgb_to_linear(f32::from(p.0[2]) / 255.0),
                        1.0,
                    ]
                })
                .collect()
        };

        Ok(Self { width, height, pixels }.fit_max_side())
    }

    /// Decode a Radiance `.hdr` (RGBE) image from raw bytes.
    pub fn from_hdr_bytes(data: &[u8]) -> Result<Self, HdriError> {
        let mut cursor = 0usize;
        let first_line = read_line(data, &mut cursor).ok_or(HdriError::InvalidHeader("empty file"))?;
        if !first_line.starts_with("#?RADIANCE") && !first_line.starts_with("#?RGBE") {
            return Err(HdriError::InvalidHeader("missing #?RADIANCE or #?RGBE magic"));
        }

        // Parse header key=value lines until the first empty line.
        loop {
            let line = read_line(data, &mut cursor).ok_or(HdriError::InvalidHeader("unterminated header"))?;
            if line.is_empty() {
                break;
            }
            if let Some(val) = line.strip_prefix("FORMAT=") {
                let trimmed = val.trim();
                if trimmed != "32-bit_rle_rgbe" {
                    return Err(HdriError::UnsupportedFormat(trimmed.to_owned()));
                }
            }
        }

        // Resolution line, standard is `-Y <height> +X <width>`.
        let res_line = read_line(data, &mut cursor).ok_or(HdriError::InvalidHeader("missing resolution line"))?;
        let (width, height, flip_y, flip_x) = parse_resolution_line(res_line)?;
        let pixel_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or(HdriError::InvalidDimensions)?;
        if width == 0 || height == 0 || pixel_count > 33_554_432 {
            return Err(HdriError::InvalidDimensions);
        }

        let w = width as usize;
        let h = height as usize;
        let mut pixels = vec![[0.0f32; 4]; pixel_count];
        let mut scanline = vec![[0u8; 4]; w];

        for row in 0..h {
            decode_scanline(data, &mut cursor, &mut scanline)?;
            let dst_y = if flip_y { h - 1 - row } else { row };
            let row_base = dst_y * w;
            for (x, rgbe) in scanline.iter().enumerate() {
                let dst_x = if flip_x { w - 1 - x } else { x };
                let rgb = rgbe_to_linear(*rgbe);
                pixels[row_base + dst_x] = [rgb[0], rgb[1], rgb[2], 1.0];
            }
        }

        // Keep GPU storage buffers compact (<= 64 MiB) so they stay under the 128 MiB WebGPU
        // storage-buffer binding limit. The 33,554,432-pixel cap above means the largest
        // accepted .hdr is about 8K x 4K; 16K x 8K files are rejected, not downsampled.
        Ok(Self { width, height, pixels }.fit_max_side())
    }

    /// Halve until both sides are at most [`MAX_KEPT_SIDE`] (caps width and height, so tall
    /// images are reduced too).
    fn fit_max_side(mut self) -> Self {
        while self.width > MAX_KEPT_SIDE || self.height > MAX_KEPT_SIDE {
            self = self.downsample_half();
        }
        self
    }

    fn downsample_half(&self) -> Self {
        let nw = (self.width / 2).max(1) as usize;
        let nh = (self.height / 2).max(1) as usize;
        let ow = self.width as usize;
        let oh = self.height as usize;
        let mut out = Vec::with_capacity(nw * nh);
        for y in 0..nh {
            let y0 = (y * 2).min(oh - 1);
            let y1 = (y * 2 + 1).min(oh - 1);
            for x in 0..nw {
                let x0 = (x * 2).min(ow - 1);
                let x1 = (x * 2 + 1).min(ow - 1);
                let a = self.pixels[y0 * ow + x0];
                let b = self.pixels[y0 * ow + x1];
                let c = self.pixels[y1 * ow + x0];
                let d = self.pixels[y1 * ow + x1];
                out.push([
                    0.25 * (a[0] + b[0] + c[0] + d[0]),
                    0.25 * (a[1] + b[1] + c[1] + d[1]),
                    0.25 * (a[2] + b[2] + c[2] + d[2]),
                    1.0,
                ]);
            }
        }
        Self {
            width: nw as u32,
            height: nh as u32,
            pixels: out,
        }
    }

    /// Bilinearly sample the equirectangular HDRI for unit direction `rd` (LDraw `-Y` up) rotated
    /// around the vertical axis by `rotation_rad`.
    #[must_use]
    pub fn sample(&self, rd: [f32; 3], rotation_rad: f32) -> [f32; 3] {
        self.sample_tilted(rd, rotation_rad, 0.0)
    }

    /// Bilinearly sample the equirectangular HDRI for unit direction `rd` (LDraw `-Y` up) with
    /// horizontal `rotation_rad` and vertical horizon `tilt_rad` (positive pulls the sky/clouds
    /// downward toward the horizon).
    #[must_use]
    pub fn sample_tilted(&self, rd: [f32; 3], rotation_rad: f32, tilt_rad: f32) -> [f32; 3] {
        if self.width == 0 || self.height == 0 || self.pixels.is_empty() {
            return [0.0; 3];
        }
        // Equirectangular mapping: azimuth around Y, elevation = -rd.y (LDraw -Y is up).
        let az = rd[2].atan2(rd[0]) + rotation_rad;
        let u = (az / std::f32::consts::TAU).rem_euclid(1.0);
        let theta = ((-rd[1]).clamp(-1.0, 1.0).acos() - tilt_rad).clamp(0.0, std::f32::consts::PI);
        let v = theta / std::f32::consts::PI;

        let wf = self.width as f32;
        let hf = self.height as f32;
        let fx = u * wf - 0.5;
        let fy = v * hf - 0.5;

        let x0 = (fx.floor() as isize).rem_euclid(self.width as isize) as usize;
        let x1 = (x0 + 1) % (self.width as usize);
        let y0 = (fy.floor() as isize).clamp(0, (self.height - 1) as isize) as usize;
        let y1 = (y0 + 1).min(self.height as usize - 1);

        let tx = fx - fx.floor();
        let ty = fy - fy.floor();
        let w = self.width as usize;

        let c00 = self.pixels[y0 * w + x0];
        let c10 = self.pixels[y0 * w + x1];
        let c01 = self.pixels[y1 * w + x0];
        let c11 = self.pixels[y1 * w + x1];

        let mut out = [0.0f32; 3];
        for i in 0..3 {
            let top = c00[i] + (c10[i] - c00[i]) * tx;
            let bot = c01[i] + (c11[i] - c01[i]) * tx;
            out[i] = top + (bot - top) * ty;
        }
        out
    }
}

fn read_line<'a>(data: &'a [u8], cursor: &mut usize) -> Option<&'a str> {
    if *cursor >= data.len() {
        return None;
    }
    let start = *cursor;
    let mut end = start;
    while end < data.len() && data[end] != b'\n' {
        end += 1;
    }
    *cursor = if end < data.len() { end + 1 } else { end };
    let slice = &data[start..end];
    let trimmed = slice.strip_suffix(b"\r").unwrap_or(slice);
    std::str::from_utf8(trimmed).ok()
}

fn parse_resolution_line(line: &str) -> Result<(u32, u32, bool, bool), HdriError> {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() != 4 {
        return Err(HdriError::InvalidDimensions);
    }
    let (y_tag, y_val, x_tag, x_val) = (parts[0], parts[1], parts[2], parts[3]);
    let flip_y = match y_tag {
        "-Y" => false,
        "+Y" => true,
        _ => return Err(HdriError::InvalidDimensions),
    };
    let flip_x = match x_tag {
        "+X" => false,
        "-X" => true,
        _ => return Err(HdriError::InvalidDimensions),
    };
    let height = y_val.parse::<u32>().map_err(|_| HdriError::InvalidDimensions)?;
    let width = x_val.parse::<u32>().map_err(|_| HdriError::InvalidDimensions)?;
    Ok((width, height, flip_y, flip_x))
}

fn decode_scanline(data: &[u8], cursor: &mut usize, out: &mut [[u8; 4]]) -> Result<(), HdriError> {
    let w = out.len();
    if *cursor + 4 > data.len() {
        return Err(HdriError::UnexpectedEof);
    }
    let b0 = data[*cursor];
    let b1 = data[*cursor + 1];
    let b2 = data[*cursor + 2];
    let b3 = data[*cursor + 3];

    // New-style adaptive RLE scanline: 2, 2, hi(width), lo(width).
    if b0 == 2 && b1 == 2 && (b2 & 0x80) == 0 && (8..=0x7FFF).contains(&w) {
        let rle_width = ((b2 as usize) << 8) | (b3 as usize);
        if rle_width != w {
            return Err(HdriError::InvalidDimensions);
        }
        *cursor += 4;
        for ch in 0..4 {
            let mut x = 0usize;
            while x < w {
                if *cursor >= data.len() {
                    return Err(HdriError::UnexpectedEof);
                }
                let code = data[*cursor];
                *cursor += 1;
                if code > 128 {
                    let run = (code - 128) as usize;
                    if *cursor >= data.len() || x + run > w {
                        return Err(HdriError::UnexpectedEof);
                    }
                    let val = data[*cursor];
                    *cursor += 1;
                    for px in &mut out[x..x + run] {
                        px[ch] = val;
                    }
                    x += run;
                } else {
                    let count = code as usize;
                    if count == 0 || *cursor + count > data.len() || x + count > w {
                        return Err(HdriError::UnexpectedEof);
                    }
                    for i in 0..count {
                        out[x + i][ch] = data[*cursor + i];
                    }
                    *cursor += count;
                    x += count;
                }
            }
        }
        return Ok(());
    }

    // Uncompressed (or legacy) flat RGBE pixels.
    let needed = w.checked_mul(4).ok_or(HdriError::InvalidDimensions)?;
    if *cursor + needed > data.len() {
        return Err(HdriError::UnexpectedEof);
    }
    for (i, px) in out.iter_mut().enumerate() {
        let base = *cursor + i * 4;
        *px = [data[base], data[base + 1], data[base + 2], data[base + 3]];
    }
    *cursor += needed;
    Ok(())
}

#[inline]
fn rgbe_to_linear(rgbe: [u8; 4]) -> [f32; 3] {
    if rgbe[3] == 0 {
        return [0.0; 3];
    }
    let scale = 2.0_f32.powi(i32::from(rgbe[3]) - 128 - 8);
    // Clamp extreme solar spikes (> 40.0) so equirectangular HDRIs converge smoothly without fireflies.
    [
        ((f32::from(rgbe[0]) + 0.5) * scale).min(40.0),
        ((f32::from(rgbe[1]) + 0.5) * scale).min(40.0),
        ((f32::from(rgbe[2]) + 0.5) * scale).min(40.0),
    ]
}

/// Decoded sRGB RGBA8 tiled floor texture for the path tracer (`.png`, `.jpg`, `.jpeg`, `.exr`, `.hdr`).
#[derive(Debug, Clone)]
pub struct PtFloorTexture {
    pub width: u32,
    pub height: u32,
    /// Row-major top-to-bottom sRGB RGBA8 bytes (`width * height * 4`).
    pub rgba: Vec<u8>,
}

impl PtFloorTexture {
    /// Load a floor albedo texture from disk (`.png`, `.jpg`, `.jpeg`, `.exr`, `.hdr`),
    /// automatically downsampling images larger than 2048 px on either side. Only regular files
    /// up to [`MAX_FLOOR_TEXTURE_FILE_BYTES`] are read.
    pub fn load_file(path: &Path) -> Result<Self, HdriError> {
        let bytes = read_capped_regular_file(path, MAX_FLOOR_TEXTURE_FILE_BYTES)?;
        Self::from_bytes(&bytes)
    }

    /// Decode a floor albedo texture from raw file bytes.
    pub fn from_bytes(data: &[u8]) -> Result<Self, HdriError> {
        let mut tex = if data.starts_with(b"#?RADIANCE") || data.starts_with(b"#?RGBE") {
            let env = PtEnvMap::from_hdr_bytes(data)?;
            let mut rgba = Vec::with_capacity((env.width as usize) * (env.height as usize) * 4);
            for px in &env.pixels {
                rgba.push((linear_to_srgb(px[0].clamp(0.0, 1.0)) * 255.0).round() as u8);
                rgba.push((linear_to_srgb(px[1].clamp(0.0, 1.0)) * 255.0).round() as u8);
                rgba.push((linear_to_srgb(px[2].clamp(0.0, 1.0)) * 255.0).round() as u8);
                rgba.push(255);
            }
            Self {
                width: env.width,
                height: env.height,
                rgba,
            }
        } else {
            let format = image::guess_format(data).map_err(|err| HdriError::UnsupportedFormat(err.to_string()))?;
            let img = image::load_from_memory_with_format(data, format)
                .map_err(|err| HdriError::UnsupportedFormat(err.to_string()))?;
            let rgba_img = img.into_rgba8();
            let (width, height) = rgba_img.dimensions();
            if width == 0 || height == 0 {
                return Err(HdriError::InvalidDimensions);
            }
            Self {
                width,
                height,
                rgba: rgba_img.into_raw(),
            }
        };

        while tex.width > MAX_KEPT_SIDE || tex.height > MAX_KEPT_SIDE {
            tex = tex.downsample_half();
        }
        Ok(tex)
    }

    fn downsample_half(&self) -> Self {
        let nw = (self.width / 2).max(1) as usize;
        let nh = (self.height / 2).max(1) as usize;
        let ow = self.width as usize;
        let oh = self.height as usize;
        let mut out = vec![0u8; nw * nh * 4];
        for y in 0..nh {
            let sy0 = (y * 2).min(oh - 1);
            let sy1 = (sy0 + 1).min(oh - 1);
            for x in 0..nw {
                let sx0 = (x * 2).min(ow - 1);
                let sx1 = (sx0 + 1).min(ow - 1);
                let idx00 = (sy0 * ow + sx0) * 4;
                let idx10 = (sy0 * ow + sx1) * 4;
                let idx01 = (sy1 * ow + sx0) * 4;
                let idx11 = (sy1 * ow + sx1) * 4;
                let dst = (y * nw + x) * 4;
                for c in 0..4 {
                    let sum = u16::from(self.rgba[idx00 + c])
                        + u16::from(self.rgba[idx10 + c])
                        + u16::from(self.rgba[idx01 + c])
                        + u16::from(self.rgba[idx11 + c]);
                    out[dst + c] = (sum / 4) as u8;
                }
            }
        }
        Self {
            width: nw as u32,
            height: nh as u32,
            rgba: out,
        }
    }

    /// Seamless-repeating bilinear sRGB-to-linear lookup for the CPU path tracer.
    #[must_use]
    pub fn sample_linear(&self, u_in: f32, v_in: f32) -> Vec3 {
        if self.width == 0 || self.height == 0 || self.rgba.len() < 4 {
            return Vec3::ONE;
        }
        let u = u_in.rem_euclid(1.0);
        let v = v_in.rem_euclid(1.0);
        let fx = u * self.width as f32 - 0.5;
        let fy = v * self.height as f32 - 0.5;
        let x0 = fx.floor().rem_euclid(self.width as f32) as usize;
        let y0 = fy.floor().rem_euclid(self.height as f32) as usize;
        let x1 = (x0 + 1) % self.width as usize;
        let y1 = (y0 + 1) % self.height as usize;
        let tx = fx - fx.floor();
        let ty = fy - fy.floor();
        let w = self.width as usize;

        let fetch = |x: usize, y: usize| -> Vec3 {
            let i = (y * w + x) * 4;
            Vec3::new(
                srgb_to_linear(f32::from(self.rgba[i]) / 255.0),
                srgb_to_linear(f32::from(self.rgba[i + 1]) / 255.0),
                srgb_to_linear(f32::from(self.rgba[i + 2]) / 255.0),
            )
        };
        let c00 = fetch(x0, y0);
        let c10 = fetch(x1, y0);
        let c01 = fetch(x0, y1);
        let c11 = fetch(x1, y1);
        let top = c00.lerp(c10, tx);
        let bot = c01.lerp(c11, tx);
        top.lerp(bot, ty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_uncompressed_and_rle_radiance_hdr() {
        // Minimal 2x1 uncompressed Radiance HDR: [1.0, 0.5, 0.25] and [0.0, 0.0, 0.0].
        let mut raw = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 2\n".to_vec();
        // Exponent 129 => scale = 2^(1-8) = 1/128; 128 -> ~1.0, 64 -> ~0.5, 32 -> ~0.25.
        raw.extend_from_slice(&[128, 64, 32, 129, 0, 0, 0, 0]);
        let env = PtEnvMap::from_hdr_bytes(&raw).unwrap();
        assert_eq!((env.width, env.height), (2, 1));
        assert!((env.pixels[0][0] - 1.0).abs() < 0.02);
        assert!((env.pixels[0][1] - 0.5).abs() < 0.02);
        assert!((env.pixels[0][2] - 0.25).abs() < 0.02);
        assert_eq!(env.pixels[1][0], 0.0);

        // Minimal 8x1 RLE scanline where all 8 pixels have R=128, G=128, B=128, E=129 (~1.0).
        let mut rle = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 8\n".to_vec();
        rle.extend_from_slice(&[2, 2, 0, 8]); // RLE header for width 8
        rle.extend_from_slice(&[128 + 8, 128]); // R channel run of 8
        rle.extend_from_slice(&[128 + 8, 128]); // G channel run of 8
        rle.extend_from_slice(&[128 + 8, 128]); // B channel run of 8
        rle.extend_from_slice(&[128 + 8, 129]); // E channel run of 8
        let env_rle = PtEnvMap::from_hdr_bytes(&rle).unwrap();
        assert_eq!((env_rle.width, env_rle.height), (8, 1));
        for px in &env_rle.pixels {
            assert!((px[0] - 1.0).abs() < 0.02);
        }
    }

    #[test]
    fn load_rejects_non_regular_and_oversized_files() {
        let dir = std::env::temp_dir().join(format!("qb-hdri-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Directory: not a regular file.
        assert_eq!(PtEnvMap::load_hdr_file(&dir).unwrap_err(), HdriError::NotRegularFile);
        assert_eq!(PtFloorTexture::load_file(&dir).unwrap_err(), HdriError::NotRegularFile);
        // Character device: rejected before any read, so /dev/zero cannot exhaust memory.
        #[cfg(unix)]
        assert_eq!(
            PtEnvMap::load_hdr_file(Path::new("/dev/zero")).unwrap_err(),
            HdriError::NotRegularFile
        );
        // Over the cap: a small file read with a tiny limit is refused.
        let file = dir.join("big.hdr");
        fs::write(&file, vec![0u8; 64]).unwrap();
        assert_eq!(
            read_capped_regular_file(&file, 16).unwrap_err(),
            HdriError::FileTooLarge { limit: 16 }
        );
        assert_eq!(read_capped_regular_file(&file, 64).unwrap().len(), 64);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tall_env_map_is_capped_in_both_dimensions() {
        let env = PtEnvMap {
            width: 16,
            height: 8192,
            pixels: vec![[0.5, 0.5, 0.5, 1.0]; 16 * 8192],
        }
        .fit_max_side();
        assert!(env.width <= MAX_KEPT_SIDE && env.height <= MAX_KEPT_SIDE);
        assert_eq!(env.pixels.len(), (env.width * env.height) as usize);
    }

    #[test]
    fn decodes_png_for_env_map_and_floor_texture() {
        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 2, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer
                .write_image_data(&[255, 128, 0, 255, 255, 128, 0, 255, 255, 128, 0, 255, 255, 128, 0, 255])
                .unwrap();
        }
        let env = PtEnvMap::from_any_bytes(&png_bytes).unwrap();
        assert_eq!((env.width, env.height), (2, 2));
        assert!(env.pixels[0][0] > 0.99);
        assert!(env.pixels[0][1] > 0.2 && env.pixels[0][1] < 0.25);

        let floor = PtFloorTexture::from_bytes(&png_bytes).unwrap();
        assert_eq!((floor.width, floor.height), (2, 2));
        let lin = floor.sample_linear(0.5, 0.5);
        assert!(lin.x > 0.99 && lin.y > 0.2 && lin.z < 0.01);
    }

    #[test]
    fn sample_tilted_pulls_upper_sky_down_into_horizon() {
        // 2x4 map: top two rows (sky) are blue [0, 0, 1], bottom two rows (ground) are red [1, 0, 0].
        let mut pixels = Vec::with_capacity(8);
        for row in 0..4 {
            let c = if row < 2 {
                [0.0, 0.0, 1.0, 1.0]
            } else {
                [1.0, 0.0, 0.0, 1.0]
            };
            pixels.push(c);
            pixels.push(c);
        }
        let env = PtEnvMap {
            width: 2,
            height: 4,
            pixels,
        };
        // A ray pitched 15° below the horizon (+Y in LDraw -Y-up space) normally samples the red
        // ground half, but with +35° horizon tilt it pulls the blue sky down into frame.
        let down_ray = [15.0_f32.to_radians().cos(), 15.0_f32.to_radians().sin(), 0.0];
        let untitled = env.sample_tilted(down_ray, 0.0, 0.0);
        let tilted = env.sample_tilted(down_ray, 0.0, 35.0_f32.to_radians());
        assert!(
            untitled[0] > untitled[2],
            "without tilt, downward ray sees ground: {untitled:?}"
        );
        assert!(
            tilted[2] > tilted[0],
            "positive tilt should pull blue sky down: {tilted:?}"
        );
    }
}
