//! Headless wgpu PNG snapshot test (issue #12, runs on Mesa lavapipe in Linux CI).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_core::{Affine3A, ColorId, Vec3};
use quickbrick_render::{
    Camera, CameraPreset, GpuMesh, HeadlessContext, InstancedRenderer, OffscreenTarget, RenderInstance, compare_rgba,
    decode_png, encode_png, render_smoke_triangle_png,
};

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
    let renderer = InstancedRenderer::new(&ctx.device, target.format);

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
