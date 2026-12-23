//! Per-account risk rules in the style prop firms use.
//!
//! * Daily loss: measured from the day anchor = max(balance, equity) at the
//!   start of the trade-server day. Limit is % of the *initial* account size
//!   or a fixed money amount.
//! * Max drawdown: static (from initial balance) or trailing (from peak equity).
//!
//! Prop firms differ; the user configures numbers to match their firm. The
//! engine only measures and decides; the bridge/UI perform the actions.

use serde::{Deserialize, Serialize};

use crate::model::AccountInfo;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Limit {
    /// Percent of the account's initial size.
    Percent(f64),
    /// Account currency.
    Money(f64),
}

impl Limit {
    pub fn to_money(self, initial_balance: f64) -> f64 {
        match self {
            Limit::Percent(p) => initial_balance * p / 100.0,
            Limit::Money(m) => m,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BreachAction {
    /// Only show it.
    Warn,
    /// Refuse new orders from mt5-fleet on this account.
    BlockNewOrders,
    /// Close all positions, cancel pending orders, then block. Opt-in only.
    FlattenAndBlock,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskRules {
    /// Initial account size the % limits refer to (e.g. 100000 for a 100k account).
    pub initial_balance: f64,
    pub daily_loss: Option<Limit>,
    pub max_drawdown: Option<Limit>,
    #[serde(default)]
    pub trailing_drawdown: bool,
    /// Max money at risk (entry->SL) for one new order, % of equity.
    pub max_risk_per_trade_pct: Option<f64>,
    /// Require an SL on every new order.
    #[serde(default)]
    pub require_stop_loss: bool,
    /// Fraction of a limit at which the level becomes `Warning` (default 0.8).
    #[serde(default = "default_warn_ratio")]
    pub warn_ratio: f64,
    pub on_breach: BreachAction,
}

fn default_warn_ratio() -> f64 {
    0.8
}

impl RiskRules {
    pub fn new(initial_balance: f64) -> Self {
        Self {
            initial_balance,
            daily_loss: None,
            max_drawdown: None,
            trailing_drawdown: false,
            max_risk_per_trade_pct: None,
            require_stop_loss: false,
            warn_ratio: default_warn_ratio(),
            on_breach: BreachAction::Warn,
        }
    }
}

/// Persisted per-account state the rules need between snapshots.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RiskState {
    /// Server day (unix seconds / 86400) the anchor belongs to.
    pub day: i64,
    /// max(balance, equity) at the first snapshot of `day`.
    pub day_anchor: f64,
    /// Highest equity ever seen (for trailing drawdown).
    pub peak_equity: f64,
}

impl RiskState {
    pub fn start(account: &AccountInfo, server_time: i64) -> Self {
        Self {
            day: server_day(server_time),
            day_anchor: account.balance.max(account.equity),
            peak_equity: account.equity.max(account.balance),
        }
    }

    /// Call on every snapshot. Resets the anchor on a new server day.
    pub fn update(&mut self, account: &AccountInfo, server_time: i64) {
        let day = server_day(server_time);
        // Only forward: the server clock is a symbol's last tick time and can step back.
        if day > self.day {
            self.day = day;
            self.day_anchor = account.balance.max(account.equity);
        }
        if account.equity > self.peak_equity {
            self.peak_equity = account.equity;
        }
    }
}

pub fn server_day(server_time: i64) -> i64 {
    server_time.div_euclid(86_400)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Ok,
    Warning,
    Breached,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Money lost so far against this limit (>= 0).
    pub used: f64,
    pub limit: f64,
}

impl Usage {
    pub fn ratio(&self) -> f64 {
        if self.limit > 0.0 {
            self.used / self.limit
        } else {
            0.0
        }
    }
    /// Money left before the limit is hit.
    pub fn remaining(&self) -> f64 {
        (self.limit - self.used).max(0.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskReport {
    pub level: RiskLevel,
    pub daily: Option<Usage>,
    pub drawdown: Option<Usage>,
    pub reasons: Vec<String>,
}

pub fn evaluate(rules: &RiskRules, state: &RiskState, account: &AccountInfo) -> RiskReport {
    let mut level = RiskLevel::Ok;
    let mut reasons = Vec::new();
    let mut check = |name: &str, u: Usage| {
        if u.limit <= 0.0 {
            return;
        }
        let r = u.ratio();
        if r >= 1.0 {
            level = level.max(RiskLevel::Breached);
            reasons.push(format!(
                "{name} limit breached ({:.2} / {:.2})",
                u.used, u.limit
            ));
        } else if r >= rules.warn_ratio {
            level = level.max(RiskLevel::Warning);
            reasons.push(format!("{name} at {:.0}% of limit", r * 100.0));
        }
    };

    let daily = rules.daily_loss.map(|l| Usage {
        used: (state.day_anchor - account.equity).max(0.0),
        limit: l.to_money(rules.initial_balance),
    });
    if let Some(u) = daily {
        check("Daily loss", u);
    }

    let drawdown = rules.max_drawdown.map(|l| {
        let base = if rules.trailing_drawdown {
            state.peak_equity
        } else {
            rules.initial_balance
        };
        Usage {
            used: (base - account.equity).max(0.0),
            limit: l.to_money(rules.initial_balance),
        }
    });
    if let Some(u) = drawdown {
        check("Max drawdown", u);
    }

    RiskReport {
        level,
        daily,
        drawdown,
        reasons,
    }
}

/// Why a new order is refused on an account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PreTradeBlock {
    Breached,
    MissingStopLoss,
    RiskPerTradeTooHigh {
        risk: f64,
        max: f64,
    },
    /// The order's stop-loss risk alone would exceed what is left of a limit.
    ExceedsRemaining {
        risk: f64,
        remaining: f64,
    },
}

impl std::fmt::Display for PreTradeBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Breached => write!(f, "risk limit already breached"),
            Self::MissingStopLoss => write!(f, "stop loss required"),
            Self::RiskPerTradeTooHigh { risk, max } => {
                write!(f, "trade risk {risk:.2} > max {max:.2}")
            }
            Self::ExceedsRemaining { risk, remaining } => {
                write!(f, "trade risk {risk:.2} > remaining limit {remaining:.2}")
            }
        }
    }
}

/// `stop_risk_money`: loss if the new order hits its SL (None when no SL).
pub fn pre_trade_check(
    rules: &RiskRules,
    report: &RiskReport,
    equity: f64,
    stop_risk_money: Option<f64>,
) -> Result<(), PreTradeBlock> {
    if report.level == RiskLevel::Breached && rules.on_breach != BreachAction::Warn {
        return Err(PreTradeBlock::Breached);
    }
    let risk = match stop_risk_money {
        Some(r) => r,
        None if rules.require_stop_loss => return Err(PreTradeBlock::MissingStopLoss),
        None => return Ok(()),
    };
    if let Some(pct) = rules.max_risk_per_trade_pct {
        let max = equity * pct / 100.0;
        if risk > max + 1e-9 {
            return Err(PreTradeBlock::RiskPerTradeTooHigh { risk, max });
        }
    }
    if rules.on_breach != BreachAction::Warn {
        for u in [report.daily, report.drawdown].into_iter().flatten() {
            if risk > u.remaining() + 1e-9 {
                return Err(PreTradeBlock::ExceedsRemaining {
                    risk,
                    remaining: u.remaining(),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(balance: f64, equity: f64) -> AccountInfo {
        AccountInfo {
            balance,
            equity,
            ..Default::default()
        }
    }

    fn prop_rules() -> RiskRules {
        RiskRules {
            daily_loss: Some(Limit::Percent(5.0)),
            max_drawdown: Some(Limit::Percent(10.0)),
            on_breach: BreachAction::BlockNewOrders,
            ..RiskRules::new(100_000.0)
        }
    }

    const DAY: i64 = 86_400;

    #[test]
    fn daily_anchor_uses_higher_of_balance_and_equity_and_resets() {
        let mut st = RiskState::start(&acct(100_000.0, 101_000.0), 10 * DAY + 5);
        assert_eq!(st.day_anchor, 101_000.0);
        st.update(&acct(100_000.0, 99_000.0), 10 * DAY + 500);
        assert_eq!(st.day_anchor, 101_000.0, "same day keeps anchor");
        st.update(&acct(99_500.0, 99_000.0), 11 * DAY + 1);
        assert_eq!(st.day_anchor, 99_500.0, "new day re-anchors");
        st.update(&acct(90_000.0, 90_000.0), 10 * DAY + 900);
        assert_eq!((st.day, st.day_anchor), (11, 99_500.0), "never steps back");
    }

    #[test]
    fn levels() {
        let rules = prop_rules();
        let st = RiskState::start(&acct(100_000.0, 100_000.0), 0);
        assert_eq!(
            evaluate(&rules, &st, &acct(100_000.0, 98_000.0)).level,
            RiskLevel::Ok
        );
        let warn = evaluate(&rules, &st, &acct(100_000.0, 95_800.0));
        assert_eq!(warn.level, RiskLevel::Warning);
        assert!((warn.daily.unwrap().used - 4_200.0).abs() < 1e-6);
        assert_eq!(
            evaluate(&rules, &st, &acct(100_000.0, 95_000.0)).level,
            RiskLevel::Breached
        );
    }

    #[test]
    fn trailing_drawdown_follows_peak() {
        let mut rules = prop_rules();
        rules.daily_loss = None;
        rules.trailing_drawdown = true;
        let mut st = RiskState::start(&acct(100_000.0, 100_000.0), 0);
        st.update(&acct(108_000.0, 108_000.0), 1);
        let r = evaluate(&rules, &st, &acct(108_000.0, 98_500.0));
        assert_eq!(r.level, RiskLevel::Warning); // 9_500 of 10_000
        rules.trailing_drawdown = false;
        assert_eq!(
            evaluate(&rules, &st, &acct(108_000.0, 98_500.0)).level,
            RiskLevel::Ok
        ); // 1_500 of 10_000
    }

    #[test]
    fn pre_trade_blocks() {
        let mut rules = prop_rules();
        rules.max_risk_per_trade_pct = Some(2.0);
        rules.require_stop_loss = true;
        let st = RiskState::start(&acct(100_000.0, 100_000.0), 0);
        let rep = evaluate(&rules, &st, &acct(100_000.0, 97_000.0)); // 3k daily used, 2k left
        assert_eq!(
            pre_trade_check(&rules, &rep, 97_000.0, None),
            Err(PreTradeBlock::MissingStopLoss)
        );
        assert!(matches!(
            pre_trade_check(&rules, &rep, 97_000.0, Some(2_500.0)),
            Err(PreTradeBlock::RiskPerTradeTooHigh { .. })
        ));
        assert!(matches!(
            pre_trade_check(&rules, &rep, 97_000.0, Some(1_900.0)),
            Ok(())
        ));
        // 2% of 97k = 1_940: just above is refused even though 2k of daily is left.
        assert!(matches!(
            pre_trade_check(&rules, &rep, 97_000.0, Some(1_940.1)),
            Err(PreTradeBlock::RiskPerTradeTooHigh { .. })
        ));
        rules.max_risk_per_trade_pct = None;
        assert!(matches!(
            pre_trade_check(&rules, &rep, 97_000.0, Some(2_100.0)),
            Err(PreTradeBlock::ExceedsRemaining { .. })
        ));
        rules.max_risk_per_trade_pct = Some(2.0);
        let rep2 = evaluate(&rules, &st, &acct(100_000.0, 98_500.0)); // 1.5k used -> 3.5k left
        assert!(pre_trade_check(&rules, &rep2, 98_500.0, Some(1_900.0)).is_ok());
        let breached = evaluate(&rules, &st, &acct(100_000.0, 94_000.0));
        assert_eq!(
            pre_trade_check(&rules, &breached, 94_000.0, Some(10.0)),
            Err(PreTradeBlock::Breached)
        );
    }

    #[test]
    fn warn_mode_never_blocks_on_breach() {
        let mut rules = prop_rules();
        rules.on_breach = BreachAction::Warn;
        let st = RiskState::start(&acct(100_000.0, 100_000.0), 0);
        let breached = evaluate(&rules, &st, &acct(100_000.0, 94_000.0));
        assert!(pre_trade_check(&rules, &breached, 94_000.0, Some(10.0)).is_ok());
    }
}
