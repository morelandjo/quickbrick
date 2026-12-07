//! wgpu renderer for QuickBrick models. Has no dependency on egui.
//!
//! Layer 2. Depends only on `quickbrick-core` (and `wgpu` / `png` / `pollster` / `bytemuck`).

pub mod camera;
pub mod ground;
pub mod harness;
pub mod lines;
pub mod lod;
pub mod pipeline;
pub mod thumbnail;

pub use camera::{Camera, CameraPreset, Projection};
pub use ground::{GroundConfig, GroundMode, build_baseplate, build_ground_grid_vertices, snap_center_to_stud_grid};
pub use harness::{
    HeadlessContext, OffscreenTarget, RenderError, SnapshotDiff, compare_rgba, decode_png, encode_png,
    render_smoke_triangle_png,
};
pub use lines::{ConditionalLineVertex, EdgeVertex, LineRenderer, is_conditional_line_visible};
pub use lod::{STUD_DIAMETER_LDU, StudLodConfig, StudLodLevel, projected_stud_pixels, select_stud_lod};
pub use pipeline::{GpuMesh, InstancedRenderer, MeshVertex, RenderInstance};
pub use thumbnail::{
    DEFAULT_THUMBNAIL_SIZE, THUMBNAIL_RENDER_VERSION, ThumbnailDiskCache, default_thumbnail_cache_dir,
    render_part_thumbnail_png, render_part_thumbnail_rgba,
};

/// Per-frame counters, used by tests and a future debug overlay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderStats {
    pub draw_calls: u32,
    pub instances: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_default_to_zero() {
        assert_eq!(
            RenderStats::default(),
            RenderStats {
                draw_calls: 0,
                instances: 0
            }
        );
    }
}
