//! Headless wgpu PNG snapshot test (issue #12, runs on Mesa lavapipe in Linux CI).
//!
//! # Golden images (issue #13)
//!
//! Rendered frames are compared with reference PNGs in `tests/golden/`, generated on Mesa
//! lavapipe (the Vulkan software rasteriser Linux CI uses). Goldens are only compared when the
//! adapter is lavapipe; on other adapters (hardware GPUs, macOS and Windows CI) the comparison is
//! skipped and only the pixel-count assertions run.
//!
//! Regenerate on Linux with:
//!
//! ```text
//! VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json QUICKBRICK_FORCE_FALLBACK_ADAPTER=1 \
//!     QUICKBRICK_UPDATE_GOLDENS=1 cargo test -p quickbrick-render --test snapshot_harness
//! ```
//!
//! `QUICKBRICK_FORCE_FALLBACK_ADAPTER=1` makes `HeadlessContext` ask for the CPU adapter first, so
//! a machine with a GPU does not pick a GL adapter over lavapipe. In Linux CI (`CI` set) a
//! non-lavapipe adapter is an error, so the golden comparison cannot be skipped silently there.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_core::{Affine3A, ColorId, Vec3};
use quickbrick_render::{
    Camera, CameraPreset, ConditionalLineVertex, EdgeVertex, GpuMesh, HeadlessContext, InstancedRenderer, LineRenderer,
    OffscreenTarget, Projection, RenderInstance, compare_rgba, decode_png, encode_png, render_smoke_triangle_png,
};

/// Per-channel difference a pixel may have before it counts as differing.
const GOLDEN_CHANNEL_TOLERANCE: u8 = 8;
/// Largest share of pixels (in parts per thousand) allowed to differ beyond the tolerance, to absorb
/// edge rasterisation differences between Mesa versions.
const GOLDEN_MAX_DIFFERING_PER_MILLE: usize = 10;

fn is_lavapipe(info: &wgpu::AdapterInfo) -> bool {
    info.backend == wgpu::Backend::Vulkan
        && (info.name.to_ascii_lowercase().contains("llvmpipe")
            || info.driver.to_ascii_lowercase().contains("llvmpipe"))
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Compare `rgba` with `tests/golden/<name>.png`, or write it when regenerating.
fn check_golden(ctx: &HeadlessContext, name: &str, width: u32, height: u32, rgba: &[u8]) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden");
    let path = dir.join(format!("{name}.png"));
    let update = env_flag("QUICKBRICK_UPDATE_GOLDENS");
    let info = &ctx.adapter_info;

    if !is_lavapipe(info) {
        assert!(
            !(cfg!(target_os = "linux") && std::env::var_os("CI").is_some()),
            "golden {name}: Linux CI must render on the lavapipe Vulkan adapter, got {:?} ({:?}); \
             set QUICKBRICK_FORCE_FALLBACK_ADAPTER=1",
            info.name,
            info.backend
        );
        assert!(
            !update,
            "QUICKBRICK_UPDATE_GOLDENS=1 needs the lavapipe Vulkan adapter, got {:?} ({:?}); \
             run with VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json QUICKBRICK_FORCE_FALLBACK_ADAPTER=1",
            info.name, info.backend
        );
        eprintln!(
            "skipping golden {name}: adapter {:?} ({:?}) is not lavapipe",
            info.name, info.backend
        );
        return;
    }

    let png = encode_png(width, height, rgba).unwrap();
    if update {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, png).unwrap();
        eprintln!("wrote golden {}", path.display());
        return;
    }

    if !path.exists() {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, png).unwrap();
        assert!(
            std::env::var_os("CI").is_none(),
            "golden {} was missing; wrote the lavapipe render there. Regenerate goldens locally with \
             QUICKBRICK_UPDATE_GOLDENS=1 on lavapipe and commit them",
            path.display()
        );
        eprintln!("golden {} was missing; wrote it (commit it)", path.display());
        return;
    }

    let (ew, eh, expected) = decode_png(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!((ew, eh), (width, height), "golden {name} has a different size");
    let diff = compare_rgba(&expected, rgba, GOLDEN_CHANNEL_TOLERANCE).unwrap();
    let total = (width * height) as usize;
    let allowed = total * GOLDEN_MAX_DIFFERING_PER_MILLE / 1000;
    if diff.differing_pixels > allowed {
        let out_dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("golden-failures");
        std::fs::create_dir_all(&out_dir).unwrap();
        let actual_path = out_dir.join(format!("{name}.actual.png"));
        std::fs::write(&actual_path, png).unwrap();
        panic!(
            "golden {name}: {} of {total} pixels differ by more than {GOLDEN_CHANNEL_TOLERANCE} (allowed {allowed}, \
             max channel diff {}); actual render written to {}",
            diff.differing_pixels,
            diff.max_channel_diff,
            actual_path.display()
        );
    }
}

