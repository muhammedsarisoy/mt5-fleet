//! T08: per-account risk settings.

use eframe::egui::{self, RichText};
use fleet_core::model::AccountKey;
use fleet_core::risk::{BreachAction, Limit, RiskRules, RiskState};

use crate::app::FleetApp;
use crate::risk_loop::{AccountId, RiskStateEntry};
use crate::ui::fmt::{level_color, money, AMBER};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LimitKind {
    #[default]
    Percent,
    Money,
}

/// Text form for `RiskRules`.
#[derive(Debug, Clone, PartialEq)]
pub struct RiskForm {
    pub initial_balance: String,
    pub daily_on: bool,
    pub daily: String,
    pub daily_kind: LimitKind,
    pub dd_on: bool,
    pub dd: String,
    pub dd_kind: LimitKind,
    pub trailing: bool,
    pub per_trade_on: bool,
    pub per_trade: String,
    pub require_sl: bool,
    pub warn_ratio: String,
    pub action: BreachAction,
    pub flatten_ack: bool,
}

impl Default for RiskForm {
    fn default() -> Self {
        Self {
            initial_balance: "100000".into(),
            daily_on: true,
            daily: "5".into(),
            daily_kind: LimitKind::Percent,
            dd_on: true,
            dd: "10".into(),
            dd_kind: LimitKind::Percent,
            trailing: false,
            per_trade_on: false,
            per_trade: "1".into(),
            require_sl: false,
            warn_ratio: "0.8".into(),
            action: BreachAction::BlockNewOrders,
            flatten_ack: false,
        }
    }
}

fn pos(name: &str, s: &str) -> Result<f64, String> {
    match s.trim().replace(',', ".").parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 => Ok(v),
        _ => Err(format!("{name} must be a number > 0")),
    }
}

fn limit(name: &str, s: &str, kind: LimitKind) -> Result<Limit, String> {
    let v = pos(name, s)?;
    match kind {
        LimitKind::Percent if v > 100.0 => Err(format!("{name} cannot exceed 100%")),
        LimitKind::Percent => Ok(Limit::Percent(v)),
        LimitKind::Money => Ok(Limit::Money(v)),
    }
}

impl RiskForm {
    pub fn to_rules(&self) -> Result<RiskRules, String> {
        let warn_ratio = pos("warn ratio", &self.warn_ratio)?;
        if warn_ratio >= 1.0 {
            return Err("warn ratio must be below 1 (e.g. 0.8)".into());
        }
        if self.action == BreachAction::FlattenAndBlock && !self.flatten_ack {
            return Err("tick the confirmation box to enable automatic flatten".into());
        }
        let per_trade = if self.per_trade_on {
            Some(pos("max risk per trade", &self.per_trade)?)
        } else {
            None
        };
        if per_trade.is_some_and(|p| p > 100.0) {
            return Err("max risk per trade cannot exceed 100%".into());
        }
        Ok(RiskRules {
            initial_balance: pos("initial balance", &self.initial_balance)?,
            daily_loss: if self.daily_on {
                Some(limit("daily loss", &self.daily, self.daily_kind)?)
            } else {
                None
            },
            max_drawdown: if self.dd_on {
                Some(limit("max drawdown", &self.dd, self.dd_kind)?)
            } else {
                None
            },
            trailing_drawdown: self.trailing,
            max_risk_per_trade_pct: per_trade,
            require_stop_loss: self.require_sl,
            warn_ratio,
            on_breach: self.action,
        })
    }

    pub fn from_rules(r: &RiskRules) -> Self {
        let split = |l: Option<Limit>, default: &str| match l {
            Some(Limit::Percent(v)) => (true, v.to_string(), LimitKind::Percent),
            Some(Limit::Money(v)) => (true, v.to_string(), LimitKind::Money),
            None => (false, default.to_string(), LimitKind::Percent),
        };
        let (daily_on, daily, daily_kind) = split(r.daily_loss, "5");
        let (dd_on, dd, dd_kind) = split(r.max_drawdown, "10");
        Self {
            initial_balance: r.initial_balance.to_string(),
            daily_on,
            daily,
            daily_kind,
            dd_on,
            dd,
            dd_kind,
            trailing: r.trailing_drawdown,
            per_trade_on: r.max_risk_per_trade_pct.is_some(),
            per_trade: r.max_risk_per_trade_pct.unwrap_or(1.0).to_string(),
            require_sl: r.require_stop_loss,
            warn_ratio: r.warn_ratio.to_string(),
            action: r.on_breach,
            // Asked again for every save: it covers the accounts being saved now.
            flatten_ack: false,
        }
    }
}

