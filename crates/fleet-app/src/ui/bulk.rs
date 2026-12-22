//! T08: bulk actions bar (acts on the dashboard selection, always via confirm).

use eframe::egui;
use fleet_core::fleet::{BulkAction, BulkFilter};
use fleet_core::model::Side;

use crate::actions::ConfirmSource;
use crate::app::FleetApp;

#[derive(Default)]
pub struct BulkUi {
    pub symbol: String,
    pub magic: String,
}

/// Parses the optional filters; empty fields mean "all".
pub fn filter(ui: &BulkUi, side: Option<Side>) -> Result<BulkFilter, String> {
    let symbol = Some(ui.symbol.trim().to_string()).filter(|s| !s.is_empty());
    let magic = match ui.magic.trim() {
        "" => None,
        m => Some(
            m.parse::<u64>()
                .map_err(|_| format!("magic '{m}' is not a whole number"))?,
        ),
    };
    Ok(BulkFilter {
        symbol,
        side,
        magic,
    })
}

pub fn bar(ui: &mut egui::Ui, app: &mut FleetApp) {
    let selected = app.state.selected_keys();
    let mut chosen: Option<(&str, BulkAction, Option<Side>)> = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("Bulk ({} selected):", selected.len()));
        let enabled = !selected.is_empty() && app.inflight.is_none() && app.confirm.is_none();
        ui.add_enabled_ui(enabled, |ui| {
            if ui.button("Close all").clicked() {
                chosen = Some(("Close all positions", BulkAction::ClosePositions, None));
            }
            if ui.button("Close buys").clicked() {
                chosen = Some((
                    "Close buy positions",
                    BulkAction::ClosePositions,
                    Some(Side::Buy),
                ));
            }
            if ui.button("Close sells").clicked() {
                chosen = Some((
                    "Close sell positions",
                    BulkAction::ClosePositions,
                    Some(Side::Sell),
                ));
            }
            if ui.button("Cancel pending").clicked() {
                chosen = Some(("Cancel pending orders", BulkAction::CancelPending, None));
            }
            if ui
                .button("Flatten")
                .on_hover_text("close positions and cancel pending orders")
                .clicked()
            {
                chosen = Some(("Flatten", BulkAction::Flatten, None));
            }
            if ui
                .button("SL to breakeven")
                .on_hover_text("only positions in profit without a protective SL")
                .clicked()
            {
                chosen = Some(("Move SL to breakeven", BulkAction::StopToBreakeven, None));
            }
        });
        ui.separator();
        ui.label("filter symbol");
        ui.add(
            egui::TextEdit::singleline(&mut app.bulk_ui.symbol)
                .desired_width(80.0)
                .hint_text("all"),
        );
        ui.label("magic");
        ui.add(
            egui::TextEdit::singleline(&mut app.bulk_ui.magic)
                .desired_width(60.0)
                .hint_text("all"),
        );
    });
    if let Some((title, action, side)) = chosen {
        match filter(&app.bulk_ui, side) {
            Ok(f) => app.open_confirm(
                format!("{title} on {} account(s)", selected.len()),
                ConfirmSource::Bulk {
                    action,
                    filter: f,
                    keys: selected,
                },
            ),
            Err(e) => app.state.push_log(None, e, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters() {
        let f = filter(&BulkUi::default(), None).unwrap();
        assert_eq!(f, BulkFilter::default());
        let f = filter(
            &BulkUi {
                symbol: " XAUUSD ".into(),
                magic: "7".into(),
            },
            Some(Side::Buy),
        )
        .unwrap();
        assert_eq!(
            (f.symbol.as_deref(), f.magic, f.side),
            (Some("XAUUSD"), Some(7), Some(Side::Buy))
        );
        assert!(filter(
            &BulkUi {
                symbol: String::new(),
                magic: "x".into()
            },
            None
        )
        .is_err());
    }
}
