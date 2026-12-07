//! Non-blocking background thumbnail generator + disk/texture cache for the parts palette (issue #32).

use eframe::egui;
use quickbrick_core::{ColorId, Vec3};
use quickbrick_ldraw::{PartIndex, flatten_part};
use quickbrick_render::{
    DEFAULT_THUMBNAIL_SIZE, EdgeVertex, HeadlessContext, InstancedRenderer, LineRenderer, MeshVertex,
    ThumbnailDiskCache, default_thumbnail_cache_dir, encode_png, render_part_thumbnail_rgba,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

/// Maximum number of thumbnail textures kept on the GPU. Evicted parts are re-requested (and
/// served from the disk cache) when they scroll back into view.
const TEXTURE_CACHE_CAP: usize = 512;

/// Maximum number of pending requests. The oldest pending requests are dropped first, since
/// they are the rows the user has most likely scrolled past.
const REQUEST_QUEUE_CAP: usize = 128;

struct ReadyThumbnail {
    part_id: String,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

#[derive(Default)]
struct QueueState {
    /// Pending part ids; the newest request is at the back and is served first.
    pending: VecDeque<String>,
    shutdown: bool,
}

/// Request queue shared between the UI thread and the worker: newest-first (LIFO), bounded,
/// with a shutdown flag so the worker exits when the manager is dropped.
#[derive(Default)]
struct RequestQueue {
    state: Mutex<QueueState>,
    wake: Condvar,
}

impl RequestQueue {
    fn lock(&self) -> MutexGuard<'_, QueueState> {
        // A poisoned lock only means the other side panicked; the queue data is still valid.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queue `part_id` (or move it to the front of the line if already queued). Returns any
    /// requests dropped to keep the queue bounded.
    fn push(&self, part_id: String) -> Vec<String> {
        self.push_inner(part_id, true)
    }

    /// Move `part_id` to the front of the line if it is still queued; never adds it.
    fn promote(&self, part_id: String) {
        self.push_inner(part_id, false);
    }

    fn push_inner(&self, part_id: String, add_if_missing: bool) -> Vec<String> {
        let mut state = self.lock();
        if let Some(pos) = state.pending.iter().position(|p| *p == part_id) {
            state.pending.remove(pos);
        } else if !add_if_missing {
            return Vec::new();
        }
        state.pending.push_back(part_id);
        let mut dropped = Vec::new();
        while state.pending.len() > REQUEST_QUEUE_CAP {
            if let Some(old) = state.pending.pop_front() {
                dropped.push(old);
            }
        }
        drop(state);
        self.wake.notify_one();
        dropped
    }

    /// Block until a request is available (newest first) or shutdown is signalled (`None`).
    fn pop_blocking(&self) -> Option<String> {
        let mut state = self.lock();
        loop {
            if state.shutdown {
                return None;
            }
            if let Some(id) = state.pending.pop_back() {
                return Some(id);
            }
            state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn shutdown(&self) {
        self.lock().shutdown = true;
        self.wake.notify_all();
    }
}

/// Small LRU of egui thumbnail textures keyed by lower-case part id.
struct TextureLru {
    cap: usize,
    clock: u64,
    entries: HashMap<String, (egui::TextureHandle, u64)>,
}

impl TextureLru {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            clock: 0,
            entries: HashMap::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<&egui::TextureHandle> {
        self.clock += 1;
        let clock = self.clock;
        self.entries.get_mut(key).map(|entry| {
            entry.1 = clock;
            &entry.0
        })
    }

    fn insert(&mut self, key: String, handle: egui::TextureHandle) {
        self.clock += 1;
        self.entries.insert(key, (handle, self.clock));
        while self.entries.len() > self.cap {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.entries.remove(&k);
                }
                None => break,
            }
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }
}

/// Manages asynchronous offscreen thumbnail rendering on a background worker thread so
/// generating thumbnails for the entire LDraw library never blocks the UI thread.
pub struct ThumbnailManager {
    queue: Option<Arc<RequestQueue>>,
    worker: Option<JoinHandle<()>>,
    ready_rx: Receiver<ReadyThumbnail>,
    in_flight: HashSet<String>,
    textures: TextureLru,
}

impl ThumbnailManager {
    /// Start the background thumbnail worker thread (if an LDraw library is loaded). The worker
    /// requests a repaint of `ctx` whenever a thumbnail is ready.
    pub fn new(library: Option<PartIndex>, ctx: egui::Context) -> Self {
        let (ready_tx, ready_rx) = mpsc::channel::<ReadyThumbnail>();
        let mut manager = Self {
            queue: None,
            worker: None,
            ready_rx,
            in_flight: HashSet::new(),
            textures: TextureLru::new(TEXTURE_CACHE_CAP),
        };

        if let Some(index) = library {
            let queue = Arc::new(RequestQueue::default());
            let worker_queue = Arc::clone(&queue);
            let cache = ThumbnailDiskCache::new(default_thumbnail_cache_dir(), DEFAULT_THUMBNAIL_SIZE);
            if let Ok(handle) = thread::Builder::new()
                .name("quickbrick-thumbnails".to_owned())
                .spawn(move || worker_loop(index, cache, &worker_queue, ready_tx, ctx))
            {
                manager.queue = Some(queue);
                manager.worker = Some(handle);
            }
        }
        manager
    }

    /// Return an already-loaded texture for `part_id`, or enqueue a non-blocking background render.
    /// Re-requesting a queued part moves it to the front of the line, so visible rows win.
    pub fn texture_or_request(&mut self, part_id: &str) -> Option<&egui::TextureHandle> {
        let key = part_id.to_ascii_lowercase();
        if self.textures.get(&key).is_some() {
            return self.textures.get(&key);
        }
        if let Some(queue) = &self.queue {
            if self.in_flight.contains(&key) {
                // Queued or being rendered: only bump its priority, never queue it twice.
                queue.promote(key);
            } else {
                self.in_flight.insert(key.clone());
                for dropped in queue.push(key) {
                    // Dropped requests are re-queued if they become visible again.
                    self.in_flight.remove(&dropped);
                }
            }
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

impl Drop for ThumbnailManager {
    fn drop(&mut self) {
        if let Some(queue) = &self.queue {
            queue.shutdown();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn worker_loop(
    index: PartIndex,
    cache: ThumbnailDiskCache,
    queue: &RequestQueue,
    tx: Sender<ReadyThumbnail>,
    repaint: egui::Context,
) {
    // Lazily initialise headless wgpu only when a disk-cache miss actually needs rendering.
    let mut gpu: Option<(HeadlessContext, InstancedRenderer, LineRenderer)> = None;
    let mut gpu_failed = false;

    let send = |item: ReadyThumbnail| -> bool {
        let ok = tx.send(item).is_ok();
        if ok {
            repaint.request_repaint();
        }
        ok
    };

    while let Some(part_id) = queue.pop_blocking() {
        if let Some((width, height, rgba)) = cache.load_rgba(&part_id) {
            if !send(ReadyThumbnail {
                part_id,
                width,
                height,
                rgba,
            }) {
                return;
            }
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

        if let Ok((width, height, rgba)) = render_part_thumbnail_rgba(
            ctx,
            renderer,
            lines,
            &verts,
            &edges,
            bounds,
            DEFAULT_THUMBNAIL_SIZE,
            [0.72, 0.74, 0.78, 1.0],
        ) {
            if let Ok(png) = encode_png(width, height, &rgba) {
                let _ = cache.save_png(&part_id, &png);
            }
            if !send(ReadyThumbnail {
                part_id,
                width,
                height,
                rgba,
            }) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_serves_newest_first_and_promotes_rerequests() {
        let q = RequestQueue::default();
        q.push("a".into());
        q.push("b".into());
        q.push("c".into());
        q.push("a".into());
        assert_eq!(q.pop_blocking().as_deref(), Some("a"));
        assert_eq!(q.pop_blocking().as_deref(), Some("c"));
        assert_eq!(q.pop_blocking().as_deref(), Some("b"));
        q.promote("z".into());
        q.push("d".into());
        assert_eq!(q.pop_blocking().as_deref(), Some("d"));
    }

    #[test]
    fn queue_drops_oldest_when_full() {
        let q = RequestQueue::default();
        let mut dropped = Vec::new();
        for i in 0..REQUEST_QUEUE_CAP + 3 {
            dropped.extend(q.push(format!("p{i}")));
        }
        assert_eq!(dropped, vec!["p0", "p1", "p2"]);
    }

    #[test]
    fn worker_exits_on_shutdown() {
        let q = Arc::new(RequestQueue::default());
        let wq = Arc::clone(&q);
        let handle = thread::spawn(move || while wq.pop_blocking().is_some() {});
        q.push("x".into());
        q.shutdown();
        assert!(handle.join().is_ok());
    }

    #[test]
    fn manager_without_library_drops_cleanly() {
        let mut m = ThumbnailManager::new(None, egui::Context::default());
        assert!(m.texture_or_request("3001.dat").is_none());
        drop(m);
    }

    #[test]
    fn texture_lru_evicts_least_recently_used() {
        let ctx = egui::Context::default();
        let tex = |name: &str| ctx.load_texture(name, egui::ColorImage::example(), egui::TextureOptions::LINEAR);
        let mut lru = TextureLru::new(2);
        lru.insert("a".into(), tex("a"));
        lru.insert("b".into(), tex("b"));
        assert!(lru.get("a").is_some());
        lru.insert("c".into(), tex("c"));
        assert_eq!(lru.len(), 2);
        assert!(lru.contains("a"));
        assert!(!lru.contains("b"));
        assert!(lru.contains("c"));
    }
}
