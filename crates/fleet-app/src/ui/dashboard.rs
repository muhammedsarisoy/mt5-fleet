//! T05: fleet dashboard (totals per currency + accounts table).

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use fleet_core::fleet::totals;
use fleet_core::risk::Usage;

use crate::app::{state_color, FleetApp};
use crate::ui::fmt::{age, level_color, money, pnl_color, signed_money, usage_color};

/// Numbers older than this are hidden (shown as "-").
const HIDE_AFTER: Duration = Duration::from_secs(10);

pub fn show(ui: &mut egui::Ui, app: &mut FleetApp) {
    let now = Instant::now();
    totals_strip(ui, app, now);
    ui.add_space(4.0);

    ui.horizontal(|ui| {
        ui.label("Select:");
        if ui.small_button("all").clicked() {
            app.state
                .accounts
                .values_mut()
                .for_each(|a| a.selected = true);
        }
        if ui.small_button("none").clicked() {
            app.state
                .accounts
                .values_mut()
                .for_each(|a| a.selected = false);
        }
        if ui.small_button("connected").clicked() {
            app.state
                .accounts
                .values_mut()
                .for_each(|a| a.selected = a.is_connected() && !a.is_stale(now));
        }
    });

    egui::ScrollArea::both()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Grid::new("dashboard")
                .striped(true)
                .spacing([14.0, 6.0])
                .show(ui, |ui| {
                    for h in [
                        "",
                        "Account",
                        "Login",
                        "Server",
                        "State",
                        "Algo",
                        "Balance",
                        "Equity",
                        "Floating",
                        "Daily loss",
                        "Max DD",
                        "Pos",
                        "Pend",
                        "Updated",
                        "",
                    ] {
                        ui.strong(h);
                    }
                    ui.end_row();

                    let keys: Vec<String> = app.state.accounts.keys().cloned().collect();
                    for key in keys {
                        let report = app.risk.report(&key).cloned();
                        let warn_ratio =
                            app.cfg.risk.get(&key).map(|r| r.warn_ratio).unwrap_or(0.8);
                        let Some(a) = app.state.accounts.get_mut(&key) else {
                            continue;
                        };
                        let snap_age = a.snapshot_age(now);
                        let fresh =
                            snap_age.is_some_and(|d| d <= HIDE_AFTER) && a.snapshot.is_some();
                        let live = fresh && a.is_connected();
                        let dim = move |t: RichText| if live { t } else { t.color(Color32::GRAY) };

                        ui.checkbox(&mut a.selected, "");
                        let label = ui.add(
                            egui::Label::new(dim(RichText::new(&a.terminal.label).strong()))
                                .sense(egui::Sense::click()),
                        );
                        let clicked = label
                            .on_hover_text("click for positions and orders")
                            .clicked();

                        let snap = a.snapshot.as_ref().filter(|_| fresh);
                        match snap {
                            Some(s) => {
                                ui.label(dim(RichText::new(s.account.login.to_string())));
                                ui.label(dim(RichText::new(&s.account.server)));
                            }
                            None => {
                                ui.label("-");
                                ui.label("-");
                            }
                        }
                        ui.colored_label(
                            state_color(a.status.state),
                            format!("{:?}", a.status.state),
                        )
                        .on_hover_text(&a.status.detail);
                        match snap {
                            Some(s) if s.account.trade_expert => {
                                ui.colored_label(crate::ui::fmt::GREEN, "on")
                            }
                            Some(_) => ui.colored_label(crate::ui::fmt::RED, "OFF").on_hover_text(
                                "Enable Algo Trading in this terminal, or orders will be refused",
                            ),
                            None => ui.label("-"),
                        };
                        match snap {
                            Some(s) => {
                                ui.label(dim(RichText::new(money(s.account.balance))));
                                ui.label(dim(RichText::new(money(s.account.equity))));
                                ui.label(
                                    RichText::new(signed_money(s.account.profit))
                                        .color(pnl_color(s.account.profit)),
                                );
                            }
                            None => {
                                for _ in 0..3 {
                                    ui.label("-");
                                }
                            }
                        }
                        risk_bar(ui, report.as_ref().and_then(|r| r.daily), warn_ratio, fresh);
                        risk_bar(
                            ui,
                            report.as_ref().and_then(|r| r.drawdown),
                            warn_ratio,
                            fresh,
                        );
                        match snap {
                            Some(s) => {
                                ui.label(s.positions.len().to_string());
                                ui.label(s.orders.len().to_string());
                            }
                            None => {
                                ui.label("-");
                                ui.label("-");
                            }
                        }
                        ui.label(age(snap_age));
                        match &report {
                            Some(r) if !r.reasons.is_empty() => {
                                ui.colored_label(level_color(r.level), "●")
                                    .on_hover_text(r.reasons.join("\n"));
                            }
                            _ => {
                                ui.label("");
                            }
                        }
                        ui.end_row();
                        if clicked {
                            app.detail = Some(key.clone());
                        }
                    }
                });
        });
}

fn risk_bar(ui: &mut egui::Ui, usage: Option<Usage>, warn_ratio: f64, fresh: bool) {
    match usage {
        Some(u) if fresh => {
            let ratio = u.ratio().clamp(0.0, 1.0) as f32;
            ui.add(
                egui::ProgressBar::new(ratio)
                    .desired_width(90.0)
                    .fill(usage_color(&u, warn_ratio))
                    .text(format!("{:.0}%", u.ratio() * 100.0)),
            )
            .on_hover_text(format!(
                "used {}  of  {}\nremaining {}",
                money(u.used),
                money(u.limit),
                money(u.remaining())
            ));
        }
        Some(_) => {
            ui.label("-");
        }
        None => {
            ui.label(RichText::new("no rule").color(Color32::GRAY))
                .on_hover_text("Set a rule under Risk…");
        }
    }
}

fn totals_strip(ui: &mut egui::Ui, app: &FleetApp, now: Instant) {
    let snaps: Vec<_> = app
        .state
        .accounts
        .values()
        .filter(|a| a.is_connected() && !a.is_stale(now))
        .filter_map(|a| a.snapshot.as_ref())
        .collect();
    let t = totals(snaps);
    if t.is_empty() {
        ui.label(RichText::new("No live accounts.").color(Color32::GRAY));
        return;
    }
    ui.horizontal_wrapped(|ui| {
        for (cur, x) in &t {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(if cur.is_empty() { "?" } else { cur });
                    ui.label(format!("{} accts", x.accounts));
                    ui.label(format!("Balance {}", money(x.balance)));
                    ui.label(format!("Equity {}", money(x.equity)));
                    ui.label(
                        RichText::new(format!("Floating {}", signed_money(x.floating)))
                            .color(pnl_color(x.floating)),
                    );
                    ui.label(format!("{} pos / {} pend", x.positions, x.pending));
                    let net: Vec<String> = x
                        .net_lots
                        .iter()
                        .filter(|(_, v)| v.abs() > 1e-9)
                        .map(|(s, v)| format!("{s} {v:+.2}"))
                        .collect();
                    if !net.is_empty() {
                        ui.label(RichText::new(format!("Net: {}", net.join("  "))).monospace());
                    }
                });
            });
        }
    });
}