#[derive(Default)]
pub struct RiskUi {
    pub account: Option<AccountKey>,
    pub form: RiskForm,
    pub error: Option<String>,
    pub confirm_reset: bool,
    /// Accounts the flatten acknowledgment and the reset question refer to.
    ack_scope: Vec<(AccountKey, Option<AccountId>)>,
}

pub fn show(ctx: &egui::Context, app: &mut FleetApp) {
    let mut open = app.show_risk;
    egui::Window::new("Risk rules").open(&mut open).default_width(480.0).show(ctx, |ui| {
        let keys: Vec<AccountKey> = app.state.accounts.keys().cloned().collect();
        if app.risk_ui.account.as_ref().is_none_or(|k| !keys.contains(k)) {
            app.risk_ui.account = keys.first().cloned();
            load_form(app);
        }
        let Some(key) = app.risk_ui.account.clone() else {
            ui.label("Add a terminal first.");
            return;
        };
        let before = key.clone();
        egui::ComboBox::from_label("Account").selected_text(app.state.label(&key)).show_ui(ui, |ui| {
            for k in &keys {
                ui.selectable_value(&mut app.risk_ui.account, Some(k.clone()), app.state.label(k));
            }
        });
        if app.risk_ui.account.as_ref() != Some(&before) {
            load_form(app);
        }
        let key = app.risk_ui.account.clone().unwrap_or(before);

        // The acknowledgment is void once the accounts it would apply to change.
        let scope: Vec<_> = std::iter::once(key.clone())
            .chain(app.state.selected_keys())
            .map(|k| {
                let id = app.account_id(&k);
                (k, id)
            })
            .collect();
        if scope != app.risk_ui.ack_scope {
            app.risk_ui.ack_scope = scope;
            app.risk_ui.form.flatten_ack = false;
            app.risk_ui.confirm_reset = false;
        }

        if let Some(r) = app.risk.report(&key) {
            ui.horizontal(|ui| {
                ui.colored_label(level_color(r.level), format!("{:?}", r.level));
                ui.label(r.reasons.join("; "));
            });
        }
        ui.horizontal(|ui| {
            if ui.button("Generic 2-step prop (5% daily / 10% max)").clicked() {
                let ib = app.risk_ui.form.initial_balance.clone();
                app.risk_ui.form = RiskForm { initial_balance: ib, ..Default::default() };
            }
            if ui.button("None").clicked() {
                app.risk_ui.form.daily_on = false;
                app.risk_ui.form.dd_on = false;
                app.risk_ui.form.per_trade_on = false;
                app.risk_ui.form.require_sl = false;
            }
        });
        ui.separator();
        let f = &mut app.risk_ui.form;
        egui::Grid::new("risk_form").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.label("Initial account size");
            ui.text_edit_singleline(&mut f.initial_balance);
            ui.end_row();
            limit_row(ui, "Daily loss", &mut f.daily_on, &mut f.daily, &mut f.daily_kind);
            limit_row(ui, "Max drawdown", &mut f.dd_on, &mut f.dd, &mut f.dd_kind);
            ui.label("");
            ui.checkbox(&mut f.trailing, "trailing (from peak equity)");
            ui.end_row();
            ui.label("Max risk per trade");
            ui.horizontal(|ui| {
                ui.checkbox(&mut f.per_trade_on, "");
                ui.add_enabled(f.per_trade_on, egui::TextEdit::singleline(&mut f.per_trade).desired_width(60.0));
                ui.label("% of equity");
            });
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut f.require_sl, "require a stop loss on every order");
            ui.end_row();
            ui.label("Warn at");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut f.warn_ratio).desired_width(50.0));
                ui.label("of a limit");
            });
            ui.end_row();
            ui.label("When breached");
            ui.vertical(|ui| {
                ui.radio_value(&mut f.action, BreachAction::Warn, "warn only");
                ui.radio_value(&mut f.action, BreachAction::BlockNewOrders, "block new orders from mt5-fleet");
                ui.radio_value(&mut f.action, BreachAction::FlattenAndBlock, "close everything automatically, then block");
            });
            ui.end_row();
        });
        if f.action == BreachAction::FlattenAndBlock {
            ui.checkbox(&mut f.flatten_ack, RichText::new("I understand mt5-fleet will close all positions automatically, without asking, on every account I save this to.").color(AMBER));
        }
        ui.horizontal(|ui| {
            if ui.button("Save for this account").clicked() {
                save(app, std::slice::from_ref(&key));
            }
            let sel = app.state.selected_keys();
            if ui.add_enabled(!sel.is_empty(), egui::Button::new(format!("Apply to {} selected", sel.len()))).clicked() {
                save(app, &sel);
            }
            if ui.button("Remove rules").clicked() {
                app.cfg.risk.remove(&key);
                app.cfg.risk_owner.remove(&key);
                app.touch_config();
                app.state.push_log(Some(&key), "risk rules removed", false);
            }
        });
        if let Some(e) = &app.risk_ui.error {
            ui.colored_label(crate::ui::fmt::RED, e);
        }
        ui.separator();
        let id = app.account_id(&key);
        let entry = id.as_ref().and_then(|i| app.cfg.risk_state.get(&i.state_key(&key))).cloned();
        if let (Some(id), Some(e)) = (id, entry) {
            if app.cfg.risk.get(&key).is_some_and(|r| r.on_breach == BreachAction::FlattenAndBlock) {
                if app.cfg.risk_owner.get(&key) != Some(&id) {
                    ui.colored_label(AMBER, "Auto-flatten is OFF: these rules were not saved for the account logged in now. Review and save them again.");
                } else if e.is_latched() {
                    ui.colored_label(AMBER, "Auto-flatten already ran today and will not run again until the next server day.");
                } else if e.breached {
                    ui.colored_label(AMBER, "Already in breach: auto-flatten waits until the account recovers. Use Bulk > Flatten to close now.");
                } else {
                    ui.colored_label(crate::ui::fmt::GREEN, "Auto-flatten is armed.");
                }
            }
            let latched = e.is_latched();
            ui.label(format!("Day anchor {}   Peak equity {}", money(e.state.day_anchor), money(e.state.peak_equity)));
            ui.horizontal(|ui| {
                if !app.risk_ui.confirm_reset {
                    if ui.button("Reset anchor to now…").clicked() {
                        app.risk_ui.confirm_reset = true;
                    }
                } else {
                    ui.colored_label(AMBER, "Reset the daily anchor and peak to the current equity?");
                    if ui.button("Yes, reset").clicked() {
                        reset_anchor(app, &key, e);
                        app.risk_ui.confirm_reset = false;
                    }
                    if ui.button("No").clicked() {
                        app.risk_ui.confirm_reset = false;
                    }
                }
                if latched && ui.button("Re-arm auto-flatten").on_hover_text("fires again only after the account has recovered and breaches again").clicked() {
                    if let Some(e) = app.cfg.risk_state.get_mut(&id.state_key(&key)) {
                        e.flattened_day = None;
                    }
                    app.touch_config();
                    app.state.push_log(Some(&key), "auto-flatten re-armed", false);
                }
            });
        }
    });
    app.show_risk = open;
}

