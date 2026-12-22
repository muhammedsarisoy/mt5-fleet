//! T06: order ticket window.

use eframe::egui::{self, RichText};
use fleet_core::model::Side;

use crate::actions::ConfirmSource;
use crate::app::FleetApp;
use crate::orders::{EntryChoice, LotChoice};

pub fn show(ctx: &egui::Context, app: &mut FleetApp) {
    let mut open = app.show_ticket;
    let mut preview = false;
    let targets = app.state.selected_keys();
    app.request_symbols(&targets);
    let suggestions = app.symbol_suggestions(&targets, &app.ticket.symbol);
    egui::Window::new("New order")
        .open(&mut open)
        .default_width(380.0)
        .show(ctx, |ui| {
            let f = &mut app.ticket;
            ui.label(
                RichText::new(format!("Sends to {} selected account(s)", targets.len())).strong(),
            );
            ui.separator();
            egui::Grid::new("ticket")
                .num_columns(2)
                .spacing([10.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Symbol");
                    ui.vertical(|ui| {
                        ui.text_edit_singleline(&mut f.symbol);
                        ui.horizontal_wrapped(|ui| {
                            for s in &suggestions {
                                if ui.small_button(s).clicked() {
                                    f.symbol.clone_from(s);
                                }
                            }
                        });
                    });
                    ui.end_row();
                    ui.label("Side");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut f.side, Side::Buy, "Buy");
                        ui.selectable_value(&mut f.side, Side::Sell, "Sell");
                    });
                    ui.end_row();
                    ui.label("Entry");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut f.entry, EntryChoice::Market, "Market");
                        ui.selectable_value(&mut f.entry, EntryChoice::Limit, "Limit");
                        ui.selectable_value(&mut f.entry, EntryChoice::Stop, "Stop");
                    });
                    ui.end_row();
                    if f.entry != EntryChoice::Market {
                        ui.label("Price");
                        ui.text_edit_singleline(&mut f.price);
                        ui.end_row();
                    }
                    ui.label("Stop loss");
                    ui.add(egui::TextEdit::singleline(&mut f.sl).hint_text("empty = none"));
                    ui.end_row();
                    ui.label("Take profit");
                    ui.add(egui::TextEdit::singleline(&mut f.tp).hint_text("empty = none"));
                    ui.end_row();
                    ui.label("Size");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut f.lot, LotChoice::Fixed, "Fixed lots");
                        ui.selectable_value(
                            &mut f.lot,
                            LotChoice::EquityProportional,
                            "Per equity",
                        );
                        ui.selectable_value(&mut f.lot, LotChoice::RiskPercent, "Risk %");
                    });
                    ui.end_row();
                    match f.lot {
                        LotChoice::Fixed => {
                            ui.label("Lots");
                            ui.text_edit_singleline(&mut f.lots);
                            ui.end_row();
                        }
                        LotChoice::EquityProportional => {
                            ui.label("Lots per");
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(&mut f.lots).desired_width(60.0));
                                ui.label("per equity");
                                ui.add(
                                    egui::TextEdit::singleline(&mut f.reference_equity)
                                        .desired_width(90.0),
                                );
                            });
                            ui.end_row();
                        }
                        LotChoice::RiskPercent => {
                            ui.label("Risk % of equity");
                            ui.text_edit_singleline(&mut f.risk_percent);
                            ui.end_row();
                        }
                    }
                    ui.label("Comment");
                    ui.text_edit_singleline(&mut f.comment);
                    ui.end_row();
                });
            ui.separator();
            let busy = app.inflight.is_some();
            let enabled = !targets.is_empty() && !busy && app.confirm.is_none();
            if ui
                .add_enabled(
                    enabled,
                    egui::Button::new(RichText::new("Preview…").strong()),
                )
                .clicked()
            {
                preview = true;
            }
            if targets.is_empty() {
                ui.label("Select accounts on the dashboard first.");
            }
            if busy {
                ui.label("A batch is still running.");
            }
        });
    app.show_ticket = open;
    if preview {
        match app
            .ticket
            .to_intent(app.cfg.magic, app.cfg.deviation_points)
        {
            Ok(intent) => {
                let title = format!(
                    "{:?} {} on {} account(s)",
                    intent.side,
                    intent.symbol,
                    targets.len()
                );
                app.open_confirm(title, ConfirmSource::Order(intent, targets));
            }
            Err(e) => app.state.push_log(None, format!("ticket: {e}"), true),
        }
    }
}
