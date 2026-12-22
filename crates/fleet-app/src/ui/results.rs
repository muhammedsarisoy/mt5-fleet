//! Results of running and recent batches, with plain-language retcodes.

use eframe::egui::{self, Color32, RichText};

use crate::app::FleetApp;
use crate::retcodes::retcode_text;
use crate::ui::fmt::{GREEN, RED};

pub fn show(ctx: &egui::Context, app: &mut FleetApp) {
    let mut open = app.show_results;
    egui::Window::new("Results").open(&mut open).default_width(620.0).show(ctx, |ui| {
        if app.batches.is_empty() {
            ui.label("No batch sent yet.");
            return;
        }
        egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
        for b in app.batches.iter().rev() {
        let wait = if b.waiting > 0 { format!(" (waiting for {} result(s))", b.waiting) } else { String::new() };
        ui.label(RichText::new(format!("#{} {}{wait}", b.id, b.title)).strong());
        egui::Grid::new(("results", b.id)).striped(true).show(ui, |ui| {
            for r in app.state.results.iter().filter(|r| r.batch_id == b.id) {
                ui.label(app.state.label(&r.key));
                match &r.result {
                    Ok(t) if t.is_success() => {
                        ui.colored_label(GREEN, "OK");
                        ui.label(format!("{} · order {} · {} lots @ {}", retcode_text(t.retcode), t.order, t.volume, t.price));
                    }
                    Ok(t) => {
                        ui.colored_label(RED, t.retcode.to_string());
                        ui.label(format!("{} {}", retcode_text(t.retcode), t.comment));
                    }
                    Err(e) => {
                        ui.colored_label(RED, "FAILED");
                        ui.label(RichText::new(&e.message).color(if e.message.contains("unknown") { RED } else { Color32::LIGHT_GRAY }));
                    }
                }
                ui.end_row();
            }
        });
        ui.separator();
        }
        });
        ui.label(RichText::new("\"state unknown\" means the order may or may not have reached the terminal. Check the terminal before retrying.").small());
    });
    app.show_results = open;
}
