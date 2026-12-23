//! Top-level egui app: owns the backend, state and config; routes to screens.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use fleet_core::backend::{ConnState, FleetBackend, FleetCommand, FleetEvent};
use fleet_core::model::{AccountKey, TerminalRef};

use crate::actions::Confirm;
use crate::chart::{Chart, MAX_CHARTS};
use crate::config::{self, AppConfig};
use crate::flatten_watch::FlattenWatch;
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
const HIDE_CHECK: Duration = Duration::from_secs(2);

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
    /// Charts side by side, never empty.
    pub charts: Vec<Chart>,
    /// Terminals whose MT5 window the user asked to see.
    pub mt5_shown: BTreeSet<AccountKey>,
    /// Terminals whose window we hid; shown again when the app closes.
    mt5_hidden: BTreeSet<AccountKey>,
    hide_checked: Option<Instant>,
    /// Last time events were handled, by a frame or by the background thread.
    pub last_tick: Instant,
    pub closed: bool,
    pub risk: RiskTracker,
    /// Automatic flattens, until everything they had to close is gone.
    pub flattens: Vec<FlattenWatch>,
    pub confirm: Option<Confirm>,
    pub next_batch: u64,
    /// Running batches and the last finished ones, oldest first.
    pub batches: Vec<Batch>,
    pub show_results: bool,
    pub last_md_request: Option<Instant>,
    pub last_symbols_request: BTreeMap<AccountKey, Instant>,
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
        let saved = cfg.ui.charts.iter().take(MAX_CHARTS);
        let mut charts: Vec<Chart> = saved.map(Chart::from_prefs).collect();
        if charts.is_empty() {
            charts.push(Chart::default());
        }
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
            charts,
            mt5_shown: BTreeSet::new(),
            mt5_hidden: BTreeSet::new(),
            hide_checked: None,
            last_tick: Instant::now(),
            closed: false,
            risk: RiskTracker::default(),
            flattens: Vec::new(),
            confirm: None,
            next_batch: 0,
            batches: Vec::new(),
            show_results: false,
            last_md_request: None,
            last_symbols_request: BTreeMap::new(),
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

    /// Remembers the open charts for the next start.
    fn keep_charts(&mut self) {
        if !self
            .charts
            .iter()
            .map(Chart::prefs)
            .eq(self.cfg.ui.charts.iter().cloned())
        {
            self.cfg.ui.charts = self.charts.iter().map(Chart::prefs).collect();
            self.touch_config();
        }
    }

    /// One chart for each live account, on the market of the first chart. A chart that
    /// already shows an account stays as it is.
    pub fn chart_per_account(&mut self) {
        let now = Instant::now();
        let live = self.state.accounts.iter().filter(|(_, a)| a.is_live(now));
        let mut keys: Vec<AccountKey> = live.map(|(k, _)| k.clone()).collect();
        if keys.is_empty() {
            return;
        }
        if keys.len() > MAX_CHARTS {
            let text = format!(
                "charts: showing {MAX_CHARTS} of {} connected accounts",
                keys.len()
            );
            self.state.push_log(None, text, false);
            keys.truncate(MAX_CHARTS);
        }
        let mut old = std::mem::take(&mut self.charts);
        let model = old[0].another();
        for key in keys {
            let shown = old.iter().position(|c| c.key.as_ref() == Some(&key));
            self.charts.push(match shown {
                Some(n) => old.remove(n),
                None => {
                    let mut c = model.another();
                    c.key = Some(key);
                    c
                }
            });
        }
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
        self.show_mt5(key);
        self.mt5_shown.remove(key);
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

    /// Brings the MT5 window of a terminal back and keeps it visible.
    pub fn show_mt5(&mut self, key: &str) {
        if self.mode == Mode::Mock {
            return;
        }
        if let Some(a) = self.state.accounts.get(key) {
            fleet_bridge::window::set_terminal_visible(&a.terminal.exe_path, true);
            self.mt5_shown.insert(key.to_string());
            self.mt5_hidden.remove(key);
        }
    }

    /// Hides the windows of connected terminals. A terminal that needs attention (not
    /// connected yet, login failed) is never hidden. MT5 can show its window late, so this
    /// repeats.
    fn hide_mt5_windows(&mut self, now: Instant) {
        if self.mode == Mode::Mock
            || !self.cfg.ui.hide_mt5
            || self.hide_checked.is_some_and(|t| now - t < HIDE_CHECK)
        {
            return;
        }
        self.hide_checked = Some(now);
        for (k, a) in &self.state.accounts {
            if a.is_live(now)
                && !self.mt5_shown.contains(k)
                && fleet_bridge::window::set_terminal_visible(&a.terminal.exe_path, false)
            {
                self.mt5_hidden.insert(k.clone());
            }
        }
    }

    /// Shows everything we hid: no terminal may stay running without a window.
    pub fn restore_mt5_windows(&mut self) {
        for k in std::mem::take(&mut self.mt5_hidden) {
            if let Some(a) = self.state.accounts.get(&k) {
                fleet_bridge::window::set_terminal_visible(&a.terminal.exe_path, true);
            }
        }
    }

    fn drain_events(&mut self) {
        let now = Instant::now();
        self.last_tick = now;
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
        match e {
            FleetEvent::Rates { key, rates } => {
                for c in &mut self.charts {
                    c.on_rates(&key, &rates, now);
                }
            }
            FleetEvent::RatesFailed {
                key,
                symbol,
                timeframe,
                message,
            } => {
                for c in &mut self.charts {
                    c.on_failed(&key, &symbol, timeframe, &message, now);
                }
            }
            e => self.state.apply(e, now),
        }
        if let Some(key) = snapshot_key {
            self.run_risk(&key);
            self.follow_flatten(&key);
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
                    let charts = ui
                        .add_enabled(
                            self.state.connected_count() > 0,
                            egui::Button::new("Chart per account"),
                        )
                        .on_hover_text("Replaces the charts with one for each connected account.");
                    if charts.clicked() {
                        self.chart_per_account();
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
                                .on_hover_text("Hides this message. Nothing is closed.")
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
                    if ui.button("Find my MT5 terminals…").clicked() {
                        self.terminals_form.scan();
                        self.show_terminals = true;
                    }
                });
                return;
            }
            egui::TopBottomPanel::bottom("accounts")
                .resizable(true)
                .default_height(210.0)
                .show_inside(ui, |ui| {
                    ui::bulk::bar(ui, self);
                    ui.separator();
                    ui::dashboard::show(ui, self);
                });
            ui::chart::show(ui, self);
        });
    }
}

