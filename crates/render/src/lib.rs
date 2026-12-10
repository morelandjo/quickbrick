//! wgpu renderer for QuickBrick models. Has no dependency on egui.
//!
//! Layer 2. Depends only on `quickbrick-core` (and `wgpu` / `png` / `pollster` / `bytemuck`).

pub mod camera;
pub mod ground;
pub mod harness;
pub mod lines;
pub mod lod;
pub mod pathtrace;
pub mod pipeline;
pub mod thumbnail;

pub use camera::{Camera, CameraPreset, Projection};
pub use ground::{GroundConfig, GroundMode, build_baseplate, build_ground_grid_vertices, snap_center_to_stud_grid};
pub use harness::{
    HeadlessContext, OffscreenTarget, RenderError, SnapshotDiff, compare_rgba, decode_png, encode_png,
    render_smoke_triangle_png,
};
pub use lines::{ConditionalLineVertex, EdgeVertex, LineRenderer, is_conditional_line_visible};
pub use lod::{
    STUD_DIAMETER_LDU, STUD_LOD_HYSTERESIS, StudLodConfig, StudLodLevel, projected_stud_pixels, select_stud_lod,
    select_stud_lod_with_hysteresis, stud_lod_for_pixels_with_hysteresis,
};
pub use pathtrace::{
    BackgroundMode, HdriError, MAX_FLOOR_TEXTURE_FILE_BYTES, MAX_HDRI_FILE_BYTES, MAX_PT_POINT_LIGHTS, PtAnimatedScene,
    PtConfig, PtEnvMap, PtFloorTexture, PtLighting, PtMaterial, PtMeshInput, PtPlacementInput, PtPointLight, PtScene,
    PtSession, PtStats, RenderBackend, StudioPreset, VideoAnimationConfig, VideoBuildAnimation, VideoBuildOrder,
    render_to_png, render_to_rgba8,
};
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
