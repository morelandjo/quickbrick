//! Colour picker UI and state: LDConfig colours, favourites, recents, initial colour,
//! undoable paint, and eyedropper (issue #33).

use eframe::egui;
use quickbrick_core::{ColorId, ColorTable, Command, CommandError, CommandStack, Model, PlacementId};

const MAX_RECENTS: usize = 12;

/// Active viewport pointer tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActiveTool {
    #[default]
    Select,
    Paint,
    Eyedropper,
}

/// Optional Rebrickable part-colour catalog status passed into [`ColorPickerState::ui`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ColorCatalogUi<'a> {
    pub loaded: bool,
    pub downloading: bool,
    pub error: Option<&'a str>,
    /// Part currently being placed (ghost) or selected, if any.
    pub context_part: Option<&'a str>,
    /// Number of parts in the current context (ghost or selection) that cannot be recoloured
    /// (stickers and fixed-colour assemblies).
    pub fixed_count: usize,
    /// Total number of parts in the current context (ghost counts as one).
    pub context_count: usize,
    /// Produced LDraw colours for `context_part` when known by the catalog.
    pub allowed_colors: Option<&'a [ColorId]>,
}

/// Warning line for fixed-colour parts (stickers) in the current context, if any.
///
/// `fixed` of `total` parts cannot be recoloured. The palette stays visible either way; applying a
/// colour skips the fixed parts.
#[must_use]
pub fn fixed_color_warning(fixed: usize, total: usize) -> Option<String> {
    if fixed == 0 || total == 0 {
        None
    } else if fixed >= total {
        Some("Stickers keep their printed colours.".to_owned())
    } else if fixed == 1 {
        Some("1 sticker in the selection keeps its colours.".to_owned())
    } else {
        Some(format!("{fixed} stickers in the selection keep their colours."))
    }
}

/// Colour picker state shared across new-part placement, paint, and eyedropper tools.
#[derive(Debug, Clone)]
pub struct ColorPickerState {
    /// Active (initial) colour used for newly placed parts and the Paint tool.
    pub active_color: ColorId,
    /// User-starred favourite colours (pre-seeded with common LEGO system colours).
    pub favorites: Vec<ColorId>,
    /// Most-recently-used colours (most recent first, up to `MAX_RECENTS`).
    pub recents: Vec<ColorId>,
    /// Filter box text for searching LDConfig colours by name or numeric code.
    pub search: String,
    /// When true (and catalog data exists for the active part), show only produced LEGO colours.
    pub official_only: bool,
    /// Active viewport tool (`Select`, `Paint`, or `Eyedropper`).
    pub tool: ActiveTool,
}

impl Default for ColorPickerState {
    fn default() -> Self {
        Self {
            active_color: ColorId(4), // Classic Red
            favorites: vec![
                ColorId(4),  // Red
                ColorId(1),  // Blue
                ColorId(14), // Yellow
                ColorId(2),  // Green
                ColorId(15), // White
                ColorId(0),  // Black
                ColorId(71), // Light Bluish Gray
                ColorId(72), // Dark Bluish Gray
            ],
            recents: vec![ColorId(4)],
            search: String::new(),
            official_only: false,
            tool: ActiveTool::Select,
        }
    }
}

impl ColorPickerState {
    /// Set the active (initial) colour and move it to the front of `recents`.
    pub fn select_color(&mut self, color: ColorId) {
        self.active_color = color;
        self.recents.retain(|&c| c != color);
        self.recents.insert(0, color);
        self.recents.truncate(MAX_RECENTS);
    }

    pub fn is_favorite(&self, color: ColorId) -> bool {
        self.favorites.contains(&color)
    }

    /// Add or remove `color` from favourites.
    pub fn toggle_favorite(&mut self, color: ColorId) {
        if let Some(pos) = self.favorites.iter().position(|&c| c == color) {
            self.favorites.remove(pos);
        } else {
            self.favorites.push(color);
        }
    }

