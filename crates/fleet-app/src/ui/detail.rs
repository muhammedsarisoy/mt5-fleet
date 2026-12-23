//! T05: account detail panel (positions, pending orders, row actions).
//! Every action goes through the confirm dialog.

use std::collections::HashMap;

use eframe::egui::{self, RichText};
use fleet_core::backend::ExecOp;
use fleet_core::protocol::Op;

use crate::actions::ConfirmSource;
use crate::app::FleetApp;
use crate::ui::fmt::{money, pnl_color, signed_money};

/// SL/TP text being edited, keyed by login, server and ticket: tickets of different
/// accounts can collide.
#[derive(Default)]
pub struct Edits {
    pub sltp: HashMap<(u64, String, u64), StopEdit>,
}

#[derive(Default)]
pub struct StopEdit {
    pub sl: EditField,
    pub tp: EditField,
}

/// One text field that follows the live value until the user types in it, so
/// applying a new TP can never send back an outdated SL (and vice versa).
#[derive(Default)]
pub struct EditField {
    pub text: String,
    synced: String,
}

impl EditField {
    pub fn sync(&mut self, live: Option<f64>) {
        let live = live.map(|v| v.to_string()).unwrap_or_default();
        if self.text == self.synced || self.text == live {
            self.text.clone_from(&live);
            self.synced = live;
        }
    }
}

fn parse_stop(s: &str) -> Result<Option<f64>, String> {
    let t = s.trim().replace(',', ".");
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 => Ok(Some(v)),
        _ => Err(format!("'{s}' is not a valid price (empty = none)")),
    }
}

pub fn show(ctx: &egui::Context, app: &mut FleetApp) {
    let Some(key) = app.detail.clone() else {
        return;
    };
    let Some(a) = app.state.accounts.get(&key) else {
        app.detail = None;
        return;
    };
    let label = a.terminal.label.clone();
    let snap = a.snapshot.clone();
    let mut open = true;
    let mut action: Option<(String, ExecOp)> = None;
    let mut edit_error: Option<String> = None;

    egui::Window::new(format!("{label}: positions & orders"))
        .open(&mut open)
        .default_width(820.0)
        .show(ctx, |ui| {
            let Some(s) = snap else {
                ui.label("No data yet.");
                return;
            };
            let (login, server) = (s.account.login, s.account.server.clone());
            let mk = |op: Op| ExecOp {
                key: key.clone(),
                expected_login: login,
                expected_server: server.clone(),
                op,
            };
            ui.label(format!(
                "Balance {}   Equity {}   Floating {}",
                money(s.account.balance),
                money(s.account.equity),
                signed_money(s.account.profit)
            ));
            ui.separator();
            ui.strong(format!("Positions ({})", s.positions.len()));
            egui::ScrollArea::vertical()
                .id_salt("pos")
                .max_height(260.0)
                .show(ui, |ui| {
                    egui::Grid::new("pos_grid").striped(true).show(ui, |ui| {
                        for h in [
                            "Ticket", "Symbol", "Side", "Lots", "Open", "Now", "SL", "TP",
                            "Profit", "Magic", "Comment", "",
                        ] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for p in &s.positions {
                            ui.label(p.ticket.to_string());
                            ui.label(&p.symbol);
                            ui.label(format!("{:?}", p.side));
                            ui.label(p.volume.to_string());
                            ui.label(p.price_open.to_string());
                            ui.label(p.price_current.to_string());
                            let e = app
                                .edits
                                .sltp
                                .entry((login, server.clone(), p.ticket))
                                .or_default();
                            e.sl.sync(p.sl);
                            e.tp.sync(p.tp);
                            ui.add(
                                egui::TextEdit::singleline(&mut e.sl.text)
                                    .desired_width(70.0)
                                    .hint_text("none"),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut e.tp.text)
                                    .desired_width(70.0)
                                    .hint_text("none"),
                            );
                            ui.label(
                                RichText::new(signed_money(p.profit + p.swap))
                                    .color(pnl_color(p.profit)),
                            );
                            ui.label(p.magic.to_string());
                            ui.label(&p.comment);
                            ui.horizontal(|ui| {
                                if ui.small_button("Apply SL/TP").clicked() {
                                    match (parse_stop(&e.sl.text), parse_stop(&e.tp.text)) {
                                        (Ok(sl), Ok(tp)) => {
                                            action = Some((
                                                "Modify SL/TP".into(),
                                                mk(Op::ModifyPosition {
                                                    ticket: p.ticket,
                                                    sl,
                                                    tp,
                                                }),
                                            ))
                                        }
                                        (Err(x), _) | (_, Err(x)) => edit_error = Some(x),
                                    }
                                }
                                if ui.small_button("Close").clicked() {
                                    action = Some((
                                        "Close position".into(),
                                        mk(Op::ClosePosition {
                                            ticket: p.ticket,
                                            volume: None,
                                            deviation_points: app.cfg.deviation_points,
                                        }),
                                    ));
                                }
                            });
                            ui.end_row();
                        }
                    });
                });
            ui.separator();
            ui.strong(format!("Pending orders ({})", s.orders.len()));
            egui::Grid::new("ord_grid").striped(true).show(ui, |ui| {
                for h in [
                    "Ticket", "Symbol", "Type", "Lots", "Price", "SL", "TP", "Magic", "",
                ] {
                    ui.strong(h);
                }
                ui.end_row();
                for o in &s.orders {
                    ui.label(o.ticket.to_string());
                    ui.label(&o.symbol);
                    ui.label(format!("{:?}", o.kind));
                    ui.label(o.volume.to_string());
                    ui.label(o.price.to_string());
                    ui.label(o.sl.map(|v| v.to_string()).unwrap_or("-".into()));
                    ui.label(o.tp.map(|v| v.to_string()).unwrap_or("-".into()));
                    ui.label(o.magic.to_string());
                    if ui.small_button("Cancel").clicked() {
                        action = Some((
                            "Cancel order".into(),
                            mk(Op::CancelOrder { ticket: o.ticket }),
                        ));
                    }
                    ui.end_row();
                }
            });
        });
    if !open {
        app.detail = None;
    }
    if let Some(e) = edit_error {
        app.state.push_log(Some(&key), e, true);
    }
    if let Some((title, op)) = action {
        app.open_confirm(format!("{title} · {label}"), ConfirmSource::Ops(vec![op]));
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_stop, EditField};

    #[test]
    fn untouched_field_follows_live_value_but_typing_is_kept() {
        let mut f = EditField::default();
        f.sync(Some(1.1));
        assert_eq!(f.text, "1.1");
        f.sync(Some(1.2)); // moved elsewhere, e.g. SL to breakeven
        assert_eq!(f.text, "1.2");
        f.text = "1.25".into();
        f.sync(Some(1.3));
        assert_eq!(f.text, "1.25", "user input survives");
        f.sync(Some(1.25)); // applied
        f.sync(None);
        assert_eq!(f.text, "", "follows again after the edit was applied");
    }

    #[test]
    fn stop_parsing() {
        assert_eq!(parse_stop(""), Ok(None));
        assert_eq!(parse_stop(" 1,2345 "), Ok(Some(1.2345)));
        assert!(parse_stop("0").is_err(), "0 would remove the stop silently");
        assert!(parse_stop("abc").is_err());
        assert!(parse_stop("NaN").is_err());
    }
}
