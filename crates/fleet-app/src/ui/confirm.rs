//! Shared confirm dialog (T05/T06/T08). Nothing is sent without it.

use std::collections::BTreeSet;

use eframe::egui::{self, Color32, RichText};

use crate::app::{FleetApp, Mode};
use crate::ui::fmt::{money, AMBER, GREEN};

pub fn show(ctx: &egui::Context, app: &mut FleetApp) {
    let Some(c) = app.confirm.clone() else { return };
    let mut send = false;
    let mut cancel = false;
    let ops = c.exec.len();
    let accounts = c.exec.iter().map(|e| &e.key).collect::<BTreeSet<_>>().len();
    egui::Window::new("Confirm")
        .collapsible(false)
        .resizable(true)
        .default_width(640.0)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.heading(&c.title);
            if app.mode == Mode::Mock {
                ui.colored_label(AMBER, "MOCK mode: simulated accounts, no real orders.");
            }
            ui.separator();
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    egui::Grid::new("confirm_rows")
                        .striped(true)
                        .show(ui, |ui| {
                            for r in &c.rows {
                                ui.label(RichText::new(&r.account).strong());
                                if r.ready {
                                    ui.colored_label(GREEN, "✔");
                                    ui.label(&r.text);
                                } else {
                                    ui.colored_label(Color32::GRAY, "–");
                                    ui.label(RichText::new(&r.text).color(Color32::GRAY));
                                }
                                ui.end_row();
                            }
                        });
                });
            ui.separator();
            if let Some(n) = &c.notice {
                ui.colored_label(AMBER, n);
            }
            if !c.plan.is_empty() {
                let (risk, without_sl) = app.plan_risk(&c.plan);
                for (cur, r) in &risk {
                    ui.label(format!("Total SL risk: {} {cur}", money(*r)));
                }
                if without_sl > 0 {
                    ui.colored_label(AMBER, format!("{without_sl} order(s) without a stop loss"));
                }
            }
            let loading = c.loading();
            ui.horizontal(|ui| {
                let label = if loading {
                    "Loading prices…".to_string()
                } else {
                    format!("Send {ops} operation(s) to {accounts} account(s)")
                };
                let can = !loading && ops > 0 && app.inflight.is_none();
                if ui
                    .add_enabled(can, egui::Button::new(RichText::new(label).strong()))
                    .clicked()
                {
                    send = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
    if send {
        app.send_confirmed();
    } else if cancel {
        app.confirm = None;
    }
}
