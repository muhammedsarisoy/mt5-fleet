//! Follows up on automatic flattens: shows what is still open, and tries again once in
//! the single case where that is safe.
//!
//! Trades are never retried, with one exception here: retcode 10027 (trading is switched
//! off in the terminal). The terminal refuses such a request itself, so it never reached
//! the trade server and cannot be executed twice. Those ops are sent once more when all
//! of this holds: trading was seen off and is on again, the same account is logged
//! in, its rules are unchanged, it is still in breach on the same server day, and the
//! ticket still exists. A ticket is retried at most once per session, even if two
//! terminals are logged into its account, and never while the other one may have an
//! unfinished request for it. Every other failure is only shown.
//!
//! An op is done when its ticket is gone from two snapshots in a row, not when MT5
//! accepted it: an order can fill between the position and the order read of one snapshot.

use std::time::{Duration, Instant};

use fleet_core::backend::ExecOp;
use fleet_core::model::{AccountKey, AccountSnapshot, TradeResult};
use fleet_core::protocol::{Op, WorkerError};
use fleet_core::risk::{server_day, BreachAction, RiskRules};

use crate::actions::describe_op;
use crate::app::FleetApp;
use crate::retcodes::retcode_text;
use crate::risk_loop::AccountId;

const TRADING_OFF: u32 = 10027;
/// A snapshot read just before the failure can arrive after it.
const RETRY_DELAY: Duration = Duration::from_secs(1);
/// Time for an accepted close to show up in the snapshots before it is reported.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq)]
enum Status {
    /// Sent, no result yet.
    Sent,
    Accepted(Instant),
    Failed(String),
    /// The pending order was not cancelled and is gone; a position on its symbol is open.
    MaybeFilled,
}

#[derive(Debug, Clone)]
struct Item {
    /// Position in `FlattenWatch::items` at the start. Tickets are not unique: a partly
    /// filled order shares its ticket with the position.
    id: usize,
    op: ExecOp,
    ticket: u64,
    symbol: String,
    status: Status,
    /// The terminal itself refused the last attempt (10027): nothing is on its way.
    refused: bool,
    /// Waiting for the one retry.
    retry: bool,
    retried: bool,
    /// The user dismissed the current message.
    hidden: bool,
    /// Time of the first snapshot without the ticket.
    gone_at: Option<Instant>,
}

#[derive(Debug, Clone)]
pub struct FlattenWatch {
    pub key: AccountKey,
    account: AccountId,
    /// Rules that triggered the flatten.
    rules: Option<RiskRules>,
    /// Server time in the breach snapshot and when we saw it.
    started: (i64, Instant),
    batch_id: u64,
    /// Item ids in the order of the batch's ops.
    batch: Vec<usize>,
    items: Vec<Item>,
    failed_at: Option<Instant>,
    /// Trading was off in the terminal in some snapshot since the breach.
    seen_off: bool,
}

fn op_ticket(op: &Op) -> Option<u64> {
    match op {
        Op::ClosePosition { ticket, .. } | Op::CancelOrder { ticket } => Some(*ticket),
        _ => None,
    }
}

/// What identifies an op across terminals.
#[derive(Debug, Clone, PartialEq)]
pub struct OpId {
    account: AccountId,
    ticket: u64,
    cancel: bool,
}

impl Item {
    fn op_id(&self, account: &AccountId) -> OpId {
        OpId {
            account: account.clone(),
            ticket: self.ticket,
            cancel: matches!(self.op.op, Op::CancelOrder { .. }),
        }
    }

    /// `still_open`, confirmed by a second snapshot before anything is dropped.
    fn keep(&mut self, snap: &AccountSnapshot, snap_at: Instant) -> bool {
        if self.still_open(snap) {
            self.gone_at = None;
            return true;
        }
        snap_at <= *self.gone_at.get_or_insert(snap_at)
    }

    /// Is there still something to report? Updates the status of a vanished order.
    fn still_open(&mut self, snap: &AccountSnapshot) -> bool {
        let position = |t: u64| snap.positions.iter().any(|p| p.ticket == t);
        match (&self.op.op, &self.status) {
            (_, Status::Sent) => true,
            (Op::CancelOrder { .. }, status) => {
                if snap.orders.iter().any(|o| o.ticket == self.ticket) {
                    return true;
                }
                if matches!(status, Status::Accepted(_)) && !position(self.ticket) {
                    return false;
                }
                // Not cancelled by us, so it may have filled. Netting accounts merge it
                // into the position of its symbol.
                let filled =
                    position(self.ticket) || snap.positions.iter().any(|p| p.symbol == self.symbol);
                if filled && self.status != Status::MaybeFilled {
                    self.status = Status::MaybeFilled;
                    self.hidden = false;
                    self.retry = false;
                }
                filled
            }
            _ => position(self.ticket),
        }
    }

