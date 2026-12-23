//! T07: risk enforcement loop. Pure: takes snapshots, returns actions.
//!
//! * Keeps one `RiskState` per account (persisted via config), keyed by account
//!   (login + server) and terminal. Switching a terminal between accounts, or removing
//!   it, never mixes numbers and never loses an account's anchor or latch.
//! * Logs level transitions (Ok/Warning/Breached).
//! * `FlattenAndBlock`: on the transition into Breached, emits one `Flatten`
//!   action, latched until the server day changes or the user re-arms. The latch
//!   is persisted, so restarting the app cannot flatten the same breach twice.
//!   Flatten is never repeated while an account stays breached (no trade retries).
//!   "Breached" is persisted too: a restart is not a new breach.
//! * Rules belong to the account they were saved for. If another account logs in
//!   on the same terminal, they still warn and block, but never auto-flatten it.
//! * `BlockNewOrders` is enforced by the planner (`pre_trade_check`), not here.

use std::collections::BTreeMap;

use fleet_core::model::{AccountInfo, AccountKey, AccountSnapshot};
use fleet_core::risk::{evaluate, BreachAction, RiskLevel, RiskReport, RiskRules, RiskState};
use serde::{Deserialize, Serialize};

/// Persisted per account: whose state it is, and the state itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskStateEntry {
    pub login: u64,
    pub server: String,
    pub state: RiskState,
    /// Server day on which FlattenAndBlock already fired.
    #[serde(default)]
    pub flattened_day: Option<i64>,
    /// The account was in breach at the last evaluation.
    #[serde(default)]
    pub breached: bool,
}

impl RiskStateEntry {
    fn start(a: &AccountInfo, server_time: i64) -> Self {
        Self {
            login: a.login,
            server: a.server.clone(),
            state: RiskState::start(a, server_time),
            flattened_day: None,
            breached: false,
        }
    }

    pub fn is_latched(&self) -> bool {
        self.flattened_day.is_some()
    }
}

/// The account a terminal's rules were saved for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountId {
    pub login: u64,
    pub server: String,
}

impl AccountId {
    pub fn of(a: &AccountInfo) -> Self {
        Self {
            login: a.login,
            server: a.server.clone(),
        }
    }

