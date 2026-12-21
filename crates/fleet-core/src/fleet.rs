//! Fleet-wide aggregation and bulk-action planning.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::backend::ExecOp;
use crate::model::{AccountKey, AccountSnapshot, Side};
use crate::protocol::Op;

/// Totals for all connected accounts that share one deposit currency.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CurrencyTotals {
    pub accounts: usize,
    pub balance: f64,
    pub equity: f64,
    pub floating: f64,
    pub positions: usize,
    pub pending: usize,
    /// Net lots per symbol (buy positive, sell negative).
    pub net_lots: BTreeMap<String, f64>,
}

/// Groups by currency because summing USD and EUR accounts is meaningless.
pub fn totals<'a>(
    snapshots: impl IntoIterator<Item = &'a AccountSnapshot>,
) -> BTreeMap<String, CurrencyTotals> {
    let mut out: BTreeMap<String, CurrencyTotals> = BTreeMap::new();
    for s in snapshots {
        let t = out.entry(s.account.currency.clone()).or_default();
        t.accounts += 1;
        t.balance += s.account.balance;
        t.equity += s.account.equity;
        t.floating += s.account.profit;
        t.positions += s.positions.len();
        t.pending += s.orders.len();
        for p in &s.positions {
            *t.net_lots.entry(p.symbol.clone()).or_default() += p.volume * p.side.sign();
        }
    }
    out
}

/// Which positions/orders a bulk action applies to.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct BulkFilter {
    /// Exact symbol name on the account; None = all symbols.
    pub symbol: Option<String>,
    pub side: Option<Side>,
    /// Only positions/orders with this magic; None = all (including manual trades).
    pub magic: Option<u64>,
}