    fn line(&self, now: Instant) -> Option<String> {
        if self.hidden {
            return None;
        }
        let what = describe_op(&self.op.op);
        match &self.status {
            Status::Sent if self.retried => Some(format!("{what}: trying once more now")),
            Status::Sent => None,
            Status::Accepted(at) if now.saturating_duration_since(*at) < CLOSE_GRACE => None,
            Status::Accepted(_) => Some(format!(
                "{what}: accepted by MT5 but still open, check it in MT5"
            )),
            Status::MaybeFilled => Some(format!(
                "order #{}: not cancelled and may have filled, close the {} position yourself",
                self.ticket, self.symbol
            )),
            Status::Failed(reason) if self.retry => Some(format!(
                "{what}: {reason}, will be tried once more after you switch it on again \
                 (Algo Trading button, and trading through the Python API in the options)"
            )),
            Status::Failed(reason) => Some(format!(
                "{what}: {reason}, not tried again, close it yourself in MT5"
            )),
        }
    }
}

impl FlattenWatch {
    fn waiting(&self) -> bool {
        self.items.iter().any(|i| i.status == Status::Sent)
    }

    /// Text for the red bar: one entry per op that needs attention.
    pub fn alert(&self, now: Instant) -> Option<String> {
        let lines: Vec<String> = self.items.iter().filter_map(|i| i.line(now)).collect();
        (!lines.is_empty()).then(|| {
            format!(
                "AUTO-FLATTEN INCOMPLETE on account {} @ {}. {}",
                self.account.login,
                self.account.server,
                lines.join("; ")
            )
        })
    }

    /// Hides what is shown now and cancels its retry. Later failures show up again.
    pub fn dismiss(&mut self, now: Instant) {
        for i in &mut self.items {
            if i.line(now).is_some() {
                i.hidden = true;
                i.retry = false;
            }
        }
    }
}

impl FleetApp {
    /// Starts following the auto-flatten batch that was just sent.
    pub fn watch_flatten(&mut self, key: &AccountKey, snap: &AccountSnapshot, ops: Vec<ExecOp>) {
        let account = AccountId::of(&snap.account);
        let items: Vec<Item> = ops
            .into_iter()
            .enumerate()
            .filter_map(|(id, op)| {
                let ticket = op_ticket(&op.op)?;
                let position = snap.positions.iter().find(|p| p.ticket == ticket);
                let order = snap.orders.iter().find(|o| o.ticket == ticket);
                let symbol = match &op.op {
                    Op::CancelOrder { .. } => order.map(|o| o.symbol.clone()),
                    _ => position.map(|p| p.symbol.clone()),
                };
                Some(Item {
                    id,
                    op,
                    ticket,
                    symbol: symbol.unwrap_or_default(),
                    status: Status::Sent,
                    refused: false,
                    retry: false,
                    retried: false,
                    hidden: false,
                    gone_at: None,
                })
            })
            .collect();
        // This flatten covers everything open on the account, so it replaces a finished
        // one of the same account. Other accounts and running batches stay.
        self.flattens
            .retain(|w| w.key != *key || w.account != account || w.waiting());
        self.flattens.push(FlattenWatch {
            key: key.clone(),
            account,
            rules: self.cfg.risk.get(key).cloned(),
            started: (snap.server_time, Instant::now()),
            batch_id: self.next_batch,
            batch: items.iter().map(|i| i.id).collect(),
            items,
            failed_at: None,
            seen_off: !snap.account.trade_expert,
        });
    }

    pub fn flatten_result(
        &mut self,
        batch_id: u64,
        index: usize,
        result: &Result<TradeResult, WorkerError>,
        now: Instant,
    ) {
        let Some(w) = self.flattens.iter_mut().find(|w| w.batch_id == batch_id) else {
            return;
        };
        let Some(id) = w.batch.get(index).copied() else {
            return;
        };
        let Some(item) = w.items.iter_mut().find(|i| i.id == id) else {
            return;
        };
        item.hidden = false;
        item.refused = false;
        let reason = match result {
            Ok(r) if r.is_success() => {
                item.status = Status::Accepted(now);
                return;
            }
            Ok(r) => {
                item.refused = r.retcode == TRADING_OFF;
                item.retry = item.refused && !item.retried;
                format!("{} ({})", retcode_text(r.retcode), r.retcode)
            }
            Err(e) => e.message.clone(),
        };
        item.status = Status::Failed(reason);
        w.failed_at = Some(now);
    }

