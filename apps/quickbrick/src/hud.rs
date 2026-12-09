//! Translucent viewport HUD overlays: Blender-style left-edge tool rail and top-right view bar.

use crate::selection::SelectionMode;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use quickbrick_render::{Camera, CameraPreset, GroundMode, Projection};

/// High-level workspace mode: Build (model editing) or Render (camera, lighting & photoreal studio).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkspaceMode {
    #[default]
    Build,
    Render,
}

impl WorkspaceMode {
    pub const ALL: [Self; 2] = [Self::Build, Self::Render];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Build => "Build Mode",
            Self::Render => "Render Mode",
        }
    }
}

/// Unified viewport tool mode so users can cleanly enter and exit Move / Rotate / Paint / Eyedropper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewportTool {
    /// Click or box-select parts without showing a transform gizmo (`Q` or `Esc`).
    #[default]
    Select,
    /// Show the Move gizmo on selected parts (`G`).
    Move,
    /// Show the Rotate gizmo on selected parts (`R`).
    Rotate,
    /// Click a part to paint it with the active colour (`B`).
    Paint,
    /// Click a part to pick its colour (`I`).
    Eyedropper,
}

impl ViewportTool {
    pub const ALL: [Self; 5] = [Self::Select, Self::Move, Self::Rotate, Self::Paint, Self::Eyedropper];
    pub const RENDER_TOOLS: [Self; 3] = [Self::Select, Self::Move, Self::Rotate];

    pub fn label(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Move => "Move",
            Self::Rotate => "Rotate",
            Self::Paint => "Paint",
            Self::Eyedropper => "Eyedropper",
        }
    }

    pub fn shortcut(self) -> &'static str {
        match self {
            Self::Select => "Q / Esc",
            Self::Move => "G",
            Self::Rotate => "R",
            Self::Paint => "B",
            Self::Eyedropper => "I",
        }
    }
}

/// Actions emitted by the floating transparent View bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewAction {
    Preset(CameraPreset),
    ToggleOrtho,
    CycleGround,
    FitToModel,
}

const HUD_BG: Color32 = Color32::from_rgba_premultiplied(20, 24, 32, 205);
const HUD_BORDER: Color32 = Color32::from_rgba_premultiplied(255, 255, 255, 34);
const BTN_HOVER: Color32 = Color32::from_rgba_premultiplied(255, 255, 255, 32);
const BTN_ACTIVE: Color32 = Color32::from_rgba_premultiplied(56, 189, 248, 210);
const ICON_IDLE: Color32 = Color32::from_rgb(225, 232, 240);
const ICON_ACTIVE: Color32 = Color32::from_rgb(15, 23, 34);

/// Cached GPU textures for the AI-generated line icons used by the toolbar and selection pullout.
#[derive(Clone)]
struct ToolIconTextures {
    mode_build: Option<egui::TextureHandle>,
    mode_render: Option<egui::TextureHandle>,
    rotate: Option<egui::TextureHandle>,
    paint: Option<egui::TextureHandle>,
    eyedropper: Option<egui::TextureHandle>,
    select_click: Option<egui::TextureHandle>,
    select_colour: Option<egui::TextureHandle>,
    select_type: Option<egui::TextureHandle>,
    select_connected: Option<egui::TextureHandle>,
}