#[test]
fn png_round_trip_and_diff_helper() {
    let rgba = vec![
        10, 20, 30, 255, 40, 50, 60, 255, // row 0
        70, 80, 90, 255, 100, 110, 120, 255, // row 1
    ];
    let png = encode_png(2, 2, &rgba).unwrap();
    let (w, h, decoded) = decode_png(&png).unwrap();
    assert_eq!((w, h), (2, 2));
    assert_eq!(decoded, rgba);

    let mut slightly_off = rgba.clone();
    slightly_off[0] = 12; // diff = 2
    let diff = compare_rgba(&rgba, &slightly_off, 2).unwrap();
    assert_eq!(diff.differing_pixels, 0);
    assert_eq!(diff.max_channel_diff, 2);

    let strict = compare_rgba(&rgba, &slightly_off, 1).unwrap();
    assert_eq!(strict.differing_pixels, 1);
}

#[test]
fn headless_smoke_triangle_snapshot() {
    let ctx = match HeadlessContext::new() {
        Ok(ctx) => ctx,
        Err(err) => {
            // In Linux CI (`CI=true`), Mesa lavapipe must be installed so headless rendering runs.
            if cfg!(target_os = "linux") && std::env::var_os("CI").is_some() {
                panic!("headless wgpu context failed in Linux CI (is mesa-vulkan-drivers installed?): {err}");
            }
            eprintln!("skipping headless GPU snapshot (no adapter available locally): {err}");
            return;
        }
    };

    let png_bytes = render_smoke_triangle_png(&ctx, 64, 64).unwrap();
    let (w, h, rgba) = decode_png(&png_bytes).unwrap();
    assert_eq!((w, h), (64, 64));
    check_golden(&ctx, "smoke_triangle", w, h, &rgba);

    let pixel = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    };

    // Top-left corner (0, 0) should be the clear colour (~26, 51, 102, 255).
    let bg = pixel(0, 0);
    assert!(bg[0].abs_diff(26) <= 4, "bg={bg:?}");
    assert!(bg[1].abs_diff(51) <= 4, "bg={bg:?}");
    assert!(bg[2].abs_diff(102) <= 4, "bg={bg:?}");
    assert_eq!(bg[3], 255);

    // Center pixel (32, 32) is inside the red triangle (~204, 26, 13, 255).
    let center = pixel(32, 32);
    assert!(center[0].abs_diff(204) <= 4, "center={center:?}");
    assert!(center[1].abs_diff(26) <= 4, "center={center:?}");
    assert!(center[2].abs_diff(13) <= 4, "center={center:?}");
    assert_eq!(center[3], 255);
}