    /// Paint `placement_id` with `self.active_color` through `stack` so the edit is undoable.
    ///
    /// Returns `Ok(true)` if the placement's colour changed, `Ok(false)` if it was already that colour.
    pub fn paint_placement(
        &self,
        model: &mut Model,
        stack: &mut CommandStack,
        placement_id: PlacementId,
    ) -> Result<bool, CommandError> {
        let Some(existing) = model.get(placement_id) else {
            return Err(CommandError::MissingPlacement(placement_id));
        };
        if existing.color == self.active_color {
            return Ok(false);
        }
        let from = existing.color;
        stack.execute(
            model,
            Command::Recolour {
                id: placement_id,
                from,
                to: self.active_color,
            },
        )?;
        Ok(true)
    }

    /// Sample the colour of `placement_id` into `self.active_color` (and `self.recents`).
    pub fn eyedrop_placement(&mut self, model: &Model, placement_id: PlacementId) -> Option<ColorId> {
        let color = model.get(placement_id)?.color;
        self.select_color(color);
        Some(color)
    }

    /// Render the colour picker panel in egui.
    ///
    /// Returns `true` if the user clicked the button to download the Rebrickable part-colour catalog.
    pub fn ui(&mut self, ui: &mut egui::Ui, table: &ColorTable, catalog: &ColorCatalogUi<'_>) -> bool {
        let mut request_download = false;
        ui.heading("Colours");

        // Reserve a fixed single-line slot for the sticker notice so showing or hiding it never
        // shifts the colour picker layout vertically or widens the panel.
        let warning_height = ui.text_style_height(&egui::TextStyle::Small);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), warning_height),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                if let Some(warning) = fixed_color_warning(catalog.fixed_count, catalog.context_count) {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&warning)
                                .small()
                                .color(egui::Color32::from_rgb(245, 190, 65)),
                        )
                        .truncate(),
                    )
                    .on_hover_text(&warning);
                }
            },
        );

        // Active / initial colour preview + favourite star + truncated name (never widens panel).
        let active = self.active_color;
        let (active_rgba, active_name) = swatch_info(table, active);
        let active_label = format!("{active_name} (#{})", active.0);
        ui.horizontal(|ui| {
            draw_swatch(ui, active_rgba, true);
            let fav = self.is_favorite(active);
            let tip = if fav {
                "Remove from favourites"
            } else {
                "Add to favourites"
            };
            if draw_star_button(ui, fav).on_hover_text(tip).clicked() {
                self.toggle_favorite(active);
            }
            ui.add(egui::Label::new(&active_label).truncate())
                .on_hover_text(&active_label);
        });

        let allowed = if self.official_only {
            catalog.allowed_colors
        } else {
            None
        };
        let is_allowed = |id: ColorId| allowed.is_none_or(|list| list.contains(&id));

        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Filter:");
            ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(f32::INFINITY));
        });

        let query = self.search.trim().to_ascii_lowercase();
        let all_colors: Vec<(ColorId, String, egui::Color32)> = if table.is_empty() {
            fallback_palette()
        } else {
            table
                .iter()
                .filter(|(id, _)| **id != ColorId::MAIN && **id != ColorId::EDGE)
                .map(|(&id, def)| {
                    let [r, g, b] = def.rgb;
                    (
                        id,
                        def.name.clone(),
                        egui::Color32::from_rgba_unmultiplied(r, g, b, def.alpha),
                    )
                })
                .collect()
        };

        egui::ScrollArea::vertical()
            .id_salt("ldconfig_color_scroll")
            .max_height(260.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (id, name, rgba) in &all_colors {
                        if !is_allowed(*id) {
                            continue;
                        }
                        if !query.is_empty()
                            && !name.to_ascii_lowercase().contains(&query)
                            && !id.0.to_string().contains(&query)
                        {
                            continue;
                        }
                        let resp = draw_swatch(ui, *rgba, *id == self.active_color)
                            .on_hover_text(format!("{name} (#{})", id.0));
                        if resp.clicked() {
                            self.select_color(*id);
                        }
                        if resp.secondary_clicked() {
                            self.toggle_favorite(*id);
                        }
                    }
                });
            });

        // Optional real LEGO colour availability filter (Rebrickable catalog), at the bottom of
        // the Filter/palette section right above the divider before Recents.
        if catalog.loaded {
            ui.checkbox(&mut self.official_only, "Limit colors to real world pieces");
            if self.official_only {
                match (catalog.context_part, catalog.allowed_colors) {
                    (Some(part), Some(cols)) => {
                        ui.small(format!("{} produced colour(s) for {part}", cols.len()));
                    }
                    (Some(part), None) => {
                        ui.small(format!("No Rebrickable data for {part} (showing all)"));
                    }
                    (None, _) => {
                        ui.small("Pick or select a part to filter its real colours");
                    }
                }
            }
        } else if catalog.downloading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.small("Loading Rebrickable colour catalog...");
            });
        } else {
            if ui
                .small_button("Load real part colours (Rebrickable)")
                .on_hover_text(
                    "Downloads Rebrickable's public element colour table to filter colours per part. Colour data courtesy of Rebrickable.",
                )
                .clicked()
            {
                request_download = true;
            }
            if let Some(err) = catalog.error {
                ui.colored_label(egui::Color32::from_rgb(235, 95, 95), err);
            }
        }

        // Recents row
        if !self.recents.is_empty() {
            ui.separator();
            ui.label("Recents:");
            let recents = self.recents.clone();
            ui.horizontal_wrapped(|ui| {
                for color in recents {
                    if !is_allowed(color) {
                        continue;
                    }
                    let (rgba, name) = swatch_info(table, color);
                    let resp = draw_swatch(ui, rgba, color == self.active_color)
                        .on_hover_text(format!("{name} (#{})", color.0));
                    if resp.clicked() {
                        self.select_color(color);
                    }
                    if resp.secondary_clicked() {
                        self.toggle_favorite(color);
                    }
                }
            });
        }

        // Favourites row
        if !self.favorites.is_empty() {
            ui.label("Favourites:");
            let favs = self.favorites.clone();
            ui.horizontal_wrapped(|ui| {
                for color in favs {
                    if !is_allowed(color) {
                        continue;
                    }
                    let (rgba, name) = swatch_info(table, color);
                    let resp = draw_swatch(ui, rgba, color == self.active_color)
                        .on_hover_text(format!("{name} (#{})", color.0));
                    if resp.clicked() {
                        self.select_color(color);
                    }
                    if resp.secondary_clicked() {
                        self.toggle_favorite(color);
                    }
                }
            });
        }

        request_download
    }
}