impl ToolIconTextures {
    fn get_or_load(ctx: &egui::Context) -> Self {
        let id = egui::Id::unique("quickbrick_hud_tool_icons");
        if let Some(cached) = ctx.data(|d| d.get_temp::<Self>(id)) {
            return cached;
        }
        let loaded = Self {
            mode_build: load_icon_texture(
                ctx,
                "hud-icon-mode-build",
                include_bytes!("../assets/icon_mode_build.png"),
            ),
            mode_render: load_icon_texture(
                ctx,
                "hud-icon-mode-render",
                include_bytes!("../assets/icon_mode_render.png"),
            ),
            rotate: load_icon_texture(ctx, "hud-icon-rotate", include_bytes!("../assets/icon_rotate.png")),
            paint: load_icon_texture(ctx, "hud-icon-paint", include_bytes!("../assets/icon_paint.png")),
            eyedropper: load_icon_texture(
                ctx,
                "hud-icon-eyedropper",
                include_bytes!("../assets/icon_eyedropper.png"),
            ),
            select_click: load_icon_texture(
                ctx,
                "hud-icon-select-click",
                include_bytes!("../assets/icon_select_click.png"),
            ),
            select_colour: load_icon_texture(
                ctx,
                "hud-icon-select-colour",
                include_bytes!("../assets/icon_select_colour.png"),
            ),
            select_type: load_icon_texture(
                ctx,
                "hud-icon-select-type",
                include_bytes!("../assets/icon_select_type.png"),
            ),
            select_connected: load_icon_texture(
                ctx,
                "hud-icon-select-connected",
                include_bytes!("../assets/icon_select_connected.png"),
            ),
        };
        ctx.data_mut(|d| d.insert_temp(id, loaded.clone()));
        loaded
    }

    fn for_tool(&self, tool: ViewportTool) -> Option<&egui::TextureHandle> {
        match tool {
            ViewportTool::Rotate => self.rotate.as_ref(),
            ViewportTool::Paint => self.paint.as_ref(),
            ViewportTool::Eyedropper => self.eyedropper.as_ref(),
            ViewportTool::Select | ViewportTool::Move => None,
        }
    }

    fn for_selection_mode(&self, mode: SelectionMode) -> Option<&egui::TextureHandle> {
        match mode {
            SelectionMode::Single => self.select_click.as_ref(),
            SelectionMode::ByColour => self.select_colour.as_ref(),
            SelectionMode::ByType => self.select_type.as_ref(),
            SelectionMode::ByConnected => self.select_connected.as_ref(),
        }
    }
}

/// Decode an embedded PNG to `(width, height, RGBA bytes)`; `None` if it is malformed or not RGB(A).
fn decode_icon_png(png_bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let bytes = &buf[..info.buffer_size()];
    let (w, h) = (info.width as usize, info.height as usize);
    match info.color_type {
        png::ColorType::Rgba => Some((w, h, bytes.to_vec())),
        png::ColorType::Rgb => {
            let mut rgba = Vec::with_capacity(w * h * 4);
            for px in bytes.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            Some((w, h, rgba))
        }
        _ => None,
    }
}

fn load_icon_texture(ctx: &egui::Context, name: &str, png_bytes: &[u8]) -> Option<egui::TextureHandle> {
    let (w, h, rgba) = decode_icon_png(png_bytes)?;
    let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
    Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR))
}

/// Left offset of the selection pullout from the viewport edge (12 + 44 + 6).
const PULLOUT_LEFT: f32 = 62.0;
/// Top offset of the pullout from the viewport edge (aligned with Select below Build/Render mode buttons).
const PULLOUT_TOP: f32 = 12.0 + 32.0 * 2.0 + 4.0 * 2.0 + 10.0;
/// Width of the pullout: 4 buttons (32 px), 3 gaps (4 px), 6 px margins and a 1 px stroke each side.
const PULLOUT_WIDTH: f32 = 4.0 * 32.0 + 3.0 * 4.0 + 12.0 + 2.0;
/// Height of the pullout: one 32 px button row plus margins and stroke.
const PULLOUT_HEIGHT: f32 = 32.0 + 12.0 + 2.0;
/// Clear space kept between the pullout and the viewport's far edges.
const PULLOUT_MARGIN: f32 = 12.0;

/// Whether the selection pullout fits in the viewport; hidden otherwise so it never spills over
/// the side panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PulloutLayout {
    Shown,
    Hidden,
}