fn limit_row(
    ui: &mut egui::Ui,
    name: &str,
    on: &mut bool,
    value: &mut String,
    kind: &mut LimitKind,
) {
    ui.label(name);
    ui.horizontal(|ui| {
        ui.checkbox(on, "");
        ui.add_enabled(*on, egui::TextEdit::singleline(value).desired_width(70.0));
        ui.add_enabled_ui(*on, |ui| {
            ui.selectable_value(kind, LimitKind::Percent, "%");
            ui.selectable_value(kind, LimitKind::Money, "money");
        });
    });
    ui.end_row();
}

fn load_form(app: &mut FleetApp) {
    let rules = app
        .risk_ui
        .account
        .as_ref()
        .and_then(|k| app.cfg.risk.get(k))
        .cloned();
    app.risk_ui.form = rules.map(|r| RiskForm::from_rules(&r)).unwrap_or_default();
    app.risk_ui.error = None;
    app.risk_ui.confirm_reset = false;
}

fn save(app: &mut FleetApp, keys: &[AccountKey]) {
    match app.risk_ui.form.to_rules() {
        Ok(r) => {
            let now = std::time::Instant::now();
            // Automatic closing may only be armed for an account we can see right now.
            if r.on_breach == BreachAction::FlattenAndBlock {
                let offline: Vec<String> = keys
                    .iter()
                    .filter(|k| !app.state.accounts.get(*k).is_some_and(|a| a.is_live(now)))
                    .map(|k| app.state.label(k))
                    .collect();
                if !offline.is_empty() {
                    app.risk_ui.error = Some(format!(
                        "automatic flatten needs a connected account; not connected: {}",
                        offline.join(", ")
                    ));
                    return;
                }
            }
            for k in keys {
                app.cfg.risk.insert(k.clone(), r.clone());
                match app.account_id(k) {
                    Some(id) => app.cfg.risk_owner.insert(k.clone(), id),
                    None => app.cfg.risk_owner.remove(k),
                };
                app.state.push_log(
                    Some(k),
                    format!("risk rules saved (on breach: {:?})", r.on_breach),
                    false,
                );
                app.refresh_risk(k);
            }
            app.risk_ui.form.flatten_ack = false;
            app.risk_ui.error = None;
            app.touch_config();
        }
        Err(e) => app.risk_ui.error = Some(e),
    }
}

