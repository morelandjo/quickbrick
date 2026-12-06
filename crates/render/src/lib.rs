//! wgpu renderer for QuickBrick models. Has no dependency on egui.
//!
//! Layer 2. Depends only on `quickbrick-core` (and `wgpu` / `png` / `pollster`).

pub mod harness;

pub use harness::{
    HeadlessContext, OffscreenTarget, RenderError, SnapshotDiff, compare_rgba, decode_png, encode_png,
    render_smoke_triangle_png,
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