fn pullout_layout(viewport: Vec2) -> PulloutLayout {
    if viewport.x < PULLOUT_LEFT + PULLOUT_WIDTH + PULLOUT_MARGIN
        || viewport.y < PULLOUT_TOP + PULLOUT_HEIGHT + PULLOUT_MARGIN
    {
        PulloutLayout::Hidden
    } else {
        PulloutLayout::Shown
    }
}

/// Simple glyph shown when a selection-mode PNG icon failed to decode.
fn selection_mode_fallback_glyph(mode: SelectionMode) -> &'static str {
    match mode {
        SelectionMode::Single => "1",
        SelectionMode::ByColour => "C",
        SelectionMode::ByType => "T",
        SelectionMode::ByConnected => "A",
    }
}

/// Render the Blender-style vertical Tool rail anchored at the top-left of `viewport_rect`:
/// Build/Render mode switchers at the top, followed by mode-appropriate tools (all 5 in Build
/// mode, Select/Move/Rotate only in Render mode), plus the selection-mode pullout in Build mode.
/// Returns `(clicked_mode, clicked_tool, clicked_selection_mode)`.
pub fn show_tool_rail(
    ctx: &egui::Context,
    viewport_rect: Rect,
    mode: WorkspaceMode,
    active: ViewportTool,
    selection_mode: SelectionMode,
) -> (Option<WorkspaceMode>, Option<ViewportTool>, Option<SelectionMode>) {
    let icons = ToolIconTextures::get_or_load(ctx);
    let mut clicked_mode = None;
    let mut clicked_tool = None;
    let mut clicked_sel = None;
    let frame = egui::Frame::NONE
        .fill(HUD_BG)
        .stroke(Stroke::new(1.0, HUD_BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(6));

    egui::Area::new(egui::Id::unique("viewport_tool_rail"))
        .fixed_pos(viewport_rect.left_top() + Vec2::new(12.0, 12.0))
        .order(egui::Order::Middle)
        .interactable(true)
        .show(ctx, |ui| {
            frame.show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                for m in WorkspaceMode::ALL {
                    let is_active = m == mode;
                    let tex = match m {
                        WorkspaceMode::Build => icons.mode_build.as_ref(),
                        WorkspaceMode::Render => icons.mode_render.as_ref(),
                    };
                    if icon_button(ui, Vec2::splat(32.0), is_active, m.label(), |p, r, c| {
                        if let Some(tex) = tex {
                            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                            p.image(tex.id(), r.expand(1.5), uv, c);
                        } else {
                            let glyph = if m == WorkspaceMode::Build { "B" } else { "R" };
                            p.text(
                                r.center(),
                                egui::Align2::CENTER_CENTER,
                                glyph,
                                egui::FontId::proportional(15.0),
                                c,
                            );
                        }
                    }) {
                        clicked_mode = Some(m);
                    }
                }

                // Visual divider between workspace mode switchers and active tools.
                let (sep_rect, _) = ui.allocate_exact_size(Vec2::new(32.0, 6.0), Sense::hover());
                let y = sep_rect.center().y;
                ui.painter().line_segment(
                    [
                        Pos2::new(sep_rect.left() + 3.0, y),
                        Pos2::new(sep_rect.right() - 3.0, y),
                    ],
                    Stroke::new(1.0, HUD_BORDER),
                );

                let tools: &[ViewportTool] = match mode {
                    WorkspaceMode::Build => &ViewportTool::ALL,
                    WorkspaceMode::Render => &ViewportTool::RENDER_TOOLS,
                };
                for &tool in tools {
                    let is_active = tool == active;
                    let tip = format!("{} ({})", tool.label(), tool.shortcut());
                    if icon_button(ui, Vec2::splat(32.0), is_active, &tip, |p, r, c| {
                        if let Some(tex) = icons.for_tool(tool) {
                            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                            p.image(tex.id(), r.expand(1.5), uv, c);
                        } else {
                            draw_tool_glyph(p, r, tool, c);
                        }
                    }) {
                        clicked_tool = Some(tool);
                    }
                }
            });
        });

    if mode == WorkspaceMode::Build
        && active == ViewportTool::Select
        && pullout_layout(viewport_rect.size()) == PulloutLayout::Shown
    {
        let pullout_frame = egui::Frame::NONE
            .fill(HUD_BG)
            .stroke(Stroke::new(1.0, HUD_BORDER))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(egui::Margin::same(6));
        // Docked horizontally right beside the Select button (12 + 44 + 6 = 62px from left).
        egui::Area::new(egui::Id::unique("viewport_select_pullout"))
            .fixed_pos(viewport_rect.left_top() + Vec2::new(PULLOUT_LEFT, PULLOUT_TOP))
            .order(egui::Order::Middle)
            .interactable(true)
            .show(ctx, |ui| {
                pullout_frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                        for (sel_mode, tip) in [
                            (SelectionMode::Single, "Select: Click (Single part)"),
                            (SelectionMode::ByColour, "Select: By Colour"),
                            (SelectionMode::ByType, "Select: By Part Type"),
                            (SelectionMode::ByConnected, "Select: Connected Assembly"),
                        ] {
                            let is_active = sel_mode == selection_mode;
                            if icon_button(ui, Vec2::splat(32.0), is_active, tip, |p, r, c| {
                                if let Some(tex) = icons.for_selection_mode(sel_mode) {
                                    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                                    p.image(tex.id(), r.expand(1.5), uv, c);
                                } else {
                                    p.text(
                                        r.center(),
                                        egui::Align2::CENTER_CENTER,
                                        selection_mode_fallback_glyph(sel_mode),
                                        egui::FontId::proportional(16.0),
                                        c,
                                    );
                                }
                            }) {
                                clicked_sel = Some(sel_mode);
                            }
                        }
                    });
                });
            });
    }

    (clicked_mode, clicked_tool, clicked_sel)
}