#[test]
fn instanced_ten_part_model_with_transparency_snapshot() {
    let ctx = match HeadlessContext::new() {
        Ok(ctx) => ctx,
        Err(err) => {
            if cfg!(target_os = "linux") && std::env::var_os("CI").is_some() {
                panic!("headless wgpu context failed in Linux CI: {err}");
            }
            eprintln!("skipping instanced snapshot (no adapter locally): {err}");
            return;
        }
    };

    let target = OffscreenTarget::new(&ctx.device, 160, 120);
    let mut renderer = InstancedRenderer::new(&ctx.device, target.format);

    // One shared 2x2 brick box mesh (40 x 24 x 40 LDU).
    let brick_mesh = GpuMesh::from_box(
        &ctx.device,
        "brick-2x2",
        Vec3::new(-20.0, 0.0, -20.0),
        Vec3::new(20.0, 24.0, 20.0),
    );
    let meshes = [brick_mesh];

    // Build a 10-part model:
    // - 4 opaque Red bricks (bottom row)
    // - 4 opaque Yellow bricks (top row)
    // - 2 translucent Trans-Blue bricks placed in front of the Red bricks (-Z, toward the Front camera)
    let red = [0.85, 0.12, 0.10, 1.0];
    let yellow = [0.95, 0.80, 0.10, 1.0];
    let trans_blue = [0.10, 0.45, 0.95, 0.5];

    let mut instances = Vec::with_capacity(10);
    for i in 0..4 {
        let x = -60.0 + (i as f32) * 40.0;
        instances.push(RenderInstance {
            mesh_id: 0,
            color_id: ColorId(4),
            rgba: red,
            transform: Affine3A::from_translation(Vec3::new(x, 0.0, 0.0)),
        });
        instances.push(RenderInstance {
            mesh_id: 0,
            color_id: ColorId(14),
            rgba: yellow,
            transform: Affine3A::from_translation(Vec3::new(x, -24.0, 0.0)),
        });
    }
    for x in [-20.0, 20.0] {
        instances.push(RenderInstance {
            mesh_id: 0,
            color_id: ColorId(41),
            rgba: trans_blue,
            transform: Affine3A::from_translation(Vec3::new(x, 0.0, -40.0)),
        });
    }

    let mut camera = Camera::default();
    camera.set_preset(CameraPreset::Front);
    camera.fit_to_bounds(
        Vec3::new(-80.0, -24.0, -60.0),
        Vec3::new(80.0, 24.0, 20.0),
        160.0 / 120.0,
    );

    let stats = renderer.render(
        &ctx.device,
        &ctx.queue,
        target.view(),
        160,
        120,
        wgpu::Color {
            r: 0.08,
            g: 0.09,
            b: 0.12,
            a: 1.0,
        },
        &camera,
        &meshes,
        &instances,
    );

    // 8 opaque bricks batched into 2 (mesh, color) draw calls + 2 trans bricks coalesced into 1 draw call = 3 draws!
    assert_eq!(stats.instances, 10);
    assert_eq!(stats.draw_calls, 3);

    let rgba = target.read_rgba(&ctx).unwrap();
    let png = encode_png(160, 120, &rgba).unwrap();
    let (w, h, decoded) = decode_png(&png).unwrap();
    assert_eq!((w, h), (160, 120));
    check_golden(&ctx, "instanced_ten_part_front", w, h, &decoded);

    // Verify we have background pixels, red-dominant opaque pixels, yellow-dominant opaque pixels,
    // and blended purple-ish pixels where Trans-Blue overlaps the Red bricks behind it.
    let mut yellow_pixels = 0usize;
    let mut blended_pixels = 0usize;
    for px in decoded.as_chunks::<4>().0 {
        if px[0] > 120 && px[1] > 100 && px[2] < 50 {
            yellow_pixels += 1;
        }
        // Trans-Blue (high B) over Red (high R) produces a pixel with both noticeable R and B.
        if px[0] > 60 && px[2] > 60 && px[1] < px[2] {
            blended_pixels += 1;
        }
    }
    assert!(
        yellow_pixels > 100,
        "expected yellow opaque bricks, got {yellow_pixels} px"
    );
    assert!(
        blended_pixels > 50,
        "expected alpha-blended transparent-over-opaque pixels, got {blended_pixels} px"
    );
}