impl BulkFilter {
    fn matches(&self, symbol: &str, side: Side, magic: u64) -> bool {
        self.symbol.as_deref().map_or(true, |s| s == symbol)
            && self.side.map_or(true, |s| s == side)
            && self.magic.map_or(true, |m| m == magic)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BulkAction {
    ClosePositions,
    CancelPending,
    /// Close positions and cancel pending orders.
    Flatten,
    /// Move SL to open price on positions that are in profit.
    StopToBreakeven,
}

/// Expands a bulk action into concrete ops for one account.
pub fn bulk_ops(
    snapshot: &AccountSnapshot,
    action: BulkAction,
    filter: &BulkFilter,
    deviation_points: u32,
) -> Vec<Op> {
    let mut ops = Vec::new();
    let close = matches!(action, BulkAction::ClosePositions | BulkAction::Flatten);
    let cancel = matches!(action, BulkAction::CancelPending | BulkAction::Flatten);
    if close {
        for p in snapshot
            .positions
            .iter()
            .filter(|p| filter.matches(&p.symbol, p.side, p.magic))
        {
            ops.push(Op::ClosePosition {
                ticket: p.ticket,
                volume: None,
                deviation_points,
            });
        }
    }
    if cancel {
        for o in snapshot
            .orders
            .iter()
            .filter(|o| filter.matches(&o.symbol, o.kind.side(), o.magic))
        {
            ops.push(Op::CancelOrder { ticket: o.ticket });
        }
    }
    if action == BulkAction::StopToBreakeven {
        for p in snapshot
            .positions
            .iter()
            .filter(|p| filter.matches(&p.symbol, p.side, p.magic))
        {
            let in_profit = (p.price_current - p.price_open) * p.side.sign() > 0.0;
            let already =
                p.sl.is_some_and(|sl| (sl - p.price_open) * p.side.sign() >= 0.0);
            if in_profit && !already {
                ops.push(Op::ModifyPosition {
                    ticket: p.ticket,
                    sl: Some(p.price_open),
                    tp: p.tp,
                });
            }
        }
    }
    ops
}

/// A bulk action over several accounts, for the confirmation dialog. Each op is
/// bound to the login in the snapshot the user saw (see `ExecOp::expected_login`).
pub fn bulk_plan<'a>(
    accounts: impl IntoIterator<Item = (&'a AccountKey, &'a AccountSnapshot)>,
    action: BulkAction,
    filter: &BulkFilter,
    deviation_points: u32,
) -> Vec<ExecOp> {
    accounts
        .into_iter()
        .flat_map(|(k, s)| {
            bulk_ops(s, action, filter, deviation_points)
                .into_iter()
                .map(move |op| ExecOp {
                    key: k.clone(),
                    expected_login: s.account.login,
                    expected_server: s.account.server.clone(),
                    op,
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AccountInfo, PendingKind, PendingOrder, Position};

    fn pos(
        ticket: u64,
        symbol: &str,
        side: Side,
        open: f64,
        cur: f64,
        sl: Option<f64>,
    ) -> Position {
        Position {
            ticket,
            symbol: symbol.into(),
            side,
            volume: 1.0,
            price_open: open,
            price_current: cur,
            sl,
            tp: None,
            profit: 0.0,
            swap: 0.0,
            magic: 0,
            comment: String::new(),
            time: 0,
        }
    }

    fn snap() -> AccountSnapshot {
        AccountSnapshot {
            account: AccountInfo {
                currency: "USD".into(),
                balance: 100.0,
                equity: 110.0,
                profit: 10.0,
                ..Default::default()
            },
            positions: vec![
                pos(1, "EURUSD", Side::Buy, 1.10, 1.11, None),
                pos(2, "EURUSD", Side::Sell, 1.10, 1.11, None),
                pos(3, "XAUUSD", Side::Buy, 2000.0, 2010.0, Some(2001.0)),
            ],
            orders: vec![PendingOrder {
                ticket: 9,
                symbol: "EURUSD".into(),
                kind: PendingKind::BuyLimit,
                volume: 1.0,
                price: 1.0,
                sl: None,
                tp: None,
                magic: 0,
                comment: String::new(),
                time_setup: 0,
            }],
            server_time: 0,
        }
    }

    #[test]
    fn totals_group_by_currency_and_net_lots() {
        let a = snap();
        let mut b = snap();
        b.account.currency = "EUR".into();
        let t = totals([&a, &a, &b]);
        assert_eq!(t["USD"].accounts, 2);
        assert_eq!(t["USD"].equity, 220.0);
        assert_eq!(t["USD"].net_lots["EURUSD"], 0.0);
        assert_eq!(t["USD"].net_lots["XAUUSD"], 2.0);
        assert_eq!(t["EUR"].accounts, 1);
    }

    #[test]
    fn flatten_with_filter() {
        let f = BulkFilter {
            symbol: Some("EURUSD".into()),
            ..Default::default()
        };
        let ops = bulk_ops(&snap(), BulkAction::Flatten, &f, 10);
        assert_eq!(ops.len(), 3); // 2 positions + 1 pending
        let buys = BulkFilter {
            side: Some(Side::Buy),
            ..Default::default()
        };
        assert_eq!(
            bulk_ops(&snap(), BulkAction::ClosePositions, &buys, 10).len(),
            2
        );
    }

    #[test]
    fn bulk_plan_binds_login() {
        let mut s = snap();
        s.account.login = 42;
        let k = "k".to_string();
        let plan = bulk_plan(
            [(&k, &s)],
            BulkAction::CancelPending,
            &BulkFilter::default(),
            0,
        );
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].expected_login, 42);
    }

    #[test]
    fn breakeven_only_profitable_and_not_already_protected() {
        let ops = bulk_ops(
            &snap(),
            BulkAction::StopToBreakeven,
            &BulkFilter::default(),
            0,
        );
        // #1 buy in profit -> yes; #2 sell in loss -> no; #3 SL already above open -> no
        assert_eq!(
            ops,
            vec![Op::ModifyPosition {
                ticket: 1,
                sl: Some(1.10),
                tp: None
            }]
        );
    }
}
