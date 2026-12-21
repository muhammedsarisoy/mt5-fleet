//! Top-level egui app: owns the backend, state and config; routes to screens.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use fleet_core::backend::{ConnState, FleetBackend, FleetCommand};
use fleet_core::model::TerminalRef;

use crate::config::{self, AppConfig};
use crate::state::FleetState;
use crate::ui;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Simulated accounts. Config is kept in memory only.
    Mock,
    /// Real terminals through Python workers.
    Live,
}

pub struct FleetApp {
    pub mode: Mode,
    pub backend: Box<dyn FleetBackend>,
    pub state: FleetState,
    pub cfg: AppConfig,
    cfg_path: Option<PathBuf>,
    dirty_since: Option<Instant>,
    pub banner: Option<String>,
    pub show_terminals: bool,
    pub terminals_form: ui::terminals::AddForm,
}

impl FleetApp {
    pub fn new(
        mode: Mode,
        backend: Box<dyn FleetBackend>,
        cfg: AppConfig,
        cfg_path: Option<PathBuf>,
        banner: Option<String>,
    ) -> Self {
        let mut app = Self {
            mode,
            backend,
            state: FleetState::default(),
            cfg,
            cfg_path,
            dirty_since: None,
            banner,
            show_terminals: false,
            terminals_form: Default::default(),
        };
        for t in app.cfg.terminals.clone() {
            app.state.add_terminal(t.clone());
            app.backend.send(FleetCommand::AddTerminal(t));
        }
        app
    }

    /// Mark config changed; it is saved ~1 s later (debounced).
    pub fn touch_config(&mut self) {
        self.dirty_since.get_or_insert_with(Instant::now);
    }

    fn save_if_due(&mut self, force: bool) {
        let due = self
            .dirty_since
            .is_some_and(|t| force || t.elapsed() > Duration::from_secs(1));
        if !due {
            return;
        }
        self.dirty_since = None;
        if self.mode == Mode::Mock {
            return; // never write demo data into the real config
        }
        if let Some(p) = &self.cfg_path {
            if let Err(e) = config::save(p, &self.cfg) {
                self.state
                    .push_log(None, format!("saving config failed: {e}"), true);
            }
        }
    }

    pub fn add_terminal(&mut self, t: TerminalRef) {
        if self.cfg.terminals.iter().any(|x| x.key == t.key) {
            self.state.push_log(
                None,
                format!("{} is already in the fleet", t.exe_path),
                true,
            );
            return;
        }
        self.cfg.terminals.push(t.clone());
        self.state.add_terminal(t.clone());
        self.backend.send(FleetCommand::AddTerminal(t));
        self.touch_config();
    }

    pub fn remove_terminal(&mut self, key: &str) {
        self.cfg.terminals.retain(|t| t.key != key);
        self.state.remove_terminal(&key.to_string());
        self.backend
            .send(FleetCommand::RemoveTerminal(key.to_string()));
        self.touch_config();
    }

    fn drain_events(&mut self) {
        let now = Instant::now();
        // Bounded per frame so a flood cannot freeze the UI.
        for _ in 0..2_000 {
            match self.backend.try_recv() {
                Some(e) => {
                    // Mock accounts appear on their own; register them so they show up.
                    if self.mode == Mode::Mock {
                        if let fleet_core::backend::FleetEvent::Status { key, .. } = &e {
                            if !self.state.accounts.contains_key(key) {
                                let n = self.state.accounts.len() + 1;
                                self.state.add_terminal(TerminalRef {
                                    key: key.clone(),
                                    exe_path: key.clone(),
                                    label: format!("Demo #{n}"),
                                    portable: true,
                                });
                            }
                        }
                    }
                    self.state.apply(e, now);
                }
                None => break,
            }
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("mt5-fleet");
                let (txt, col) = match self.mode {
                    Mode::Mock => ("MOCK · simulated accounts", Color32::from_rgb(230, 150, 20)),
                    Mode::Live => ("LIVE", Color32::from_rgb(200, 50, 50)),
                };
                ui.label(
                    RichText::new(format!(" {txt} "))
                        .strong()
                        .color(Color32::BLACK)
                        .background_color(col),
                );
                ui.separator();
                let total = self.state.accounts.len();
                ui.label(format!(
                    "{} / {} connected · {} selected",
                    self.state.connected_count(),
                    total,
                    self.state.selected_keys().len()
                ));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Terminals…").clicked() {
                        self.show_terminals = !self.show_terminals;
                    }
                    let log_label = if self.cfg.ui.show_log {
                        "Hide log"
                    } else {
                        "Show log"
                    };
                    if ui.button(log_label).clicked() {
                        self.cfg.ui.show_log = !self.cfg.ui.show_log;
                        self.touch_config();
                    }
                });
            });
            if let Some(b) = self.banner.clone() {
                ui.horizontal(|ui| {
                    ui.colored_label(Color32::from_rgb(230, 80, 60), b);
                    if ui.small_button("dismiss").clicked() {
                        self.banner = None;
                    }
                });
            }
        });
    }

    fn central(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.state.accounts.is_empty() {
                ui.vertical_centered(|ui| {
                    ui.add_space(80.0);
                    ui.label("No terminals yet.");
                    if ui.button("Add a terminal…").clicked() {
                        self.show_terminals = true;
                    }
                });
                return;
            }
            ui::accounts::show(ui, &mut self.state);
        });
    }
}

impl eframe::App for FleetApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();
        self.top_bar(ctx);
        if self.cfg.ui.show_log {
            ui::log::show(ctx, &self.state);
        }
        if self.show_terminals {
            ui::terminals::show(ctx, self);
        }
        self.central(ctx);
        self.save_if_due(false);
        ctx.request_repaint_after(Duration::from_millis(200));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_if_due(true);
        self.backend.send(FleetCommand::Shutdown);
    }
}

pub fn state_color(state: ConnState) -> Color32 {
    match state {
        ConnState::Connected => Color32::from_rgb(60, 180, 90),
        ConnState::Starting => Color32::from_rgb(200, 170, 40),
        ConnState::TerminalOffline => Color32::from_rgb(220, 130, 30),
        ConnState::Failed => Color32::from_rgb(220, 60, 60),
        ConnState::Stopped => Color32::GRAY,
    }
}