#[test]
fn renderer_reuses_instance_buffer_and_depth_texture_between_frames() {
    let ctx = match HeadlessContext::new() {
        Ok(ctx) => ctx,
        Err(err) => {
            if cfg!(target_os = "linux") && std::env::var_os("CI").is_some() {
                panic!("headless wgpu context failed in Linux CI: {err}");
            }
            eprintln!("skipping renderer reuse test (no adapter locally): {err}");
            return;
        }
    };

    let small = OffscreenTarget::new(&ctx.device, 32, 32);
    let large = OffscreenTarget::new(&ctx.device, 48, 32);
    let mut renderer = InstancedRenderer::new(&ctx.device, small.format);
    let meshes = [GpuMesh::from_box(
        &ctx.device,
        "box",
        Vec3::new(-10.0, -10.0, -10.0),
        Vec3::new(10.0, 10.0, 10.0),
    )];
    let make = |n: usize| -> Vec<RenderInstance> {
        (0..n)
            .map(|i| RenderInstance {
                mesh_id: 0,
                color_id: ColorId(4),
                rgba: [0.8, 0.1, 0.1, 1.0],
                transform: Affine3A::from_translation(Vec3::new(i as f32, 0.0, 0.0)),
            })
            .collect()
    };
    let camera = Camera::default();
    let clear = wgpu::Color::BLACK;
    let frame = |r: &mut InstancedRenderer, target: &OffscreenTarget, w: u32, h: u32, n: usize| {
        let stats = r.render(
            &ctx.device,
            &ctx.queue,
            target.view(),
            w,
            h,
            clear,
            &camera,
            &meshes,
            &make(n),
        );
        assert_eq!(stats.instances as usize, n);
    };

    // First frame: one instance buffer (minimum 64) and one depth texture.
    frame(&mut renderer, &small, 32, 32, 10);
    assert_eq!(renderer.instance_capacity(), 64);
    assert_eq!(renderer.depth_size(), Some((32, 32)));
    assert_eq!(renderer.frame_allocations(), 2);

    // Same size and fewer or equal instances: nothing is allocated.
    for n in [10, 64, 1] {
        frame(&mut renderer, &small, 32, 32, n);
    }
    assert_eq!(renderer.frame_allocations(), 2);

    // More instances than capacity: the buffer doubles until it fits (64 -> 128 -> 256).
    frame(&mut renderer, &small, 32, 32, 200);
    assert_eq!(renderer.instance_capacity(), 256);
    assert_eq!(renderer.frame_allocations(), 3);

    // A size change recreates only the depth texture.
    frame(&mut renderer, &large, 48, 32, 200);
    assert_eq!(renderer.depth_size(), Some((48, 32)));
    assert_eq!(renderer.instance_capacity(), 256);
    assert_eq!(renderer.frame_allocations(), 4);

    // An empty frame still clears and allocates nothing.
    frame(&mut renderer, &large, 48, 32, 0);
    assert_eq!(renderer.frame_allocations(), 4);
}

#[test]
fn edge_and_conditional_lines_snapshot() {
    let ctx = match HeadlessContext::new() {
        Ok(ctx) => ctx,
        Err(err) => {
            if cfg!(target_os = "linux") && std::env::var_os("CI").is_some() {
                panic!("headless wgpu context failed in Linux CI: {err}");
            }
            eprintln!("skipping edge/cond snapshot (no adapter locally): {err}");
            return;
        }
    };

    let target = OffscreenTarget::new(&ctx.device, 128, 128);
    let mut renderer = InstancedRenderer::new(&ctx.device, target.format);
    let mut line_renderer = LineRenderer::new(&ctx.device, target.format, 1);

    let box_mesh = GpuMesh::from_box(
        &ctx.device,
        "box",
        Vec3::new(-20.0, -20.0, -20.0),
        Vec3::new(20.0, 20.0, 20.0),
    );
    let instances = [RenderInstance {
        mesh_id: 0,
        color_id: ColorId(14),
        rgba: [0.95, 0.90, 0.15, 1.0],
        transform: Affine3A::IDENTITY,
    }];

    // Type-2 black outline across the front (-Z) face of the box.
    let black = [0.02, 0.02, 0.02, 1.0];
    let edges = [
        EdgeVertex {
            position: [-20.0, -20.0, -20.0],
            color: black,
        },
        EdgeVertex {
            position: [20.0, -20.0, -20.0],
            color: black,
        },
        EdgeVertex {
            position: [20.0, -20.0, -20.0],
            color: black,
        },
        EdgeVertex {
            position: [20.0, 20.0, -20.0],
            color: black,
        },
    ];

    // Two type-5 conditional lines on the front plane (z = -20, which the Front preset faces):
    // 1. Green silhouette line (both control points to the left, x < -10) -> MUST be drawn.
    // 2. Magenta interior line (control points on opposite sides of x = 0) -> MUST be culled.
    let mut conds = Vec::new();
    conds.extend_from_slice(&ConditionalLineVertex::pair(
        Vec3::new(-10.0, -18.0, -20.0),
        Vec3::new(-10.0, 18.0, -20.0),
        Vec3::new(-18.0, 0.0, -20.0),
        Vec3::new(-15.0, 5.0, -20.0),
        [0.05, 0.95, 0.10, 1.0],
    ));
    conds.extend_from_slice(&ConditionalLineVertex::pair(
        Vec3::new(0.0, -18.0, -20.0),
        Vec3::new(0.0, 18.0, -20.0),
        Vec3::new(-10.0, 0.0, -20.0),
        Vec3::new(10.0, 0.0, -20.0),
        [0.95, 0.05, 0.95, 1.0],
    ));

    let mut camera = Camera::default();
    camera.set_preset(CameraPreset::Front);
    camera.fit_to_bounds(Vec3::splat(-20.0), Vec3::splat(20.0), 1.0);

    line_renderer.upload(&ctx.device, &ctx.queue, &edges, &conds);
    renderer.render_scene(
        &ctx.device,
        &ctx.queue,
        target.view(),
        None,
        128,
        128,
        wgpu::Color {
            r: 0.25,
            g: 0.28,
            b: 0.35,
            a: 1.0,
        },
        &camera,
        &[box_mesh],
        &instances,
        Some(&line_renderer),
    );

    let rgba = target.read_rgba(&ctx).unwrap();
    check_golden(&ctx, "edge_and_conditional_lines", 128, 128, &rgba);
    let mut black_edge_pixels = 0usize;
    let mut green_silhouette_pixels = 0usize;
    let mut magenta_interior_pixels = 0usize;
    for px in rgba.as_chunks::<4>().0 {
        if px[0] < 20 && px[1] < 20 && px[2] < 20 {
            black_edge_pixels += 1;
        }
        if px[1] > 180 && px[0] < 60 && px[2] < 60 {
            green_silhouette_pixels += 1;
        }
        if px[0] > 180 && px[2] > 180 && px[1] < 60 {
            magenta_interior_pixels += 1;
        }
    }

    assert!(
        black_edge_pixels > 20,
        "expected black type-2 edges, got {black_edge_pixels}"
    );
    assert!(
        green_silhouette_pixels > 10,
        "expected green type-5 silhouette line, got {green_silhouette_pixels}"
    );
    assert_eq!(
        magenta_interior_pixels, 0,
        "interior type-5 conditional line should have been culled"
    );
}