    /// Runs on every snapshot, also on queued old ones: only takes notes.
    pub fn observe_flatten(&mut self, key: &AccountKey) {
        let view = self.state.accounts.get(key);
        let Some((snap, at)) = view.and_then(|a| Some((a.snapshot.as_ref()?, a.snapshot_at?)))
        else {
            return;
        };
        let account = &snap.account;
        let id = AccountId::of(account);
        // The server clock is a symbol's last tick, so it can only be late. The largest
        // offset to our own clock seen so far is the best estimate of the real one.
        let offset = snap.server_time - self.uptime(at);
        self.clock_offsets
            .entry(id.state_key(key))
            .and_modify(|o| *o = offset.max(*o))
            .or_insert(offset);
        for w in self.flattens.iter_mut().filter(|w| w.key == *key) {
            if w.account == id {
                w.seen_off |= !account.trade_expert;
            } else {
                w.items.iter_mut().for_each(|i| i.retry = false);
            }
        }
    }

    /// Clears what was closed and sends the one retry. Only call this when the event
    /// queue is empty, so the decision uses the newest snapshot.
    pub fn follow_flattens(&mut self, now: Instant) {
        let mut watches = std::mem::take(&mut self.flattens);
        for n in 0..watches.len() {
            // Ops another terminal sent for the same account that may still execute.
            let busy: Vec<OpId> = watches
                .iter()
                .enumerate()
                .filter(|(m, _)| *m != n)
                .flat_map(|(_, w)| {
                    let open = w.items.iter().filter(|i| !i.refused);
                    open.map(|i| i.op_id(&w.account))
                })
                .collect();
            self.follow_one(&mut watches[n], &busy, now);
        }
        watches.retain(|w| !w.items.is_empty());
        self.flattens = watches;
    }

    fn uptime(&self, at: Instant) -> i64 {
        at.saturating_duration_since(self.started).as_secs() as i64
    }

    fn follow_one(&mut self, w: &mut FlattenWatch, busy: &[OpId], now: Instant) {
        let Some(a) = self.state.accounts.get(&w.key).filter(|a| a.is_live(now)) else {
            return;
        };
        let (Some(snap), Some(snap_at)) = (a.snapshot.clone(), a.snapshot_at) else {
            return;
        };
        if AccountId::of(&snap.account) != w.account {
            return;
        }
        // Received while catching up after a stall: it may be old.
        if self.caught_up_at.is_some_and(|t| snap_at <= t) {
            return;
        }
        w.items.retain_mut(|i| i.keep(&snap, snap_at));
        if w.waiting() || !w.items.iter().any(|i| i.retry) {
            return;
        }

        // Both the reported day and the estimated one must be the day of the breach.
        let offset = self.clock_offsets.get(&w.account.state_key(&w.key));
        let offset = offset.copied().unwrap_or(0);
        let day_at = |t: Instant| server_day(offset + self.uptime(t));
        let same_day = server_day(snap.server_time) == server_day(w.started.0)
            && day_at(now) == day_at(w.started.1);
        let rules = self.cfg.risk.get(&w.key);
        let same_rules = rules.is_some_and(|r| r.on_breach == BreachAction::FlattenAndBlock)
            && rules == w.rules.as_ref()
            && self.cfg.risk_owner.get(&w.key) == Some(&w.account);
        for i in w.items.iter_mut().filter(|i| i.retry) {
            let tried = self.flatten_retried.contains(&i.op_id(&w.account));
            i.retry = same_rules && same_day && !tried;
        }

        let fresh = w.failed_at.is_some_and(|t| {
            snap_at.saturating_duration_since(t) >= RETRY_DELAY
                && now.saturating_duration_since(t) >= RETRY_DELAY
        });
        let breached = self
            .cfg
            .risk_state
            .get(&w.account.state_key(&w.key))
            .is_some_and(|e| e.breached);
        let can_trade = w.seen_off && snap.account.trade_expert && snap.account.trade_allowed;
        if !(fresh && breached && can_trade) {
            return;
        }
        let mut ops = Vec::new();
        let mut batch = Vec::new();
        for i in w.items.iter_mut().filter(|i| i.retry) {
            let op_id = i.op_id(&w.account);
            if busy.contains(&op_id) {
                continue;
            }
            i.retry = false;
            i.retried = true;
            i.refused = false;
            i.status = Status::Sent;
            self.flatten_retried.push(op_id);
            batch.push(i.id);
            ops.push(i.op.clone());
        }
        if ops.is_empty() {
            return;
        }
        w.batch = batch;
        let title = format!("AUTO-FLATTEN RETRY {}", self.state.label(&w.key));
        self.execute(ops, title);
        w.batch_id = self.next_batch;
    }
}
