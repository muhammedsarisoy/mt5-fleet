//! T06 model: order ticket form, plan building from live state, and the
//! "did the plan change since the user saw it" check. No egui here.

use std::time::{Duration, Instant};

use fleet_core::model::{AccountKey, Side};
use fleet_core::plan::{
    plan_broadcast, AccountContext, EntryKind, OrderIntent, PlanLine, SkipReason,
};
use fleet_core::protocol::Op;
use fleet_core::risk::pre_trade_check;
use fleet_core::sizing::LotMode;

use crate::config::AppConfig;
use crate::risk_loop::RiskTracker;
use crate::state::FleetState;

/// Ticks older than this are not used to price a market order.
pub const MAX_TICK_AGE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EntryChoice {
    #[default]
    Market,
    Limit,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LotChoice {
    #[default]
    Fixed,
    EquityProportional,
    RiskPercent,
}

/// Raw text inputs of the ticket (what the user typed).
#[derive(Debug, Clone, PartialEq)]
pub struct TicketForm {
    pub symbol: String,
    pub side: Side,
    pub entry: EntryChoice,
    pub price: String,
    pub sl: String,
    pub tp: String,
    pub lot: LotChoice,
    pub lots: String,
    pub reference_equity: String,
    pub risk_percent: String,
    pub comment: String,
}

impl Default for TicketForm {
    fn default() -> Self {
        Self {
            symbol: "EURUSD".into(),
            side: Side::Buy,
            entry: EntryChoice::Market,
            price: String::new(),
            sl: String::new(),
            tp: String::new(),
            lot: LotChoice::Fixed,
            lots: "0.10".into(),
            reference_equity: "100000".into(),
            risk_percent: "0.5".into(),
            comment: "mt5-fleet".into(),
        }
    }
}

fn num(name: &str, s: &str) -> Result<f64, String> {
    let t = s.trim().replace(',', ".");
    let v: f64 = t
        .parse()
        .map_err(|_| format!("{name}: '{s}' is not a number"))?;
    if !(v.is_finite() && v > 0.0) {
        return Err(format!("{name} must be > 0"));
    }
    Ok(v)
}

fn opt_num(name: &str, s: &str) -> Result<Option<f64>, String> {
    if s.trim().is_empty() {
        Ok(None)
    } else {
        num(name, s).map(Some)
    }
}

impl TicketForm {
    pub fn to_intent(&self, magic: u64, deviation_points: u32) -> Result<OrderIntent, String> {
        let symbol = self.symbol.trim().to_string();
        if symbol.is_empty() {
            return Err("symbol is empty".into());
        }
        let entry = match self.entry {
            EntryChoice::Market => EntryKind::Market,
            EntryChoice::Limit => EntryKind::Limit {
                price: num("price", &self.price)?,
            },
            EntryChoice::Stop => EntryKind::Stop {
                price: num("price", &self.price)?,
            },
        };
        let lot_mode = match self.lot {
            LotChoice::Fixed => LotMode::Fixed {
                lots: num("lots", &self.lots)?,
            },
            LotChoice::EquityProportional => LotMode::EquityProportional {
                base_lots: num("lots", &self.lots)?,
                reference_equity: num("reference equity", &self.reference_equity)?,
            },
            LotChoice::RiskPercent => {
                let percent = num("risk %", &self.risk_percent)?;
                if percent > 10.0 {
                    return Err("risk % above 10 is refused".into());
                }
                LotMode::RiskPercent { percent }
            }
        };
        let sl = opt_num("SL", &self.sl)?;
        if matches!(lot_mode, LotMode::RiskPercent { .. }) && sl.is_none() {
            return Err("risk-% sizing needs an SL".into());
        }
        Ok(OrderIntent {
            symbol,
            side: self.side,
            entry,
            sl,
            tp: opt_num("TP", &self.tp)?,
            lot_mode,
            deviation_points,
            magic,
            comment: self.comment.chars().take(31).collect(),
        })
    }
}

/// Builds the per-account plan from current state. Market orders only use ticks
/// younger than `MAX_TICK_AGE` (older ones show up as `MissingMarketData`).
pub fn build_plan(
    intent: &OrderIntent,
    keys: &[AccountKey],
    state: &FleetState,
    cfg: &AppConfig,
    risk: &RiskTracker,
    now: Instant,
) -> Vec<PlanLine> {
    let empty: Vec<String> = Vec::new();
    let mut ctxs = Vec::new();
    let mut accounts = Vec::new();
    for k in keys {
        if let Some(a) = state.accounts.get(k) {
            accounts.push((k, a));
        }
    }
    let default_account = Default::default();
    for (k, a) in &accounts {
        let snap_ok = a.snapshot.is_some() && !a.is_stale(now);
        let account = a
            .snapshot
            .as_ref()
            .map(|s| &s.account)
            .unwrap_or(&default_account);
        let resolved = fleet_core::plan::resolved_symbol(intent, &a.symbols);
        let spec = resolved.as_ref().and_then(|s| a.specs.get(s));
        let tick = resolved
            .as_ref()
            .and_then(|s| a.ticks.get(s))
            .filter(|(_, at)| now.saturating_duration_since(*at) <= MAX_TICK_AGE)
            .map(|(t, _)| t);
        ctxs.push(AccountContext {
            key: k,
            // Rules without a current report cannot be checked: treat as not ready.
            connected: a.is_connected()
                && snap_ok
                && (!cfg.risk.contains_key(*k) || risk.report(k).is_some()),
            account,
            symbols: if a.symbols.is_empty() {
                &empty
            } else {
                &a.symbols
            },
            spec,
            tick,
            rules: cfg.risk.get(*k),
            report: risk.report(k),
        });
    }
    let mut plan = plan_broadcast(intent, &ctxs);
    let dup = state.duplicates(keys, now);
    // One account, one order: the rules of all its selected terminals apply to it, even
    // if a twin terminal could not trade itself.
    for (twin, kept) in &dup {
        let Some(rules) = cfg.risk.get(twin) else {
            continue;
        };
        // Snapshots of the two terminals can differ slightly: use the lower equity.
        let equity = [twin, kept]
            .into_iter()
            .filter_map(|k| state.accounts[k].snapshot.as_ref())
            .map(|s| s.account.equity)
            .fold(f64::INFINITY, f64::min);
        for l in &mut plan {
            let PlanLine::Ready { key, stop_risk, .. } = &*l else {
                continue;
            };
            if key != kept {
                continue;
            }
            let block = match risk.report(twin) {
                Some(r) => pre_trade_check(rules, r, equity, *stop_risk)
                    .err()
                    .map(|b| b.to_string()),
                None => Some("no current risk data".into()),
            };
            if let Some(b) = block {
                let why = format!("{b} (rule of {})", state.label(twin));
                *l = PlanLine::Skipped {
                    key: kept.clone(),
                    reason: SkipReason::Risk(why),
                };
            }
        }
    }
    for l in &mut plan {
        let key = l.key().clone();
        if dup.contains_key(&key) {
            *l = PlanLine::Skipped {
                key,
                reason: SkipReason::DuplicateAccount,
            };
        } else if matches!(
            l,
            PlanLine::Skipped {
                reason: SkipReason::SymbolNotFound,
                ..
            }
        ) && !state.accounts[&key].symbols_loaded
        {
            // The symbol list has not arrived yet.
            *l = PlanLine::Skipped {
                key,
                reason: SkipReason::MissingMarketData,
            };
        }
    }
    plan
}

/// True when the plan about to be sent is not what the user confirmed. Accounts,
/// symbol, volume, stops and pending prices must be identical. Market entries move
/// all the time, so they may drift by the order's own deviation, and the stop-loss
/// risk may grow by at most `MAX_RISK_GROWTH`. `point` gives a symbol's point size.
pub fn plan_changed(
    shown: &[PlanLine],
    fresh: &[PlanLine],
    point: impl Fn(&AccountKey, &str) -> Option<f64>,
) -> bool {
    let ready = |p: &[PlanLine]| -> Vec<PlanLine> {
        p.iter()
            .filter(|l| matches!(l, PlanLine::Ready { .. }))
            .cloned()
            .collect()
    };
    let (a, b) = (ready(shown), ready(fresh));
    a.len() != b.len() || a.iter().zip(&b).any(|(x, y)| line_changed(x, y, &point))
}

/// Stop-loss risk may be up to this factor of the confirmed one.
const MAX_RISK_GROWTH: f64 = 1.1;

fn line_changed(
    shown: &PlanLine,
    fresh: &PlanLine,
    point: &impl Fn(&AccountKey, &str) -> Option<f64>,
) -> bool {
    let (
        PlanLine::Ready {
            key,
            login,
            server,
            symbol,
            entry_price,
            stop_risk,
            op,
            ..
        },
        PlanLine::Ready {
            key: key2,
            login: login2,
            server: server2,
            entry_price: entry2,
            stop_risk: risk2,
            op: op2,
            ..
        },
    ) = (shown, fresh)
    else {
        return true;
    };
    if (key, login, server) != (key2, login2, server2) || op != op2 {
        return true;
    }
    let deviation = match op {
        Op::MarketOrder {
            deviation_points, ..
        } => f64::from(*deviation_points),
        _ => 0.0,
    };
    let p = point(key, symbol).unwrap_or(0.0);
    let moved = (entry_price - entry2).abs() > (deviation + 0.5) * p + 1e-12;
    let riskier = match (stop_risk, risk2) {
        (Some(a), Some(b)) => *b > a * MAX_RISK_GROWTH + 1e-9,
        (a, b) => a.is_some() != b.is_some(),
    };
    moved || riskier
}

/// Plain-language skip reason for the confirm dialog.
pub fn skip_text(r: &fleet_core::plan::SkipReason) -> String {
    use fleet_core::plan::SkipReason::*;
    match r {
        NotConnected => "not connected or data stale".into(),
        TradingDisabled => "trading disabled on this account".into(),
        AlgoTradingOff => "Algo Trading is off in the terminal".into(),
        DuplicateAccount => "same account as another selected terminal".into(),
        SymbolNotFound => "symbol not available".into(),
        MissingMarketData => "loading prices…".into(),
        InvalidStops(e) => format!("invalid stops: {e}"),
        Sizing(e) => format!("size: {e}"),
        Risk(e) => format!("blocked by risk rule: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_to_intent() {
        let mut f = TicketForm {
            sl: "1.0950".into(),
            tp: "".into(),
            ..Default::default()
        };
        let i = f.to_intent(7, 20).unwrap();
        assert_eq!(i.sl, Some(1.095));
        assert_eq!(i.tp, None);
        assert_eq!(i.magic, 7);
        assert!(matches!(i.lot_mode, LotMode::Fixed { lots } if (lots - 0.1).abs() < 1e-12));

        f.lots = "0,25".into();
        assert!(
            matches!(f.to_intent(0, 0).unwrap().lot_mode, LotMode::Fixed { lots } if (lots - 0.25).abs() < 1e-12)
        );

        f.entry = EntryChoice::Limit;
        assert!(f.to_intent(0, 0).is_err(), "limit needs a price");
        f.price = "1.08".into();
        assert!(
            matches!(f.to_intent(0, 0).unwrap().entry, EntryKind::Limit { price } if price == 1.08)
        );
    }

    #[test]
    fn form_rejects_bad_numbers_and_unsafe_risk() {
        let mut f = TicketForm {
            lots: "abc".into(),
            ..Default::default()
        };
        assert!(f.to_intent(0, 0).is_err());
        f.lots = "-1".into();
        assert!(f.to_intent(0, 0).is_err());
        f.lots = "NaN".into();
        assert!(f.to_intent(0, 0).is_err());
        let mut f = TicketForm {
            lot: LotChoice::RiskPercent,
            ..Default::default()
        };
        assert!(f.to_intent(0, 0).unwrap_err().contains("SL"));
        f.sl = "1.0".into();
        f.risk_percent = "25".into();
        assert!(f.to_intent(0, 0).is_err());
        f.risk_percent = "1".into();
        assert!(f.to_intent(0, 0).is_ok());
        f.sl = "0".into();
        assert!(f.to_intent(0, 0).is_err(), "SL 0 would mean no stop");
    }

    fn ready(key: &str, vol: f64, op: Op) -> PlanLine {
        PlanLine::Ready {
            key: key.into(),
            login: 1,
            server: "S".into(),
            symbol: "EURUSD".into(),
            volume: vol,
            entry_price: 1.1,
            stop_risk: None,
            op,
        }
    }

    fn market() -> Op {
        Op::MarketOrder {
            symbol: "EURUSD".into(),
            side: Side::Buy,
            volume: 1.0,
            sl: None,
            tp: None,
            deviation_points: 20,
            magic: 0,
            comment: String::new(),
        }
    }

    #[test]
    fn plan_change_detection() {
        let a = vec![
            ready("a", 1.0, market()),
            PlanLine::Skipped {
                key: "b".into(),
                reason: fleet_core::plan::SkipReason::MissingMarketData,
            },
        ];
        let point = |_: &AccountKey, _: &str| Some(0.00001);
        let with = |entry: f64, risk: Option<f64>| {
            let mut p = a.clone();
            if let PlanLine::Ready {
                entry_price,
                stop_risk,
                ..
            } = &mut p[0]
            {
                *entry_price = entry;
                *stop_risk = risk;
            }
            p
        };
        assert!(
            !plan_changed(&a, &with(1.10015, None), point),
            "in deviation"
        );
        assert!(
            plan_changed(&a, &with(1.105, None), point),
            "price ran away"
        );
        let risk = |r| with(1.1, Some(r));
        assert!(!plan_changed(&risk(100.0), &risk(105.0), point));
        assert!(plan_changed(&risk(100.0), &risk(120.0), point));
        let mut other_server = a.clone();
        if let PlanLine::Ready { server, .. } = &mut other_server[0] {
            *server = "Other".into();
        }
        assert!(plan_changed(&a, &other_server, point));
        let bigger = vec![
            ready(
                "a",
                2.0,
                Op::MarketOrder {
                    symbol: "EURUSD".into(),
                    side: Side::Buy,
                    volume: 2.0,
                    sl: None,
                    tp: None,
                    deviation_points: 20,
                    magic: 0,
                    comment: String::new(),
                },
            ),
            a[1].clone(),
        ];
        assert!(plan_changed(&a, &bigger, point));
        let b_now_ready = vec![a[0].clone(), ready("b", 1.0, market())];
        assert!(
            plan_changed(&a, &b_now_ready, point),
            "a new receiving account must be confirmed"
        );
    }
}
