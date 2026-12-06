//! Headless wgpu PNG snapshot test (issue #12, runs on Mesa lavapipe in Linux CI).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use quickbrick_render::{HeadlessContext, compare_rgba, decode_png, encode_png, render_smoke_triangle_png};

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
