//! Results of the last batch, with plain-language retcodes.

use eframe::egui::{self, Color32, RichText};

use crate::app::FleetApp;
use crate::retcodes::retcode_text;
use crate::ui::fmt::{GREEN, RED};

pub fn show(ctx: &egui::Context, app: &mut FleetApp) {
    let mut open = app.show_results;
    egui::Window::new("Results").open(&mut open).default_width(620.0).show(ctx, |ui| {
        let batch = match (&app.inflight, &app.results_batch) {
            (Some(f), _) => {
                ui.label(RichText::new(format!("#{} {} (waiting for {} result(s))", f.batch_id, f.title, f.expected)).strong());
                Some(f.batch_id)
            }
            (None, Some((id, title))) => {
                ui.label(RichText::new(format!("#{id} {title}")).strong());
                Some(*id)
            }
            _ => {
                ui.label("No batch sent yet.");
                None
            }
        };
        let Some(batch) = batch else { return };
        egui::Grid::new("results").striped(true).show(ui, |ui| {
            for r in app.state.results.iter().filter(|r| r.batch_id == batch) {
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
        ui.label(RichText::new("\"state unknown\" means the order may or may not have reached the terminal. Check the terminal before retrying.").small());
    });
    app.show_results = open;
}