fn draw_star_button(ui: &mut egui::Ui, filled: bool) -> egui::Response {
    let size = egui::vec2(22.0, 22.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, 4.0, egui::Color32::from_rgba_premultiplied(255, 255, 255, 28));
    }
    let center = rect.center();
    let outer_r = 7.5_f32;
    let inner_r = 3.3_f32;
    let pts: Vec<egui::Pos2> = (0..10)
        .map(|i| {
            let angle = -std::f32::consts::FRAC_PI_2 + (i as f32) * (std::f32::consts::TAU / 10.0);
            let r = if i % 2 == 0 { outer_r } else { inner_r };
            egui::pos2(center.x + r * angle.cos(), center.y + r * angle.sin())
        })
        .collect();
    if filled {
        let gold = egui::Color32::from_rgb(245, 196, 48);
        // Triangulate the 5-point star around `center` so concave valleys fill cleanly.
        for i in 0..10 {
            let next = (i + 1) % 10;
            painter.add(egui::Shape::convex_polygon(
                vec![center, pts[i], pts[next]],
                gold,
                egui::Stroke::NONE,
            ));
        }
    } else {
        painter.add(egui::Shape::closed_line(
            pts,
            egui::Stroke::new(1.4, egui::Color32::from_rgb(195, 202, 212)),
        ));
    }
    response
}

fn draw_swatch(ui: &mut egui::Ui, color: egui::Color32, selected: bool) -> egui::Response {
    let size = egui::vec2(20.0, 20.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, 3.0, color);
    let stroke = if selected {
        egui::Stroke::new(2.0, egui::Color32::WHITE)
    } else {
        egui::Stroke::new(1.0, egui::Color32::from_gray(80))
    };
    painter.rect_stroke(rect, 3.0, stroke, egui::StrokeKind::Inside);
    response
}