/// Edge vertices for the segment `a`-`b` in `color`.
fn segment(a: [f32; 3], b: [f32; 3], color: [f32; 4]) -> [EdgeVertex; 2] {
    [EdgeVertex { position: a, color }, EdgeVertex { position: b, color }]
}

#[test]
fn hidden_back_edges_stay_hidden_when_viewed_from_far_away() {
    let ctx = match HeadlessContext::new() {
        Ok(ctx) => ctx,
        Err(err) => {
            if cfg!(target_os = "linux") && std::env::var_os("CI").is_some() {
                panic!("headless wgpu context failed in Linux CI: {err}");
            }
            eprintln!("skipping far back-edge snapshot (no adapter locally): {err}");
            return;
        }
    };

    let target = OffscreenTarget::new(&ctx.device, 128, 128);
    let mut renderer = InstancedRenderer::new(&ctx.device, target.format);
    let mut line_renderer = LineRenderer::new(&ctx.device, target.format, 1);

    let box_mesh = GpuMesh::from_box(
        &ctx.device,
        "box",
        Vec3::new(-20.0, -20.0, -20.0),
        Vec3::new(20.0, 20.0, 20.0),
    );
    let instances = [RenderInstance {
        mesh_id: 0,
        color_id: ColorId(14),
        rgba: [0.95, 0.90, 0.15, 1.0],
        transform: Affine3A::IDENTITY,
    }];

    // The Isometric eye is in front (-Z), right (+X) and above (-Y), so the corner
    // (-20, +20, +20) is hidden and so are the three edges that meet there (magenta). The other
    // nine edges are at least partly visible (black).
    let black = [0.02, 0.02, 0.02, 1.0];
    let magenta = [0.95, 0.05, 0.95, 1.0];
    let corner = |x: f32, y: f32, z: f32| [x * 20.0, y * 20.0, z * 20.0];
    let hidden = corner(-1.0, 1.0, 1.0);
    let mut edges = Vec::new();
    for (sx, sy, sz) in [(1.0, 1.0, 1.0), (-1.0, -1.0, 1.0), (-1.0, 1.0, -1.0)] {
        edges.extend_from_slice(&segment(hidden, corner(sx, sy, sz), magenta));
    }
    let corners: Vec<[f32; 3]> = (0..8)
        .map(|i| {
            let s = |bit: u32| if i & bit == 0 { -1.0 } else { 1.0 };
            corner(s(1), s(2), s(4))
        })
        .collect();
    for (i, a) in corners.iter().enumerate() {
        for b in &corners[i + 1..] {
            let differing = (0..3).filter(|&k| a[k] != b[k]).count();
            if differing == 1 && *a != hidden && *b != hidden {
                edges.extend_from_slice(&segment(*a, *b, black));
            }
        }
    }
    assert_eq!(edges.len(), 24);

    // Frame the box from 4000 LDU away with a narrow field of view. The depth-to-near-plane
    // ratio is what matters for line depth bias, and it is the same as zooming far out of a
    // normally framed model without the near plane following.
    let mut camera = Camera::default();
    camera.set_preset(CameraPreset::Isometric);
    camera.fit_to_bounds(Vec3::splat(-20.0), Vec3::splat(20.0), 1.0);
    camera.distance = 4000.0;
    camera.far = 20_000.0;
    camera.projection = Projection::Perspective {
        fov_y_radians: (2.0 * (45.0_f32 / 4000.0).atan()).max(1e-3),
    };

    line_renderer.upload(&ctx.device, &ctx.queue, &edges, &[]);
    renderer.render_scene(
        &ctx.device,
        &ctx.queue,
        target.view(),
        None,
        128,
        128,
        wgpu::Color {
            r: 0.25,
            g: 0.28,
            b: 0.35,
            a: 1.0,
        },
        &camera,
        &[box_mesh],
        &instances,
        Some(&line_renderer),
    );

    let rgba = target.read_rgba(&ctx).unwrap();
    check_golden(&ctx, "far_back_edges_hidden", 128, 128, &rgba);
    // Where a hidden edge meets the silhouette it is within a pixel or two of the visible faces
    // in depth and on screen, so any depth bias lets it through there. Ignore those spots.
    let view_proj = camera.view_proj(1.0);
    let emerge: Vec<(f32, f32)> = [corner(1.0, 1.0, 1.0), corner(-1.0, -1.0, 1.0), corner(-1.0, 1.0, -1.0)]
        .iter()
        .map(|&p| {
            let ndc = view_proj.project_point3(Vec3::from_array(p));
            ((ndc.x + 1.0) * 64.0, (1.0 - ndc.y) * 64.0)
        })
        .collect();
    let near_emerge = |x: f32, y: f32| {
        emerge
            .iter()
            .any(|&(ex, ey)| (x - ex).powi(2) + (y - ey).powi(2) <= 4.0_f32.powi(2))
    };

    let mut black_pixels = 0usize;
    let mut magenta_pixels = 0usize;
    let mut yellow_pixels = 0usize;
    for (i, px) in rgba.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = ((i % 128) as f32 + 0.5, (i / 128) as f32 + 0.5);
        if px[0] < 20 && px[1] < 20 && px[2] < 20 {
            black_pixels += 1;
        }
        if px[0] > 180 && px[2] > 180 && px[1] < 60 && !near_emerge(x, y) {
            magenta_pixels += 1;
        }
        if px[0] > 100 && px[1] > 100 && px[2] < 60 {
            yellow_pixels += 1;
        }
    }
    assert!(
        yellow_pixels > 128 * 128 / 4,
        "the box should fill much of the frame, got {yellow_pixels} yellow pixels"
    );
    assert!(black_pixels > 100, "expected visible black edges, got {black_pixels}");
    assert_eq!(
        magenta_pixels, 0,
        "hidden back edges showed through the box from far away"
    );
}

