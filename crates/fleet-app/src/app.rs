//! Top-level egui app: owns the backend, state and config; routes to screens.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use fleet_core::backend::{ConnState, FleetBackend, FleetCommand, FleetEvent};
use fleet_core::model::{AccountKey, TerminalRef};

use crate::actions::Confirm;
use crate::config::{self, AppConfig};
use crate::flatten_watch::{FlattenWatch, OpId};
use crate::orders::TicketForm;
use crate::risk_loop::{AccountId, RiskAction, RiskTracker};
use crate::state::FleetState;
use crate::ui;

/// A batch that was sent. `waiting` counts the results still to come.
#[derive(Debug, Clone)]
pub struct Batch {
    pub id: u64,
    pub waiting: usize,
    pub title: String,
}

/// Finished batches kept for the results window.
const FINISHED_BATCHES: usize = 5;
/// Delay before a failed config save is tried again.
const SAVE_RETRY: Duration = Duration::from_secs(30);
/// A longer pause between two reads of the event queue counts as a stall.
const STALL: Duration = Duration::from_secs(1);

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
    /// Automatic flattens, until everything they had to close is gone.
    pub flattens: Vec<FlattenWatch>,
    /// Ops that had their one flatten retry in this session.
    pub flatten_retried: Vec<OpId>,
    /// Best known server time minus uptime, per account (`AccountId::state_key`).
    pub clock_offsets: BTreeMap<String, i64>,
    pub started: Instant,
    last_drain: Option<Instant>,
    /// End of the last drain that came late: what it read may be old.
    pub caught_up_at: Option<Instant>,
    pub confirm: Option<Confirm>,
    pub next_batch: u64,
    /// Running batches and the last finished ones, oldest first.
    pub batches: Vec<Batch>,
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
            flattens: Vec::new(),
            flatten_retried: Vec::new(),
            clock_offsets: BTreeMap::new(),
            started: Instant::now(),
            last_drain: None,
            caught_up_at: None,
            confirm: None,
            next_batch: 0,
            batches: Vec::new(),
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

    /// Any batch still waiting for results? Manual sends are blocked meanwhile.
    pub fn busy(&self) -> bool {
        self.batches.iter().any(|b| b.waiting > 0)
    }

    pub fn add_batch(&mut self, batch: Batch) {
        self.batches.push(batch);
        let mut finished = self.batches.iter().filter(|b| b.waiting == 0).count();
        self.batches.retain(|b| {
            let drop = b.waiting == 0 && finished > FINISHED_BATCHES;
            finished -= usize::from(drop);
            !drop
        });
    }

    /// Identity of the account last seen on a terminal.
    pub fn account_id(&self, key: &AccountKey) -> Option<AccountId> {
        let s = self.state.accounts.get(key)?.snapshot.as_ref()?;
        (s.account.login != 0).then(|| AccountId::of(&s.account))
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
                self.dirty_since = Some(Instant::now() + SAVE_RETRY);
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
        self.risk.forget(&key.to_string());
        self.flattens.retain(|w| w.key != key);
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
        let stalled = self.last_drain.is_some_and(|t| now - t > STALL);
        let mut emptied = false;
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
                None => {
                    emptied = true;
                    break;
                }
            }
        }
        let end = Instant::now();
        if stalled || !emptied {
            self.caught_up_at = Some(end);
        }
        self.last_drain = Some(end);
        if emptied {
            self.follow_flattens(end);
        }
    }

    fn on_event(&mut self, e: FleetEvent, now: Instant) {
        let snapshot_key = match &e {
            FleetEvent::Snapshot { key, .. } => Some(key.clone()),
            _ => None,
        };
        if let FleetEvent::OpResult {
            batch_id,
            index,
            result,
            ..
        } = &e
        {
            self.flatten_result(*batch_id, *index, result, now);
            if let Some(b) = self.batches.iter_mut().find(|b| b.id == *batch_id) {
                b.waiting = b.waiting.saturating_sub(1);
            }
        }
        self.state.apply(e, now);
        if let Some(key) = snapshot_key {
            self.run_risk(&key);
            self.observe_flatten(&key);
        }
    }

    /// Re-evaluates right after the rules or the anchor changed, so no order can be
    /// checked against an old report. Without live data the report is dropped, which
    /// blocks new orders until the next snapshot.
    pub fn refresh_risk(&mut self, key: &AccountKey) {
        let now = Instant::now();
        if self.state.accounts.get(key).is_some_and(|a| a.is_live(now)) {
            self.run_risk(key);
        } else {
            self.risk.forget(key);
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
        let id = AccountId::of(&snap.account);
        let mut entry = self.cfg.risk_state.get(&id.state_key(key)).cloned();
        let rules = self.cfg.risk.get(key).cloned();
        // Rules without a known owner never close positions.
        let rules_match = self.cfg.risk_owner.get(key) == Some(&id);
        let actions = self
            .risk
            .on_snapshot(key, &snap, rules.as_ref(), &mut entry, rules_match);
        if let Some(e) = entry {
            self.cfg.risk_state.insert(id.state_key(key), e);
        }
        for a in actions {
            match a {
                RiskAction::Log {
                    key,
                    message,
                    is_error,
                } => self.state.push_log(Some(&key), message, is_error),
                RiskAction::Flatten { key } => {
                    // The latch must be on disk before anything is sent, so a crash
                    // cannot repeat the flatten. A failed save is logged, but does not
                    // stop the protective close.
                    self.touch_config();
                    self.save_if_due(true);
                    self.auto_flatten(&key);
                }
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
            let now = Instant::now();
            let mut dismissed = None;
            for (n, w) in self.flattens.iter().enumerate() {
                let Some(text) = w.alert(now) else { continue };
                egui::Frame::new()
                    .fill(Color32::from_rgb(170, 20, 20))
                    .inner_margin(6)
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let text = format!("{}: {text}", self.state.label(&w.key));
                            ui.label(RichText::new(text).strong().color(Color32::WHITE));
                            if ui
                                .button("Dismiss")
                                .on_hover_text("Hides this message and cancels its retry")
                                .clicked()
                            {
                                dismissed = Some(n);
                            }
                        });
                    });
            }
            if let Some(n) = dismissed {
                self.flattens[n].dismiss(now);
            }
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
#[path = "live_test.rs"]
mod live_test;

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

    fn owner(login: u64) -> AccountId {
        AccountId {
            login,
            server: "Demo-Server".into(),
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
        assert!(
            matches!(rec.batches()[0][0].op, Op::ClosePosition { volume: Some(v), .. } if v == 1.0),
            "manual closes carry the confirmed volume"
        );
    }

    #[test]
    fn latch_is_on_disk_before_the_flatten_is_sent() {
        let (mut app, rec, key) = setup();
        let path = std::env::temp_dir()
            .join(format!("mt5fleet-latch-{}", std::process::id()))
            .join("config.json");
        app.cfg_path = Some(path.clone());
        app.cfg.risk.insert(key.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key.clone(), owner(1));
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        snapshot(&mut app, &key, 1, 94_000.0, &[7]);
        assert_eq!(rec.batches().len(), 1);
        let (saved, warn) = config::load(&path);
        let _ = std::fs::remove_file(&path);
        assert!(warn.is_none());
        assert!(saved.risk_state[&owner(1).state_key(&key)].is_latched());
    }

    /// Two positions, breach with Algo Trading off, one result per flatten op.
    fn failed_flatten(codes: [u32; 2]) -> (FleetApp, Recorder, AccountKey, Instant) {
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key.clone(), owner(1));
        snapshot(&mut app, &key, 1, 100_000.0, &[7, 8]);
        snapshot(&mut app, &key, 1, 94_000.0, &[7, 8]);
        assert_eq!(rec.batches().len(), 1);
        let t = Instant::now();
        flatten_results(&mut app, &key, 1, &codes, t);
        set_algo(&mut app, &key, false);
        app.observe_flatten(&key);
        (app, rec, key, t)
    }

    fn flatten_results(
        app: &mut FleetApp,
        key: &AccountKey,
        batch: u64,
        codes: &[u32],
        t: Instant,
    ) {
        for (index, retcode) in codes.iter().enumerate() {
            let result = Ok(fleet_core::model::TradeResult {
                retcode: *retcode,
                order: 0,
                deal: 0,
                volume: 0.0,
                price: 0.0,
                comment: String::new(),
            });
            let (batch_id, key) = (batch, key.clone());
            let e = FleetEvent::OpResult {
                batch_id,
                index,
                key,
                result,
            };
            app.on_event(e, t);
        }
    }

    fn pending(ticket: u64) -> fleet_core::model::PendingOrder {
        fleet_core::model::PendingOrder {
            ticket,
            symbol: "EURUSD".into(),
            kind: fleet_core::model::PendingKind::BuyLimit,
            volume: 1.0,
            price: 1.0,
            sl: None,
            tp: None,
            magic: 0,
            comment: String::new(),
            time_setup: 0,
        }
    }

    /// A snapshot received at `at`, then the follow-up an idle event queue triggers.
    fn follow(app: &mut FleetApp, key: &AccountKey, equity: f64, tickets: &[u64], at: Instant) {
        snapshot(app, key, 1, equity, tickets);
        app.state.accounts.get_mut(key).unwrap().snapshot_at = Some(at);
        app.follow_flattens(at);
    }

    fn alert(app: &FleetApp, at: Instant) -> String {
        let all: Vec<String> = app.flattens.iter().filter_map(|w| w.alert(at)).collect();
        all.join("\n")
    }

    fn set_algo(app: &mut FleetApp, key: &AccountKey, on: bool) {
        let a = app.state.accounts.get_mut(key).unwrap();
        a.snapshot.as_mut().unwrap().account.trade_expert = on;
    }

    const S2: Duration = Duration::from_secs(2);

    #[test]
    fn flatten_refused_by_algo_trading_is_retried_exactly_once() {
        let (mut app, rec, key, t) = failed_flatten([10027, 10009]);
        assert!(alert(&app, t).contains("will be tried once more"));
        app.follow_flattens(t + S2);
        assert_eq!(rec.batches().len(), 1, "Algo Trading still off");
        follow(&mut app, &key, 94_000.0, &[7], t);
        assert_eq!(rec.batches().len(), 1, "too soon after the failure");
        follow(&mut app, &key, 94_000.0, &[7], t + S2);
        app.follow_flattens(t + S2);
        let b = rec.batches();
        assert_eq!(b.len(), 2);
        assert_eq!(b[1].len(), 1, "only the refused op");
        assert!(matches!(b[1][0].op, Op::ClosePosition { ticket: 7, .. }));
        assert!(alert(&app, t + S2).contains("trying once more now"));
        flatten_results(&mut app, &key, 2, &[10027], t + S2);
        set_algo(&mut app, &key, false);
        app.observe_flatten(&key);
        follow(&mut app, &key, 94_000.0, &[7], t + S2 * 30);
        assert_eq!(rec.batches().len(), 2, "one retry only");
        assert!(alert(&app, t + S2 * 30).contains("not tried again"));
        follow(&mut app, &key, 94_000.0, &[], t + S2 * 31);
        assert_eq!(app.flattens.len(), 1, "one empty snapshot is not enough");
        follow(&mut app, &key, 94_000.0, &[], t + S2 * 32);
        assert!(app.flattens.is_empty(), "closed by hand clears the alert");
    }

    #[test]
    fn queued_snapshots_never_trigger_the_retry() {
        let (mut app, rec, key, _) = failed_flatten([10027, 10027]);
        let old = Instant::now() - S2;
        app.flattens.clear();
        app.cfg.risk_state.clear();
        snapshot(&mut app, &key, 1, 100_000.0, &[7, 8]);
        snapshot(&mut app, &key, 1, 94_000.0, &[7, 8]);
        flatten_results(&mut app, &key, 2, &[10027, 10027], old);
        set_algo(&mut app, &key, false);
        app.observe_flatten(&key);
        // Backlog after a stall: on and breached, then recovered.
        snapshot(&mut app, &key, 1, 94_000.0, &[7, 8]);
        assert_eq!(
            rec.batches().len(),
            2,
            "nothing is sent while events are queued"
        );
        snapshot(&mut app, &key, 1, 99_000.0, &[7, 8]);
        app.drain_events();
        assert_eq!(rec.batches().len(), 2, "recovered: no retry");
        snapshot(&mut app, &key, 1, 94_000.0, &[7, 8]);
        app.drain_events();
        assert_eq!(rec.batches().len(), 3, "an empty queue allows it");
    }

    #[test]
    fn retry_needs_algo_trading_seen_off() {
        // 10027 with Algo Trading on: the Python API is disabled. Do not waste the retry.
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key.clone(), owner(1));
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        snapshot(&mut app, &key, 1, 94_000.0, &[7]);
        let t = Instant::now();
        flatten_results(&mut app, &key, 1, &[10027], t);
        follow(&mut app, &key, 94_000.0, &[7], t + S2);
        assert_eq!(rec.batches().len(), 1);
        assert!(alert(&app, t + S2).contains("Python API"));
        set_algo(&mut app, &key, false);
        app.observe_flatten(&key);
        follow(&mut app, &key, 94_000.0, &[7], t + S2 * 2);
        assert_eq!(rec.batches().len(), 2);
    }

    #[test]
    fn two_terminals_on_one_account_retry_a_ticket_once() {
        let (mut app, rec, key, t) = failed_flatten([10027, 10027]);
        let twin = TerminalRef::new(r"C:\MT5\B\terminal64.exe", "B", true);
        let key2 = twin.key.clone();
        app.add_terminal(twin);
        let status = ConnStatus {
            state: ConnState::Connected,
            detail: String::new(),
        };
        let k = key2.clone();
        app.on_event(FleetEvent::Status { key: k, status }, Instant::now());
        app.cfg.risk.insert(key2.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key2.clone(), owner(1));
        snapshot(&mut app, &key2, 1, 100_000.0, &[7, 8]);
        snapshot(&mut app, &key2, 1, 94_000.0, &[7, 8]);
        flatten_results(&mut app, &key2, 2, &[10027, 10027], t);
        set_algo(&mut app, &key2, false);
        app.observe_flatten(&key2);
        for k in [&key, &key2] {
            snapshot(&mut app, k, 1, 94_000.0, &[7, 8]);
            app.state.accounts.get_mut(k).unwrap().snapshot_at = Some(t + S2);
        }
        app.follow_flattens(t + S2);
        app.follow_flattens(t + S2);
        assert_eq!(rec.batches().len(), 3, "two flattens, one retry");
    }

    #[test]
    fn other_flatten_failures_only_alert() {
        // 10031 no connection, 10012 timeout: the order may have reached the server.
        let (mut app, rec, key, t) = failed_flatten([10031, 10012]);
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2);
        assert_eq!(rec.batches().len(), 1);
        assert_eq!(alert(&app, t).matches("not tried again").count(), 2);
        // The red bar is really on screen.
        let ctx = egui::Context::default();
        let mut texts = String::new();
        for _ in 0..2 {
            let out = ctx.run(egui::RawInput::default(), |ctx| app.top_bar(ctx));
            for s in out.shapes {
                if let egui::Shape::Text(t) = s.shape {
                    texts.push_str(t.galley.text());
                }
            }
        }
        assert!(texts.contains("AUTO-FLATTEN INCOMPLETE") && texts.contains("Dismiss"));
    }

    #[test]
    fn retry_waits_while_the_twin_may_still_close_the_ticket() {
        let (mut app, rec, key, t) = failed_flatten([10027, 10027]);
        // A second terminal on the same account: its requests were accepted or unknown.
        let mut twin = app.flattens[0].clone();
        twin.key = "twin".into();
        app.flattens.insert(0, twin);
        flatten_results(&mut app, &key, 1, &[10008, 10012], t);
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2);
        assert_eq!(rec.batches().len(), 1);
        app.flattens.remove(0);
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2);
        assert_eq!(rec.batches().len(), 2);
    }

    #[test]
    fn dismiss_keeps_later_failures_visible() {
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key.clone(), owner(1));
        snapshot(&mut app, &key, 1, 100_000.0, &[7, 8]);
        snapshot(&mut app, &key, 1, 94_000.0, &[7, 8]);
        let t = Instant::now();
        flatten_results(&mut app, &key, 1, &[10027], t);
        assert!(alert(&app, t).contains("on account 1 @ Demo-Server"));
        app.flattens[0].dismiss(t);
        assert_eq!(alert(&app, t), "");
        let result = Err(fleet_core::protocol::WorkerError {
            code: fleet_core::protocol::ErrorCode::Internal,
            message: "state unknown".into(),
        });
        app.flatten_result(1, 1, &result, t);
        let text = alert(&app, t);
        assert!(text.contains("#8") && !text.contains("#7"), "{text}");
        set_algo(&mut app, &key, false);
        app.observe_flatten(&key);
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2);
        assert_eq!(rec.batches().len(), 1, "dismiss cancelled the retry");
    }

    #[test]
    fn partly_filled_order_and_its_position_share_a_ticket() {
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key.clone(), owner(1));
        snapshot(&mut app, &key, 1, 100_000.0, &[9]);
        let mut both = app.state.accounts[&key].snapshot.clone().unwrap();
        both.account.equity = 94_000.0;
        both.orders.push(pending(9));
        let mut send = |app: &mut FleetApp, algo: bool| {
            both.account.trade_expert = algo;
            let (key, snapshot) = (key.clone(), both.clone());
            app.on_event(FleetEvent::Snapshot { key, snapshot }, Instant::now());
        };
        send(&mut app, false);
        flatten_results(&mut app, &key, 1, &[10027, 10027], Instant::now() - S2);
        send(&mut app, true);
        app.follow_flattens(Instant::now());
        assert_eq!(rec.batches().len(), 2);
        assert_eq!(rec.batches()[1].len(), 2, "the close and the cancel");
    }

    #[test]
    fn snapshots_read_after_a_stall_do_not_count() {
        let (mut app, rec, key, t) = failed_flatten([10027, 10027]);
        app.caught_up_at = Some(t + S2 * 2);
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2);
        assert_eq!(rec.batches().len(), 1);
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2 * 3);
        assert_eq!(rec.batches().len(), 2);
    }

    #[test]
    fn stale_server_clock_does_not_hide_midnight() {
        let (mut app, rec, key, t) = failed_flatten([10027, 10027]);
        // A fresh tick earlier in the session: really 30 s before midnight at the breach.
        let id = owner(1).state_key(&key);
        app.clock_offsets.insert(id, 86_400 - 30);
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2 * 30);
        assert_eq!(rec.batches().len(), 1);
    }

    #[test]
    fn mixed_failures_stay_visible_during_the_retry() {
        let (mut app, rec, key, t) = failed_flatten([10012, 10027]);
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2);
        assert_eq!(rec.batches()[1].len(), 1);
        let text = alert(&app, t + S2);
        assert!(text.contains("(10012), not tried again"), "{text}");
        assert!(text.contains("trying once more now"), "{text}");
    }

    #[test]
    fn accepted_close_that_stays_open_is_reported() {
        let (mut app, _rec, key, t) = failed_flatten([10008, 10009]);
        follow(&mut app, &key, 94_000.0, &[7], t + S2);
        assert_eq!(alert(&app, t + S2), "", "short grace");
        assert!(alert(&app, t + S2 * 5).contains("accepted by MT5 but still open"));
        follow(&mut app, &key, 94_000.0, &[], t + S2 * 5);
        follow(&mut app, &key, 94_000.0, &[], t + S2 * 6);
        assert!(app.flattens.is_empty());
    }

    #[test]
    fn uncancelled_order_that_fills_keeps_the_alert() {
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key.clone(), owner(1));
        snapshot(&mut app, &key, 1, 100_000.0, &[]);
        let base = app.state.accounts[&key].snapshot.clone().unwrap();
        let mut breached = base.clone();
        breached.account.equity = 94_000.0;
        breached.orders.push(pending(9));
        let k = key.clone();
        let e = FleetEvent::Snapshot {
            key: k,
            snapshot: breached,
        };
        app.on_event(e, Instant::now());
        let t = Instant::now();
        flatten_results(&mut app, &key, 1, &[10027], t);
        set_algo(&mut app, &key, false);
        app.observe_flatten(&key);
        follow(&mut app, &key, 94_000.0, &[9], t + S2);
        assert_eq!(
            rec.batches().len(),
            1,
            "a cancel is not turned into a close"
        );
        assert!(alert(&app, t + S2).contains("may have filled"));
        follow(&mut app, &key, 94_000.0, &[], t + S2 * 2);
        follow(&mut app, &key, 94_000.0, &[], t + S2 * 3);
        assert!(app.flattens.is_empty());
    }

    #[test]
    fn another_account_breaching_keeps_the_first_alert() {
        let (mut app, rec, key, t) = failed_flatten([10012, 10012]);
        app.cfg.risk_owner.insert(key.clone(), owner(2));
        snapshot(&mut app, &key, 2, 100_000.0, &[20]);
        snapshot(&mut app, &key, 2, 94_000.0, &[20]);
        assert_eq!(rec.batches().len(), 2);
        app.follow_flattens(t + S2);
        assert_eq!(app.flattens.len(), 2);
        assert!(alert(&app, t + S2).contains("#7"));
    }

    #[test]
    fn flatten_retry_needs_the_same_account_rules_day_and_breach() {
        // Any changed rule cancels the retry for good.
        let (mut app, rec, key, t) = failed_flatten([10027, 10027]);
        let tighter = RiskRules {
            daily_loss: Some(Limit::Percent(4.0)),
            ..flatten_rules()
        };
        app.cfg.risk.insert(key.clone(), tighter);
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2);
        app.cfg.risk.insert(key.clone(), flatten_rules());
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2);
        assert_eq!(rec.batches().len(), 1);

        let (mut app, rec, key, t) = failed_flatten([10027, 10027]);
        snapshot(&mut app, &key, 2, 94_000.0, &[7, 8]);
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2);
        assert_eq!(rec.batches().len(), 1, "account switch");
        assert!(!alert(&app, t + S2).is_empty());

        // The server clock stands still, ours moved on by a day.
        let (mut app, rec, key, t) = failed_flatten([10027, 10027]);
        follow(
            &mut app,
            &key,
            94_000.0,
            &[7, 8],
            t + Duration::from_secs(86_400),
        );
        assert_eq!(rec.batches().len(), 1, "another server day");

        let (mut app, rec, key, t) = failed_flatten([10027, 10027]);
        follow(&mut app, &key, 99_000.0, &[7, 8], t + S2);
        assert_eq!(rec.batches().len(), 1, "not in breach now");
        follow(&mut app, &key, 94_000.0, &[7, 8], t + S2);
        assert_eq!(rec.batches().len(), 2);
    }

    #[test]
    fn grown_position_must_be_reviewed_again() {
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        let source = ConfirmSource::Bulk {
            action: BulkAction::ClosePositions,
            filter: BulkFilter::default(),
            keys: vec![key.clone()],
        };
        app.open_confirm("close", source);
        let a = app.state.accounts.get_mut(&key).unwrap();
        a.snapshot.as_mut().unwrap().positions[0].volume = 2.0;
        app.send_confirmed();
        assert!(rec.batches().is_empty(), "same ticket, bigger position");
    }

    #[test]
    fn same_account_on_two_terminals_gets_one_order() {
        let (mut app, rec, key) = setup();
        let t = TerminalRef::new(r"C:\MT5\B\terminal64.exe", "B", true);
        let key2 = t.key.clone();
        app.add_terminal(t);
        let status = ConnStatus {
            state: ConnState::Connected,
            detail: String::new(),
        };
        let k = key2.clone();
        app.on_event(FleetEvent::Status { key: k, status }, Instant::now());
        for k in [&key, &key2] {
            snapshot(&mut app, k, 1, 100_000.0, &[]);
            market_data(&mut app, k, Instant::now());
        }
        let intent = app.ticket.to_intent(0, 20).unwrap();
        // The skipped twin requires an SL: its rule still protects the shared account.
        let strict = RiskRules {
            require_stop_loss: true,
            ..RiskRules::new(100_000.0)
        };
        app.cfg.risk.insert(key2.clone(), strict);
        app.refresh_risk(&key2);
        // Even with Algo Trading off on the twin.
        let twin = app.state.accounts.get_mut(&key2).unwrap();
        twin.snapshot.as_mut().unwrap().account.trade_expert = false;
        let source = ConfirmSource::Order(intent, vec![key.clone(), key2.clone()]);
        app.open_confirm("t", source.clone());
        app.send_confirmed();
        assert!(rec.batches().is_empty());
        app.cfg.risk.remove(&key2);
        app.open_confirm("t", source.clone());
        app.send_confirmed();
        assert_eq!(rec.batches()[0].len(), 1);
        // A disconnected twin must not shadow the live terminal.
        app.batches.clear();
        let twin = app.state.accounts.get_mut(&key2).unwrap();
        twin.snapshot.as_mut().unwrap().account.trade_expert = true;
        app.state.accounts.get_mut(&key).unwrap().status.state = ConnState::Failed;
        app.open_confirm("t", source);
        app.send_confirmed();
        assert_eq!(rec.batches()[1][0].key, key2);
    }

    #[test]
    fn twin_risk_limit_uses_the_lower_equity() {
        let (mut app, rec, key) = setup();
        let t = TerminalRef::new(r"C:\MT5\B\terminal64.exe", "B", true);
        let key2 = t.key.clone();
        app.add_terminal(t);
        let status = ConnStatus {
            state: ConnState::Connected,
            detail: String::new(),
        };
        let k = key2.clone();
        app.on_event(FleetEvent::Status { key: k, status }, Instant::now());
        let rules = RiskRules {
            max_risk_per_trade_pct: Some(1.0),
            ..RiskRules::new(100_000.0)
        };
        app.cfg.risk.insert(key2.clone(), rules);
        for (k, equity) in [(&key, 100_000.0), (&key2, 90_000.0)] {
            snapshot(&mut app, k, 1, equity, &[]);
            market_data(&mut app, k, Instant::now());
        }
        // 500 points x 1.9 lots = 950: under 1% of 100k, over 1% of 90k.
        app.ticket.sl = "1.0950".into();
        app.ticket.lots = "1.9".into();
        let intent = app.ticket.to_intent(0, 20).unwrap();
        app.open_confirm("t", ConfirmSource::Order(intent, vec![key, key2]));
        app.send_confirmed();
        assert!(rec.batches().is_empty());
    }

    #[test]
    fn rules_without_a_report_block_orders() {
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[]);
        market_data(&mut app, &key, Instant::now());
        app.cfg.risk.insert(key.clone(), RiskRules::new(100_000.0));
        open_order(&mut app, &key);
        app.send_confirmed();
        assert!(rec.batches().is_empty());
    }

    #[test]
    fn preview_before_symbols_arrive_keeps_loading() {
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[]);
        open_order(&mut app, &key);
        assert!(app.confirm.as_ref().unwrap().loading());
        market_data(&mut app, &key, Instant::now());
        app.tick_confirm();
        app.send_confirmed();
        assert_eq!(rec.batches().len(), 1);
    }

    #[test]
    fn account_switch_drops_market_data() {
        let (mut app, _rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[]);
        market_data(&mut app, &key, Instant::now());
        snapshot(&mut app, &key, 2, 100_000.0, &[]);
        let a = &app.state.accounts[&key];
        assert!(a.symbols.is_empty() && a.specs.is_empty() && a.ticks.is_empty());
    }

    #[test]
    fn rules_without_an_owner_never_flatten() {
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        snapshot(&mut app, &key, 1, 90_000.0, &[7]);
        assert!(rec.batches().is_empty());
    }

    #[test]
    fn disconnect_drops_market_data_and_empty_list_is_not_loading() {
        let (mut app, _rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[]);
        market_data(&mut app, &key, Instant::now());
        for state in [ConnState::TerminalOffline, ConnState::Connected] {
            let status = ConnStatus {
                state,
                detail: String::new(),
            };
            let key = key.clone();
            app.on_event(FleetEvent::Status { key, status }, Instant::now());
        }
        assert!(app.state.accounts[&key].specs.is_empty());
        open_order(&mut app, &key);
        assert!(app.confirm.as_ref().unwrap().loading());
        let symbols = vec![];
        let k = key.clone();
        app.on_event(FleetEvent::Symbols { key: k, symbols }, Instant::now());
        app.tick_confirm();
        assert!(!app.confirm.as_ref().unwrap().loading());
    }

    #[test]
    fn stop_moved_elsewhere_must_be_reviewed_again() {
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        let op = ExecOp {
            key: key.clone(),
            expected_login: 1,
            expected_server: "Demo-Server".into(),
            op: Op::ModifyPosition {
                ticket: 7,
                sl: None,
                tp: Some(1.2),
            },
        };
        app.open_confirm("tp", ConfirmSource::Ops(vec![op]));
        let a = app.state.accounts.get_mut(&key).unwrap();
        a.snapshot.as_mut().unwrap().positions[0].sl = Some(1.09);
        app.send_confirmed();
        assert!(rec.batches().is_empty(), "would have removed the new SL");
    }

    #[test]
    fn unknown_tick_value_blocks_orders_with_a_stop() {
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[]);
        market_data(&mut app, &key, Instant::now());
        let a = app.state.accounts.get_mut(&key).unwrap();
        a.specs.get_mut("EURUSD").unwrap().tick_value = 0.0;
        open_order(&mut app, &key);
        app.send_confirmed();
        assert!(rec.batches().is_empty());
    }

    #[test]
    fn market_data_from_an_offline_terminal_is_ignored() {
        let (mut app, _rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[]);
        let status = ConnStatus {
            state: ConnState::TerminalOffline,
            detail: String::new(),
        };
        let k = key.clone();
        app.on_event(FleetEvent::Status { key: k, status }, Instant::now());
        market_data(&mut app, &key, Instant::now());
        assert!(app.state.accounts[&key].specs.is_empty());
    }

    #[test]
    fn every_window_draws() {
        let (mut app, _rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key.clone(), owner(1));
        snapshot(&mut app, &key, 1, 100_000.0, &[7, 8]);
        market_data(&mut app, &key, Instant::now());
        app.state.accounts.get_mut(&key).unwrap().selected = true;
        open_order(&mut app, &key);
        app.add_batch(Batch {
            id: 1,
            waiting: 1,
            title: "t".into(),
        });
        app.show_terminals = true;
        app.show_ticket = true;
        app.show_risk = true;
        app.show_results = true;
        app.detail = Some(key);
        let ctx = egui::Context::default();
        for _ in 0..3 {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                app.top_bar(ctx);
                ui::log::show(ctx, &app.state);
                ui::terminals::show(ctx, &mut app);
                ui::ticket::show(ctx, &mut app);
                ui::risk::show(ctx, &mut app);
                ui::results::show(ctx, &mut app);
                ui::detail::show(ctx, &mut app);
                ui::confirm::show(ctx, &mut app);
                app.central(ctx);
            });
        }
        assert!(app.confirm.is_some() && app.detail.is_some());
    }

    #[test]
    fn breach_flattens_once_without_dialog() {
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key.clone(), owner(1));
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        snapshot(&mut app, &key, 1, 94_000.0, &[7]);
        snapshot(&mut app, &key, 1, 93_000.0, &[7]);
        let b = rec.batches();
        assert_eq!(b.len(), 1);
        assert!(matches!(b[0][0].op, Op::ClosePosition { ticket: 7, .. }));
        assert!(app.cfg.risk_state[&owner(1).state_key(&key)].is_latched());
        // Switching away and back on the same day keeps the latch.
        snapshot(&mut app, &key, 2, 100_000.0, &[]);
        snapshot(&mut app, &key, 1, 93_000.0, &[7]);
        assert_eq!(rec.batches().len(), 1);
    }

    #[test]
    fn rules_saved_for_another_account_never_close_positions() {
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key.clone(), owner(1));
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