/// Height of the single-row View bar (28px icons + 10px vertical margin + 12px bottom inset).
const VIEW_BAR_BOTTOM_OFFSET: f32 = 50.0;

/// Left inset of the View bar from the viewport edge.
const VIEW_BAR_LEFT: f32 = 12.0;
/// Approximate width of the full bar: 10 icon buttons (28 px), 9 gaps (3 px), separator and margins.
const VIEW_BAR_FULL_WIDTH: f32 = 340.0;
/// Viewport height below which the bar would overlap the tool rail (5 x 32 px at top + 12) and is hidden.
const VIEW_BAR_MIN_VIEWPORT_HEIGHT: f32 = 250.0;

/// Whether the View bar should show every toggle, only the essentials, or nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewBarLayout {
    Full,
    /// Drops the six face-view buttons, keeping Isometric, projection, ground and fit.
    Compact,
    Hidden,
}

fn view_bar_layout(viewport: Vec2) -> ViewBarLayout {
    if viewport.y < VIEW_BAR_MIN_VIEWPORT_HEIGHT {
        ViewBarLayout::Hidden
    } else if viewport.x < VIEW_BAR_FULL_WIDTH + 2.0 * VIEW_BAR_LEFT {
        ViewBarLayout::Compact
    } else {
        ViewBarLayout::Full
    }
}

