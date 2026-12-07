//! 5,000-part real LDraw `3001.dat` Stud LOD benchmark (issue #19).
//!
//! Run with:
//! `cargo test --release -p quickbrick --test bench_lod_5000 -- --ignored --nocapture`

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use eframe::wgpu;
use quickbrick_core::{Affine3A, ColorId, Vec3};
use quickbrick_ldraw::{PartIndex, StudDetail, flatten_part_with_lod, locate_library};
use quickbrick_render::{
    Camera, GpuMesh, HeadlessContext, InstancedRenderer, MeshVertex, OffscreenTarget, RenderInstance,
};
use std::time::Instant;

#[test]
#[ignore = "requires local LDraw library and GPU: run with `cargo test --release -p quickbrick --test bench_lod_5000 -- --ignored --nocapture`"]
fn benchmark_5000_real_3001_lod() {
    let workspace_zip = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ldraw/complete.zip");
    let explicit = workspace_zip.is_file().then_some(workspace_zip.as_path());
    let source = locate_library(explicit).expect("local LDraw library (e.g. ./ldraw/complete.zip) required");
    let index = PartIndex::build(source).expect("failed to index LDraw library");

    let ctx = HeadlessContext::new().expect("wgpu adapter required for 5000-part LOD benchmark");
    let (width, height) = (1280, 720);
    let target = OffscreenTarget::new(&ctx.device, width, height);
    let mut renderer = InstancedRenderer::new(&ctx.device, target.format);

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
                        (x as f32) * 80.0,
                        -(layer as f32) * 24.0,
                        (z as f32) * 40.0,
                    )),
                });
            }
        }
    }
    assert_eq!(instances.len(), 5_000);

    let mut start_camera = Camera::default();
    start_camera.fit_to_bounds(
        Vec3::new(-40.0, -240.0, -20.0),
        Vec3::new(2000.0, 24.0, 800.0),
        width as f32 / height as f32,
    );

    println!(
        "ADAPTER: name={:?} backend={:?} type={:?}",
        ctx.adapter_info.name, ctx.adapter_info.backend, ctx.adapter_info.device_type
    );

    for (label, detail) in [
        ("Full", StudDetail::Full),
        ("Simplified", StudDetail::Simplified),
        ("Omitted", StudDetail::Omitted),
    ] {
        // Same starting pose for every tier so tiers are comparable.
        let mut camera = start_camera;
        let flat = flatten_part_with_lod("3001.dat", ColorId::MAIN, &index, detail)
            .expect("3001.dat must exist in LDraw library");
        let tris_per_brick = flat.triangles.len();
        let verts: Vec<MeshVertex> = flat
            .triangles
            .iter()
            .flat_map(|t| {
                let n = t.normal.to_array();
                t.vertices.map(|v| MeshVertex {
                    position: v.to_array(),
                    normal: n,
                })
            })
            .collect();
        let mesh = GpuMesh::from_vertices(&ctx.device, &format!("3001-{label}"), &verts);
        let meshes = [mesh];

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
        for _ in 0..FRAMES {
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
        }
        let elapsed = t0.elapsed().as_secs_f64();
        let fps = f64::from(FRAMES) / elapsed;
        println!(
            "LOD_5000_BENCH[{label}]: tris_per_brick={tris_per_brick} total_tris={} draw_calls={} frames={FRAMES} elapsed_ms={:.1} fps={:.1}",
            tris_per_brick * instances.len(),
            stats.draw_calls,
            elapsed * 1000.0,
            fps,
        );
    }
}
