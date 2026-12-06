//! QuickBrick desktop app (layer 3). A thin egui shell; the model lives in `quickbrick-core`.

use eframe::egui;

struct QuickBrickApp;

impl eframe::App for QuickBrickApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::top("menu_bar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("Quit").clicked() {
                        ui.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
        });
        egui::Panel::left("parts").show(ui, |ui| {
            ui.heading("Parts");
            ui.label("Part browser goes here.");
        });
        egui::Panel::right("properties").show(ui, |ui| {
            ui.heading("Properties");
            ui.label("Selection properties go here.");
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.centered_and_justified(|ui| {
                ui.label("Viewport (coming soon)");
            });
        });
    }
}

fn main() -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("QuickBrick")
            .with_inner_size([1280.0, 800.0]),
        ..Default::default()
    };
    eframe::run_native("QuickBrick", options, Box::new(|_cc| Ok(Box::new(QuickBrickApp))))
        .map_err(|e| anyhow::anyhow!("failed to run QuickBrick: {e}"))
}