#[test]
fn line_renderer_reuses_vertex_buffers_between_uploads() {
    let ctx = match HeadlessContext::new() {
        Ok(ctx) => ctx,
        Err(err) => {
            if cfg!(target_os = "linux") && std::env::var_os("CI").is_some() {
                panic!("headless wgpu context failed in Linux CI: {err}");
            }
            eprintln!("skipping line buffer reuse test (no adapter locally): {err}");
            return;
        }
    };
    let mut lines = LineRenderer::new(&ctx.device, wgpu::TextureFormat::Rgba8Unorm, 1);
    let edges = |n: usize| -> Vec<EdgeVertex> {
        (0..n)
            .map(|i| EdgeVertex {
                position: [i as f32, 0.0, 0.0],
                color: [0.0, 0.0, 0.0, 1.0],
            })
            .collect()
    };
    let conds = |n: usize| -> Vec<ConditionalLineVertex> {
        (0..n)
            .flat_map(|i| {
                let x = i as f32;
                ConditionalLineVertex::pair(
                    Vec3::new(x, 0.0, 0.0),
                    Vec3::new(x, 1.0, 0.0),
                    Vec3::new(x + 1.0, 0.0, 0.0),
                    Vec3::new(x + 1.0, 1.0, 0.0),
                    [0.0, 0.0, 0.0, 1.0],
                )
            })
            .collect()
    };

    lines.upload(&ctx.device, &ctx.queue, &edges(10), &conds(5));
    assert_eq!(lines.allocations(), 2);
    assert_eq!(lines.vertex_counts(), (10, 10));

    // Same or smaller data reuses both buffers, and empty uploads allocate nothing.
    lines.upload(&ctx.device, &ctx.queue, &edges(10), &conds(5));
    lines.upload(&ctx.device, &ctx.queue, &edges(3), &[]);
    assert_eq!(lines.vertex_counts(), (3, 0));
    assert_eq!(lines.allocations(), 2);

    // Outgrowing the edge buffer reallocates only that buffer.
    lines.upload(&ctx.device, &ctx.queue, &edges(10_000), &conds(5));
    assert_eq!(lines.allocations(), 3);
    assert_eq!(lines.vertex_counts(), (10_000, 10));
    lines.upload(&ctx.device, &ctx.queue, &edges(10_000), &conds(5));
    assert_eq!(lines.allocations(), 3);
}

