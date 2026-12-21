//! Minimal accounts table. Replaced by the full dashboard in T05.

use std::time::Instant;

use eframe::egui;

use crate::app::state_color;
use crate::state::FleetState;

pub fn show(ui: &mut egui::Ui, state: &mut FleetState) {
    let now = Instant::now();
    egui::ScrollArea::both().show(ui, |ui| {
        egui::Grid::new("accounts")
            .striped(true)
            .num_columns(9)
            .show(ui, |ui| {
                for h in [
                    "",
                    "Account",
                    "Login",
                    "Server",
                    "State",
                    "Balance",
                    "Equity",
                    "Floating",
                    "Positions",
                ] {
                    ui.strong(h);
                }
                ui.end_row();
                for a in state.accounts.values_mut() {
                    ui.checkbox(&mut a.selected, "");
                    ui.label(&a.terminal.label);
                    let stale = a.is_stale(now);
                    match (&a.snapshot, stale) {
                        (Some(s), false) => {
                            ui.label(s.account.login.to_string());
                            ui.label(&s.account.server);
                        }
                        _ => {
                            ui.label("-");
                            ui.label("-");
                        }
                    }
                    ui.colored_label(state_color(a.status.state), format!("{:?}", a.status.state))
                        .on_hover_text(&a.status.detail);
                    match (&a.snapshot, stale) {
                        (Some(s), false) => {
                            ui.label(format!("{:.2}", s.account.balance));
                            ui.label(format!("{:.2}", s.account.equity));
                            ui.label(format!("{:+.2}", s.account.profit));
                            ui.label(s.positions.len().to_string());
                        }
                        _ => {
                            for _ in 0..4 {
                                ui.label("-");
                            }
                        }
                    }
                    ui.end_row();
                }
            });
    });
}