/// Render the translucent floating View bar docked at the bottom-left of `viewport_rect`.
pub fn show_view_bar(
    ctx: &egui::Context,
    viewport_rect: Rect,
    camera: &Camera,
    ground_mode: GroundMode,
) -> Option<ViewAction> {
    let mut action = None;
    let layout = view_bar_layout(viewport_rect.size());
    if layout == ViewBarLayout::Hidden {
        return None;
    }
    let frame = egui::Frame::NONE
        .fill(HUD_BG)
        .stroke(Stroke::new(1.0, HUD_BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(6, 5));

    let is_ortho = matches!(camera.projection, Projection::Orthographic { .. });

    egui::Area::new(egui::Id::unique("viewport_view_bar"))
        .fixed_pos(Pos2::new(
            viewport_rect.left() + VIEW_BAR_LEFT,
            (viewport_rect.bottom() - VIEW_BAR_BOTTOM_OFFSET).max(viewport_rect.top() + 12.0),
        ))
        .order(egui::Order::Middle)
        .interactable(true)
        .show(ctx, |ui| {
            frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(3.0, 0.0);

                    if icon_button(ui, Vec2::splat(28.0), false, "Isometric View", draw_iso_cube_glyph) {
                        action = Some(ViewAction::Preset(CameraPreset::Isometric));
                    }
                    let face_views: &[(&str, CameraPreset)] = if layout == ViewBarLayout::Full {
                        &[
                            ("Front View", CameraPreset::Front),
                            ("Back View", CameraPreset::Back),
                            ("Left View", CameraPreset::Left),
                            ("Right View", CameraPreset::Right),
                            ("Top View", CameraPreset::Top),
                            ("Bottom View", CameraPreset::Bottom),
                        ]
                    } else {
                        &[]
                    };
                    for &(tip, preset) in face_views {
                        if icon_button(ui, Vec2::splat(28.0), false, tip, |p, r, c| {
                            draw_cube_face_glyph(p, r, preset, c);
                        }) {
                            action = Some(ViewAction::Preset(preset));
                        }
                    }

                    ui.separator();

                    let ortho_tip = if is_ortho {
                        "Orthographic (click for Perspective)"
                    } else {
                        "Perspective (click for Orthographic)"
                    };
                    if icon_button(ui, Vec2::splat(28.0), is_ortho, ortho_tip, draw_projection_glyph) {
                        action = Some(ViewAction::ToggleOrtho);
                    }

                    let ground_tip = match ground_mode {
                        GroundMode::Grid => "Ground: Stud Grid (Ctrl+B to cycle)",
                        GroundMode::Baseplate => "Ground: Baseplate (Ctrl+B to cycle)",
                        GroundMode::Hidden => "Ground: Hidden (Ctrl+B to cycle)",
                    };
                    if icon_button(
                        ui,
                        Vec2::splat(28.0),
                        ground_mode != GroundMode::Hidden,
                        ground_tip,
                        draw_ground_grid_glyph,
                    ) {
                        action = Some(ViewAction::CycleGround);
                    }

                    if icon_button(ui, Vec2::splat(28.0), false, "Fit Camera to Model (F)", draw_fit_glyph) {
                        action = Some(ViewAction::FitToModel);
                    }
                });
            });
        });

    action
}