impl FleetApp {
    /// Everything that must go on without a window: events, risk rules, saving.
    pub fn tick(&mut self) {
        self.drain_events();
        self.hide_mt5_windows(Instant::now());
        self.save_if_due(false);
    }

    /// Draws one frame.
    pub fn frame(&mut self, ctx: &egui::Context) {
        self.tick();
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
        self.keep_charts();
        ctx.request_repaint_after(Duration::from_millis(200));
    }

    pub fn close(&mut self) {
        self.closed = true;
        self.save_if_due(true);
        self.restore_mt5_windows();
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

    /// Positions 7 and 8 and pending order 9 breach the limit; one flatten is sent.
    fn flattened() -> (FleetApp, Recorder, AccountKey) {
        let (mut app, rec, key) = setup();
        app.cfg.risk.insert(key.clone(), flatten_rules());
        app.cfg.risk_owner.insert(key.clone(), owner(1));
        snapshot(&mut app, &key, 1, 100_000.0, &[7, 8]);
        open_now(&mut app, &key, &[7, 8], &[9]);
        assert_eq!(rec.batches().len(), 1);
        assert_eq!(rec.batches()[0].len(), 3);
        (app, rec, key)
    }

    /// A breached snapshot with these positions and pending orders.
    fn open_now(app: &mut FleetApp, key: &AccountKey, positions: &[u64], orders: &[u64]) {
        let mut s = app.state.accounts[key].snapshot.clone().unwrap();
        let p = s.positions.first().cloned();
        s.positions = positions
            .iter()
            .map(|t| Position {
                ticket: *t,
                ..p.clone().unwrap()
            })
            .collect();
        s.orders = orders
            .iter()
            .map(|t| fleet_core::model::PendingOrder {
                ticket: *t,
                symbol: "EURUSD".into(),
                kind: fleet_core::model::PendingKind::BuyLimit,
                volume: 1.0,
                price: 1.0,
                sl: None,
                tp: None,
                magic: 0,
                comment: String::new(),
                time_setup: 0,
            })
            .collect();
        s.account.equity = 94_000.0;
        let (key, snapshot) = (key.clone(), s);
        std::thread::sleep(Duration::from_millis(2)); // distinct snapshot times
        app.on_event(FleetEvent::Snapshot { key, snapshot }, Instant::now());
    }

    fn result(app: &mut FleetApp, key: &AccountKey, index: usize, retcode: u32) {
        let result = Ok(fleet_core::model::TradeResult {
            retcode,
            order: 0,
            deal: 0,
            volume: 0.0,
            price: 0.0,
            comment: String::new(),
        });
        let (batch_id, key) = (1, key.clone());
        let e = FleetEvent::OpResult {
            batch_id,
            index,
            key,
            result,
        };
        app.on_event(e, Instant::now());
    }

    fn alert(app: &FleetApp) -> String {
        // Late enough for accepted closes to count as overdue.
        let at = Instant::now() + Duration::from_secs(10);
        let all: Vec<String> = app.flattens.iter().filter_map(|w| w.alert(at)).collect();
        all.join("\n")
    }

    #[test]
    fn incomplete_flatten_alerts_and_sends_nothing_more() {
        let (mut app, rec, key) = flattened();
        for (index, code) in [10027, 10009, 10009].into_iter().enumerate() {
            result(&mut app, &key, index, code);
        }
        for _ in 0..3 {
            open_now(&mut app, &key, &[7], &[]);
        }
        assert_eq!(rec.batches().len(), 1, "never sent again");
        let text = alert(&app);
        assert!(text.contains("account 1 @ Demo-Server") && text.contains("10027"));
        assert!(text.contains("#7") && !text.contains("#8") && !text.contains("#9"));
        // The red bar is really on screen.
        let ctx = egui::Context::default();
        let mut shown = String::new();
        for _ in 0..2 {
            let out = ctx.run(egui::RawInput::default(), |ctx| app.top_bar(ctx));
            for s in out.shapes {
                if let egui::Shape::Text(t) = s.shape {
                    shown.push_str(t.galley.text());
                }
            }
        }
        assert!(shown.contains("AUTO-FLATTEN INCOMPLETE") && shown.contains("Dismiss"));
        open_now(&mut app, &key, &[], &[]);
        assert!(!alert(&app).is_empty(), "one empty snapshot is not enough");
        open_now(&mut app, &key, &[], &[]);
        assert!(app.flattens.is_empty(), "closed by hand clears the alert");
    }

    #[test]
    fn accepted_close_that_stays_open_is_reported() {
        let (mut app, _rec, key) = flattened();
        for index in 0..3 {
            result(&mut app, &key, index, 10008);
        }
        for _ in 0..2 {
            open_now(&mut app, &key, &[8], &[]);
        }
        assert!(app.flattens[0].alert(Instant::now()).is_none(), "grace");
        assert!(alert(&app).contains("#8: accepted by MT5, but not confirmed closed yet"));
    }

    #[test]
    fn uncancelled_order_that_fills_keeps_the_alert() {
        let (mut app, _rec, key) = flattened();
        for (index, code) in [10009, 10009, 10027].into_iter().enumerate() {
            result(&mut app, &key, index, code);
        }
        for _ in 0..3 {
            open_now(&mut app, &key, &[9], &[]);
        }
        let text = alert(&app);
        assert!(text.contains("order #9") && text.contains("may have filled"));
    }

    #[test]
    fn dismiss_keeps_later_failures_visible() {
        let (mut app, _rec, key) = flattened();
        result(&mut app, &key, 0, 10018);
        assert!(alert(&app).contains("#7"));
        app.flattens[0].dismiss(Instant::now());
        assert_eq!(alert(&app), "");
        result(&mut app, &key, 1, 10012);
        assert!(alert(&app).contains("#8") && !alert(&app).contains("#7"));
    }

    #[test]
    fn another_account_breaching_keeps_the_first_alert() {
        let (mut app, rec, key) = flattened();
        result(&mut app, &key, 0, 10018);
        app.cfg.risk_owner.insert(key.clone(), owner(2));
        snapshot(&mut app, &key, 2, 100_000.0, &[20]);
        snapshot(&mut app, &key, 2, 94_000.0, &[20]);
        snapshot(&mut app, &key, 2, 94_000.0, &[]);
        assert_eq!(rec.batches().len(), 2);
        assert!(alert(&app).contains("account 1 @") && alert(&app).contains("#7"));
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
    fn chart_loads_draws_and_orders_through_the_dialog() {
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        market_data(&mut app, &key, Instant::now());
        app.state.accounts.get_mut(&key).unwrap().selected = true;
        let ctx = egui::Context::default();
        let frame = |app: &mut FleetApp| -> String {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200.0, 720.0),
                )),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| app.central(ctx));
            let texts = out.shapes.into_iter().filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            });
            texts.collect::<Vec<_>>().join("\n")
        };
        frame(&mut app);
        let asked = rec.0.lock().unwrap().iter().any(
            |c| matches!(c, FleetCommand::LoadRates { symbol, start: 0, .. } if symbol == "EURUSD"),
        );
        assert!(asked, "history is requested");
        let bars = (0..300).map(|n| fleet_core::model::Bar {
            time: n * 900,
            open: 1.09,
            high: 1.11,
            low: 1.08,
            close: 1.1,
            volume: 5,
        });
        let rates = fleet_core::model::Rates {
            symbol: "EURUSD".into(),
            timeframe: app.charts[0].timeframe,
            start: 0,
            bars: bars.collect(),
        };
        let k = key.clone();
        app.on_event(FleetEvent::Rates { key: k, rates }, Instant::now());
        let text = frame(&mut app);
        assert!(
            text.contains("O 1.09000") && text.contains("Buy 1"),
            "{text}"
        );
        assert!(text.contains("SELL  1.09990") && text.contains("BUY  1.10000"));

        ui::chart::order(&mut app, 0, Side::Sell, None);
        assert!(
            rec.batches().is_empty(),
            "nothing is sent without the dialog"
        );
        app.send_confirmed();
        assert!(matches!(
            &rec.batches()[0][0].op,
            Op::MarketOrder { side: Side::Sell, volume, .. } if *volume == 0.01
        ));

        // A right-click order at a price, then a dragged entry line.
        app.batches.clear();
        let pending = Some((crate::orders::EntryChoice::Limit, 1.095));
        ui::chart::order(&mut app, 0, Side::Buy, pending);
        app.send_confirmed();
        assert!(matches!(
            &rec.batches()[1][0].op,
            Op::PendingOrder { kind: fleet_core::model::PendingKind::BuyLimit, price, .. }
                if *price == 1.095
        ));
        app.batches.clear();
        let snap = app.state.accounts[&key].snapshot.clone().unwrap();
        let line = crate::chart::lines(&snap, "EURUSD").remove(0);
        ui::chart_tools::drop_line(&mut app, 0, &line, 1.2);
        assert_eq!(rec.batches().len(), 2, "the dialog comes first");
        app.send_confirmed();
        let sent = &rec.batches()[2][0];
        assert_eq!((sent.key.as_str(), sent.expected_login), (key.as_str(), 1));
        let want = Op::ModifyPosition {
            ticket: 7,
            sl: None,
            tp: Some(1.2),
        };
        assert_eq!(sent.op, want);
    }

    #[test]
    fn one_chart_per_account_with_its_own_orders_and_saved_layout() {
        let (mut app, rec, key) = setup();
        let t = TerminalRef::new(r"C:\MT5\B\terminal64.exe", "B", true);
        let other = t.key.clone();
        app.add_terminal(t);
        let status = ConnStatus {
            state: ConnState::Connected,
            detail: String::new(),
        };
        let k = other.clone();
        app.on_event(FleetEvent::Status { key: k, status }, Instant::now());
        for (k, login) in [(&key, 1), (&other, 2)] {
            snapshot(&mut app, k, login, 100_000.0, &[]);
        }
        for _ in 0..2 {
            app.request_symbols(std::slice::from_ref(&key));
            app.request_symbols(std::slice::from_ref(&other));
        }
        let asked = |k: &AccountKey| {
            let log = rec.0.lock().unwrap();
            log.iter()
                .filter(|c| matches!(c, FleetCommand::LoadSymbols(x) if x == k))
                .count()
        };
        assert_eq!((asked(&key), asked(&other)), (1, 1), "no account waits");
        for k in [&key, &other] {
            market_data(&mut app, k, Instant::now());
        }
        app.charts[0].key = Some(other.clone());
        app.charts[0].timeframe = fleet_core::model::Timeframe::H4;
        app.charts[0].quick.lots = "0.03".into();
        let extra = app.charts[0].another();
        app.charts.push(extra);
        app.chart_per_account();
        let shown: Vec<_> = app.charts.iter().map(|c| c.key.clone().unwrap()).collect();
        assert_eq!(shown, [key.clone(), other.clone()], "one each, no doubles");
        assert_eq!(app.charts[1].quick.lots, "0.03", "an open chart stays");
        assert_eq!(app.charts[0].timeframe, app.charts[1].timeframe);

        // Only the first account is ticked, but chart 1 trades its own account.
        app.state.accounts.get_mut(&key).unwrap().selected = true;
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.frame(ctx));
        let keys = |app: &FleetApp| match &app.confirm.as_ref().expect("dialog").source {
            crate::actions::ConfirmSource::Order(_, keys) => keys.clone(),
            other => panic!("{other:?}"),
        };
        ui::chart::order(&mut app, 1, Side::Buy, None);
        assert_eq!(
            keys(&app),
            std::slice::from_ref(&key),
            "selected accounts by default"
        );
        app.confirm = None;
        app.charts[1].only_this = true;
        ui::chart::order(&mut app, 1, Side::Buy, None);
        assert_eq!(keys(&app), std::slice::from_ref(&other));
        assert!(app.confirm.as_ref().unwrap().title.ends_with("on B"));
        app.send_confirmed();
        let sent = &rec.batches()[0];
        assert_eq!(sent.len(), 1);
        assert_eq!((&sent[0].key, sent[0].expected_login), (&other, 2));
        app.batches.clear();

        // Without a live account behind the chart nothing falls back to the ticked ones.
        app.charts[1].source = None;
        ui::chart::order(&mut app, 1, Side::Buy, None);
        assert!(app.confirm.is_none());

        app.keep_charts();
        let again = FleetApp::new(Mode::Live, Box::new(rec), app.cfg.clone(), None, None);
        let layout = |a: &FleetApp| a.charts.iter().map(Chart::prefs).collect::<Vec<_>>();
        assert_eq!(layout(&again), layout(&app));
        assert_eq!(again.charts[1].quick.lots, "0.01", "lots are not saved");
    }

    #[test]
    fn charts_side_by_side_are_independent() {
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        market_data(&mut app, &key, Instant::now());
        let a = app.state.accounts.get_mut(&key).unwrap();
        a.selected = true;
        a.symbols.push("GBPUSD".into());
        let ctx = egui::Context::default();
        let frame = |app: &mut FleetApp| -> String {
            let size = egui::vec2(1200.0, 720.0);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| app.central(ctx));
            let texts = out.shapes.into_iter().filter_map(|s| match s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            });
            texts.collect::<Vec<_>>().join("\n")
        };
        for n in 2..=crate::chart::MAX_CHARTS {
            app.charts[0].add = true;
            frame(&mut app);
            assert_eq!(app.charts.len(), n);
        }
        app.charts[1].symbol = "GBPUSD".into();
        app.charts[2].timeframe = fleet_core::model::Timeframe::H1;
        let text = frame(&mut app);
        assert!(!text.lines().any(|t| t == "+"), "four at most");
        assert!(!text.contains("use of"), "widget ids clash: {text}");
        let sources: Vec<_> = app
            .charts
            .iter()
            .map(|c| c.source.clone().unwrap())
            .collect();
        for s in &sources[..3] {
            let asked = rec.0.lock().unwrap().iter().any(|c| {
                matches!(c, FleetCommand::LoadRates { symbol, timeframe, .. }
                    if *symbol == s.symbol && *timeframe == s.timeframe)
            });
            assert!(asked, "{s:?}");
        }

        // One chart's failure and one chart's prices stay with that chart.
        let failed = FleetEvent::RatesFailed {
            key: key.clone(),
            symbol: "GBPUSD".into(),
            timeframe: sources[1].timeframe,
            message: "x".into(),
        };
        app.on_event(failed, Instant::now());
        let bar = fleet_core::model::Bar {
            time: 3600,
            open: 1.09,
            high: 1.11,
            low: 1.08,
            close: 1.1,
            volume: 5,
        };
        let rates = fleet_core::model::Rates {
            symbol: "EURUSD".into(),
            timeframe: sources[2].timeframe,
            start: 0,
            bars: vec![bar],
        };
        let k = key.clone();
        app.on_event(FleetEvent::Rates { key: k, rates }, Instant::now());
        let errors: Vec<_> = app.charts.iter().map(|c| c.error.is_some()).collect();
        assert_eq!(errors, [false, true, false, false]);
        let bars: Vec<_> = app.charts.iter().map(|c| c.bars.len()).collect();
        assert_eq!(bars, [0, 0, 1, 0]);

        // An order takes symbol and lots from its own chart.
        app.charts[1].quick.lots = "0.05".into();
        ui::chart::order(&mut app, 1, Side::Buy, None);
        let c = app.confirm.take().expect("dialog");
        let crate::actions::ConfirmSource::Order(intent, _) = c.source else {
            panic!("{:?}", c.source);
        };
        assert_eq!(intent.symbol, "GBPUSD");
        assert!(c.title.contains("GBPUSD"));
        assert!(rec.batches().is_empty());

        app.charts[1].close = true;
        frame(&mut app);
        assert_eq!(app.charts.len(), 3);
        assert!(app.charts.iter().all(|c| c.symbol == "EURUSD"));
        for _ in 0..4 {
            app.charts[0].close = true;
            frame(&mut app);
            app.charts[0].close = false;
        }
        assert_eq!(app.charts.len(), 1, "the last chart stays");
    }

    #[test]
    fn mouse_drags_a_stop_and_right_click_offers_orders() {
        use egui::{Event, PointerButton, Pos2};
        let (mut app, rec, key) = setup();
        snapshot(&mut app, &key, 1, 100_000.0, &[7]);
        market_data(&mut app, &key, Instant::now());
        app.state.accounts.get_mut(&key).unwrap().selected = true;
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let mut frame = |app: &mut FleetApp, events: Vec<Event>| -> Vec<(String, egui::Rect)> {
            time += 0.1;
            let size = egui::vec2(1200.0, 720.0);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, size)),
                time: Some(time),
                events,
                ..Default::default()
            };
            let out = ctx.run(input, |ctx| app.central(ctx));
            let texts = out.shapes.into_iter().filter_map(|s| match s.shape {
                egui::Shape::Text(t) => {
                    let rect = egui::Rect::from_min_size(t.pos, t.galley.size());
                    Some((t.galley.text().to_string(), rect))
                }
                _ => None,
            });
            texts.collect()
        };
        let find = |texts: &[(String, egui::Rect)], what: &str| {
            texts.iter().find(|t| t.0.contains(what)).map(|t| t.1)
        };
        let button = |pos: Pos2, button: PointerButton, pressed: bool| Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Default::default(),
        };
        frame(&mut app, vec![]);
        let bars = (0..300).map(|n| fleet_core::model::Bar {
            time: n * 900,
            open: 1.09,
            high: 1.11,
            low: 1.08,
            close: 1.1,
            volume: 5,
        });
        let rates = fleet_core::model::Rates {
            symbol: "EURUSD".into(),
            timeframe: app.charts[0].timeframe,
            start: 0,
            bars: bars.collect(),
        };
        let k = key.clone();
        app.on_event(FleetEvent::Rates { key: k, rates }, Instant::now());
        let texts = frame(&mut app, vec![]);
        // The label sits just above its line.
        let label = find(&texts, "Buy 1 ").expect("entry line");
        let on_line = Pos2::new(600.0, label.bottom() + 1.0);
        let below = on_line + egui::vec2(0.0, 40.0);
        let scroll = app.charts[0].scroll;

        frame(&mut app, vec![Event::PointerMoved(on_line)]);
        frame(
            &mut app,
            vec![button(on_line, PointerButton::Primary, true)],
        );
        frame(&mut app, vec![Event::PointerMoved(below)]);
        let texts = frame(&mut app, vec![Event::PointerMoved(below)]);
        assert!(find(&texts, "set SL / TP").is_some());
        assert!(app.confirm.is_none());
        frame(&mut app, vec![button(below, PointerButton::Primary, false)]);
        let c = app.confirm.clone().expect("dropping opens the dialog");
        let Op::ModifyPosition {
            sl: Some(sl),
            tp: None,
            ..
        } = c.exec[0].op
        else {
            panic!("{:?}", c.exec);
        };
        assert!(sl > 1.08 && sl < 1.1, "{sl}");
        assert_eq!(app.charts[0].scroll, scroll, "the chart did not scroll");
        assert!(rec.batches().is_empty());
        app.confirm = None;

        // Dragging an empty place scrolls and changes nothing.
        let empty = on_line + egui::vec2(0.0, 80.0);
        frame(&mut app, vec![Event::PointerMoved(empty)]);
        frame(&mut app, vec![button(empty, PointerButton::Primary, true)]);
        let moved = empty + egui::vec2(60.0, 0.0);
        frame(&mut app, vec![Event::PointerMoved(moved)]);
        frame(&mut app, vec![button(moved, PointerButton::Primary, false)]);
        assert!(app.confirm.is_none() && app.charts[0].scroll > scroll);

        frame(
            &mut app,
            vec![button(moved, PointerButton::Secondary, true)],
        );
        frame(
            &mut app,
            vec![button(moved, PointerButton::Secondary, false)],
        );
        let texts = frame(&mut app, vec![]);
        let item = find(&texts, "Buy Limit, 0.01 lots").expect("menu").center();
        frame(&mut app, vec![Event::PointerMoved(item)]);
        frame(&mut app, vec![button(item, PointerButton::Primary, true)]);
        frame(&mut app, vec![button(item, PointerButton::Primary, false)]);
        let c = app.confirm.clone().expect("the menu opens the dialog");
        assert!(
            matches!(&c.exec[0].op, Op::PendingOrder { price, .. } if *price < 1.0999),
            "{:?}",
            c.exec
        );
        assert!(rec.batches().is_empty());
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