fn swatch_info(table: &ColorTable, id: ColorId) -> (egui::Color32, String) {
    if let Some(def) = table.get(id) {
        let [r, g, b] = def.rgb;
        (
            egui::Color32::from_rgba_unmultiplied(r, g, b, def.alpha),
            def.name.clone(),
        )
    } else {
        for (fid, name, col) in fallback_palette() {
            if fid == id {
                return (col, name);
            }
        }
        (egui::Color32::from_rgb(165, 173, 184), format!("Color {}", id.0))
    }
}

fn fallback_palette() -> Vec<(ColorId, String, egui::Color32)> {
    vec![
        (ColorId(0), "Black".to_owned(), egui::Color32::from_rgb(27, 42, 52)),
        (ColorId(1), "Blue".to_owned(), egui::Color32::from_rgb(0, 85, 191)),
        (ColorId(2), "Green".to_owned(), egui::Color32::from_rgb(35, 120, 65)),
        (ColorId(4), "Red".to_owned(), egui::Color32::from_rgb(201, 26, 9)),
        (ColorId(14), "Yellow".to_owned(), egui::Color32::from_rgb(242, 205, 55)),
        (ColorId(15), "White".to_owned(), egui::Color32::from_rgb(244, 244, 244)),
        (
            ColorId(71),
            "Light Bluish Gray".to_owned(),
            egui::Color32::from_rgb(160, 165, 169),
        ),
        (
            ColorId(72),
            "Dark Bluish Gray".to_owned(),
            egui::Color32::from_rgb(108, 110, 104),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_color_warning_states() {
        assert_eq!(fixed_color_warning(0, 0), None);
        assert_eq!(fixed_color_warning(0, 3), None);
        assert_eq!(
            fixed_color_warning(2, 2).as_deref(),
            Some("Stickers keep their printed colours.")
        );
        assert_eq!(
            fixed_color_warning(1, 3).as_deref(),
            Some("1 sticker in the selection keeps its colours.")
        );
        assert_eq!(
            fixed_color_warning(2, 3).as_deref(),
            Some("2 stickers in the selection keep their colours.")
        );
    }
    use quickbrick_core::{Affine3A, PartId};

    #[test]
    fn picker_updates_initial_color_favorites_recents_paint_and_eyedropper() {
        let mut picker = ColorPickerState::default();
        assert_eq!(picker.active_color, ColorId(4));

        // Select Blue -> becomes active_color and front of recents.
        picker.select_color(ColorId(1));
        assert_eq!(picker.active_color, ColorId(1));
        assert_eq!(picker.recents[0], ColorId(1));
        assert_eq!(picker.recents[1], ColorId(4));

        // Toggle favourite adds & removes cleanly.
        assert!(!picker.is_favorite(ColorId(47)));
        picker.toggle_favorite(ColorId(47));
        assert!(picker.is_favorite(ColorId(47)));
        picker.toggle_favorite(ColorId(47));
        assert!(!picker.is_favorite(ColorId(47)));

        // Paint placement is undoable via CommandStack.
        let mut model = Model::new();
        let mut stack = CommandStack::new();
        let id = model
            .insert(PartId::from("3001.dat"), ColorId(14), Affine3A::IDENTITY)
            .unwrap();

        assert!(picker.paint_placement(&mut model, &mut stack, id).unwrap());
        assert_eq!(model.get(id).unwrap().color, ColorId(1));
        // Painting with same colour again is a no-op.
        assert!(!picker.paint_placement(&mut model, &mut stack, id).unwrap());

        // Undo restores original colour 14.
        assert!(stack.undo(&mut model).unwrap());
        assert_eq!(model.get(id).unwrap().color, ColorId(14));

        // Eyedropper samples the placement's colour (14) into active_color.
        assert_eq!(picker.eyedrop_placement(&model, id), Some(ColorId(14)));
        assert_eq!(picker.active_color, ColorId(14));
        assert_eq!(picker.recents[0], ColorId(14));
    }
}
