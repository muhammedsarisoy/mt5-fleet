//! Mouse actions on the chart: dragging stops and pending orders, and the right-click
//! order menu. Everything ends in the confirm dialog.

use eframe::egui::{self, CursorIcon, Key, PointerButton::Primary, Pos2};
use fleet_core::backend::ExecOp;
use fleet_core::model::{Side, SymbolSpec};

use super::chart::{order, quote, target_text, targets, View};
use crate::actions::ConfirmSource;
use crate::app::FleetApp;
use crate::chart::{drop_op, lines, Line};
use crate::orders::EntryChoice;

/// Distance in points at which a line can be grabbed.
const GRAB: f32 = 5.0;

/// Nearest price the symbol can have, without binary noise like 1.0850000000000002.
fn round_price(price: f64, spec: &SymbolSpec) -> f64 {
    let step = if spec.tick_size > 0.0 {
        spec.tick_size
    } else {
        spec.point
    };
    let p = if step > 0.0 {
        (price / step).round() * step
    } else {
        price
    };
    let digits = spec.digits as usize;
    format!("{p:.digits$}").parse().unwrap_or(p)
}

/// The price at a height, if the symbol is loaded.
fn price_at(app: &FleetApp, i: usize, v: &View, y: f32) -> Option<f64> {
    let s = app.charts[i].source.as_ref()?;
    let spec = app.state.accounts.get(&s.key)?.specs.get(&s.symbol)?;
    let y = y.clamp(v.plot.top(), v.plot.bottom());
    Some(round_price(v.price(y), spec)).filter(|p| *p > 0.0)
}

fn line_at(app: &FleetApp, i: usize, v: &View, at: Pos2) -> Option<Line> {
    if !v.plot.contains(at) || app.busy() || app.confirm.is_some() {
        return None;
    }
    let s = app.charts[i].source.as_ref()?;
    let snap = app.state.accounts.get(&s.key)?.snapshot.as_ref()?;
    let distance = |l: &Line| (v.y(l.price) - at.y).abs();
    lines(snap, &s.symbol)
        .into_iter()
        .filter(|l| distance(l) <= GRAB)
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
}

/// Opens the confirm dialog for a line dropped at a price. Only the chart's account.
pub fn drop_line(app: &mut FleetApp, i: usize, line: &Line, price: f64) {
    let Some(s) = app.charts[i].source.clone() else {
        return;
    };
    let account = app.state.accounts.get(&s.key);
    let Some(snap) = account.and_then(|a| a.snapshot.as_ref()) else {
        return;
    };
    match drop_op(snap, line, price) {
        Ok(op) => {
            let title = format!("Move line · {}", app.state.label(&s.key));
            let op = ExecOp {
                key: s.key,
                expected_login: s.account.login,
                expected_server: s.account.server,
                op,
            };
            app.open_confirm(title, ConfirmSource::Ops(vec![op]));
        }
        Err(e) => {
            app.charts[i].note = Some(e.clone());
            app.state
                .push_log(Some(&s.key), format!("chart: {e}"), true);
        }
    }
}

/// Dragging lines. True while a line is held, so the chart does not scroll too.
pub(super) fn drag_line(
    ui: &egui::Ui,
    app: &mut FleetApp,
    i: usize,
    r: &egui::Response,
    v: &View,
) -> bool {
    if app.charts[i].drag.is_none() {
        if r.hover_pos()
            .is_some_and(|p| line_at(app, i, v, p).is_some())
        {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
        }
        if r.drag_started_by(Primary) {
            app.charts[i].note = None;
            let from = ui.input(|input| input.pointer.press_origin());
            let line = from.and_then(|p| line_at(app, i, v, p));
            app.charts[i].drag = line.map(|l| (l.clone(), l.price));
        }
    }
    let Some((line, _)) = app.charts[i].drag.clone() else {
        return false;
    };
    ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
    let price = r
        .interact_pointer_pos()
        .and_then(|p| price_at(app, i, v, p.y));
    if let (Some(p), Some(d)) = (price, &mut app.charts[i].drag) {
        d.1 = p;
    }
    if ui.input(|input| input.key_pressed(Key::Escape)) {
        app.charts[i].drag = None;
    } else if r.drag_stopped_by(Primary) {
        let at = app.charts[i].drag.take().map(|d| d.1);
        if let Some(price) = at.filter(|p| *p != line.price) {
            drop_line(app, i, &line, price);
        }
    } else if !r.dragged_by(Primary) {
        app.charts[i].drag = None;
    }
    true
}

/// Pending orders that make sense at a price, or none at the market or without a quote.
fn choices(app: &FleetApp, i: usize, price: f64) -> Option<[(Side, EntryChoice); 2]> {
    let (bid, ask, _) = quote(app, i)?;
    if price < bid {
        Some([
            (Side::Buy, EntryChoice::Limit),
            (Side::Sell, EntryChoice::Stop),
        ])
    } else if price > ask {
        Some([
            (Side::Sell, EntryChoice::Limit),
            (Side::Buy, EntryChoice::Stop),
        ])
    } else {
        None
    }
}

/// Right click: pending orders at that price, and stops for the next order.
pub(super) fn menu(app: &mut FleetApp, i: usize, r: &egui::Response, v: &View) {
    if r.secondary_clicked() {
        let at = r.interact_pointer_pos().filter(|p| v.plot.contains(*p));
        app.charts[i].menu_price = at.and_then(|p| price_at(app, i, v, p.y));
    }
    let Some(price) = app.charts[i].menu_price else {
        return;
    };
    r.context_menu(|ui| {
        let targets = targets(app, i).len();
        let ready = targets > 0 && !app.busy() && app.confirm.is_none();
        ui.strong(price.to_string());
        match choices(app, i, price) {
            Some(list) => {
                for (side, entry) in list {
                    let text = format!("{side:?} {entry:?}, {} lots", app.charts[i].quick.lots);
                    if ui.add_enabled(ready, egui::Button::new(text)).clicked() {
                        order(app, i, side, Some((entry, price)));
                        ui.close_menu();
                    }
                }
                ui.label(target_text(app, i));
            }
            None => {
                ui.label("No pending order here: at the market, or no fresh quote.");
            }
        }
        ui.separator();
        if ui.button("Use as SL of the next order").clicked() {
            app.charts[i].quick.sl = price.to_string();
            ui.close_menu();
        }
        if ui.button("Use as TP of the next order").clicked() {
            app.charts[i].quick.tp = price.to_string();
            ui.close_menu();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_snap_to_the_tick_size() {
        let mut spec = SymbolSpec {
            name: "X".into(),
            digits: 5,
            point: 0.00001,
            volume_min: 0.01,
            volume_max: 1.0,
            volume_step: 0.01,
            tick_value: 1.0,
            tick_size: 0.00001,
            contract_size: 1.0,
        };
        assert_eq!(round_price(1.085_004_9, &spec).to_string(), "1.085");
        assert_eq!(round_price(1.085_006, &spec).to_string(), "1.08501");
        (spec.digits, spec.tick_size) = (2, 0.25);
        assert_eq!(round_price(5000.30, &spec), 5000.25);
        (spec.tick_size, spec.point) = (0.0, 0.01);
        assert_eq!(round_price(5000.304, &spec), 5000.3);
    }
}
