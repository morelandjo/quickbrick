//! Non-blocking background thumbnail generator + disk/texture cache for the parts palette (issue #32).

use eframe::egui;
use quickbrick_core::{ColorId, Vec3};
use quickbrick_ldraw::{PartIndex, flatten_part};
use quickbrick_render::{
    DEFAULT_THUMBNAIL_SIZE, EdgeVertex, HeadlessContext, InstancedRenderer, LineRenderer, MeshVertex,
    ThumbnailDiskCache, decode_png, default_thumbnail_cache_dir, render_part_thumbnail_png,
};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

struct ReadyThumbnail {
    part_id: String,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// Manages asynchronous offscreen thumbnail rendering on a background worker thread so
/// generating thumbnails for the entire LDraw library never blocks the UI thread.
pub struct ThumbnailManager {
    request_tx: Option<Sender<String>>,
    ready_rx: Receiver<ReadyThumbnail>,
    in_flight: HashSet<String>,
    textures: HashMap<String, egui::TextureHandle>,
}

impl ThumbnailManager {
    /// Start the background thumbnail worker thread (if an LDraw library is loaded).
    pub fn new(library: Option<PartIndex>) -> Self {
        let (request_tx, request_rx) = mpsc::channel::<String>();
        let (ready_tx, ready_rx) = mpsc::channel::<ReadyThumbnail>();

        let cache = ThumbnailDiskCache::new(default_thumbnail_cache_dir());

        if let Some(index) = library {
            let _ = thread::Builder::new()
                .name("quickbrick-thumbnails".to_owned())
                .spawn(move || {
                    worker_loop(index, cache, request_rx, ready_tx);
                });
            Self {
                request_tx: Some(request_tx),
                ready_rx,
                in_flight: HashSet::new(),
                textures: HashMap::new(),
            }
        } else {
            Self {
                request_tx: None,
                ready_rx,
                in_flight: HashSet::new(),
                textures: HashMap::new(),
            }
        }
    }

    /// Return an already-loaded texture for `part_id`, or enqueue a non-blocking background render.
    pub fn texture_or_request(&mut self, part_id: &str) -> Option<&egui::TextureHandle> {
        let key = part_id.to_ascii_lowercase();
        if self.textures.contains_key(&key) {
            return self.textures.get(&key);
        }
        if let Some(tx) = &self.request_tx
            && self.in_flight.insert(key.clone())
        {
            let _ = tx.send(key);
        }
        None
    }

    /// Drain newly rendered thumbnails from the worker thread into egui textures (non-blocking).
    /// Returns `true` if any new textures arrived (so the UI can repaint).
    pub fn poll_ready(&mut self, ctx: &egui::Context) -> bool {
        let mut received_any = false;
        while let Ok(item) = self.ready_rx.try_recv() {
            self.in_flight.remove(&item.part_id);
            let image =
                egui::ColorImage::from_rgba_unmultiplied([item.width as usize, item.height as usize], &item.rgba);
            let handle = ctx.load_texture(format!("thumb:{}", item.part_id), image, egui::TextureOptions::LINEAR);
            self.textures.insert(item.part_id, handle);
            received_any = true;
        }
        received_any
    }
}

fn worker_loop(index: PartIndex, cache: ThumbnailDiskCache, rx: Receiver<String>, tx: Sender<ReadyThumbnail>) {
    // Lazily initialise headless wgpu only when a disk-cache miss actually needs rendering.
    let mut gpu: Option<(HeadlessContext, InstancedRenderer, LineRenderer)> = None;
    let mut gpu_failed = false;

    while let Ok(part_id) = rx.recv() {
        if let Some((width, height, rgba)) = cache.load_rgba(&part_id) {
            let _ = tx.send(ReadyThumbnail {
                part_id,
                width,
                height,
                rgba,
            });
            continue;
        }

        if gpu.is_none() && !gpu_failed {
            match HeadlessContext::new() {
                Ok(ctx) => {
                    let renderer = InstancedRenderer::new(&ctx.device, eframe::wgpu::TextureFormat::Rgba8Unorm);
                    let lines = LineRenderer::new(&ctx.device, eframe::wgpu::TextureFormat::Rgba8Unorm, 1);
                    gpu = Some((ctx, renderer, lines));
                }
                Err(_) => {
                    gpu_failed = true;
                }
            }
        }

        let Some((ctx, renderer, lines)) = gpu.as_mut() else {
            continue;
        };

        let Ok(mesh) = flatten_part(&part_id, ColorId::MAIN, &index) else {
            continue;
        };
        let bounds = mesh
            .bounds
            .unwrap_or((Vec3::new(-20.0, 0.0, -20.0), Vec3::new(20.0, 24.0, 20.0)));
        let verts: Vec<MeshVertex> = mesh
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
        let edges: Vec<EdgeVertex> = mesh
            .edges
            .iter()
            .flat_map(|e| {
                let col = [0.15, 0.15, 0.15, 1.0];
                [
                    EdgeVertex {
                        position: e.v1.to_array(),
                        color: col,
                    },
                    EdgeVertex {
                        position: e.v2.to_array(),
                        color: col,
                    },
                ]
            })
            .collect();

        if let Ok(png) = render_part_thumbnail_png(
            ctx,
            renderer,
            lines,
            &verts,
            &edges,
            bounds,
            DEFAULT_THUMBNAIL_SIZE,
            [0.72, 0.74, 0.78, 1.0],
        ) {
            let _ = cache.save_png(&part_id, &png);
            if let Ok((width, height, rgba)) = decode_png(&png) {
                let _ = tx.send(ReadyThumbnail {
                    part_id,
                    width,
                    height,
                    rgba,
                });
            }
        }
    }
}
