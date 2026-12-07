//! Virtualised parts palette panel: categories, search box, and thumbnail grid (issue #31).

use crate::thumbnails::ThumbnailManager;
use eframe::egui;
use quickbrick_ldraw::{PartIndex, PartSearchIndex};

/// One entry displayed in the palette grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub id: String,
    pub description: String,
}

/// State for the parts palette panel, backed by [`PartSearchIndex`] for sub-5 ms filtering.
pub struct PaletteState {
    search_index: Option<PartSearchIndex>,
    pub query: String,
    pub selected_category: Option<String>,
    results: Vec<PaletteItem>,
    dirty: bool,
}

impl PaletteState {
    pub fn new(library: Option<&PartIndex>) -> Self {
        let search_index = library.map(PartSearchIndex::from_part_index);
        let mut state = Self {
            search_index,
            query: String::new(),
            selected_category: None,
            results: Vec::new(),
            dirty: true,
        };
        if let Some(lib) = library {
            state.refresh(lib);
        } else {
            // Built-in starter parts when no LDraw library is installed yet.
            state.results = default_starter_parts();
            state.dirty = false;
        }
        state
    }

    #[cfg(test)]
    pub fn results(&self) -> &[PaletteItem] {
        &self.results
    }

    /// Re-run the search query against `library` if the query or category changed.
    pub fn refresh(&mut self, library: &PartIndex) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        let Some(search_idx) = &self.search_index else {
            return;
        };
        // Cap at the full library size so the virtualised grid can scroll all parts smoothly.
        let limit = search_idx.len().max(1);
        self.results = search_idx
            .search(library, &self.query, self.selected_category.as_deref(), limit)
            .into_iter()
            .map(|e| PaletteItem {
                id: e.id.as_str().to_owned(),
                description: e.description.clone(),
            })
            .collect();
    }

    /// Render the palette panel; returns `Some(part_id)` when the user clicks a part to start placement.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        library: Option<&PartIndex>,
        thumbnails: &mut ThumbnailManager,
    ) -> Option<String> {
        ui.heading("Parts Palette");

        // Search box
        ui.horizontal(|ui| {
            ui.label("Search:");
            let resp = ui.text_edit_singleline(&mut self.query);
            if resp.changed() {
                self.dirty = true;
            }
            if !self.query.is_empty() && ui.small_button("×").clicked() {
                self.query.clear();
                self.dirty = true;
            }
        });

        // Category dropdown
        if let Some(search_idx) = &self.search_index {
            let current_label = self.selected_category.as_deref().unwrap_or("All categories");
            egui::ComboBox::from_id_salt("palette_category_combo")
                .selected_text(current_label)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(self.selected_category.is_none(), "All categories")
                        .clicked()
                    {
                        self.selected_category = None;
                        self.dirty = true;
                    }
                    for cat in search_idx.categories() {
                        let selected = self.selected_category.as_deref() == Some(cat.name.as_str());
                        if ui
                            .selectable_label(selected, format!("{} ({})", cat.name, cat.count))
                            .clicked()
                        {
                            self.selected_category = Some(cat.name.clone());
                            self.dirty = true;
                        }
                    }
                });
        }

        if let Some(lib) = library {
            self.refresh(lib);
        }

        ui.label(format!("{} part(s)", self.results.len()));
        ui.separator();

        if self.results.is_empty() {
            ui.label("No parts match");
            return None;
        }

        // Virtualised 2-column grid using `show_rows` so scrolling 25,000+ parts is O(visible rows).
        const COLS: usize = 2;
        const THUMB_SIZE: f32 = 64.0;
        // A card is the thumbnail plus one small-text label line; `show_rows` adds row spacing.
        let row_height = THUMB_SIZE + ui.spacing().item_spacing.y + ui.text_style_height(&egui::TextStyle::Small);
        let total_rows = self.results.len().div_ceil(COLS);
        let mut picked: Option<String> = None;

        egui::ScrollArea::vertical().id_salt("palette_virtual_grid").show_rows(
            ui,
            row_height,
            total_rows,
            |ui, row_range| {
                for row in row_range {
                    ui.horizontal(|ui| {
                        for col in 0..COLS {
                            let idx = row * COLS + col;
                            let Some(item) = self.results.get(idx) else {
                                break;
                            };
                            let thumb_tex = thumbnails.texture_or_request(&item.id);
                            let card = ui.vertical(|ui| {
                                ui.set_width(96.0);
                                let img_resp = if let Some(tex) = thumb_tex {
                                    ui.add(
                                        egui::Image::new((tex.id(), egui::vec2(THUMB_SIZE, THUMB_SIZE)))
                                            .sense(egui::Sense::click()),
                                    )
                                } else {
                                    let (r, resp) = ui
                                        .allocate_exact_size(egui::vec2(THUMB_SIZE, THUMB_SIZE), egui::Sense::click());
                                    ui.painter().rect_filled(r, 4.0, egui::Color32::from_gray(42));
                                    resp
                                };
                                let label_resp = ui
                                    .add(
                                        egui::Label::new(egui::RichText::new(&item.id).small())
                                            .truncate()
                                            .sense(egui::Sense::click()),
                                    )
                                    .on_hover_text(&item.description);
                                img_resp.clicked() || label_resp.clicked()
                            });
                            if card.inner {
                                picked = Some(item.id.clone());
                            }
                        }
                    });
                }
            },
        );

        picked
    }
}

fn default_starter_parts() -> Vec<PaletteItem> {
    vec![
        PaletteItem {
            id: "3001.dat".to_owned(),
            description: "Brick  2 x  4".to_owned(),
        },
        PaletteItem {
            id: "3002.dat".to_owned(),
            description: "Brick  2 x  3".to_owned(),
        },
        PaletteItem {
            id: "3003.dat".to_owned(),
            description: "Brick  2 x  2".to_owned(),
        },
        PaletteItem {
            id: "3004.dat".to_owned(),
            description: "Brick  1 x  2".to_owned(),
        },
        PaletteItem {
            id: "3020.dat".to_owned(),
            description: "Plate  2 x  4".to_owned(),
        },
        PaletteItem {
            id: "3022.dat".to_owned(),
            description: "Plate  2 x  2".to_owned(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use quickbrick_ldraw::LibrarySource;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn palette_filters_by_query_and_category() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("quickbrick_palette_{nanos}"));
        fs::create_dir_all(dir.join("parts")).unwrap();
        fs::write(dir.join("parts/3001.dat"), "0 Brick  2 x  4\n0 !CATEGORY Brick\n").unwrap();
        fs::write(dir.join("parts/3020.dat"), "0 Plate  2 x  4\n0 !CATEGORY Plate\n").unwrap();

        let index = PartIndex::build(LibrarySource::Folder(dir.clone())).unwrap();
        let mut palette = PaletteState::new(Some(&index));
        assert_eq!(palette.results().len(), 2);

        palette.selected_category = Some("Plate".to_owned());
        palette.dirty = true;
        palette.refresh(&index);
        assert_eq!(palette.results().len(), 1);
        assert_eq!(palette.results()[0].id, "3020.dat");

        palette.selected_category = None;
        palette.query = "3001".to_owned();
        palette.dirty = true;
        palette.refresh(&index);
        assert_eq!(palette.results().len(), 1);
        assert_eq!(palette.results()[0].id, "3001.dat");

        let _ = fs::remove_dir_all(&dir);
    }
}
