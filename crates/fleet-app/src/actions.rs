//! Plan -> confirm -> execute, shared by the ticket (T06), dashboard row actions
//! (T05), bulk actions (T08) and auto-flatten (T07).
//!
//! Invariant: an `Execute` is only sent for exactly what the user saw in the
//! confirm dialog. On "Send" the plan is rebuilt from fresh state; if anything
//! that matters changed, the dialog shows the new plan and asks again.

use std::collections::BTreeMap;
use std::time::Instant;

use fleet_core::backend::{ExecOp, FleetCommand};
use fleet_core::fleet::{bulk_plan, BulkAction, BulkFilter};
use fleet_core::model::AccountKey;
use fleet_core::plan::{OrderIntent, PlanLine, SkipReason};
use fleet_core::protocol::Op;

use crate::app::{Batch, FleetApp};
use crate::orders::{build_plan, plan_changed, skip_text};

const QUOTE_WARNING: &str = "WARNING: last quote";

#[derive(Debug, Clone)]
pub enum ConfirmSource {
    /// New order to several accounts.
    Order(OrderIntent, Vec<AccountKey>),
    /// Bulk action over several accounts.
    Bulk {
        action: BulkAction,
        filter: BulkFilter,
        keys: Vec<AccountKey>,
    },
    /// Fixed ops on known tickets (close one position, edit SL/TP, cancel one order).
    Ops(Vec<ExecOp>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfirmRow {
    pub account: String,
    pub text: String,
    pub ready: bool,
}

#[derive(Debug, Clone)]
pub struct Confirm {
    pub title: String,
    pub source: ConfirmSource,
    pub rows: Vec<ConfirmRow>,
    pub exec: Vec<ExecOp>,
    /// Order plans only: what the user saw, for change detection.
    pub plan: Vec<PlanLine>,
    pub notice: Option<String>,
}

impl Confirm {
    pub fn loading(&self) -> bool {
        self.plan.iter().any(|l| {
            matches!(
                l,
                PlanLine::Skipped {
                    reason: SkipReason::MissingMarketData,
                    ..
                }
            )
        })
    }
}

pub struct Built {
    pub rows: Vec<ConfirmRow>,
    pub exec: Vec<ExecOp>,
    pub plan: Vec<PlanLine>,
}

impl FleetApp {
    /// Opens the confirm dialog for a source (and requests the market data an order needs).
    pub fn open_confirm(&mut self, title: impl Into<String>, source: ConfirmSource) {
        if let ConfirmSource::Order(intent, keys) = &source {
            self.request_market_data(intent, keys);
        }
        let b = self.build(&source);
        self.confirm = Some(Confirm {
            title: title.into(),
            source,
            rows: b.rows,
            exec: b.exec,
            plan: b.plan,
            notice: None,
        });
    }

    /// Asks for the symbol list of accounts that do not have it yet (each at most every 2 s).
    pub fn request_symbols(&mut self, keys: &[AccountKey]) {
        for k in keys {
            let asked = self.last_symbols_request.get(k);
            if asked.is_some_and(|t| t.elapsed().as_secs() < 2) {
                continue;
            }
            if self
                .state
                .accounts
                .get(k)
                .is_some_and(|a| a.is_connected() && !a.symbols_loaded)
            {
                self.backend.send(FleetCommand::LoadSymbols(k.clone()));
                self.last_symbols_request.insert(k.clone(), Instant::now());
            }
        }
    }

    /// Up to 8 symbols of the given accounts containing `typed`. Empty once it is an exact name.
    pub fn symbol_suggestions(&self, keys: &[AccountKey], typed: &str) -> Vec<String> {
        const MAX: usize = 8;
        let needle = typed.trim().to_uppercase();
        let mut out: Vec<String> = Vec::new();
        for a in keys.iter().filter_map(|k| self.state.accounts.get(k)) {
            if a.symbols.iter().any(|s| *s == typed.trim()) {
                return Vec::new();
            }
            for s in &a.symbols {
                if out.len() < MAX && s.to_uppercase().contains(&needle) && !out.contains(s) {
                    out.push(s.clone());
                }
            }
        }
        out
    }

    pub fn request_market_data(&mut self, intent: &OrderIntent, keys: &[AccountKey]) {
        for k in keys {
            let Some(a) = self.state.accounts.get(k).filter(|a| a.is_connected()) else {
                continue;
            };
            if !a.symbols_loaded {
                self.backend.send(FleetCommand::LoadSymbols(k.clone()));
                continue;
            }
            if let Some(sym) = fleet_core::plan::resolved_symbol(intent, &a.symbols) {
                self.backend.send(FleetCommand::LoadMarketData {
                    key: k.clone(),
                    symbol: sym,
                });
            }
        }
    }

    /// Total stop-loss risk of the ready lines per deposit currency, plus how many
    /// ready lines have no stop loss (their risk is unbounded, not zero).
    pub fn plan_risk(&self, plan: &[PlanLine]) -> (BTreeMap<String, f64>, usize) {
        let mut sums = BTreeMap::new();
        let mut without_sl = 0;
        for l in plan {
            let PlanLine::Ready { key, stop_risk, .. } = l else {
                continue;
            };
            let Some(r) = stop_risk else {
                without_sl += 1;
                continue;
            };
            let currency = self
                .state
                .accounts
                .get(key)
                .and_then(|a| a.snapshot.as_ref())
                .map(|s| s.account.currency.clone())
                .unwrap_or_default();
            *sums.entry(currency).or_insert(0.0) += r;
        }
        (sums, without_sl)
    }

    pub fn build(&self, source: &ConfirmSource) -> Built {
        let now = Instant::now();
        match source {
            ConfirmSource::Order(intent, keys) => {
                let plan = build_plan(intent, keys, &self.state, &self.cfg, &self.risk, now);
                let rows = plan
                    .iter()
                    .map(|l| match l {
                        PlanLine::Ready {
                            key,
                            login,
                            server,
                            symbol,
                            entry_price,
                            stop_risk,
                            op,
                            ..
                        } => {
                            let eq = self
                                .state
                                .accounts
                                .get(key)
                                .and_then(|a| a.snapshot.as_ref())
                                .map(|s| s.account.equity)
                                .unwrap_or(0.0);
                            let risk = match stop_risk {
                                Some(r) if eq > 0.0 => {
                                    format!("SL risk {r:.2} ({:.2}% of equity)", r / eq * 100.0)
                                }
                                Some(r) => format!("SL risk {r:.2}"),
                                None => "no SL".into(),
                            };
                            let lag = self
                                .quote_lag(key, symbol)
                                .map(|s| format!("  ·  {QUOTE_WARNING} {s}s old"))
                                .unwrap_or_default();
                            ConfirmRow {
                                account: format!("{} ({login} @ {server})", self.state.label(key)),
                                text: format!(
                                    "{}  ·  entry ~{entry_price}  ·  {risk}{lag}",
                                    describe_op(op)
                                ),
                                ready: true,
                            }
                        }
                        PlanLine::Skipped { key, reason } => ConfirmRow {
                            account: self.state.label(key),
                            text: skip_text(reason),
                            ready: false,
                        },
                    })
                    .collect();
                let exec = plan.iter().filter_map(PlanLine::to_exec).collect();
                Built { rows, exec, plan }
            }
            ConfirmSource::Bulk {
                action,
                filter,
                keys,
            } => {
                let dup = self.state.duplicates(keys, now);
                let snaps: Vec<(&AccountKey, &fleet_core::model::AccountSnapshot)> = keys
                    .iter()
                    .filter(|k| !dup.contains_key(*k))
                    .filter_map(|k| {
                        let a = self.state.accounts.get(k)?;
                        (a.is_connected() && !a.is_stale(now)).then_some(())?;
                        a.snapshot.as_ref().map(|s| (k, s))
                    })
                    .collect();
                let mut exec = bulk_plan(snaps, *action, filter, self.cfg.deviation_points);
                exec.iter_mut().for_each(|e| self.pin_close_volume(e));
                let mut rows: Vec<ConfirmRow> = exec
                    .iter()
                    .map(|e| ConfirmRow {
                        account: self.state.label(&e.key),
                        text: self.describe_exec(e),
                        ready: true,
                    })
                    .collect();
                for k in keys {
                    let a = self.state.accounts.get(k);
                    if let Some(first) = dup.get(k) {
                        rows.push(ConfirmRow {
                            account: self.state.label(k),
                            text: format!("skipped: same account as {}", self.state.label(first)),
                            ready: false,
                        });
                    } else if a.is_none_or(|a| !a.is_connected() || a.is_stale(now)) {
                        rows.push(ConfirmRow {
                            account: self.state.label(k),
                            text: "skipped: not connected or data stale".into(),
                            ready: false,
                        });
                    }
                }
                Built {
                    rows,
                    exec,
                    plan: Vec::new(),
                }
            }
            ConfirmSource::Ops(ops) => {
                let mut rows = Vec::new();
                let mut exec = Vec::new();
                for e in ops {
                    let a = self.state.accounts.get(&e.key);
                    let snap = a
                        .filter(|a| a.is_connected() && !a.is_stale(now))
                        .and_then(|a| a.snapshot.as_ref());
                    let ok = snap.is_some_and(|s| {
                        s.account.login == e.expected_login
                            && s.account.server == e.expected_server
                            && ticket_exists(s, &e.op)
                    });
                    rows.push(ConfirmRow {
                        account: self.state.label(&e.key),
                        text: if ok {
                            self.describe_exec(e)
                        } else {
                            format!("skipped: {} no longer valid", describe_op(&e.op))
                        },
                        ready: ok,
                    });
                    if ok {
                        let mut e = e.clone();
                        self.pin_close_volume(&mut e);
                        exec.push(e);
                    }
                }
                Built {
                    rows,
                    exec,
                    plan: Vec::new(),
                }
            }
        }
    }

    /// Manual closes carry the volume the user saw, so a position that grows after the
    /// confirmation is never closed beyond it. (Auto-flatten closes everything.)
    fn pin_close_volume(&self, e: &mut ExecOp) {
        if let Op::ClosePosition { ticket, volume, .. } = &mut e.op {
            let snap = self
                .state
                .accounts
                .get(&e.key)
                .and_then(|a| a.snapshot.as_ref());
            if let Some(p) = snap.and_then(|s| s.positions.iter().find(|p| p.ticket == *ticket)) {
                volume.get_or_insert(p.volume);
            }
        }
    }

    /// `describe_op` plus what the ticket refers to right now (side, volume, symbol).
    fn describe_exec(&self, e: &ExecOp) -> String {
        let text = describe_op(&e.op);
        let snap = self
            .state
            .accounts
            .get(&e.key)
            .and_then(|a| a.snapshot.as_ref());
        let target = snap.and_then(|s| match &e.op {
            Op::ClosePosition { ticket, .. } => s
                .positions
                .iter()
                .find(|p| p.ticket == *ticket)
                .map(|p| format!("{:?} {} {}", p.side, p.volume, p.symbol)),
            // Shows the live stops too, so a stop moved elsewhere counts as a change.
            Op::ModifyPosition { ticket, .. } => {
                s.positions.iter().find(|p| p.ticket == *ticket).map(|p| {
                    format!(
                        "{:?} {} {}, now SL {}  TP {}",
                        p.side,
                        p.volume,
                        p.symbol,
                        price_text(&p.sl),
                        price_text(&p.tp)
                    )
                })
            }
            Op::CancelOrder { ticket } | Op::ModifyOrder { ticket, .. } => s
                .orders
                .iter()
                .find(|o| o.ticket == *ticket)
                .map(|o| format!("{:?} {} {} @ {}", o.kind, o.volume, o.symbol, o.price)),
            _ => None,
        });
        match target {
            Some(t) => format!("{text}  ·  {t}"),
            None => text,
        }
    }

    /// Seconds the last quote is behind the trade server clock, if notable. The market
    /// may be closed or the symbol illiquid, so this warns instead of blocking.
    fn quote_lag(&self, key: &AccountKey, symbol: &str) -> Option<i64> {
        let a = self.state.accounts.get(key)?;
        let lag = a.snapshot.as_ref()?.server_time - a.ticks.get(symbol)?.0.time_msc / 1000;
        (lag > 30).then_some(lag)
    }

    /// Called every frame while the dialog is open: keeps prices fresh for the re-check
    /// on Send and rebuilds a loading plan. A complete plan is frozen until Send.
    pub fn tick_confirm(&mut self) {
        let Some(c) = &self.confirm else { return };
        let loading = c.loading();
        let source = c.source.clone();
        if self
            .last_md_request
            .is_none_or(|t| t.elapsed().as_millis() > 800)
        {
            if let ConfirmSource::Order(intent, keys) = &source {
                self.request_market_data(intent, keys);
            }
            self.last_md_request = Some(Instant::now());
        }
        if !loading {
            return;
        }
        let b = self.build(&source);
        if let Some(c) = &mut self.confirm {
            c.rows = b.rows;
            c.exec = b.exec;
            c.plan = b.plan;
        }
    }

    /// The user pressed Send. Rebuild, compare, then execute or ask again.
    pub fn send_confirmed(&mut self) {
        if self.busy() {
            return;
        }
        let Some(c) = self.confirm.clone() else {
            return;
        };
        let fresh = self.build(&c.source);
        let changed = match &c.source {
            ConfirmSource::Order(..) => plan_changed(&c.plan, &fresh.plan, |k, sym| {
                Some(self.state.accounts.get(k)?.specs.get(sym)?.point)
            }),
            // Rows carry symbol, side and volume, so a grown position counts as a change.
            _ => fresh.exec != c.exec || fresh.rows != c.rows,
        };
        // A quote that went stale while the dialog was open must be seen first.
        let warned = |r: &&ConfirmRow| r.text.contains(QUOTE_WARNING);
        let changed = changed
            || fresh.rows.iter().filter(warned).any(|new| {
                !c.rows
                    .iter()
                    .filter(warned)
                    .any(|old| old.account == new.account)
            });
        let fresh_loading = fresh.plan.iter().any(|l| {
            matches!(
                l,
                PlanLine::Skipped {
                    reason: SkipReason::MissingMarketData,
                    ..
                }
            )
        });
        if fresh_loading {
            if let ConfirmSource::Order(intent, keys) = &c.source {
                self.request_market_data(intent, keys);
            }
            if let Some(cc) = &mut self.confirm {
                cc.notice = Some("Prices are refreshing; press Send again in a moment.".into());
            }
            return;
        }
        if changed {
            if let Some(cc) = &mut self.confirm {
                cc.rows = fresh.rows;
                cc.exec = fresh.exec;
                cc.plan = fresh.plan;
                cc.notice = Some(
                    "The plan changed since you opened it. Review it again before sending.".into(),
                );
            }
            return;
        }
        if fresh.exec.is_empty() {
            if let Some(cc) = &mut self.confirm {
                cc.notice = Some("Nothing to send.".into());
            }
            return;
        }
        self.execute(fresh.exec, c.title.clone());
        self.confirm = None;
    }

    /// Sends ops (already confirmed, or auto-flatten) as one batch.
    pub fn execute(&mut self, ops: Vec<ExecOp>, title: String) {
        self.next_batch += 1;
        let batch_id = self.next_batch;
        let count = ops.len();
        self.state.push_log(
            None,
            format!("#{batch_id} {title}: sending {count} op(s)"),
            false,
        );
        self.backend.send(FleetCommand::Execute { batch_id, ops });
        self.add_batch(Batch {
            id: batch_id,
            waiting: count,
            title,
        });
        self.show_results = true;
    }

    /// T07: auto-flatten without a dialog (opt-in rule). Uses the latest snapshot.
    pub fn auto_flatten(&mut self, key: &AccountKey) {
        let Some(snap) = self
            .state
            .accounts
            .get(key)
            .and_then(|a| a.snapshot.clone())
        else {
            return;
        };
        let ops = bulk_plan(
            [(key, &snap)],
            BulkAction::Flatten,
            &BulkFilter::default(),
            self.cfg.deviation_points,
        );
        if ops.is_empty() {
            self.state
                .push_log(Some(key), "auto-flatten: nothing open", false);
            return;
        }
        let title = format!("AUTO-FLATTEN {}", self.state.label(key));
        // Never waits for a running batch: risk actions go out immediately.
        self.execute(ops.clone(), title);
        self.watch_flatten(key, &snap, ops);
    }
}

fn ticket_exists(s: &fleet_core::model::AccountSnapshot, op: &Op) -> bool {
    match op {
        Op::ClosePosition { ticket, .. } | Op::ModifyPosition { ticket, .. } => {
            s.positions.iter().any(|p| p.ticket == *ticket)
        }
        Op::CancelOrder { ticket } | Op::ModifyOrder { ticket, .. } => {
            s.orders.iter().any(|o| o.ticket == *ticket)
        }
        _ => true,
    }
}

fn price_text(v: &Option<f64>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "none".into())
}

pub fn describe_op(op: &Op) -> String {
    let px = price_text;
    match op {
        Op::MarketOrder {
            symbol,
            side,
            volume,
            sl,
            tp,
            ..
        } => format!(
            "{side:?} {volume} {symbol} market  SL {}  TP {}",
            px(sl),
            px(tp)
        ),
        Op::PendingOrder {
            symbol,
            kind,
            volume,
            price,
            sl,
            tp,
            ..
        } => format!(
            "{kind:?} {volume} {symbol} @ {price}  SL {}  TP {}",
            px(sl),
            px(tp)
        ),
        Op::ClosePosition { ticket, volume, .. } => match volume {
            Some(v) => format!("close {v} lots of position #{ticket}"),
            None => format!("close position #{ticket}"),
        },
        Op::CancelOrder { ticket } => format!("cancel order #{ticket}"),
        Op::ModifyPosition { ticket, sl, tp } => {
            format!("position #{ticket}: SL {}  TP {}", px(sl), px(tp))
        }
        Op::ModifyOrder {
            ticket,
            price,
            sl,
            tp,
        } => format!(
            "order #{ticket}: price {price}  SL {}  TP {}",
            px(sl),
            px(tp)
        ),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_core::model::Side;

    #[test]
    fn describes_ops_readably() {
        assert_eq!(
            describe_op(&Op::ClosePosition {
                ticket: 5,
                volume: None,
                deviation_points: 0
            }),
            "close position #5"
        );
        assert_eq!(
            describe_op(&Op::ModifyPosition {
                ticket: 5,
                sl: Some(1.1),
                tp: None
            }),
            "position #5: SL 1.1  TP none"
        );
        let m = Op::MarketOrder {
            symbol: "EURUSD".into(),
            side: Side::Sell,
            volume: 0.5,
            sl: None,
            tp: Some(1.0),
            deviation_points: 0,
            magic: 0,
            comment: String::new(),
        };
        assert_eq!(describe_op(&m), "Sell 0.5 EURUSD market  SL none  TP 1");
    }
}
