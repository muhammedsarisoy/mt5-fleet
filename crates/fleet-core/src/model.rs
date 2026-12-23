//! Plain data models shared by worker protocol, bridge and UI.
//!
//! Prices and volumes are `f64` as MT5 reports them. "No SL/TP" is `None`
//! (the worker maps MT5's `0.0` to JSON `null`).

use serde::{Deserialize, Serialize};

/// Stable identifier of one managed account = one MT5 terminal installation.
/// It is the lower-cased absolute path of that terminal's `terminal64.exe`.
pub type AccountKey = String;

/// Builds the canonical [`AccountKey`] for a terminal executable path.
pub fn account_key(exe_path: &str) -> AccountKey {
    exe_path.trim().replace('/', "\\").to_lowercase()
}

/// A terminal the user added to the fleet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalRef {
    pub key: AccountKey,
    pub exe_path: String,
    /// User-facing name, e.g. "FP 100k #1".
    pub label: String,
    /// Launch with `/portable` (needed when several copies are installed side by side).
    #[serde(default)]
    pub portable: bool,
}

impl TerminalRef {
    pub fn new(exe_path: impl Into<String>, label: impl Into<String>, portable: bool) -> Self {
        let exe_path = exe_path.into();
        Self {
            key: account_key(&exe_path),
            exe_path,
            label: label.into(),
            portable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AccountInfo {
    pub login: u64,
    pub server: String,
    pub name: String,
    pub currency: String,
    pub leverage: u32,
    pub balance: f64,
    pub equity: f64,
    /// Floating PnL of open positions (MT5 `account_info().profit`).
    pub profit: f64,
    pub margin: f64,
    pub margin_free: f64,
    /// Percent; 0.0 when no margin is used.
    pub margin_level: f64,
    /// Account allows trading at all.
    pub trade_allowed: bool,
    /// Terminal "Algo Trading" button is on (required for API orders).
    pub trade_expert: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn sign(self) -> f64 {
        match self {
            Side::Buy => 1.0,
            Side::Sell => -1.0,
        }
    }
    pub fn opposite(self) -> Side {
        match self {
            Side::Buy => Side::Sell,
            Side::Sell => Side::Buy,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub ticket: u64,
    pub symbol: String,
    pub side: Side,
    pub volume: f64,
    pub price_open: f64,
    pub price_current: f64,
    pub sl: Option<f64>,
    pub tp: Option<f64>,
    pub profit: f64,
    pub swap: f64,
    pub magic: u64,
    pub comment: String,
    /// Open time, unix seconds (server time as reported by MT5).
    pub time: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingKind {
    BuyLimit,
    SellLimit,
    BuyStop,
    SellStop,
}

impl PendingKind {
    pub fn side(self) -> Side {
        match self {
            PendingKind::BuyLimit | PendingKind::BuyStop => Side::Buy,
            PendingKind::SellLimit | PendingKind::SellStop => Side::Sell,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingOrder {
    pub ticket: u64,
    pub symbol: String,
    pub kind: PendingKind,
    pub volume: f64,
    pub price: f64,
    pub sl: Option<f64>,
    pub tp: Option<f64>,
    pub magic: u64,
    pub comment: String,
    pub time_setup: i64,
}

/// Trading specification of one symbol on one account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymbolSpec {
    pub name: String,
    pub digits: u32,
    pub point: f64,
    pub volume_min: f64,
    pub volume_max: f64,
    pub volume_step: f64,
    /// Account-currency value of one `tick_size` move for 1.0 lot.
    pub tick_value: f64,
    pub tick_size: f64,
    pub contract_size: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tick {
    pub symbol: String,
    pub bid: f64,
    pub ask: f64,
    pub time_msc: i64,
}

impl Tick {
    /// Price a market order of `side` would fill at.
    pub fn entry_for(&self, side: Side) -> f64 {
        match side {
            Side::Buy => self.ask,
            Side::Sell => self.bid,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Timeframe {
    M1,
    M5,
    M15,
    M30,
    H1,
    H4,
    D1,
}

impl Timeframe {
    pub const ALL: [Timeframe; 7] = [
        Timeframe::M1,
        Timeframe::M5,
        Timeframe::M15,
        Timeframe::M30,
        Timeframe::H1,
        Timeframe::H4,
        Timeframe::D1,
    ];

    pub fn seconds(self) -> i64 {
        match self {
            Timeframe::M1 => 60,
            Timeframe::M5 => 300,
            Timeframe::M15 => 900,
            Timeframe::M30 => 1_800,
            Timeframe::H1 => 3_600,
            Timeframe::H4 => 14_400,
            Timeframe::D1 => 86_400,
        }
    }
}

/// One price bar: `[time, open, high, low, close, tick_volume]` on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(
    from = "(i64, f64, f64, f64, f64, u64)",
    into = "(i64, f64, f64, f64, f64, u64)"
)]
pub struct Bar {
    /// Open time, unix seconds (server time as reported by MT5).
    pub time: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: u64,
}

impl From<(i64, f64, f64, f64, f64, u64)> for Bar {
    fn from((time, open, high, low, close, volume): (i64, f64, f64, f64, f64, u64)) -> Self {
        Self {
            time,
            open,
            high,
            low,
            close,
            volume,
        }
    }
}

impl From<Bar> for (i64, f64, f64, f64, f64, u64) {
    fn from(b: Bar) -> Self {
        (b.time, b.open, b.high, b.low, b.close, b.volume)
    }
}

/// Part of a symbol's price history, oldest bar first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rates {
    pub symbol: String,
    pub timeframe: Timeframe,
    /// Bars back from the current one at which this part ends (0 = includes the current bar).
    pub start: u32,
    pub bars: Vec<Bar>,
}

/// Everything the UI needs to draw one account row and its detail view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AccountSnapshot {
    pub account: AccountInfo,
    pub positions: Vec<Position>,
    pub orders: Vec<PendingOrder>,
    /// Current trade-server time, unix seconds. Used for daily risk resets.
    pub server_time: i64,
}

/// Result of a trade request as returned by MT5 `order_send`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradeResult {
    pub retcode: u32,
    pub order: u64,
    pub deal: u64,
    pub volume: f64,
    pub price: f64,
    pub comment: String,
}

impl TradeResult {
    /// MT5 TRADE_RETCODE_PLACED (10008), DONE (10009), DONE_PARTIAL (10010).
    pub fn is_success(&self) -> bool {
        matches!(self.retcode, 10008..=10010)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_key_is_case_and_slash_insensitive() {
        assert_eq!(
            account_key(" C:/Program Files/MT5 A/terminal64.exe "),
            account_key(r"c:\program files\mt5 a\TERMINAL64.EXE")
        );
    }

    #[test]
    fn trade_result_success_codes() {
        let mut r = TradeResult {
            retcode: 10009,
            order: 1,
            deal: 1,
            volume: 1.0,
            price: 1.0,
            comment: String::new(),
        };
        assert!(r.is_success());
        r.retcode = 10006; // REJECT
        assert!(!r.is_success());
    }
}
