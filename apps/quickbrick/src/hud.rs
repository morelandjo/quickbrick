//! Translucent viewport HUD overlays: Blender-style left-edge tool rail and top-right view bar.

use eframe::egui::{self, Align2, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2};
use quickbrick_render::{Camera, CameraPreset, GroundMode, Projection};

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

/// Render the Blender-style vertical Tool rail anchored at the top-left of `viewport_rect`.
/// Returns `Some(tool)` when the user clicks a tool button.
pub fn show_tool_rail(ctx: &egui::Context, viewport_rect: Rect, active: ViewportTool) -> Option<ViewportTool> {
    let mut clicked = None;
    let frame = egui::Frame::NONE
        .fill(HUD_BG)
        .stroke(Stroke::new(1.0, HUD_BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::same(6));

    egui::Area::new(egui::Id::unique("viewport_tool_rail"))
        .fixed_pos(viewport_rect.left_top() + Vec2::new(12.0, 12.0))
        .order(egui::Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            frame.show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                for tool in ViewportTool::ALL {
                    let is_active = tool == active;
                    let tip = format!("{} ({})", tool.label(), tool.shortcut());
                    if icon_button(ui, Vec2::splat(32.0), is_active, &tip, |p, r, c| {
                        draw_tool_glyph(p, r, tool, c);
                    }) {
                        clicked = Some(tool);
                    }
                }
            });
        });

    clicked
}

/// Estimated view-bar width: 4 icon buttons (28 px) + 6 text pills (26 px), 3 px gaps between the
/// 10 buttons plus the separator, frame margins, separator width and a right-edge margin.
const VIEW_BAR_BUTTONS: f32 = 10.0;
const VIEW_BAR_WIDTH: f32 = 28.0 * 4.0 + 26.0 * 6.0 + 3.0 * (VIEW_BAR_BUTTONS + 1.0) + 12.0 + 12.0 + 16.0;

/// Render the translucent floating View bar anchored at the top-right of `viewport_rect`.
pub fn show_view_bar(
    ctx: &egui::Context,
    viewport_rect: Rect,
    camera: &Camera,
    ground_mode: GroundMode,
) -> Option<ViewAction> {
    let mut action = None;
    let frame = egui::Frame::NONE
        .fill(HUD_BG)
        .stroke(Stroke::new(1.0, HUD_BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(6, 5));

    let is_ortho = matches!(camera.projection, Projection::Orthographic { .. });

    egui::Area::new(egui::Id::unique("viewport_view_bar"))
        .anchor(Align2::LEFT_TOP, Vec2::ZERO)
        .fixed_pos(Pos2::new(
            (viewport_rect.right() - VIEW_BAR_WIDTH).max(viewport_rect.left() + 58.0),
            viewport_rect.top() + 12.0,
        ))
        .order(egui::Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(3.0, 0.0);

                    if icon_button(ui, Vec2::splat(28.0), false, "Isometric View", draw_iso_cube_glyph) {
                        action = Some(ViewAction::Preset(CameraPreset::Isometric));
                    }
                    for (short, tip, preset) in [
                        ("F", "Front View", CameraPreset::Front),
                        ("Bk", "Back View", CameraPreset::Back),
                        ("L", "Left View", CameraPreset::Left),
                        ("R", "Right View", CameraPreset::Right),
                        ("T", "Top View", CameraPreset::Top),
                        ("Bt", "Bottom View", CameraPreset::Bottom),
                    ] {
                        if text_pill_button(ui, short, false, tip) {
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

fn text_pill_button(ui: &mut egui::Ui, text: &str, active: bool, tooltip: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(26.0, 28.0), Sense::click());
    let bg = if active {
        BTN_ACTIVE
    } else if resp.hovered() {
        BTN_HOVER
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active { ICON_ACTIVE } else { ICON_IDLE };
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(11.5),
        fg,
    );
    resp.on_hover_text(tooltip).clicked()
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
