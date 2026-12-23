//! Follows up on automatic flattens: shows what is still open, and tries again once in
//! the single case where that is safe.
//!
//! Trades are never retried, with one exception here: retcode 10027 (Algo Trading is
//! switched off in the terminal). The terminal refuses such a request itself, so it never
//! reached the trade server and cannot be executed twice. Those ops are sent once more
//! when Algo Trading is on again, if the account is still in breach under the same rules,
//! on the same server day, and the ticket still exists. Every other failure is only shown.

use std::time::{Duration, Instant};

use fleet_core::backend::ExecOp;
use fleet_core::model::{AccountKey, AccountSnapshot, TradeResult};
use fleet_core::protocol::WorkerError;
use fleet_core::risk::BreachAction;

use crate::actions::{describe_op, ticket_exists};
use crate::app::FleetApp;
use crate::retcodes::retcode_text;
use crate::risk_loop::AccountId;

const ALGO_TRADING_OFF: u32 = 10027;
/// A snapshot read just before the failure can arrive after it and still say "on".
const RETRY_DELAY: Duration = Duration::from_secs(1);

/// An op that did not close its ticket.
#[derive(Debug, Clone)]
struct Failed {
    op: ExecOp,
    reason: String,
    retry: bool,
}

#[derive(Debug, Clone)]
pub struct FlattenWatch {
    batch_id: u64,
    account: AccountId,
    day: i64,
    ops: Vec<ExecOp>,
    waiting: usize,
    failed: Vec<Failed>,
    failed_at: Option<Instant>,
    retried: bool,
}

impl FlattenWatch {
    fn on_result(&mut self, index: usize, result: &Result<TradeResult, WorkerError>, now: Instant) {
        self.waiting = self.waiting.saturating_sub(1);
        let (reason, retry) = match result {
            // A partial fill (10010) leaves the rest of the position open.
            Ok(r) if matches!(r.retcode, 10008 | 10009) => return,
            Ok(r) => (
                format!("{} ({})", retcode_text(r.retcode), r.retcode),
                r.retcode == ALGO_TRADING_OFF && !self.retried,
            ),
            Err(e) => (e.message.clone(), false),
        };
        if let Some(op) = self.ops.get(index).cloned() {
            self.failed.push(Failed { op, reason, retry });
            self.failed_at = Some(now);
        }
    }

    /// Text for the red bar, or None while results are pending or nothing is wrong.
    pub fn alert(&self) -> Option<String> {
        if self.waiting > 0 || self.failed.is_empty() {
            return None;
        }
        let list: Vec<String> = self
            .failed
            .iter()
            .map(|f| format!("{}: {}", describe_op(&f.op.op), f.reason))
            .collect();
        let hint = if self.failed.iter().any(|f| f.retry) {
            "Turn on Algo Trading: mt5-fleet will then try once more."
        } else {
            "It will not be tried again. Close it yourself in MT5."
        };
        Some(format!(
            "AUTO-FLATTEN FAILED, STILL OPEN: {}. {hint}",
            list.join("; ")
        ))
    }
}

impl FleetApp {
    /// Starts following the auto-flatten batch that was just sent.
    pub fn watch_flatten(&mut self, key: &AccountKey, snap: &AccountSnapshot, ops: Vec<ExecOp>) {
        let watch = FlattenWatch {
            batch_id: self.next_batch,
            account: AccountId::of(&snap.account),
            day: self.risk_day(key, &AccountId::of(&snap.account)),
            waiting: ops.len(),
            ops,
            failed: Vec::new(),
            failed_at: None,
            retried: false,
        };
        self.flattens.insert(key.clone(), watch);
    }

    fn risk_day(&self, key: &AccountKey, id: &AccountId) -> i64 {
        let entry = self.cfg.risk_state.get(&id.state_key(key));
        entry.map_or(0, |e| e.state.day)
    }

    pub fn flatten_result(
        &mut self,
        batch_id: u64,
        index: usize,
        result: &Result<TradeResult, WorkerError>,
        now: Instant,
    ) {
        if let Some(w) = self.flattens.values_mut().find(|w| w.batch_id == batch_id) {
            w.on_result(index, result, now);
        }
    }

    /// Runs after the risk update of every snapshot.
    pub fn follow_flatten(&mut self, key: &AccountKey, now: Instant) {
        let snap = self
            .state
            .accounts
            .get(key)
            .and_then(|a| a.snapshot.clone());
        let (Some(snap), Some(mut w)) = (snap, self.flattens.remove(key)) else {
            return;
        };
        let id = AccountId::of(&snap.account);
        if w.waiting > 0 {
            self.flattens.insert(key.clone(), w);
            return;
        }
        let same_account = id == w.account;
        if same_account {
            // Closed meanwhile, by the retry, by hand or by a stop: nothing left to report.
            w.failed.retain(|f| ticket_exists(&snap, &f.op.op));
        }
        if w.failed.is_empty() {
            return;
        }
        let entry = self.cfg.risk_state.get(&id.state_key(key));
        let breached = entry.is_some_and(|e| e.breached);
        let rules_apply = same_account
            && self.risk_day(key, &id) == w.day
            && self.cfg.risk_owner.get(key) == Some(&id)
            && self
                .cfg
                .risk
                .get(key)
                .is_some_and(|r| r.on_breach == BreachAction::FlattenAndBlock);
        if !rules_apply {
            w.failed.iter_mut().for_each(|f| f.retry = false);
        }
        let settled = w
            .failed_at
            .is_some_and(|t| now.saturating_duration_since(t) >= RETRY_DELAY);
        let can_trade = snap.account.trade_expert && snap.account.trade_allowed;
        if settled && can_trade && breached && w.failed.iter().any(|f| f.retry) {
            let (again, rest): (Vec<Failed>, Vec<Failed>) =
                w.failed.into_iter().partition(|f| f.retry);
            let ops: Vec<ExecOp> = again.into_iter().map(|f| f.op).collect();
            w.failed = rest;
            w.waiting = ops.len();
            w.ops = ops.clone();
            w.retried = true;
            let title = format!("AUTO-FLATTEN RETRY {}", self.state.label(key));
            self.execute(ops, title);
            w.batch_id = self.next_batch;
        }
        self.flattens.insert(key.clone(), w);
    }
}
