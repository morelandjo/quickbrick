//! Progressive offline photoreal render dialog (`File > Render Image...`, M11).

use eframe::egui;
use quickbrick_render::{
    BackgroundMode, Camera, PtConfig, PtLighting, PtScene, PtSession, RenderBackend, StudioPreset, encode_png,
};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolutionPreset {
    Preview,
    Hd720,
    FullHd1080,
}

impl ResolutionPreset {
    const ALL: [Self; 3] = [Self::Preview, Self::Hd720, Self::FullHd1080];

    const fn dims(self) -> (u32, u32) {
        match self {
            Self::Preview => (800, 600),
            Self::Hd720 => (1280, 720),
            Self::FullHd1080 => (1920, 1080),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Preview => "800 × 600 (Preview)",
            Self::Hd720 => "1280 × 720 (HD)",
            Self::FullHd1080 => "1920 × 1080 (Full HD)",
        }
    }
}

enum RenderMsg {
    /// Scene preparation (mesh flattening + BVH build) finished; the path tracer is initialising.
    Prepared {
        bvh_ms: f64,
    },
    Frame {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        samples_done: u32,
        samples_target: u32,
        backend_label: String,
        fallback_notice: Option<String>,
        bvh_ms: f64,
        elapsed: Duration,
    },
    Done {
        samples_done: u32,
        samples_target: u32,
        backend_label: String,
        fallback_notice: Option<String>,
        bvh_ms: f64,
        elapsed: Duration,
        cancelled: bool,
    },
    Error(String),
}

/// Actions emitted by [`RenderDialog::ui_window`] for the host app to handle.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderDialogAction {
    pub start_render: bool,
    pub backend_changed: bool,
}

pub struct RenderDialog {
    open: bool,
    resolution: ResolutionPreset,
    samples: u32,
    max_bounces: u32,
    backend: RenderBackend,
    studio: StudioPreset,
    background: BackgroundMode,
    background_color: [u8; 3],
    show_floor: bool,
    lighting: PtLighting,

    in_progress: bool,
    cancel: Arc<AtomicBool>,
    /// True from the start of a run until the scene has been built on the worker thread.
    preparing: bool,
    rx: Option<mpsc::Receiver<RenderMsg>>,
    /// Result of an in-flight background PNG save (`Ok` = status text, `Err` = error text).
    save_rx: Option<mpsc::Receiver<Result<String, String>>>,

    samples_done: u32,
    samples_target: u32,
    backend_label: String,
    fallback_notice: Option<String>,
    bvh_ms: f64,
    elapsed: Duration,
    latest_rgba: Option<(u32, u32, Vec<u8>)>,
    preview_tex: Option<egui::TextureHandle>,
    status: String,
    error: Option<String>,
}

impl Default for RenderDialog {
    fn default() -> Self {
        Self {
            open: false,
            resolution: ResolutionPreset::Hd720,
            samples: 256,
            max_bounces: 5,
            backend: RenderBackend::Auto,
            studio: StudioPreset::StudioLight,
            background: BackgroundMode::Cyclorama,
            background_color: StudioPreset::StudioLight.default_background_color(),
            show_floor: true,
            lighting: PtLighting::default(),
            in_progress: false,
            cancel: Arc::new(AtomicBool::new(false)),
            preparing: false,
            rx: None,
            save_rx: None,
            samples_done: 0,
            samples_target: 0,
            backend_label: String::new(),
            fallback_notice: None,
            bvh_ms: 0.0,
            elapsed: Duration::ZERO,
            latest_rgba: None,
            preview_tex: None,
            status: "Ready — renders the current viewport camera.".to_owned(),
            error: None,
        }
    }
}

fn format_session_backend(session: &PtSession) -> String {
    match (session.backend_used(), session.adapter_name()) {
        ("igpu", Some(name)) => format!("Integrated GPU ({name})"),
        (_, Some(name)) => format!("GPU ({name})"),
        _ => "CPU (multi-core)".to_owned(),
    }
}