fn icon_button(
    ui: &mut egui::Ui,
    size: Vec2,
    active: bool,
    tooltip: &str,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> bool {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let bg = if active {
        BTN_ACTIVE
    } else if resp.hovered() {
        BTN_HOVER
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active { ICON_ACTIVE } else { ICON_IDLE };
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    draw(ui.painter(), rect.shrink(6.0), fg);
    resp.on_hover_text(tooltip).clicked()
}

/// Draw an isometric cube with the face corresponding to `preset` highlighted.
fn draw_cube_face_glyph(p: &egui::Painter, r: Rect, preset: CameraPreset, c: Color32) {
    let dim = Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 110);
    let outline = Stroke::new(1.3, dim);
    let accent = Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 235);
    let back_fill = Color32::from_rgba_unmultiplied(56, 189, 248, 175);

    let cx = r.center().x;
    let cy = r.center().y;
    let dx = r.width() * 0.44;
    let dy = r.height() * 0.24;
    let top = Pos2::new(cx, r.top() + 0.5);
    let mid = Pos2::new(cx, cy);
    let bot = Pos2::new(cx, r.bottom() - 0.5);
    let tl = Pos2::new(cx - dx, cy - dy);
    let tr = Pos2::new(cx + dx, cy - dy);
    let bl = Pos2::new(cx - dx, cy + dy);
    let br = Pos2::new(cx + dx, cy + dy);
    // Interior back vertex (opposite `mid`) for Back/Bottom/Left-rear face icons.

    // Fill the highlighted face first so crisp outlines draw on top.
    match preset {
        CameraPreset::Top => {
            p.add(egui::Shape::convex_polygon(
                vec![top, tr, mid, tl],
                accent,
                Stroke::NONE,
            ));
        }
        CameraPreset::Bottom => {
            let b_top = Pos2::new(cx, cy + dy * 0.15);
            p.add(egui::Shape::convex_polygon(
                vec![b_top, br, bot, bl],
                back_fill,
                Stroke::NONE,
            ));
        }
        CameraPreset::Front => {
            // Front-left face (camera looks from +Z/+X isometric orientation)
            p.add(egui::Shape::convex_polygon(
                vec![tl, mid, bot, bl],
                accent,
                Stroke::NONE,
            ));
        }
        CameraPreset::Right => {
            p.add(egui::Shape::convex_polygon(
                vec![mid, tr, br, bot],
                accent,
                Stroke::NONE,
            ));
        }
        CameraPreset::Back => {
            // Rear-right face behind the front-left face (shown in translucent cyan)
            let rear_c = Pos2::new(cx, top.y + (bot.y - top.y) * 0.52);
            p.add(egui::Shape::convex_polygon(
                vec![top, tr, br, rear_c],
                back_fill,
                Stroke::NONE,
            ));
        }
        CameraPreset::Left => {
            // Rear-left face (shown in translucent cyan)
            let rear_c = Pos2::new(cx, top.y + (bot.y - top.y) * 0.52);
            p.add(egui::Shape::convex_polygon(
                vec![top, rear_c, bl, tl],
                back_fill,
                Stroke::NONE,
            ));
        }
        CameraPreset::Isometric => {}
    }

    p.add(egui::Shape::closed_line(vec![top, tr, br, bot, bl, tl], outline));
    p.line_segment([tl, mid], outline);
    p.line_segment([tr, mid], outline);
    p.line_segment([mid, bot], outline);
}

