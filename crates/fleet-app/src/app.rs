//! Top-level egui app: owns the backend, state and config; routes to screens.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use fleet_core::backend::{ConnState, FleetBackend, FleetCommand, FleetEvent};
use fleet_core::model::{AccountKey, TerminalRef};

use crate::actions::Confirm;
use crate::config::{self, AppConfig};
use crate::orders::TicketForm;
use crate::risk_loop::{AccountId, RiskAction, RiskTracker};
use crate::state::FleetState;
use crate::ui;

/// A batch that was sent and is still waiting for results.
#[derive(Debug, Clone)]
pub struct Inflight {
    pub batch_id: u64,
    pub expected: usize,
    pub title: String,
}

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
    pub risk: RiskTracker,
    pub confirm: Option<Confirm>,
    pub next_batch: u64,
    pub inflight: Option<Inflight>,
    /// Batch shown in the results window.
    pub results_batch: Option<(u64, String)>,
    pub show_results: bool,
    pub last_md_request: Option<Instant>,
    pub last_symbols_request: Option<Instant>,
    pub ticket: TicketForm,
    pub show_ticket: bool,
    pub show_risk: bool,
    pub risk_ui: ui::risk::RiskUi,
    pub bulk_ui: ui::bulk::BulkUi,
    pub detail: Option<AccountKey>,
    pub edits: ui::detail::Edits,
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
            risk: RiskTracker::default(),
            confirm: None,
            next_batch: 0,
            inflight: None,
            results_batch: None,
            show_results: false,
            last_md_request: None,
            last_symbols_request: None,
            ticket: TicketForm::default(),
            show_ticket: false,
            show_risk: false,
            risk_ui: Default::default(),
            bulk_ui: Default::default(),
            detail: None,
            edits: Default::default(),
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
        self.cfg.risk_state.remove(key);
        self.risk.forget(&key.to_string());
        if self.detail.as_deref() == Some(key) {
            self.detail = None;
        }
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
                    self.on_event(e, now);
                }
                None => break,
            }
        }
    }

    fn on_event(&mut self, e: FleetEvent, now: Instant) {
        let snapshot_key = match &e {
            FleetEvent::Snapshot { key, .. } => Some(key.clone()),
            _ => None,
        };
        if let FleetEvent::OpResult { batch_id, .. } = &e {
            if let Some(f) = &mut self.inflight {
                if f.batch_id == *batch_id {
                    f.expected = f.expected.saturating_sub(1);
                }
            }
        }
        self.state.apply(e, now);
        if self.inflight.as_ref().is_some_and(|f| f.expected == 0) {
            if let Some(f) = self.inflight.take() {
                self.results_batch = Some((f.batch_id, f.title));
            }
        }
        if let Some(key) = snapshot_key {
            self.run_risk(&key);
        }
    }

    /// T07: risk tracking on every snapshot.
    fn run_risk(&mut self, key: &AccountKey) {
        let Some(snap) = self
            .state
            .accounts
            .get(key)
            .and_then(|a| a.snapshot.clone())
        else {
            return;
        };
        let mut entry = self.cfg.risk_state.get(key).cloned();
        let rules = self.cfg.risk.get(key).cloned();
        // Rules saved while the terminal was offline bind to the first account seen.
        let mut rules_match = true;
        if rules.is_some() && snap.account.login != 0 {
            let id = AccountId::of(&snap.account);
            match self.cfg.risk_owner.get(key) {
                Some(owner) => rules_match = *owner == id,
                None => {
                    self.cfg.risk_owner.insert(key.clone(), id);
                    self.touch_config();
                }
            }
        }
        let actions = self
            .risk
            .on_snapshot(key, &snap, rules.as_ref(), &mut entry, rules_match);
        if let Some(e) = entry {
            self.cfg.risk_state.insert(key.clone(), e);
        }
        for a in actions {
            match a {
                RiskAction::Log {
                    key,
                    message,
                    is_error,
                } => self.state.push_log(Some(&key), message, is_error),
                RiskAction::Flatten { key } => self.auto_flatten(&key),
                RiskAction::StateChanged => self.touch_config(),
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
                    if ui.button("Risk…").clicked() {
                        self.show_risk = !self.show_risk;
                    }
                    if ui.button("Results").clicked() {
                        self.show_results = !self.show_results;
                    }
                    if ui
                        .add(egui::Button::new(RichText::new("New order…").strong()))
                        .clicked()
                    {
                        self.show_ticket = !self.show_ticket;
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
            ui::bulk::bar(ui, self);
            ui.separator();
            ui::dashboard::show(ui, self);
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
        if self.show_ticket {
            ui::ticket::show(ctx, self);
        }
        if self.show_risk {
            ui::risk::show(ctx, self);
        }
        if self.show_results {
            ui::results::show(ctx, self);
        }
        if self.detail.is_some() {
            ui::detail::show(ctx, self);
        }
        self.tick_confirm();
        if self.confirm.is_some() {
            ui::confirm::show(ctx, self);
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::actions::ConfirmSource;
    use crate::risk_loop::AccountId;
    use fleet_core::backend::{ConnStatus, ExecOp};
    use fleet_core::fleet::{BulkAction, BulkFilter};
    use fleet_core::model::{AccountInfo, AccountSnapshot, Position, Side, SymbolSpec, Tick};
    use fleet_core::protocol::Op;
    use fleet_core::risk::{BreachAction, Limit, RiskRules};

    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<FleetCommand>>>);

    impl FleetBackend for Recorder {
        fn send(&self, cmd: FleetCommand) {
            self.0.lock().unwrap().push(cmd);
        }
        fn try_recv(&self) -> Option<FleetEvent> {
            None
        }
    }

    impl Recorder {
        fn batches(&self) -> Vec<Vec<ExecOp>> {
            let cmds = self.0.lock().unwrap();
            cmds.iter()
                .filter_map(|c| match c {
                    FleetCommand::Execute { ops, .. } => Some(ops.clone()),
                    _ => None,
                })
                .collect()
        }
    }

    fn setup() -> (FleetApp, Recorder, AccountKey) {
        let t = TerminalRef::new(r"C:\MT5\A\terminal64.exe", "A", true);
        let key = t.key.clone();
        let cfg = AppConfig {
            terminals: vec![t],
            ..Default::default()
        };
        let rec = Recorder::default();
        let mut app = FleetApp::new(Mode::Live, Box::new(rec.clone()), cfg, None, None);
        let status = ConnStatus {
            state: ConnState::Connected,
            detail: String::new(),
        };
        let k = key.clone();
        app.on_event(FleetEvent::Status { key: k, status }, Instant::now());
        (app, rec, key)
    }

    fn snapshot(app: &mut FleetApp, key: &AccountKey, login: u64, equity: f64, tickets: &[u64]) {
        let snapshot = AccountSnapshot {
            account: AccountInfo {
                login,
                server: "Demo-Server".into(),
                currency: "USD".into(),
                balance: 100_000.0,
                equity,
                trade_allowed: true,
                trade_expert: true,
                ..Default::default()
            },
            positions: tickets
                .iter()
                .map(|t| Position {
                    ticket: *t,
                    symbol: "EURUSD".into(),
                    side: Side::Buy,
                    volume: 1.0,
                    price_open: 1.1,
                    price_current: 1.1,
                    sl: None,
                    tp: None,
                    profit: 0.0,
                    swap: 0.0,
                    magic: 0,
                    comment: String::new(),
                    time: 0,
                })
                .collect(),
            orders: vec![],
            server_time: 1_000,
        };
        let key = key.clone();
        app.on_event(FleetEvent::Snapshot { key, snapshot }, Instant::now());
    }

    fn market_data(app: &mut FleetApp, key: &AccountKey, at: Instant) {
        let symbol = "EURUSD".to_string();
        let spec = SymbolSpec {
            name: symbol.clone(),
            digits: 5,
            point: 0.00001,
            volume_min: 0.01,
            volume_max: 100.0,
            volume_step: 0.01,
            tick_value: 1.0,
            tick_size: 0.00001,
            contract_size: 100_000.0,
        };
        let tick = Tick {
            symbol: symbol.clone(),
            bid: 1.0999,
            ask: 1.1,
            time_msc: 0,
        };
        for e in [
            FleetEvent::Symbols {
                key: key.clone(),
                symbols: vec![symbol],
            },
            FleetEvent::SymbolSpec {
                key: key.clone(),
                spec,
            },
            FleetEvent::Tick {
                key: key.clone(),
                tick,
            },
        ] {
            app.on_event(e, at);
        }
    }

    fn flatten_rules() -> RiskRules {
        RiskRules {
            daily_loss: Some(Limit::Percent(5.0)),
            on_breach: BreachAction::FlattenAndBlock,
            ..RiskRules::new(100_000.0)
        }
    }

    fn open_order(app: &mut FleetApp, key: &AccountKey) {
        app.ticket.sl = "1.0950".into();
        let intent = app.ticket.to_intent(0, 20).unwrap();
        app.open_confirm("t", ConfirmSource::Order(intent, vec![key.clone()]));
    }

    #[test]
    fn order_is_sent_once_and_only_after_confirm() {
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[]);
        market_data(&mut app, &key, Instant::now());
        open_order(&mut app, &key);
        app.tick_confirm();
        assert!(rec.batches().is_empty(), "nothing sent before Send");
        let (risk, without_sl) = app.plan_risk(&app.confirm.as_ref().unwrap().plan);
        assert!((risk["USD"] - 50.0).abs() < 1e-6, "{risk:?}");
        assert_eq!(without_sl, 0);
        app.send_confirmed();
        app.send_confirmed();
        let b = rec.batches();
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].len(), 1);
        assert_eq!(b[0][0].expected_login, 1);
        assert!(matches!(&b[0][0].op, Op::MarketOrder { volume, .. } if *volume == 0.1));
    }

    #[test]
    fn stale_price_blocks_send_until_refreshed() {
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[]);
        market_data(&mut app, &key, Instant::now());
        open_order(&mut app, &key);
        let old = Instant::now() - Duration::from_secs(5);
        market_data(&mut app, &key, old);
        app.send_confirmed();
        assert!(rec.batches().is_empty());
        assert!(app.confirm.as_ref().unwrap().notice.is_some());
        market_data(&mut app, &key, Instant::now());
        app.send_confirmed();
        assert_eq!(rec.batches().len(), 1);
    }

    #[test]
    fn changed_bulk_plan_must_be_reviewed_again() {
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        let source = ConfirmSource::Bulk {
            action: BulkAction::ClosePositions,
            filter: BulkFilter::default(),
            keys: vec![key.clone()],
        };
        app.open_confirm("close", source);
        snapshot(&mut app, &key, 1, 100_000.0, &[7, 8]);
        app.send_confirmed();
        assert!(rec.batches().is_empty(), "position 8 was never shown");
        app.send_confirmed();
        assert_eq!(rec.batches()[0].len(), 2);
    }

    #[test]
    fn breach_flattens_once_without_dialog() {
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        assert_eq!(app.cfg.risk_owner[&key].login, 1);
        snapshot(&mut app, &key, 1, 94_000.0, &[7]);
        snapshot(&mut app, &key, 1, 93_000.0, &[7]);
        let b = rec.batches();
        assert_eq!(b.len(), 1);
        assert!(matches!(b[0][0].op, Op::ClosePosition { ticket: 7, .. }));
        assert!(app.cfg.risk_state[&key].is_latched());
    }

    #[test]
    fn rules_saved_for_another_account_never_close_positions() {
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        let owner = AccountId {
            login: 1,
            server: "Demo-Server".into(),
        };
        app.cfg.risk_owner.insert(key.clone(), owner);
        snapshot(&mut app, &key, 2, 100_000.0, &[7]);
        snapshot(&mut app, &key, 2, 50_000.0, &[7]);
        assert!(rec.batches().is_empty());
        assert!(app
            .state
            .log
            .iter()
            .any(|l| l.message.contains("auto-flatten NOT done")));
    }
}