impl RenderDialog {
    pub fn open(&mut self) {
        self.open = true;
    }

    #[must_use]
    pub const fn backend(&self) -> RenderBackend {
        self.backend
    }

    pub fn set_backend(&mut self, backend: RenderBackend) {
        self.backend = backend;
    }

    /// Start a render. `build_scene` runs on the worker thread (flattening meshes and building the
    /// BVH can take seconds on large models) and returns the scene plus the floor height.
    pub fn start_render<F>(&mut self, build_scene: F, camera: Camera, ctx: egui::Context)
    where
        F: FnOnce() -> (PtScene, f32) + Send + 'static,
    {
        // Cancel any previous run.
        self.cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Arc::clone(&cancel);

        let (width, height) = self.resolution.dims();
        let base_config = PtConfig {
            width,
            height,
            samples: self.samples,
            max_bounces: self.max_bounces,
            studio: self.studio,
            background: self.background,
            background_color: self.background_color,
            show_floor: self.show_floor,
            floor_y: 0.0,
            backend: self.backend,
            lighting: self.lighting,
        };

        self.in_progress = true;
        self.preparing = true;
        self.samples_done = 0;
        self.samples_target = base_config.samples;
        self.backend_label.clear();
        self.fallback_notice = None;
        self.bvh_ms = 0.0;
        self.elapsed = Duration::ZERO;
        self.error = None;
        self.status = "Preparing scene...".to_owned();

        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);

