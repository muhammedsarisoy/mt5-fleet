//! mt5-fleet desktop app.
//!
//! `mt5-fleet --mock` runs with simulated accounts (nothing saved, no MT5 needed).
//! Without `--mock` it manages the real terminals listed in the config.

// No console window next to the app in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod app;
mod background;
mod chart;
mod config;
mod flatten_watch;
mod orders;
mod retcodes;
mod risk_loop;
mod state;
mod ui;

use eframe::egui;
use fleet_bridge::{locate_worker_script, MockBackend, ProcessBackend, ProcessConfig};
use fleet_core::backend::FleetBackend;

use app::{FleetApp, Mode};

fn main() -> eframe::Result<()> {
    let mock = std::env::args().any(|a| a == "--mock");
    let (mode, backend, cfg, cfg_path, banner): (
        Mode,
        Box<dyn FleetBackend>,
        _,
        _,
        Option<String>,
    ) = if mock {
        (
            Mode::Mock,
            Box::new(MockBackend::with_accounts(4, 500)),
            config::AppConfig::default(),
            None,
            None,
        )
    } else {
        let cfg_path = config::default_path();
        let (cfg, mut banner) = match &cfg_path {
            Some(p) => config::load(p),
            None => (
                config::AppConfig::default(),
                Some("APPDATA not set; settings will not be saved".into()),
            ),
        };
        let script = locate_worker_script();
        if script.is_none() {
            banner = Some(
                "worker/mt5_worker.py not found next to mt5-fleet.exe; terminals cannot connect"
                    .into(),
            );
        }
        let pcfg = ProcessConfig::new(script.unwrap_or_else(|| "worker/mt5_worker.py".into()));
        (
            Mode::Live,
            Box::new(ProcessBackend::start(pcfg)),
            cfg,
            cfg_path,
            banner,
        )
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 720.0])
            .with_min_inner_size([900.0, 500.0])
            .with_title("mt5-fleet"),
        ..Default::default()
    };
    eframe::run_native(
        "mt5-fleet",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let app = FleetApp::new(mode, backend, cfg, cfg_path, banner);
            Ok(Box::new(background::Shared::start(app, move || {
                ctx.request_repaint()
            })))
        }),
    )
}
