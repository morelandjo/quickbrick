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
#[derive(Debug, Clone)]
pub struct ThumbnailDiskCache {
    root: PathBuf,
}

impl ThumbnailDiskCache {
    pub fn new(root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&root);
        Self { root }
    }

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
    encode_png(size, size, &pixels)
}