fn draw_tool_glyph(p: &egui::Painter, r: Rect, tool: ViewportTool, c: Color32) {
    let s = Stroke::new(1.75, c);
    let cx = r.center().x;
    let cy = r.center().y;
    let hw = r.width() * 0.45;
    let hh = r.height() * 0.45;

    match tool {
        ViewportTool::Select => {
            // Classic CAD cursor arrow
            let pts = vec![
                Pos2::new(r.left() + r.width() * 0.20, r.top() + r.height() * 0.08),
                Pos2::new(r.left() + r.width() * 0.20, r.bottom() - r.height() * 0.14),
                Pos2::new(r.left() + r.width() * 0.46, r.bottom() - r.height() * 0.34),
                Pos2::new(r.right() - r.width() * 0.12, r.bottom() - r.height() * 0.34),
            ];
            p.add(egui::Shape::convex_polygon(pts, c, Stroke::NONE));
        }
        ViewportTool::Move => {
            // 4-way orthogonal arrows
            p.line_segment([Pos2::new(cx - hw, cy), Pos2::new(cx + hw, cy)], s);
            p.line_segment([Pos2::new(cx, cy - hh), Pos2::new(cx, cy + hh)], s);
            let a = 3.5;
            for (tip, d1, d2) in [
                (Pos2::new(cx, cy - hh), Vec2::new(-a, a), Vec2::new(a, a)),
                (Pos2::new(cx, cy + hh), Vec2::new(-a, -a), Vec2::new(a, -a)),
                (Pos2::new(cx - hw, cy), Vec2::new(a, -a), Vec2::new(a, a)),
                (Pos2::new(cx + hw, cy), Vec2::new(-a, -a), Vec2::new(-a, a)),
            ] {
                p.line_segment([tip, tip + d1], s);
                p.line_segment([tip, tip + d2], s);
            }
        }
        ViewportTool::Rotate => {
            // Circular arc with arrowhead
            let rad = hw.min(hh) * 0.92;
            let segs = 18;
            let start = -0.35_f32;
            let sweep = std::f32::consts::TAU * 0.78;
            let pts: Vec<Pos2> = (0..=segs)
                .map(|i| {
                    let a = start + sweep * (i as f32 / segs as f32);
                    Pos2::new(cx + rad * a.cos(), cy + rad * a.sin())
                })
                .collect();
            p.add(egui::Shape::line(pts, s));
            // Arrowhead at the start of the arc
            let tip = Pos2::new(cx + rad * start.cos(), cy + rad * start.sin());
            p.line_segment([tip, tip + Vec2::new(-4.5, -1.5)], s);
            p.line_segment([tip, tip + Vec2::new(-1.0, -5.0)], s);
        }
        ViewportTool::Paint => {
            // Tilted paint bucket + droplet
            let body = vec![
                Pos2::new(cx - hw * 0.65, cy - hh * 0.05),
                Pos2::new(cx + hw * 0.10, cy - hh * 0.80),
                Pos2::new(cx + hw * 0.70, cy - hh * 0.20),
                Pos2::new(cx - hw * 0.05, cy + hh * 0.55),
            ];
            p.add(egui::Shape::closed_line(body, s));
            p.circle_filled(Pos2::new(cx + hw * 0.68, cy + hh * 0.55), 2.6, c);
        }
        ViewportTool::Eyedropper => {
            // Diagonal pipette
            p.line_segment(
                [
                    Pos2::new(cx - hw * 0.75, cy + hh * 0.75),
                    Pos2::new(cx + hw * 0.35, cy - hh * 0.35),
                ],
                s,
            );
            p.line_segment(
                [
                    Pos2::new(cx + hw * 0.05, cy - hh * 0.65),
                    Pos2::new(cx + hw * 0.65, cy - hh * 0.05),
                ],
                s,
            );
            p.circle_filled(Pos2::new(cx + hw * 0.55, cy - hh * 0.55), 3.0, c);
        }
    }
}

fn draw_iso_cube_glyph(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.5, c);
    let cx = r.center().x;
    let cy = r.center().y;
    let dx = r.width() * 0.44;
    let dy = r.height() * 0.24;
    let top = Pos2::new(cx, r.top() + 0.5);
    let mid = Pos2::new(cx, cy);
    let bot = Pos2::new(cx, r.bottom() - 0.5);
    let tl = Pos2::new(cx - dx, cy - dy);
    let tr = Pos2::new(cx + dx, cy - dy);
    let bl = Pos2::new(cx - dx, cy + dy);
    let br = Pos2::new(cx + dx, cy + dy);
    p.add(egui::Shape::closed_line(vec![top, tr, br, bot, bl, tl], s));
    p.line_segment([tl, mid], s);
    p.line_segment([tr, mid], s);
    p.line_segment([mid, bot], s);
}

fn draw_projection_glyph(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.5, c);
    let pts = vec![
        Pos2::new(r.left() + 2.0, r.top() + 2.5),
        Pos2::new(r.right() - 2.0, r.top() + 2.5),
        Pos2::new(r.right(), r.bottom() - 2.0),
        Pos2::new(r.left(), r.bottom() - 2.0),
    ];
    p.add(egui::Shape::closed_line(pts, s));
}

