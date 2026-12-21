//! mt5-fleet desktop app.
//!
//! Minimal shell: shows one row per account from the backend. The real UI is
//! built in tasks T04-T06 (see docs/tasks). Run with `--mock` (default until
//! the process backend lands) to use simulated accounts.

use std::collections::BTreeMap;

use eframe::egui;
use fleet_bridge::MockBackend;
use fleet_core::backend::{ConnStatus, FleetBackend, FleetEvent};
use fleet_core::model::{AccountKey, AccountSnapshot};

fn main() -> eframe::Result<()> {
    let backend: Box<dyn FleetBackend> = Box::new(MockBackend::with_accounts(4, 500));
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 650.0])
            .with_title("mt5-fleet"),
        ..Default::default()
    };
    eframe::run_native(
        "mt5-fleet",
        options,
        Box::new(|_cc| Ok(Box::new(FleetApp::new(backend)))),
    )
}

struct FleetApp {
    backend: Box<dyn FleetBackend>,
    status: BTreeMap<AccountKey, ConnStatus>,
    snapshots: BTreeMap<AccountKey, AccountSnapshot>,
}

impl FleetApp {
    fn new(backend: Box<dyn FleetBackend>) -> Self {
        Self {
            backend,
            status: BTreeMap::new(),
            snapshots: BTreeMap::new(),
        }
    }

    fn drain_events(&mut self) {
        while let Some(e) = self.backend.try_recv() {
            match e {
                FleetEvent::Status { key, status } => {
                    self.status.insert(key, status);
                }
                FleetEvent::Snapshot { key, snapshot } => {
                    self.snapshots.insert(key, snapshot);
                }
                _ => {}
            }
        }
    }
}

impl eframe::App for FleetApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("mt5-fleet (mock)");
            egui::Grid::new("accounts")
                .striped(true)
                .num_columns(7)
                .show(ui, |ui| {
                    for h in [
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
                    for (key, s) in &self.snapshots {
                        let a = &s.account;
                        ui.label(a.login.to_string());
                        ui.label(&a.server);
                        ui.label(
                            self.status
                                .get(key)
                                .map(|st| format!("{:?}", st.state))
                                .unwrap_or_default(),
                        );
                        ui.label(format!("{:.2}", a.balance));
                        ui.label(format!("{:.2}", a.equity));
                        ui.label(format!("{:+.2}", a.profit));
                        ui.label(s.positions.len().to_string());
                        ui.end_row();
                    }
                });
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
}