    /// Key of this account's entry in `AppConfig::risk_state`. Includes the terminal,
    /// so two terminals on one account (with different rules) do not disturb each other.
    pub fn state_key(&self, terminal: &AccountKey) -> String {
        format!("{}@{}|{terminal}", self.login, self.server)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RiskAction {
    Log {
        key: AccountKey,
        message: String,
        is_error: bool,
    },
    /// Close all positions and cancel pending orders on this account, without a dialog.
    Flatten { key: AccountKey },
    /// The persisted state changed and should be saved.
    StateChanged,
}

#[derive(Default)]
pub struct RiskTracker {
    pub reports: BTreeMap<AccountKey, RiskReport>,
    levels: BTreeMap<AccountKey, RiskLevel>,
    /// Account last seen on each terminal.
    current: BTreeMap<AccountKey, AccountId>,
}

impl RiskTracker {
    pub fn report(&self, key: &AccountKey) -> Option<&RiskReport> {
        self.reports.get(key)
    }

    pub fn forget(&mut self, key: &AccountKey) {
        self.reports.remove(key);
        self.levels.remove(key);
    }

    /// `rules_match_account`: the rules were saved for the account now logged in.
    /// Automatic flatten is refused otherwise.
    pub fn on_snapshot(
        &mut self,
        key: &AccountKey,
        snap: &AccountSnapshot,
        rules: Option<&RiskRules>,
        entry: &mut Option<RiskStateEntry>,
        rules_match_account: bool,
    ) -> Vec<RiskAction> {
        let mut out = Vec::new();
        let a = &snap.account;
        if a.login == 0 {
            return out;
        }
        let log = |out: &mut Vec<RiskAction>, message: String, is_error: bool| {
            out.push(RiskAction::Log {
                key: key.clone(),
                message,
                is_error,
            });
        };

        let id = AccountId::of(a);
        let previous = self.current.insert(key.clone(), id.clone());
        if previous.is_some_and(|p| p != id) {
            self.forget(key);
            log(
                &mut out,
                "terminal switched accounts; now tracking the new account".into(),
                true,
            );
        }
        match entry {
            Some(e) if e.login == a.login && e.server == a.server => {
                let before = e.state;
                e.state.update(a, snap.server_time);
                if e.state != before {
                    out.push(RiskAction::StateChanged);
                }
            }
            _ => {
                *entry = Some(RiskStateEntry::start(a, snap.server_time));
                out.push(RiskAction::StateChanged);
            }
        }
        let entry = entry.as_mut().expect("set above");
        let state = entry.state;

        // A new server day un-latches automatic flatten.
        if entry.flattened_day.is_some_and(|d| d != state.day) {
            entry.flattened_day = None;
            out.push(RiskAction::StateChanged);
        }

        let Some(rules) = rules else {
            self.reports.remove(key);
            self.levels.remove(key);
            entry.breached = false;
            return out;
        };
        let report = evaluate(rules, &state, a);
        let prev = self
            .levels
            .insert(key.clone(), report.level)
            .unwrap_or(RiskLevel::Ok);
        if report.level != prev {
            let reasons = report.reasons.join("; ");
            match report.level {
                RiskLevel::Ok => log(&mut out, "risk back to normal".into(), false),
                RiskLevel::Warning => log(&mut out, format!("risk warning: {reasons}"), true),
                RiskLevel::Breached => {
                    log(&mut out, format!("RISK LIMIT BREACHED: {reasons}"), true)
                }
            }
        }
        let was_breached = entry.breached;
        entry.breached = report.level == RiskLevel::Breached;
        if entry.breached != was_breached {
            out.push(RiskAction::StateChanged);
        }
        if entry.breached
            && !was_breached
            && rules.on_breach == BreachAction::FlattenAndBlock
            && !entry.is_latched()
        {
            if rules_match_account {
                entry.flattened_day = Some(state.day);
                out.push(RiskAction::StateChanged);
                log(
                    &mut out,
                    "auto-flatten: closing all positions and cancelling pending orders".into(),
                    true,
                );
                out.push(RiskAction::Flatten { key: key.clone() });
            } else {
                log(
                    &mut out,
                    "auto-flatten NOT done: these rules were saved for another account; \
                     review and save them under Risk"
                        .into(),
                    true,
                );
            }
        }
        self.reports.insert(key.clone(), report);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_core::risk::Limit;

    const DAY: i64 = 86_400;

    fn snap(login: u64, equity: f64, t: i64) -> AccountSnapshot {
        AccountSnapshot {
            account: AccountInfo {
                login,
                server: "Demo-Server".into(),
                balance: 100_000.0,
                equity,
                ..Default::default()
            },
            server_time: t,
            ..Default::default()
        }
    }

    /// Like `snap`, with the loss (or gain) realised: balance == equity.
    fn flat(login: u64, equity: f64, t: i64) -> AccountSnapshot {
        let mut s = snap(login, equity, t);
        s.account.balance = equity;
        s
    }

    fn rules(action: BreachAction) -> RiskRules {
        RiskRules {
            daily_loss: Some(Limit::Percent(5.0)),
            on_breach: action,
            ..RiskRules::new(100_000.0)
        }
    }

    fn flattens(actions: &[RiskAction]) -> usize {
        actions
            .iter()
            .filter(|a| matches!(a, RiskAction::Flatten { .. }))
            .count()
    }

    #[test]
    fn transitions_are_logged_and_flatten_fires_once_per_breach() {
        let mut t = RiskTracker::default();
        let k = "k".to_string();
        let r = rules(BreachAction::FlattenAndBlock);
        let mut e = None;
        t.on_snapshot(&k, &snap(1, 100_000.0, 10 * DAY), Some(&r), &mut e, true);
        let warn = t.on_snapshot(&k, &snap(1, 95_800.0, 10 * DAY + 1), Some(&r), &mut e, true);
        assert!(warn
            .iter()
            .any(|a| matches!(a, RiskAction::Log { message, .. } if message.contains("warning"))));
        let breach = t.on_snapshot(&k, &snap(1, 94_900.0, 10 * DAY + 2), Some(&r), &mut e, true);
        assert_eq!(flattens(&breach), 1);
        // Still breached, or breached again the same day after recovering: no second flatten.
        assert_eq!(
            flattens(&t.on_snapshot(&k, &snap(1, 94_000.0, 10 * DAY + 3), Some(&r), &mut e, true)),
            0
        );
        t.on_snapshot(&k, &snap(1, 99_000.0, 10 * DAY + 4), Some(&r), &mut e, true);
        assert_eq!(
            flattens(&t.on_snapshot(&k, &snap(1, 94_000.0, 10 * DAY + 5), Some(&r), &mut e, true)),
            0
        );
        assert!(e.as_ref().unwrap().is_latched());
    }

    #[test]
    fn new_server_day_unlatches() {
        let mut t = RiskTracker::default();
        let k = "k".to_string();
        let r = rules(BreachAction::FlattenAndBlock);
        let mut e = None;
        t.on_snapshot(&k, &snap(1, 100_000.0, 10 * DAY), Some(&r), &mut e, true);
        assert_eq!(
            flattens(&t.on_snapshot(&k, &snap(1, 94_000.0, 10 * DAY + 1), Some(&r), &mut e, true)),
            1
        );
        // Positions closed; next day the anchor resets, the latch clears and a fresh
        // breach can fire again.
        t.on_snapshot(&k, &flat(1, 94_000.0, 11 * DAY + 1), Some(&r), &mut e, true);
        assert!(!e.as_ref().unwrap().is_latched());
        assert_eq!(
            flattens(&t.on_snapshot(&k, &flat(1, 88_900.0, 11 * DAY + 2), Some(&r), &mut e, true)),
            1
        );
    }

    #[test]
    fn still_breached_on_a_new_day_does_not_flatten_again() {
        let mut t = RiskTracker::default();
        let k = "k".to_string();
        let r = rules(BreachAction::FlattenAndBlock);
        let mut e = None;
        t.on_snapshot(&k, &snap(1, 100_000.0, 10 * DAY), Some(&r), &mut e, true);
        t.on_snapshot(&k, &snap(1, 94_000.0, 10 * DAY + 1), Some(&r), &mut e, true);
        // Balance is still 100k, so the new anchor keeps the account breached.
        let acts = t.on_snapshot(&k, &snap(1, 94_000.0, 11 * DAY), Some(&r), &mut e, true);
        assert_eq!(flattens(&acts), 0);
    }

    #[test]
    fn restart_does_not_repeat_the_flatten() {
        let k = "k".to_string();
        let r = rules(BreachAction::FlattenAndBlock);
        let mut e = None;
        let mut t = RiskTracker::default();
        t.on_snapshot(&k, &snap(1, 100_000.0, 0), Some(&r), &mut e, true);
        t.on_snapshot(&k, &snap(1, 94_000.0, 1), Some(&r), &mut e, true);
        // New process: tracker is empty, the entry comes back from the config file.
        let json = serde_json::to_string(&e).unwrap();
        let mut e: Option<RiskStateEntry> = serde_json::from_str(&json).unwrap();
        let mut t = RiskTracker::default();
        let acts = t.on_snapshot(&k, &snap(1, 94_000.0, 2), Some(&r), &mut e, true);
        assert_eq!(flattens(&acts), 0);
    }

    #[test]
    fn rearm_during_a_breach_waits_for_recovery_even_after_restart() {
        let k = "k".to_string();
        let r = rules(BreachAction::FlattenAndBlock);
        let mut e = None;
        let mut t = RiskTracker::default();
        t.on_snapshot(&k, &snap(1, 100_000.0, 0), Some(&r), &mut e, true);
        t.on_snapshot(&k, &snap(1, 94_000.0, 1), Some(&r), &mut e, true);
        e.as_mut().unwrap().flattened_day = None;
        let mut t = RiskTracker::default();
        let acts = t.on_snapshot(&k, &snap(1, 94_000.0, 2), Some(&r), &mut e, true);
        assert_eq!(flattens(&acts), 0);
        t.on_snapshot(&k, &snap(1, 99_000.0, 3), Some(&r), &mut e, true);
        let acts = t.on_snapshot(&k, &snap(1, 94_000.0, 4), Some(&r), &mut e, true);
        assert_eq!(flattens(&acts), 1);
    }

    #[test]
    fn rearm_allows_another_flatten() {
        let mut t = RiskTracker::default();
        let k = "k".to_string();
        let r = rules(BreachAction::FlattenAndBlock);
        let mut e = None;
        t.on_snapshot(&k, &snap(1, 100_000.0, 0), Some(&r), &mut e, true);
        t.on_snapshot(&k, &snap(1, 94_000.0, 1), Some(&r), &mut e, true);
        t.on_snapshot(&k, &snap(1, 99_000.0, 2), Some(&r), &mut e, true);
        e.as_mut().unwrap().flattened_day = None;
        assert_eq!(
            flattens(&t.on_snapshot(&k, &snap(1, 94_000.0, 3), Some(&r), &mut e, true)),
            1
        );
    }

    #[test]
    fn warn_and_block_modes_never_flatten() {
        for action in [BreachAction::Warn, BreachAction::BlockNewOrders] {
            let mut t = RiskTracker::default();
            let k = "k".to_string();
            let mut e = None;
            t.on_snapshot(
                &k,
                &snap(1, 100_000.0, 0),
                Some(&rules(action)),
                &mut e,
                true,
            );
            assert_eq!(
                flattens(&t.on_snapshot(
                    &k,
                    &snap(1, 90_000.0, 1),
                    Some(&rules(action)),
                    &mut e,
                    true
                )),
                0
            );
            assert_eq!(t.report(&k).unwrap().level, RiskLevel::Breached);
        }
    }

    #[test]
    fn account_switch_restarts_state_instead_of_mixing() {
        let mut t = RiskTracker::default();
        let k = "k".to_string();
        let r = rules(BreachAction::FlattenAndBlock);
        let mut e = None;
        t.on_snapshot(&k, &snap(1, 100_000.0, 0), Some(&r), &mut e, true);
        // A smaller account logs in on the same terminal: its own anchor, so no breach.
        let acts = t.on_snapshot(&k, &flat(2, 50_000.0, 1), Some(&r), &mut e, false);
        assert_eq!(flattens(&acts), 0);
        assert_eq!(t.report(&k).unwrap().level, RiskLevel::Ok);
        assert_eq!(e.as_ref().unwrap().login, 2);
        assert!(acts
            .iter()
            .any(|a| matches!(a, RiskAction::Log { message, .. } if message.contains("switched"))));
    }

    #[test]
    fn rules_of_another_account_never_flatten() {
        let mut t = RiskTracker::default();
        let k = "k".to_string();
        let r = RiskRules {
            max_drawdown: Some(Limit::Percent(10.0)),
            ..rules(BreachAction::FlattenAndBlock)
        };
        let mut e = None;
        t.on_snapshot(&k, &snap(1, 100_000.0, 0), Some(&r), &mut e, true);
        // 50k account against a 100k static drawdown rule: breached at once.
        let acts = t.on_snapshot(&k, &flat(2, 50_000.0, 1), Some(&r), &mut e, false);
        assert_eq!(t.report(&k).unwrap().level, RiskLevel::Breached);
        assert_eq!(flattens(&acts), 0);
        assert!(!e.unwrap().is_latched());
        assert!(acts
            .iter()
            .any(|a| matches!(a, RiskAction::Log { message, .. } if message.contains("NOT done"))));
    }

    #[test]
    fn no_rules_means_no_report() {
        let mut t = RiskTracker::default();
        let k = "k".to_string();
        let mut e = None;
        let acts = t.on_snapshot(&k, &snap(1, 1.0, 0), None, &mut e, true);
        assert!(t.report(&k).is_none());
        assert!(acts.contains(&RiskAction::StateChanged));
    }
}