        thread::spawn(move || {
            let (scene, floor_y) = build_scene();
            let config = PtConfig { floor_y, ..base_config };
            let bvh_ms = scene.bvh_build_time.as_secs_f64() * 1000.0;
            if cancel.load(Ordering::Relaxed) {
                let _ = tx.send(RenderMsg::Done {
                    samples_done: 0,
                    samples_target: config.samples,
                    backend_label: String::new(),
                    fallback_notice: None,
                    bvh_ms,
                    elapsed: Duration::ZERO,
                    cancelled: true,
                });
                ctx.request_repaint();
                return;
            }
            let _ = tx.send(RenderMsg::Prepared { bvh_ms });
            ctx.request_repaint();
            let mut session = match PtSession::new(&scene, &camera, config) {
                Ok(s) => s,
                Err(err) => {
                    let _ = tx.send(RenderMsg::Error(err.to_string()));
                    ctx.request_repaint();
                    return;
                }
            };

            let start = Instant::now();
            let mut done = 0u32;

            while done < config.samples {
                if cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(RenderMsg::Done {
                        samples_done: done,
                        samples_target: config.samples,
                        backend_label: format_session_backend(&session),
                        fallback_notice: session.fallback_reason().map(str::to_owned),
                        bvh_ms,
                        elapsed: start.elapsed(),
                        cancelled: true,
                    });
                    ctx.request_repaint();
                    return;
                }
                let batch_size = if session.is_gpu() { 4 } else { 1 };
                let step = batch_size.min(config.samples - done);
                // step_samples returns the batch size; track the session's running total.
                session.step_samples(&scene, step, Some(&cancel));
                done = session.samples_done();
                match session.readback_rgba8() {
                    Ok(rgba) => {
                        let _ = tx.send(RenderMsg::Frame {
                            width: config.width,
                            height: config.height,
                            rgba,
                            samples_done: done,
                            samples_target: config.samples,
                            backend_label: format_session_backend(&session),
                            fallback_notice: session.fallback_reason().map(str::to_owned),
                            bvh_ms,
                            elapsed: start.elapsed(),
                        });
                        ctx.request_repaint();
                    }
                    Err(err) if session.fallback_on_error(&scene, &err) => {
                        // Automatically stepped down (discrete GPU -> integrated GPU -> CPU);
                        // restart accumulation cleanly on the fallback tier.
                        done = 0;
                    }
                    Err(err) => {
                        let _ = tx.send(RenderMsg::Error(err.to_string()));
                        ctx.request_repaint();
                        return;
                    }
                }
            }

            let _ = tx.send(RenderMsg::Done {
                samples_done: done,
                samples_target: config.samples,
                backend_label: format_session_backend(&session),
                fallback_notice: session.fallback_reason().map(str::to_owned),
                bvh_ms,
                elapsed: start.elapsed(),
                cancelled: false,
            });
            ctx.request_repaint();
        });
    }

    fn poll_worker(&mut self, ctx: &egui::Context) {
        let mut finished = false;
        let mut latest_frame: Option<(u32, u32, Vec<u8>)> = None;

        if let Some(rx) = &self.rx {
            loop {
                let msg = match rx.try_recv() {
                    Ok(msg) => msg,
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        // The worker exited without a final message (it panicked).
                        self.in_progress = false;
                        self.preparing = false;
                        finished = true;
                        self.error = Some("Render worker stopped unexpectedly.".to_owned());
                        self.status = "Render failed.".to_owned();
                        break;
                    }
                };
                match msg {
                    RenderMsg::Prepared { bvh_ms } => {
                        self.preparing = false;
                        self.bvh_ms = bvh_ms;
                        self.status = "Initialising path tracer...".to_owned();
                    }
                    RenderMsg::Frame {
                        width,
                        height,
                        rgba,
                        samples_done,
                        samples_target,
                        backend_label,
                        fallback_notice,
                        bvh_ms,
                        elapsed,
                    } => {
                        self.preparing = false;
                        self.samples_done = samples_done;
                        self.samples_target = samples_target;
                        self.backend_label = backend_label;
                        self.fallback_notice = fallback_notice;
                        self.bvh_ms = bvh_ms;
                        self.elapsed = elapsed;
                        let spp_s = if elapsed.as_secs_f64() > 0.0 {
                            f64::from(samples_done) / elapsed.as_secs_f64()
                        } else {
                            0.0
                        };
                        self.status = format!(
                            "Rendering {samples_done}/{samples_target} spp · {:.1}s ({spp_s:.1} spp/s)",
                            elapsed.as_secs_f64()
                        );
                        latest_frame = Some((width, height, rgba));
                    }
                    RenderMsg::Done {
                        samples_done,
                        samples_target,
                        backend_label,
                        fallback_notice,
                        bvh_ms,
                        elapsed,
                        cancelled,
                    } => {
                        self.samples_done = samples_done;
                        self.samples_target = samples_target;
                        self.backend_label = backend_label;
                        self.fallback_notice = fallback_notice;
                        self.bvh_ms = bvh_ms;
                        self.elapsed = elapsed;
                        self.in_progress = false;
                        self.preparing = false;
                        finished = true;
                        self.status = if cancelled {
                            format!(
                                "Cancelled at {samples_done}/{samples_target} spp ({:.2}s).",
                                elapsed.as_secs_f64()
                            )
                        } else {
                            format!(
                                "Done — {samples_done} spp in {:.2}s (BVH {:.0} ms).",
                                elapsed.as_secs_f64(),
                                bvh_ms
                            )
                        };
                    }
                    RenderMsg::Error(err) => {
                        self.in_progress = false;
                        self.preparing = false;
                        finished = true;
                        self.error = Some(err);
                        self.status = "Render failed.".to_owned();
                    }
                }
            }
        }

        if let Some((w, h, rgba)) = latest_frame {
            let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
            match &mut self.preview_tex {
                Some(tex) => tex.set(image, egui::TextureOptions::LINEAR),
                None => {
                    self.preview_tex = Some(ctx.load_texture("render_preview", image, egui::TextureOptions::LINEAR));
                }
            }
            self.latest_rgba = Some((w, h, rgba));
        }

        if finished {
            self.rx = None;
        }

        if let Some(rx) = &self.save_rx {
            match rx.try_recv() {
                Ok(Ok(text)) => {
                    self.status = text;
                    self.error = None;
                    self.save_rx = None;
                }
                Ok(Err(err)) => {
                    self.error = Some(err);
                    self.status = "Save failed.".to_owned();
                    self.save_rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.error = Some("PNG save stopped unexpectedly.".to_owned());
                    self.status = "Save failed.".to_owned();
                    self.save_rx = None;
                }
            }
        }
    }

    /// Show the Render Image window. Returns actions requested by the user.
    pub fn ui_window(
        &mut self,
        ctx: &egui::Context,
        default_save_stem: &str,
        default_dir: Option<&Path>,
    ) -> RenderDialogAction {
        self.poll_worker(ctx);
        if !self.open {
            return RenderDialogAction::default();
        }

        let mut open = self.open;
        let mut action = RenderDialogAction::default();
        let prev_backend = self.backend;

        egui::Window::new("Render Image (Photoreal Path Tracer)")
            .open(&mut open)
            .resizable(true)
            .default_size([740.0, 560.0])
            .min_size([540.0, 400.0])
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    egui::ComboBox::from_id_salt("render_res")
                        .selected_text(self.resolution.label())
                        .show_ui(ui, |ui| {
                            for preset in ResolutionPreset::ALL {
                                ui.selectable_value(&mut self.resolution, preset, preset.label());
                            }
                        });

                    egui::ComboBox::from_id_salt("render_samples")
                        .selected_text(format!("{} spp", self.samples))
                        .width(86.0)
                        .show_ui(ui, |ui| {
                            // Powers of two: the sampler's index shuffle stratifies at these counts.
                            for n in [16u32, 32, 64, 128, 256, 512, 1024, 2048, 4096] {
                                ui.selectable_value(&mut self.samples, n, format!("{n} spp"));
                            }
                        });

                    let prev_studio = self.studio;
                    egui::ComboBox::from_id_salt("render_studio")
                        .selected_text(self.studio.label())
                        .width(116.0)
                        .show_ui(ui, |ui| {
                            for preset in [
                                StudioPreset::StudioLight,
                                StudioPreset::StudioDark,
                                StudioPreset::StudioWarm,
                            ] {
                                ui.selectable_value(&mut self.studio, preset, preset.label());
                            }
                        });
                    if self.studio != prev_studio {
                        self.background_color = self.studio.default_background_color();
                    }

                    egui::ComboBox::from_id_salt("render_background")
                        .selected_text(self.background.label())
                        .width(116.0)
                        .show_ui(ui, |ui| {
                            for mode in BackgroundMode::ALL {
                                ui.selectable_value(&mut self.background, mode, mode.label());
                            }
                        });

                    ui.color_edit_button_srgb(&mut self.background_color)
                        .on_hover_text("Background / cyclorama colour");

                    egui::ComboBox::from_id_salt("render_backend")
                        .selected_text(self.backend.label())
                        .width(210.0)
                        .show_ui(ui, |ui| {
                            for b in RenderBackend::ALL {
                                ui.selectable_value(&mut self.backend, b, b.label());
                            }
                        });

                    if self.background == BackgroundMode::Cyclorama {
                        ui.checkbox(&mut self.show_floor, "Floor");
                    }
                });

                egui::CollapsingHeader::new("Lighting & Exposure Settings")
                    .default_open(false)
                    .show(ui, |ui| {
                        egui::Grid::new("render_lighting_grid")
                            .num_columns(4)
                            .spacing([12.0, 4.0])
                            .show(ui, |ui| {
                                ui.label("Exposure (EV):");
                                ui.add(egui::Slider::new(&mut self.lighting.exposure_ev, -2.0..=2.0).fixed_decimals(2));
                                ui.label("Key Strength:");
                                ui.add(
                                    egui::Slider::new(&mut self.lighting.key_intensity, 0.0..=3.0).fixed_decimals(2),
                                );
                                ui.end_row();

                                ui.label("Light Angle:");
                                ui.add(
                                    egui::Slider::new(&mut self.lighting.key_azimuth_deg, 0.0..=360.0)
                                        .suffix("°")
                                        .fixed_decimals(0),
                                );
                                ui.label("Light Height:");
                                ui.add(
                                    egui::Slider::new(&mut self.lighting.key_elevation_deg, 10.0..=85.0)
                                        .suffix("°")
                                        .fixed_decimals(0),
                                );
                                ui.end_row();

                                ui.label("Shadow Softness:");
                                ui.add(
                                    egui::Slider::new(&mut self.lighting.shadow_softness, 0.0..=0.45).fixed_decimals(2),
                                );
                                ui.label("Ambient / Fill:");
                                ui.add(
                                    egui::Slider::new(&mut self.lighting.env_intensity, 0.0..=2.0).fixed_decimals(2),
                                );
                                ui.end_row();
                            });
                        if ui.small_button("Reset Lighting").clicked() {
                            self.lighting = PtLighting::default();
                        }
                    });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if self.in_progress {
                        if ui.button("Cancel").clicked() {
                            self.cancel.store(true, Ordering::Relaxed);
                        }
                    } else if ui.button("Render").clicked() {
                        action.start_render = true;
                    }

                    let can_save = self.latest_rgba.is_some() && self.save_rx.is_none();
                    if ui.add_enabled(can_save, egui::Button::new("Save PNG...")).clicked() {
                        self.save_png_dialog(ctx, default_save_stem, default_dir);
                    }

                    ui.separator();
                    if !self.backend_label.is_empty() {
                        ui.strong(&self.backend_label);
                        ui.separator();
                    }
                    ui.label(&self.status);
                });

                if self.in_progress && !self.preparing && self.samples_target > 0 {
                    let frac = (self.samples_done as f32) / (self.samples_target as f32);
                    ui.add(egui::ProgressBar::new(frac).show_percentage());
                }

                if let Some(note) = &self.fallback_notice {
                    ui.colored_label(egui::Color32::from_rgb(240, 185, 70), note);
                }

                if let Some(err) = &self.error {
                    ui.colored_label(egui::Color32::from_rgb(235, 95, 95), err);
                }

                ui.separator();

                // Progressive image preview fitted inside the remaining window area.
                let avail = ui.available_size();
                if let Some(tex) = &self.preview_tex {
                    let tex_size = tex.resolution_vec2();
                    let scale = (avail.x / tex_size.x.max(1.0))
                        .min(avail.y / tex_size.y.max(1.0))
                        .min(1.0);
                    let display = tex_size * scale;
                    ui.centered_and_justified(|ui| {
                        ui.image((tex.id(), display));
                    });
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.weak("Click Render to path-trace the current viewport view.");
                    });
                }
            });

        if !open && self.in_progress {
            self.cancel.store(true, Ordering::Relaxed);
        }
        self.open = open;
        action.backend_changed = self.backend != prev_backend;
        action
    }

    fn save_png_dialog(&mut self, ctx: &egui::Context, default_save_stem: &str, default_dir: Option<&Path>) {
        let Some((w, h, ref rgba)) = self.latest_rgba else {
            return;
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save Rendered PNG")
            .set_file_name(format!("{default_save_stem}.png"))
            .add_filter("PNG Image (*.png)", &["png"]);
        if let Some(dir) = default_dir {
            dialog = dialog.set_directory(dir);
        }
        let Some(mut path) = dialog.save_file() else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension("png");
        }
        // Encode and write off the UI thread; the result comes back through `save_rx`.
        let rgba = rgba.clone();
        let (tx, rx) = mpsc::channel();
        self.save_rx = Some(rx);
        self.status = format!("Saving {}...", path.display());
        let ctx = ctx.clone();
        thread::spawn(move || {
            let result = match encode_png(w, h, &rgba) {
                Ok(bytes) => fs::write(&path, bytes)
                    .map(|()| format!("Saved {}", path.display()))
                    .map_err(|err| format!("Failed to write {}: {err}", path.display())),
                Err(err) => Err(format!("Failed to encode PNG: {err}")),
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
}