fn reset_anchor(app: &mut FleetApp, key: &AccountKey, e: RiskStateEntry) {
    let Some(state_key) = app.account_id(key).map(|i| i.state_key(key)) else {
        return;
    };
    if let Some(s) = app
        .state
        .accounts
        .get(key)
        .filter(|a| a.is_live(std::time::Instant::now()))
        .and_then(|a| a.snapshot.as_ref())
    {
        let mut state = RiskState::start(&s.account, s.server_time);
        // The day never steps back, or the flatten latch would be lost.
        state.day = state.day.max(e.state.day);
        app.cfg
            .risk_state
            .insert(state_key, RiskStateEntry { state, ..e });
        app.touch_config();
        app.state
            .push_log(Some(key), "risk anchor reset to current equity", false);
        app.refresh_risk(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_form_is_generic_prop() {
        let r = RiskForm::default().to_rules().unwrap();
        assert_eq!(r.daily_loss, Some(Limit::Percent(5.0)));
        assert_eq!(r.max_drawdown, Some(Limit::Percent(10.0)));
        assert_eq!(r.on_breach, BreachAction::BlockNewOrders);
    }

    #[test]
    fn validation() {
        let bad = |f: RiskForm| f.to_rules().is_err();
        assert!(bad(RiskForm {
            initial_balance: "0".into(),
            ..Default::default()
        }));
        assert!(bad(RiskForm {
            daily: "150".into(),
            ..Default::default()
        }));
        assert!(bad(RiskForm {
            dd: "-5".into(),
            ..Default::default()
        }));
        assert!(bad(RiskForm {
            warn_ratio: "1.2".into(),
            ..Default::default()
        }));
        assert!(bad(RiskForm {
            per_trade_on: true,
            per_trade: "abc".into(),
            ..Default::default()
        }));
        assert!(
            bad(RiskForm {
                action: BreachAction::FlattenAndBlock,
                ..Default::default()
            }),
            "flatten needs explicit ack"
        );
        assert!(RiskForm {
            action: BreachAction::FlattenAndBlock,
            flatten_ack: true,
            ..Default::default()
        }
        .to_rules()
        .is_ok());
        let money = RiskForm {
            daily_kind: LimitKind::Money,
            daily: "2500".into(),
            ..Default::default()
        }
        .to_rules()
        .unwrap();
        assert_eq!(money.daily_loss, Some(Limit::Money(2500.0)));
    }

    #[test]
    fn round_trip_form() {
        let r = RiskForm {
            trailing: true,
            per_trade_on: true,
            per_trade: "0.5".into(),
            ..Default::default()
        }
        .to_rules()
        .unwrap();
        assert_eq!(RiskForm::from_rules(&r).to_rules().unwrap(), r);
    }
}