fn draw_ground_grid_glyph(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.3, c);
    let y0 = r.top() + r.height() * 0.25;
    let y1 = r.bottom() - 1.0;
    let ym = (y0 + y1) * 0.5;
    let inset = r.width() * 0.18;
    // Horizontal lines
    p.line_segment([Pos2::new(r.left() + inset, y0), Pos2::new(r.right() - inset, y0)], s);
    p.line_segment(
        [
            Pos2::new(r.left() + inset * 0.5, ym),
            Pos2::new(r.right() - inset * 0.5, ym),
        ],
        s,
    );
    p.line_segment([Pos2::new(r.left(), y1), Pos2::new(r.right(), y1)], s);
    // Perspective vertical lines
    p.line_segment([Pos2::new(r.left() + inset, y0), Pos2::new(r.left(), y1)], s);
    p.line_segment([Pos2::new(r.center().x, y0), Pos2::new(r.center().x, y1)], s);
    p.line_segment([Pos2::new(r.right() - inset, y0), Pos2::new(r.right(), y1)], s);
}

fn draw_fit_glyph(p: &egui::Painter, r: Rect, c: Color32) {
    let s = Stroke::new(1.5, c);
    let b = 4.5;
    // Four corner brackets
    p.line_segment([r.left_top(), r.left_top() + Vec2::new(b, 0.0)], s);
    p.line_segment([r.left_top(), r.left_top() + Vec2::new(0.0, b)], s);
    p.line_segment([r.right_top(), r.right_top() + Vec2::new(-b, 0.0)], s);
    p.line_segment([r.right_top(), r.right_top() + Vec2::new(0.0, b)], s);
    p.line_segment([r.left_bottom(), r.left_bottom() + Vec2::new(b, 0.0)], s);
    p.line_segment([r.left_bottom(), r.left_bottom() + Vec2::new(0.0, -b)], s);
    p.line_segment([r.right_bottom(), r.right_bottom() + Vec2::new(-b, 0.0)], s);
    p.line_segment([r.right_bottom(), r.right_bottom() + Vec2::new(0.0, -b)], s);
    // Center dot/square
    p.rect_stroke(
        Rect::from_center_size(r.center(), Vec2::splat(5.0)),
        1.0,
        s,
        StrokeKind::Middle,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_bar_layout_degrades_with_viewport_size() {
        assert_eq!(view_bar_layout(Vec2::new(1200.0, 800.0)), ViewBarLayout::Full);
        assert_eq!(view_bar_layout(Vec2::new(300.0, 800.0)), ViewBarLayout::Compact);
        assert_eq!(view_bar_layout(Vec2::new(1200.0, 200.0)), ViewBarLayout::Hidden);
    }

    #[test]
    fn pullout_layout_hides_when_viewport_too_small() {
        assert_eq!(pullout_layout(Vec2::new(1200.0, 800.0)), PulloutLayout::Shown);
        assert_eq!(
            pullout_layout(Vec2::new(PULLOUT_LEFT + PULLOUT_WIDTH + PULLOUT_MARGIN, 300.0)),
            PulloutLayout::Shown
        );
        assert_eq!(pullout_layout(Vec2::new(200.0, 800.0)), PulloutLayout::Hidden);
        assert_eq!(pullout_layout(Vec2::new(1200.0, 40.0)), PulloutLayout::Hidden);
    }

    #[test]
    fn embedded_icons_decode_to_64x64_rgba() {
        let icons: [&[u8]; 9] = [
            include_bytes!("../assets/icon_mode_build.png"),
            include_bytes!("../assets/icon_mode_render.png"),
            include_bytes!("../assets/icon_rotate.png"),
            include_bytes!("../assets/icon_paint.png"),
            include_bytes!("../assets/icon_eyedropper.png"),
            include_bytes!("../assets/icon_select_click.png"),
            include_bytes!("../assets/icon_select_colour.png"),
            include_bytes!("../assets/icon_select_type.png"),
            include_bytes!("../assets/icon_select_connected.png"),
        ];
        for bytes in icons {
            let decoded = decode_icon_png(bytes);
            assert!(matches!(&decoded, Some((64, 64, rgba)) if rgba.len() == 64 * 64 * 4));
        }
    }
}