#[test]
#[ignore = "performance benchmark: run with `cargo test --release -p quickbrick-render --test snapshot_harness -- --ignored --nocapture benchmark_5000`"]
fn benchmark_5000_part_instanced_render() {
    use std::time::Instant;

    let ctx = HeadlessContext::new().expect("wgpu adapter required for 5000-part benchmark");
    let (width, height) = (1280, 720);
    let target = OffscreenTarget::new(&ctx.device, width, height);
    let mut renderer = InstancedRenderer::new(&ctx.device, target.format);

    // 5000 instanced 2x2 bricks arranged in a 25 x 20 x 10 grid across 5 colours.
    let mesh = GpuMesh::from_box(
        &ctx.device,
        "brick-2x2",
        Vec3::new(-20.0, 0.0, -20.0),
        Vec3::new(20.0, 24.0, 20.0),
    );
    let meshes = [mesh];
    let palette = [
        (ColorId(4), [0.79, 0.10, 0.04, 1.0]),
        (ColorId(1), [0.00, 0.33, 0.75, 1.0]),
        (ColorId(14), [0.95, 0.80, 0.05, 1.0]),
        (ColorId(2), [0.14, 0.47, 0.25, 1.0]),
        (ColorId(15), [0.95, 0.95, 0.95, 1.0]),
    ];

    let mut instances = Vec::with_capacity(5_000);
    for layer in 0..10 {
        for z in 0..20 {
            for x in 0..25 {
                let (color_id, rgba) = palette[(x + z + layer) % palette.len()];
                instances.push(RenderInstance {
                    mesh_id: 0,
                    color_id,
                    rgba,
                    transform: Affine3A::from_translation(Vec3::new(
                        (x as f32) * 40.0,
                        -(layer as f32) * 24.0,
                        (z as f32) * 40.0,
                    )),
                });
            }
        }
    }
    assert_eq!(instances.len(), 5_000);

    let mut camera = Camera::default();
    camera.fit_to_bounds(
        Vec3::new(-20.0, -240.0, -20.0),
        Vec3::new(1000.0, 24.0, 800.0),
        width as f32 / height as f32,
    );

    // Warm-up frame
    let stats = renderer.render(
        &ctx.device,
        &ctx.queue,
        target.view(),
        width,
        height,
        wgpu::Color::BLACK,
        &camera,
        &meshes,
        &instances,
    );
    let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());

    const FRAMES: u32 = 30;
    let t0 = Instant::now();
    for i in 0..FRAMES {
        camera.orbit(0.02, 0.0);
        let _ = renderer.render(
            &ctx.device,
            &ctx.queue,
            target.view(),
            width,
            height,
            wgpu::Color::BLACK,
            &camera,
            &meshes,
            &instances,
        );
        let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
        let _ = i;
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let fps = f64::from(FRAMES) / elapsed;
    println!(
        "RENDER_5000_BENCH: adapter={:?} backend={:?} type={:?} instances={} draw_calls={} frames={} elapsed_ms={:.1} fps={:.1}",
        ctx.adapter_info.name,
        ctx.adapter_info.backend,
        ctx.adapter_info.device_type,
        stats.instances,
        stats.draw_calls,
        FRAMES,
        elapsed * 1000.0,
        fps,
    );
}
