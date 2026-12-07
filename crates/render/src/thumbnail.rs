//! Offscreen part thumbnail renderer and PNG disk cache (issue #32).

use crate::camera::{Camera, CameraPreset};
use crate::harness::{HeadlessContext, OffscreenTarget, RenderError, decode_png, encode_png};
use crate::lines::{EdgeVertex, LineRenderer};
use crate::pipeline::{GpuMesh, InstancedRenderer, MeshVertex, RenderInstance};
use quickbrick_core::{Affine3A, ColorId, Vec3};
use std::fs;
use std::path::{Path, PathBuf};

/// Default thumbnail edge length in pixels.
pub const DEFAULT_THUMBNAIL_SIZE: u32 = 96;

/// Version of the thumbnail render style (camera, lighting, colours, edges). Bump this whenever
/// the rendered output changes so stale cached PNGs are never served.
pub const THUMBNAIL_RENDER_VERSION: u32 = 1;

/// Default OS cache directory for rendered part thumbnails.
pub fn default_thumbnail_cache_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Library/Caches/quickbrick/thumbnails");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("quickbrick").join("thumbnails");
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(xdg).join("quickbrick/thumbnails");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".cache/quickbrick/thumbnails");
    }
    std::env::temp_dir().join("quickbrick-thumbnails")
}

/// On-disk PNG cache for rendered part thumbnails.
///
/// Entries live in a `v{THUMBNAIL_RENDER_VERSION}-{size}` subdirectory of the base directory,
/// so a render-style change or a different pixel size never serves a stale PNG.
#[derive(Debug, Clone)]
pub struct ThumbnailDiskCache {
    root: PathBuf,
}

impl ThumbnailDiskCache {
    /// Create a cache for thumbnails of `size` pixels under `base`.
    pub fn new(base: PathBuf, size: u32) -> Self {
        Self::with_version(base, size, THUMBNAIL_RENDER_VERSION)
    }

    fn with_version(base: PathBuf, size: u32, version: u32) -> Self {
        let root = base.join(format!("v{version}-{size}"));
        let _ = fs::create_dir_all(&root);
        Self { root }
    }

    /// The versioned directory holding this cache's PNG files.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path_for(&self, part_id: &str) -> PathBuf {
        let safe: String = part_id
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| match c {
                'a'..='z' | '0'..='9' | '-' | '_' | '.' => c,
                _ => '_',
            })
            .collect();
        self.root.join(format!("{safe}.png"))
    }

    /// Load a cached thumbnail from disk as `(width, height, rgba8)`.
    pub fn load_rgba(&self, part_id: &str) -> Option<(u32, u32, Vec<u8>)> {
        let bytes = fs::read(self.path_for(part_id)).ok()?;
        decode_png(&bytes).ok()
    }

    /// Atomically persist encoded PNG bytes for `part_id`.
    pub fn save_png(&self, part_id: &str, png_bytes: &[u8]) -> std::io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let dest = self.path_for(part_id);
        let tmp = dest.with_extension(format!("png.{}.tmp", std::process::id()));
        fs::write(&tmp, png_bytes)?;
        fs::rename(&tmp, &dest)?;
        Ok(())
    }
}

/// Render a single part mesh + edges into a square offscreen PNG thumbnail from an isometric angle.
#[allow(clippy::too_many_arguments)]
pub fn render_part_thumbnail_png(
    ctx: &HeadlessContext,
    renderer: &mut InstancedRenderer,
    line_renderer: &mut LineRenderer,
    vertices: &[MeshVertex],
    edges: &[EdgeVertex],
    bounds: (Vec3, Vec3),
    size: u32,
    rgba: [f32; 4],
) -> Result<Vec<u8>, RenderError> {
    let (w, h, pixels) = render_part_thumbnail_rgba(ctx, renderer, line_renderer, vertices, edges, bounds, size, rgba)?;
    encode_png(w, h, &pixels)
}

/// Render a single part thumbnail and return `(width, height, rgba8)` pixels without PNG encoding.
#[allow(clippy::too_many_arguments)]
pub fn render_part_thumbnail_rgba(
    ctx: &HeadlessContext,
    renderer: &mut InstancedRenderer,
    line_renderer: &mut LineRenderer,
    vertices: &[MeshVertex],
    edges: &[EdgeVertex],
    bounds: (Vec3, Vec3),
    size: u32,
    rgba: [f32; 4],
) -> Result<(u32, u32, Vec<u8>), RenderError> {
    let size = size.max(16);
    let target = OffscreenTarget::new(&ctx.device, size, size);
    let mesh = if vertices.is_empty() {
        GpuMesh::from_box(&ctx.device, "thumb-fallback-box", bounds.0, bounds.1)
    } else {
        GpuMesh::from_vertices(&ctx.device, "thumb-mesh", vertices)
    };
    let instance = RenderInstance {
        mesh_id: 0,
        color_id: ColorId(71),
        rgba,
        transform: Affine3A::IDENTITY,
    };

    let mut camera = Camera::default();
    camera.set_preset(CameraPreset::Isometric);
    camera.fit_to_bounds(bounds.0, bounds.1, 1.0);

    line_renderer.upload(&ctx.device, &ctx.queue, edges, &[]);
    renderer.render_scene(
        &ctx.device,
        &ctx.queue,
        target.view(),
        None,
        size,
        size,
        wgpu::Color::TRANSPARENT,
        &camera,
        &[mesh],
        &[instance],
        Some(line_renderer),
    );

    let pixels = target.read_rgba(ctx)?;
    Ok((size, size, pixels))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_base(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("quickbrick-thumb-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn sample_png() -> Vec<u8> {
        let pixels: Vec<u8> = (0..4 * 4 * 4).map(|i| (i * 7 % 256) as u8).collect();
        match encode_png(4, 4, &pixels) {
            Ok(png) => png,
            Err(e) => panic!("encode failed: {e}"),
        }
    }

    #[test]
    fn disk_cache_round_trip_returns_same_bytes() {
        let base = temp_base("roundtrip");
        let cache = ThumbnailDiskCache::new(base.clone(), 96);
        let png = sample_png();
        assert!(cache.save_png("3001.dat", &png).is_ok());
        let on_disk = fs::read(cache.path_for("3001.dat")).ok();
        assert_eq!(on_disk.as_deref(), Some(png.as_slice()));
        let expected = decode_png(&png).ok();
        assert!(expected.is_some());
        assert_eq!(cache.load_rgba("3001.DAT"), expected);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn size_or_version_change_misses_cache() {
        let base = temp_base("miss");
        let cache = ThumbnailDiskCache::new(base.clone(), 96);
        assert!(cache.save_png("3001.dat", &sample_png()).is_ok());
        assert!(cache.load_rgba("3001.dat").is_some());

        let other_size = ThumbnailDiskCache::new(base.clone(), 128);
        assert!(other_size.load_rgba("3001.dat").is_none());

        let other_version = ThumbnailDiskCache::with_version(base.clone(), 96, THUMBNAIL_RENDER_VERSION + 1);
        assert!(other_version.load_rgba("3001.dat").is_none());
        assert_ne!(cache.root(), other_size.root());
        assert_ne!(cache.root(), other_version.root());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn path_for_sanitises_part_names() {
        let cache = ThumbnailDiskCache::new(temp_base("sanitise"), 96);
        let path = cache.path_for("s\\..\\Foo Bar.DAT");
        assert_eq!(path.parent(), Some(cache.root()));
        let _ = fs::remove_dir_all(cache.root());
    }
}
