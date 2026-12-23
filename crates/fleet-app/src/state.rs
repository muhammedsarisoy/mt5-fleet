//! UI-independent fleet state: applies backend events, answers questions the
//! screens ask. No egui types here, so everything is unit-testable.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant};

use fleet_core::backend::{ConnState, ConnStatus, FleetEvent};
use fleet_core::model::{AccountKey, AccountSnapshot, SymbolSpec, TerminalRef, Tick, TradeResult};
use fleet_core::protocol::WorkerError;

/// A snapshot older than this marks the account stale.
pub const STALE_AFTER: Duration = Duration::from_secs(3);
pub const LOG_CAPACITY: usize = 500;
pub const RESULT_CAPACITY: usize = 2_000;

#[derive(Debug, Clone)]
pub struct AccountView {
    pub terminal: TerminalRef,
    pub status: ConnStatus,
    pub snapshot: Option<AccountSnapshot>,
    pub snapshot_at: Option<Instant>,
    pub symbols: Vec<String>,
    /// The symbol list arrived (it may be empty).
    pub symbols_loaded: bool,
    pub specs: HashMap<String, SymbolSpec>,
    pub ticks: HashMap<String, (Tick, Instant)>,
    pub selected: bool,
}

impl AccountView {
    fn new(terminal: TerminalRef) -> Self {
        Self {
            terminal,
            status: ConnStatus {
                state: ConnState::Starting,
                detail: String::new(),
            },
            snapshot: None,
            snapshot_at: None,
            symbols: Vec::new(),
            symbols_loaded: false,
            specs: HashMap::new(),
            ticks: HashMap::new(),
            selected: false,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.status.state == ConnState::Connected
    }

    pub fn snapshot_age(&self, now: Instant) -> Option<Duration> {
        self.snapshot_at.map(|t| now.saturating_duration_since(t))
    }

    /// Specs can change while offline, so nothing is reused after a reconnect.
    fn clear_market_data(&mut self) {
        self.symbols.clear();
        self.symbols_loaded = false;
        self.specs.clear();
        self.ticks.clear();
    }

    /// Connected, with a recent snapshot of a logged-in account.
    pub fn is_live(&self, now: Instant) -> bool {
        self.is_connected()
            && !self.is_stale(now)
            && self.snapshot.as_ref().is_some_and(|s| s.account.login != 0)
    }

    pub fn is_stale(&self, now: Instant) -> bool {
        self.snapshot_age(now).is_none_or(|a| a > STALE_AFTER)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogLine {
    /// Local wall-clock time, `HH:MM:SS`.
    pub time: String,
    pub account: Option<String>,
    pub message: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpResultRow {
    pub batch_id: u64,
    pub index: usize,
    pub key: AccountKey,
    pub result: Result<TradeResult, WorkerError>,
}

#[derive(Default)]
pub struct FleetState {
    pub accounts: BTreeMap<AccountKey, AccountView>,
    pub log: VecDeque<LogLine>,
    pub results: VecDeque<OpResultRow>,
}

impl FleetState {
    pub fn add_terminal(&mut self, t: TerminalRef) {
        match self.accounts.get_mut(&t.key) {
            Some(a) => a.terminal = t,
            None => {
                self.accounts.insert(t.key.clone(), AccountView::new(t));
            }
        }
    }

    pub fn remove_terminal(&mut self, key: &AccountKey) {
        self.accounts.remove(key);
    }

    pub fn label(&self, key: &AccountKey) -> String {
        self.accounts
            .get(key)
            .map(|a| a.terminal.label.clone())
            .unwrap_or_else(|| key.clone())
    }

    pub fn push_log(
        &mut self,
        account: Option<&AccountKey>,
        message: impl Into<String>,
        is_error: bool,
    ) {
        let account = account.map(|k| self.label(k));
        self.log.push_back(LogLine {
            time: chrono::Local::now().format("%H:%M:%S").to_string(),
            account,
            message: message.into(),
            is_error,
        });
        while self.log.len() > LOG_CAPACITY {
            self.log.pop_front();
        }
    }

    pub fn selected_keys(&self) -> Vec<AccountKey> {
        self.accounts
            .iter()
            .filter(|(_, a)| a.selected)
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Among the live `keys`, terminals logged into an account that an earlier key already
    /// covers. Maps the duplicate to the terminal that is kept.
    pub fn duplicates(
        &self,
        keys: &[AccountKey],
        now: Instant,
    ) -> BTreeMap<AccountKey, AccountKey> {
        let mut seen: HashMap<(u64, &str), &AccountKey> = HashMap::new();
        let mut out = BTreeMap::new();
        for k in keys {
            let live = self.accounts.get(k).filter(|a| a.is_live(now));
            let Some(s) = live.and_then(|a| a.snapshot.as_ref()) else {
                continue;
            };
            let id = (s.account.login, s.account.server.as_str());
            match seen.get(&id) {
                Some(first) if *first != k => {
                    out.insert(k.clone(), (*first).clone());
                }
                Some(_) => {}
                None => {
                    seen.insert(id, k);
                }
            }
        }
        out
    }

    pub fn connected_count(&self) -> usize {
        self.accounts.values().filter(|a| a.is_connected()).count()
    }

    /// Market data is accepted only while connected: an offline terminal answers from
    /// its own cache.
    fn online_mut(&mut self, key: &AccountKey) -> Option<&mut AccountView> {
        self.accounts.get_mut(key).filter(|a| a.is_connected())
    }

    /// Applies one backend event. `now` is injected for testability.
    pub fn apply(&mut self, e: FleetEvent, now: Instant) {
        match e {
            FleetEvent::Status { key, status } => {
                let changed = self.accounts.get(&key).is_some_and(|a| a.status != status);
                if changed {
                    let is_error = status.state == ConnState::Failed;
                    let msg = if status.detail.is_empty() {
                        format!("{:?}", status.state)
                    } else {
                        format!("{:?}: {}", status.state, status.detail)
                    };
                    self.push_log(Some(&key), msg, is_error);
                }
                if let Some(a) = self.accounts.get_mut(&key) {
                    let was = a.status.state;
                    if status.state != ConnState::Connected || was != ConnState::Connected {
                        a.clear_market_data();
                    }
                    a.status = status;
                }
            }
            FleetEvent::Snapshot { key, snapshot } => {
                if let Some(a) = self.accounts.get_mut(&key) {
                    // Symbols, specs and ticks belong to one account.
                    let switched = a.snapshot.as_ref().is_some_and(|old| {
                        old.account.login != snapshot.account.login
                            || old.account.server != snapshot.account.server
                    });
                    if switched {
                        a.clear_market_data();
                    }
                    a.snapshot = Some(snapshot);
                    a.snapshot_at = Some(now);
                }
            }
            FleetEvent::Symbols { key, symbols } => {
                if let Some(a) = self.online_mut(&key) {
                    a.symbols = symbols;
                    a.symbols_loaded = true;
                }
            }
            FleetEvent::SymbolSpec { key, spec } => {
                if let Some(a) = self.online_mut(&key) {
                    a.specs.insert(spec.name.clone(), spec);
                }
            }
            FleetEvent::Tick { key, tick } => {
                if let Some(a) = self.online_mut(&key) {
                    a.ticks.insert(tick.symbol.clone(), (tick, now));
                }
            }
            // Handled by the chart.
            FleetEvent::Rates { .. } | FleetEvent::RatesFailed { .. } => {}
            FleetEvent::OpResult {
                batch_id,
                index,
                key,
                result,
            } => {
                let (msg, is_error) = match &result {
                    Ok(r) if r.is_success() => (
                        format!(
                            "#{batch_id}.{index} ok: retcode {} order {} vol {} @ {}",
                            r.retcode, r.order, r.volume, r.price
                        ),
                        false,
                    ),
                    Ok(r) => (
                        format!(
                            "#{batch_id}.{index} rejected: retcode {} {}",
                            r.retcode, r.comment
                        ),
                        true,
                    ),
                    Err(e) => (format!("#{batch_id}.{index} failed: {}", e.message), true),
                };
                self.push_log(Some(&key), msg, is_error);
                self.results.push_back(OpResultRow {
                    batch_id,
                    index,
                    key,
                    result,
                });
                while self.results.len() > RESULT_CAPACITY {
                    self.results.pop_front();
                }
            }
            FleetEvent::Log { key, message } => self.push_log(key.as_ref(), message, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_core::protocol::ErrorCode;

    fn term(n: u32) -> TerminalRef {
        TerminalRef::new(
            format!(r"C:\MT5\A{n}\terminal64.exe"),
            format!("Acc {n}"),
            true,
        )
    }

    #[test]
    fn applies_events_and_tracks_staleness() {
        let mut s = FleetState::default();
        let t = term(1);
        s.add_terminal(t.clone());
        let t0 = Instant::now();
        assert!(s.accounts[&t.key].is_stale(t0), "no snapshot yet = stale");
        s.apply(
            FleetEvent::Status {
                key: t.key.clone(),
                status: ConnStatus {
                    state: ConnState::Connected,
                    detail: "x".into(),
                },
            },
            t0,
        );
        s.apply(
            FleetEvent::Snapshot {
                key: t.key.clone(),
                snapshot: AccountSnapshot::default(),
            },
            t0,
        );
        let a = &s.accounts[&t.key];
        assert!(a.is_connected());
        assert!(!a.is_stale(t0 + Duration::from_secs(2)));
        assert!(a.is_stale(t0 + Duration::from_secs(4)));
        assert_eq!(s.connected_count(), 1);
    }

    #[test]
    fn events_for_unknown_accounts_are_ignored() {
        let mut s = FleetState::default();
        s.apply(
            FleetEvent::Snapshot {
                key: "ghost".into(),
                snapshot: AccountSnapshot::default(),
            },
            Instant::now(),
        );
        assert!(s.accounts.is_empty());
    }

    #[test]
    fn status_changes_are_logged_once() {
        let mut s = FleetState::default();
        let t = term(1);
        s.add_terminal(t.clone());
        let st = ConnStatus {
            state: ConnState::Failed,
            detail: "boom".into(),
        };
        s.apply(
            FleetEvent::Status {
                key: t.key.clone(),
                status: st.clone(),
            },
            Instant::now(),
        );
        s.apply(
            FleetEvent::Status {
                key: t.key.clone(),
                status: st,
            },
            Instant::now(),
        );
        assert_eq!(s.log.len(), 1);
        assert!(s.log[0].is_error);
        assert_eq!(s.log[0].account.as_deref(), Some("Acc 1"));
    }

    #[test]
    fn op_results_are_logged_and_kept() {
        let mut s = FleetState::default();
        let t = term(1);
        s.add_terminal(t.clone());
        let err = WorkerError {
            code: ErrorCode::Internal,
            message: "state unknown".into(),
        };
        s.apply(
            FleetEvent::OpResult {
                batch_id: 4,
                index: 0,
                key: t.key.clone(),
                result: Err(err),
            },
            Instant::now(),
        );
        assert_eq!(s.results.len(), 1);
        assert!(s.log.back().unwrap().message.contains("state unknown"));
        assert!(s.log.back().unwrap().is_error);
    }

    #[test]
    fn log_is_capped() {
        let mut s = FleetState::default();
        for i in 0..(LOG_CAPACITY + 10) {
            s.push_log(None, format!("{i}"), false);
        }
        assert_eq!(s.log.len(), LOG_CAPACITY);
        assert_eq!(s.log.front().unwrap().message, "10");
    }

    #[test]
    fn selection() {
        let mut s = FleetState::default();
        let (a, b) = (term(1), term(2));
        s.add_terminal(a.clone());
        s.add_terminal(b.clone());
        s.accounts.get_mut(&b.key).unwrap().selected = true;
        assert_eq!(s.selected_keys(), vec![b.key]);
    }
}
