use eframe::egui::{self, Color32, RichText};

use crate::state::FleetState;

pub fn show(ctx: &egui::Context, state: &FleetState) {
    egui::TopBottomPanel::bottom("log")
        .resizable(true)
        .default_height(140.0)
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for l in &state.log {
                        let who = l.account.as_deref().unwrap_or("fleet");
                        let text = RichText::new(format!("{}  [{}]  {}", l.time, who, l.message))
                            .monospace();
                        ui.label(if l.is_error {
                            text.color(Color32::from_rgb(230, 90, 80))
                        } else {
                            text
                        });
                    }
                });
        });
}
