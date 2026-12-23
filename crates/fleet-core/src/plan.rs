//! Turns one order intent into a per-account execution plan.
//!
//! The plan is what the confirmation dialog shows: every selected account is
//! either `Ready` (with its own symbol name, size and risk) or `Skipped` with a
//! reason. Nothing is sent until the user confirms the plan.

use serde::{Deserialize, Serialize};

use crate::backend::ExecOp;
use crate::model::{AccountInfo, AccountKey, PendingKind, Side, SymbolSpec, Tick};
use crate::protocol::Op;
use crate::risk::{pre_trade_check, RiskReport, RiskRules};
use crate::sizing::{loss_at_stop, normalize_lots, raw_lots, LotMode};
use crate::symbols::resolve_symbol;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EntryKind {
    Market,
    Limit { price: f64 },
    Stop { price: f64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderIntent {
    pub symbol: String,
    pub side: Side,
    pub entry: EntryKind,
    pub sl: Option<f64>,
    pub tp: Option<f64>,
    pub lot_mode: LotMode,
    pub deviation_points: u32,
    pub magic: u64,
    pub comment: String,
}

/// What the planner needs to know about one selected account.
pub struct AccountContext<'a> {
    pub key: &'a AccountKey,
    pub connected: bool,
    pub account: &'a AccountInfo,
    pub symbols: &'a [String],
    /// Spec of the *resolved* symbol, if already fetched.
    pub spec: Option<&'a SymbolSpec>,
    /// Current tick of the resolved symbol (needed for market entries).
    pub tick: Option<&'a Tick>,
    pub rules: Option<&'a RiskRules>,
    pub report: Option<&'a RiskReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SkipReason {
    NotConnected,
    TradingDisabled,
    AlgoTradingOff,
    /// Another selected terminal is logged into the same account.
    DuplicateAccount,
    SymbolNotFound,
    /// Spec or tick for the symbol not fetched yet; bridge should fetch and re-plan.
    MissingMarketData,
    InvalidStops(String),
    Sizing(String),
    Risk(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PlanLine {
    Ready {
        key: AccountKey,
        /// Account login the plan was computed for (from the snapshot the user saw).
        login: u64,
        server: String,
        symbol: String,
        volume: f64,
        entry_price: f64,
        /// Loss if SL is hit, account currency. None when no SL.
        stop_risk: Option<f64>,
        op: Op,
    },
    Skipped {
        key: AccountKey,
        reason: SkipReason,
    },
}

impl PlanLine {
    pub fn key(&self) -> &AccountKey {
        match self {
            PlanLine::Ready { key, .. } | PlanLine::Skipped { key, .. } => key,
        }
    }

    /// The confirmed op to send, if this line is `Ready`.
    pub fn to_exec(&self) -> Option<ExecOp> {
        match self {
            PlanLine::Ready {
                key,
                login,
                server,
                op,
                ..
            } => Some(ExecOp {
                key: key.clone(),
                expected_login: *login,
                expected_server: server.clone(),
                op: op.clone(),
            }),
            PlanLine::Skipped { .. } => None,
        }
    }
}

/// Resolves the symbol name for an account (exposed so the bridge can fetch spec/tick first).
pub fn resolved_symbol(intent: &OrderIntent, symbols: &[String]) -> Option<String> {
    resolve_symbol(&intent.symbol, symbols)
}

pub fn plan_broadcast(intent: &OrderIntent, accounts: &[AccountContext<'_>]) -> Vec<PlanLine> {
    accounts.iter().map(|ctx| plan_one(intent, ctx)).collect()
}

fn plan_one(intent: &OrderIntent, ctx: &AccountContext<'_>) -> PlanLine {
    let skip = |reason| PlanLine::Skipped {
        key: ctx.key.clone(),
        reason,
    };
    if !ctx.connected {
        return skip(SkipReason::NotConnected);
    }
    if !ctx.account.trade_allowed {
        return skip(SkipReason::TradingDisabled);
    }
    if !ctx.account.trade_expert {
        return skip(SkipReason::AlgoTradingOff);
    }
    let Some(symbol) = resolve_symbol(&intent.symbol, ctx.symbols) else {
        return skip(SkipReason::SymbolNotFound);
    };
    let Some(spec) = ctx.spec.filter(|s| s.name == symbol) else {
        return skip(SkipReason::MissingMarketData);
    };
    let entry_price = match intent.entry {
        EntryKind::Market => match ctx.tick.filter(|t| t.symbol == symbol) {
            Some(t) => t.entry_for(intent.side),
            None => return skip(SkipReason::MissingMarketData),
        },
        EntryKind::Limit { price } | EntryKind::Stop { price } => price,
    };
    if let Err(e) = validate_stops(intent.side, entry_price, intent.sl, intent.tp) {
        return skip(SkipReason::InvalidStops(e));
    }
    if ctx.account.login == 0 || ctx.account.server.is_empty() {
        return skip(SkipReason::MissingMarketData);
    }

    let raw = match raw_lots(
        intent.lot_mode,
        ctx.account.equity,
        spec,
        entry_price,
        intent.sl,
    ) {
        Ok(v) => v,
        Err(e) => return skip(SkipReason::Sizing(e.to_string())),
    };
    let volume = match normalize_lots(raw, spec) {
        Ok(v) => v,
        Err(e) => return skip(SkipReason::Sizing(e.to_string())),
    };
    // Without a usable tick value the SL risk would read as 0 and pass every limit.
    let usable = |v: f64| v.is_finite() && v > 0.0;
    if intent.sl.is_some() && !(usable(spec.tick_size) && usable(spec.tick_value)) {
        return skip(SkipReason::Sizing(
            "symbol tick size/value unknown, stop-loss risk cannot be computed".into(),
        ));
    }
    let stop_risk = intent
        .sl
        .map(|sl| loss_at_stop(spec, entry_price, sl, volume));

    if let (Some(rules), Some(report)) = (ctx.rules, ctx.report) {
        if let Err(b) = pre_trade_check(rules, report, ctx.account.equity, stop_risk) {
            return skip(SkipReason::Risk(b.to_string()));
        }
    }

    let op = match intent.entry {
        EntryKind::Market => Op::MarketOrder {
            symbol: symbol.clone(),
            side: intent.side,
            volume,
            sl: intent.sl,
            tp: intent.tp,
            deviation_points: intent.deviation_points,
            magic: intent.magic,
            comment: intent.comment.clone(),
        },
        EntryKind::Limit { price } | EntryKind::Stop { price } => Op::PendingOrder {
            symbol: symbol.clone(),
            kind: pending_kind(intent.side, intent.entry),
            volume,
            price,
            sl: intent.sl,
            tp: intent.tp,
            magic: intent.magic,
            comment: intent.comment.clone(),
        },
    };
    if let Err(e) = op.validate() {
        return skip(SkipReason::InvalidStops(e));
    }
    PlanLine::Ready {
        key: ctx.key.clone(),
        login: ctx.account.login,
        server: ctx.account.server.clone(),
        symbol,
        volume,
        entry_price,
        stop_risk,
        op,
    }
}

fn pending_kind(side: Side, entry: EntryKind) -> PendingKind {
    match (side, entry) {
        (Side::Buy, EntryKind::Limit { .. }) => PendingKind::BuyLimit,
        (Side::Sell, EntryKind::Limit { .. }) => PendingKind::SellLimit,
        (Side::Buy, _) => PendingKind::BuyStop,
        (Side::Sell, _) => PendingKind::SellStop,
    }
}

/// SL must be on the losing side of entry, TP on the winning side.
pub fn validate_stops(
    side: Side,
    entry: f64,
    sl: Option<f64>,
    tp: Option<f64>,
) -> Result<(), String> {
    let finite_pos = |name: &str, v: f64| -> Result<(), String> {
        if v.is_finite() && v > 0.0 {
            Ok(())
        } else {
            Err(format!("{name} must be a finite price > 0, got {v}"))
        }
    };
    finite_pos("entry", entry)?;
    if let Some(v) = sl {
        finite_pos("SL", v)?;
    }
    if let Some(v) = tp {
        finite_pos("TP", v)?;
    }
    let s = side.sign();
    if let Some(sl) = sl {
        if (entry - sl) * s <= 0.0 {
            return Err(format!("SL {sl} is not on the loss side of entry {entry}"));
        }
    }
    if let Some(tp) = tp {
        if (tp - entry) * s <= 0.0 {
            return Err(format!(
                "TP {tp} is not on the profit side of entry {entry}"
            ));
        }
    }
    Ok(())
}

/// Number of accounts that will receive the order.
pub fn ready_count(lines: &[PlanLine]) -> usize {
    lines
        .iter()
        .filter(|l| matches!(l, PlanLine::Ready { .. }))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::{evaluate, BreachAction, Limit, RiskState};
    use crate::sizing::test_spec;

    fn account(equity: f64) -> AccountInfo {
        AccountInfo {
            login: 5000001,
            server: "Demo-Server".into(),
            balance: equity,
            equity,
            trade_allowed: true,
            trade_expert: true,
            currency: "USD".into(),
            ..Default::default()
        }
    }

    fn intent(mode: LotMode) -> OrderIntent {
        OrderIntent {
            symbol: "EURUSD".into(),
            side: Side::Buy,
            entry: EntryKind::Market,
            sl: Some(1.09500),
            tp: Some(1.11000),
            lot_mode: mode,
            deviation_points: 20,
            magic: 0,
            comment: "fleet".into(),
        }
    }

    fn tick(sym: &str) -> Tick {
        Tick {
            symbol: sym.into(),
            bid: 1.09990,
            ask: 1.10000,
            time_msc: 0,
        }
    }

    #[test]
    fn plans_each_account_with_its_own_symbol_and_size() {
        let syms_a = vec!["EURUSD".to_string()];
        let syms_b = vec!["EURUSD.r".to_string()];
        let spec_a = test_spec();
        let mut spec_b = test_spec();
        spec_b.name = "EURUSD.r".into();
        let (ta, tb) = (tick("EURUSD"), tick("EURUSD.r"));
        let (a100, a50) = (account(100_000.0), account(50_000.0));
        let (ka, kb) = ("a".to_string(), "b".to_string());
        let ctxs = [
            AccountContext {
                key: &ka,
                connected: true,
                account: &a100,
                symbols: &syms_a,
                spec: Some(&spec_a),
                tick: Some(&ta),
                rules: None,
                report: None,
            },
            AccountContext {
                key: &kb,
                connected: true,
                account: &a50,
                symbols: &syms_b,
                spec: Some(&spec_b),
                tick: Some(&tb),
                rules: None,
                report: None,
            },
        ];
        let lines = plan_broadcast(&intent(LotMode::RiskPercent { percent: 1.0 }), &ctxs);
        assert_eq!(ready_count(&lines), 2);
        match &lines[1] {
            PlanLine::Ready {
                symbol,
                volume,
                stop_risk,
                op,
                ..
            } => {
                assert_eq!(symbol, "EURUSD.r");
                assert_eq!(*volume, 1.0); // 500 / 500 per lot
                assert!((stop_risk.unwrap() - 500.0).abs() < 1e-6);
                assert!(matches!(op, Op::MarketOrder { symbol, .. } if symbol == "EURUSD.r"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn skips_with_reasons() {
        let syms = vec!["EURUSD".to_string()];
        let spec = test_spec();
        let t = tick("EURUSD");
        let k = "k".to_string();
        let run = |acct: &AccountInfo, i: &OrderIntent| -> PlanLine {
            let ctx = AccountContext {
                key: &k,
                connected: true,
                account: acct,
                symbols: &syms,
                spec: Some(&spec),
                tick: Some(&t),
                rules: None,
                report: None,
            };
            plan_broadcast(i, &[ctx]).remove(0)
        };
        let mut off = account(100_000.0);
        off.trade_expert = false;
        let ok = account(100_000.0);

        assert!(matches!(
            run(&off, &intent(LotMode::Fixed { lots: 1.0 })),
            PlanLine::Skipped {
                reason: SkipReason::AlgoTradingOff,
                ..
            }
        ));

        let mut bad = intent(LotMode::Fixed { lots: 1.0 });
        bad.sl = Some(1.2);
        assert!(matches!(
            run(&ok, &bad),
            PlanLine::Skipped {
                reason: SkipReason::InvalidStops(_),
                ..
            }
        ));

        let mut nosym = intent(LotMode::Fixed { lots: 1.0 });
        nosym.symbol = "GBPJPY".into();
        assert!(matches!(
            run(&ok, &nosym),
            PlanLine::Skipped {
                reason: SkipReason::SymbolNotFound,
                ..
            }
        ));
    }

    #[test]
    fn risk_rules_block_oversized_order() {
        let syms = vec!["EURUSD".to_string()];
        let spec = test_spec();
        let t = tick("EURUSD");
        let k = "k".to_string();
        let a = account(100_000.0);
        let rules = RiskRules {
            max_risk_per_trade_pct: Some(1.0),
            daily_loss: Some(Limit::Percent(5.0)),
            on_breach: BreachAction::BlockNewOrders,
            ..RiskRules::new(100_000.0)
        };
        let st = RiskState::start(&a, 0);
        let rep = evaluate(&rules, &st, &a);
        let ctx = AccountContext {
            key: &k,
            connected: true,
            account: &a,
            symbols: &syms,
            spec: Some(&spec),
            tick: Some(&t),
            rules: Some(&rules),
            report: Some(&rep),
        };
        // 3 lots * $500 = $1500 > 1% of 100k
        let lines = plan_broadcast(&intent(LotMode::Fixed { lots: 3.0 }), &[ctx]);
        assert!(matches!(
            &lines[0],
            PlanLine::Skipped {
                reason: SkipReason::Risk(_),
                ..
            }
        ));
    }

    #[test]
    fn stops_must_be_finite_and_positive() {
        assert!(validate_stops(Side::Buy, 1.1, Some(f64::NAN), None).is_err());
        assert!(
            validate_stops(Side::Buy, 1.1, Some(0.0), None).is_err(),
            "SL 0 means no stop in MT5"
        );
        assert!(validate_stops(Side::Sell, 1.1, None, Some(f64::NEG_INFINITY)).is_err());
        assert!(validate_stops(Side::Buy, f64::NAN, None, None).is_err());
        assert!(validate_stops(Side::Buy, 1.1, Some(1.0), Some(1.2)).is_ok());
    }

    #[test]
    fn ready_lines_carry_login_into_exec_ops() {
        let syms = vec!["EURUSD".to_string()];
        let spec = test_spec();
        let t = tick("EURUSD");
        let k = "k".to_string();
        let a = account(100_000.0);
        let ctx = AccountContext {
            key: &k,
            connected: true,
            account: &a,
            symbols: &syms,
            spec: Some(&spec),
            tick: Some(&t),
            rules: None,
            report: None,
        };
        let line = plan_broadcast(&intent(LotMode::Fixed { lots: 1.0 }), &[ctx]).remove(0);
        let exec = line.to_exec().expect("ready");
        assert_eq!(exec.expected_login, 5000001);
        assert_eq!(exec.expected_server, "Demo-Server");
        assert_eq!(exec.key, "k");
    }

    #[test]
    fn pending_kinds() {
        assert_eq!(
            pending_kind(Side::Buy, EntryKind::Limit { price: 1.0 }),
            PendingKind::BuyLimit
        );
        assert_eq!(
            pending_kind(Side::Sell, EntryKind::Stop { price: 1.0 }),
            PendingKind::SellStop
        );
    }
}
