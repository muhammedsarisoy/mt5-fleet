//! Watches automatic flattens and reports what they did not close. Display only: it never
//! sends anything, failed ops are for the user to handle.
//!
//! An op is done when its ticket is missing from two snapshots in a row, not when MT5
//! accepted it: an order can fill between the position and the order read of one snapshot.

use std::time::{Duration, Instant};

use fleet_core::backend::ExecOp;
use fleet_core::model::{AccountKey, AccountSnapshot, TradeResult};
use fleet_core::protocol::{Op, WorkerError};

use crate::actions::describe_op;
use crate::app::FleetApp;
use crate::retcodes::retcode_text;
use crate::risk_loop::AccountId;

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
    /// Index in the batch. Tickets are not unique: a partly filled order shares its
    /// ticket with the position.
    index: usize,
    op: Op,
    ticket: u64,
    symbol: String,
    status: Status,
    /// The user dismissed the current message.
    hidden: bool,
    /// Time of the first snapshot without the ticket.
    gone_at: Option<Instant>,
}

#[derive(Debug, Clone)]
pub struct FlattenWatch {
    pub key: AccountKey,
    account: AccountId,
    batch_id: u64,
    items: Vec<Item>,
}

impl Item {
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
        let position = snap.positions.iter().any(|p| p.ticket == self.ticket);
        match (&self.op, &self.status) {
            (_, Status::Sent) => true,
            (Op::CancelOrder { .. }, status) => {
                if snap.orders.iter().any(|o| o.ticket == self.ticket) {
                    return true;
                }
                if matches!(status, Status::Accepted(_)) && !position {
                    return false;
                }
                // Not cancelled by us, so it may have filled. Netting accounts merge it
                // into the position of its symbol.
                let filled = position || snap.positions.iter().any(|p| p.symbol == self.symbol);
                if filled && self.status != Status::MaybeFilled {
                    self.status = Status::MaybeFilled;
                    self.hidden = false;
                }
                filled
            }
            _ => position,
        }
    }

    fn line(&self, now: Instant) -> Option<String> {
        if self.hidden {
            return None;
        }
        let what = describe_op(&self.op);
        match &self.status {
            Status::Sent => None,
            Status::Accepted(at) if now.saturating_duration_since(*at) < CLOSE_GRACE => None,
            Status::Accepted(_) => Some(format!(
                "{what}: accepted by MT5, but not confirmed closed yet"
            )),
            Status::MaybeFilled => Some(format!(
                "order #{}: not cancelled and may have filled, check the {} position",
                self.ticket, self.symbol
            )),
            Status::Failed(reason) => Some(format!("{what}: {reason}")),
        }
    }
}

impl FlattenWatch {
    /// Text for the red bar: one entry per op that needs attention.
    pub fn alert(&self, now: Instant) -> Option<String> {
        let lines: Vec<String> = self.items.iter().filter_map(|i| i.line(now)).collect();
        (!lines.is_empty()).then(|| {
            format!(
                "AUTO-FLATTEN INCOMPLETE on account {} @ {}. {}. It is not tried again: check \
                 the account in MT5 and close what is still open yourself.",
                self.account.login,
                self.account.server,
                lines.join("; ")
            )
        })
    }

    /// Hides what is shown now. Later failures show up again.
    pub fn dismiss(&mut self, now: Instant) {
        for i in &mut self.items {
            i.hidden |= i.line(now).is_some();
        }
    }
}

impl FleetApp {
    /// Starts watching the auto-flatten batch that was just sent.
    pub fn watch_flatten(&mut self, key: &AccountKey, snap: &AccountSnapshot, ops: Vec<ExecOp>) {
        let account = AccountId::of(&snap.account);
        let items = ops.into_iter().enumerate().filter_map(|(index, e)| {
            let (ticket, symbol) = match &e.op {
                Op::ClosePosition { ticket, .. } => {
                    let p = snap.positions.iter().find(|p| p.ticket == *ticket);
                    (*ticket, p.map(|p| p.symbol.clone()))
                }
                Op::CancelOrder { ticket } => {
                    let o = snap.orders.iter().find(|o| o.ticket == *ticket);
                    (*ticket, o.map(|o| o.symbol.clone()))
                }
                _ => return None,
            };
            Some(Item {
                index,
                op: e.op,
                ticket,
                symbol: symbol.unwrap_or_default(),
                status: Status::Sent,
                hidden: false,
                gone_at: None,
            })
        });
        self.flattens.push(FlattenWatch {
            key: key.clone(),
            account,
            batch_id: self.next_batch,
            items: items.collect(),
        });
    }

    pub fn flatten_result(
        &mut self,
        batch_id: u64,
        index: usize,
        result: &Result<TradeResult, WorkerError>,
        now: Instant,
    ) {
        let watch = self.flattens.iter_mut().find(|w| w.batch_id == batch_id);
        let Some(item) = watch.and_then(|w| w.items.iter_mut().find(|i| i.index == index)) else {
            return;
        };
        item.hidden = false;
        item.status = match result {
            Ok(r) if r.is_success() => Status::Accepted(now),
            Ok(r) => Status::Failed(format!("{} ({})", retcode_text(r.retcode), r.retcode)),
            Err(e) => Status::Failed(e.message.clone()),
        };
    }

    /// Runs on every snapshot: forgets what is closed.
    pub fn follow_flatten(&mut self, key: &AccountKey) {
        let view = self.state.accounts.get(key);
        let Some((snap, at)) = view.and_then(|a| Some((a.snapshot.as_ref()?, a.snapshot_at?)))
        else {
            return;
        };
        let id = AccountId::of(&snap.account);
        for w in &mut self.flattens {
            if w.key == *key && w.account == id {
                w.items.retain_mut(|i| i.keep(snap, at));
            }
        }
        self.flattens.retain(|w| !w.items.is_empty());
    }
}
