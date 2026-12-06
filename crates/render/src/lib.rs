//! wgpu renderer for QuickBrick models. Has no dependency on egui.
//!
//! Layer 2. Planned design (wgpu is added in the MVP):
//! - Instanced draws, one batch per (part, color), so large models stay cheap.
//! - LDraw edge lines and conditional lines drawn as a separate pass.
//! - Level of detail for studs (full geometry near, flat or omitted far away).
//! - GPU picking: render object ids to an offscreen target and read back under the cursor.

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
