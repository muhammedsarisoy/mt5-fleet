//! JSON-lines protocol between the bridge and one Python worker.
//!
//! The normative spec is `docs/PROTOCOL.md`; these types must match it exactly
//! and `worker/mt5_worker.py` must produce/accept the same shapes.
//! One JSON object per line, UTF-8, `\n` terminated, on the worker's stdin/stdout.

use serde::{Deserialize, Serialize};

use crate::model::{
    AccountInfo, AccountSnapshot, PendingKind, Rates, Side, SymbolSpec, Tick, Timeframe,
    TradeResult,
};

/// v4: added `rates`. v3: trading ops carry expected_login + expected_server.
pub const PROTOCOL_VERSION: u32 = 4;

/// Most bars one `rates` request may ask for.
pub const MAX_RATES: u32 = 2_000;

/// Bridge -> worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    /// For trading ops: the account login the user confirmed the op for. The worker
    /// refuses the op with `account_mismatch` if the terminal is logged into another account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_login: Option<u64>,
    /// Trade server of that account (logins are only unique per server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_server: Option<String>,
    #[serde(flatten)]
    pub op: Op,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Handshake. Result: [`HelloResult`].
    Hello,
    /// Result: [`AccountSnapshot`].
    Snapshot,
    /// Result: `Vec<String>` of symbol names visible in Market Watch.
    ListSymbols,
    /// Selects the symbol into Market Watch if needed. Result: [`SymbolSpec`].
    SymbolSpec { symbol: String },
    /// Result: [`Tick`].
    Tick { symbol: String },
    /// `count` bars ending `start` bars before the current one. Result: [`Rates`].
    Rates {
        symbol: String,
        timeframe: Timeframe,
        start: u32,
        count: u32,
    },
    /// Result: [`TradeResult`].
    MarketOrder {
        symbol: String,
        side: Side,
        volume: f64,
        sl: Option<f64>,
        tp: Option<f64>,
        deviation_points: u32,
        magic: u64,
        comment: String,
    },
    /// Result: [`TradeResult`].
    PendingOrder {
        symbol: String,
        kind: PendingKind,
        volume: f64,
        price: f64,
        sl: Option<f64>,
        tp: Option<f64>,
        magic: u64,
        comment: String,
    },
    /// Result: [`TradeResult`].
    ModifyPosition {
        ticket: u64,
        sl: Option<f64>,
        tp: Option<f64>,
    },
    /// Result: [`TradeResult`].
    ModifyOrder {
        ticket: u64,
        price: f64,
        sl: Option<f64>,
        tp: Option<f64>,
    },
    /// `volume: None` closes the whole position. Result: [`TradeResult`].
    ClosePosition {
        ticket: u64,
        volume: Option<f64>,
        deviation_points: u32,
    },
    /// Result: [`TradeResult`].
    CancelOrder { ticket: u64 },
    /// Worker calls `mt5.shutdown()` and exits 0. Result: `null`.
    Shutdown,
}

impl Op {
    /// Rejects values that would change meaning on the wire or in MT5:
    /// non-finite numbers (serde_json writes NaN/inf as `null`, which means
    /// "none"/"full close"), non-positive volumes/prices, and SL/TP of 0
    /// (MT5 reads 0 as "no stop"). Call before sending any op.
    pub fn validate(&self) -> Result<(), String> {
        fn pos(name: &str, v: f64) -> Result<(), String> {
            if v.is_finite() && v > 0.0 {
                Ok(())
            } else {
                Err(format!("{name} must be a finite number > 0, got {v}"))
            }
        }
        fn opt(name: &str, v: Option<f64>) -> Result<(), String> {
            v.map_or(Ok(()), |x| pos(name, x))
        }
        fn sym(s: &str) -> Result<(), String> {
            if s.trim().is_empty() {
                Err("symbol is empty".into())
            } else {
                Ok(())
            }
        }
        match self {
            Op::SymbolSpec { symbol } | Op::Tick { symbol } => sym(symbol),
            Op::Rates { symbol, count, .. } => {
                sym(symbol)?;
                if (1..=MAX_RATES).contains(count) {
                    Ok(())
                } else {
                    Err(format!("count must be 1..={MAX_RATES}, got {count}"))
                }
            }
            Op::MarketOrder {
                symbol,
                volume,
                sl,
                tp,
                ..
            } => {
                sym(symbol)?;
                pos("volume", *volume)?;
                opt("sl", *sl)?;
                opt("tp", *tp)
            }
            Op::PendingOrder {
                symbol,
                volume,
                price,
                sl,
                tp,
                ..
            } => {
                sym(symbol)?;
                pos("volume", *volume)?;
                pos("price", *price)?;
                opt("sl", *sl)?;
                opt("tp", *tp)
            }
            Op::ModifyPosition { sl, tp, .. } => {
                opt("sl", *sl)?;
                opt("tp", *tp)
            }
            Op::ModifyOrder { price, sl, tp, .. } => {
                pos("price", *price)?;
                opt("sl", *sl)?;
                opt("tp", *tp)
            }
            Op::ClosePosition { volume, .. } => opt("volume", *volume),
            Op::Hello | Op::Snapshot | Op::ListSymbols | Op::CancelOrder { .. } | Op::Shutdown => {
                Ok(())
            }
        }
    }

    /// True for operations that can change positions or orders on the account.
    pub fn is_trading(&self) -> bool {
        matches!(
            self,
            Op::MarketOrder { .. }
                | Op::PendingOrder { .. }
                | Op::ModifyPosition { .. }
                | Op::ModifyOrder { .. }
                | Op::ClosePosition { .. }
                | Op::CancelOrder { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelloResult {
    pub protocol_version: u32,
    pub worker_version: String,
    /// `mt5.version()` joined, e.g. "500.5120".
    pub mt5_version: String,
    pub terminal_path: String,
    pub account: AccountInfo,
}

/// Worker -> bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerMessage {
    /// Exactly one per request. Either `result` or `error` is set.
    Response {
        id: u64,
        #[serde(default)]
        result: Option<serde_json::Value>,
        #[serde(default)]
        error: Option<WorkerError>,
    },
    /// Unsolicited periodic snapshot (every `--interval-ms`).
    Snapshot {
        snapshot: AccountSnapshot,
    },
    /// Terminal connection lost or regained.
    Connection {
        connected: bool,
        reason: String,
    },
    Log {
        level: LogLevel,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerError {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// `mt5.initialize` failed or terminal disconnected.
    NotConnected,
    /// Line was not valid JSON or had an unknown `op`.
    BadRequest,
    UnknownSymbol,
    UnknownTicket,
    /// `order_send` returned `None` (see message for `mt5.last_error()`).
    TradeFailed,
    /// The terminal is logged into a different account than `expected_login`.
    AccountMismatch,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// Typed decode helpers for `Response.result`.
pub mod results {
    use super::*;

    pub fn hello(v: serde_json::Value) -> serde_json::Result<HelloResult> {
        serde_json::from_value(v)
    }
    pub fn snapshot(v: serde_json::Value) -> serde_json::Result<AccountSnapshot> {
        serde_json::from_value(v)
    }
    pub fn symbols(v: serde_json::Value) -> serde_json::Result<Vec<String>> {
        serde_json::from_value(v)
    }
    pub fn symbol_spec(v: serde_json::Value) -> serde_json::Result<SymbolSpec> {
        serde_json::from_value(v)
    }
    pub fn tick(v: serde_json::Value) -> serde_json::Result<Tick> {
        serde_json::from_value(v)
    }
    pub fn rates(v: serde_json::Value) -> serde_json::Result<Rates> {
        serde_json::from_value(v)
    }
    pub fn trade(v: serde_json::Value) -> serde_json::Result<TradeResult> {
        serde_json::from_value(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_wire_format_is_flat() {
        let r = Request {
            id: 7,
            expected_login: Some(5000001),
            expected_server: Some("Demo-Server".into()),
            op: Op::MarketOrder {
                symbol: "EURUSD".into(),
                side: Side::Buy,
                volume: 0.5,
                sl: Some(1.05),
                tp: None,
                deviation_points: 20,
                magic: 1,
                comment: "x".into(),
            },
        };
        let v: serde_json::Value = serde_json::to_value(&r).unwrap();
        assert_eq!(v["id"], 7);
        assert_eq!(v["op"], "market_order");
        assert_eq!(v["side"], "buy");
        assert_eq!(v["expected_login"], 5000001);
        assert!(v["tp"].is_null());
        let back: Request = serde_json::from_value(v).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn rates_wire_format() {
        let op = Op::Rates {
            symbol: "EURUSD".into(),
            timeframe: Timeframe::M15,
            start: 0,
            count: 3,
        };
        assert!(op.validate().is_ok() && !op.is_trading());
        let v = serde_json::to_value(&op).unwrap();
        assert_eq!(
            (&v["op"], &v["timeframe"]),
            (&"rates".into(), &"m15".into())
        );
        let line =
            r#"{"symbol":"EURUSD","timeframe":"h1","start":0,"bars":[[3600,1.1,1.3,1.0,1.2,42]]}"#;
        let r = results::rates(serde_json::from_str(line).unwrap()).unwrap();
        assert_eq!((r.bars[0].high, r.bars[0].volume), (1.3, 42));
        assert_eq!(serde_json::to_string(&r).unwrap(), line);
        let too_many = Op::Rates {
            symbol: "EURUSD".into(),
            timeframe: Timeframe::M1,
            start: 0,
            count: MAX_RATES + 1,
        };
        assert!(too_many.validate().is_err());
    }

    #[test]
    fn unit_ops_round_trip() {
        let line = r#"{"id":1,"op":"hello"}"#;
        let r: Request = serde_json::from_str(line).unwrap();
        assert_eq!(r.op, Op::Hello);
    }

    #[test]
    fn worker_messages_decode() {
        let ok = r#"{"type":"response","id":3,"result":{"retcode":10009,"order":5,"deal":6,"volume":0.1,"price":1.1,"comment":"done"}}"#;
        match serde_json::from_str::<WorkerMessage>(ok).unwrap() {
            WorkerMessage::Response {
                id: 3,
                result: Some(v),
                error: None,
            } => {
                assert!(results::trade(v).unwrap().is_success());
            }
            other => panic!("unexpected {other:?}"),
        }
        let err =
            r#"{"type":"response","id":4,"error":{"code":"unknown_symbol","message":"XAUUSD.x"}}"#;
        match serde_json::from_str::<WorkerMessage>(err).unwrap() {
            WorkerMessage::Response { error: Some(e), .. } => {
                assert_eq!(e.code, ErrorCode::UnknownSymbol)
            }
            other => panic!("unexpected {other:?}"),
        }
        let log = r#"{"type":"log","level":"warn","message":"hi"}"#;
        assert!(matches!(
            serde_json::from_str::<WorkerMessage>(log).unwrap(),
            WorkerMessage::Log {
                level: LogLevel::Warn,
                ..
            }
        ));
    }

    #[test]
    fn expected_login_is_omitted_when_none() {
        let v = serde_json::to_value(Request {
            id: 1,
            expected_login: None,
            expected_server: None,
            op: Op::Snapshot,
        })
        .unwrap();
        assert!(v.get("expected_login").is_none());
        assert!(v.get("expected_server").is_none());
    }

    #[test]
    fn validate_rejects_values_that_change_meaning() {
        let m = |volume: f64, sl: Option<f64>| Op::MarketOrder {
            symbol: "EURUSD".into(),
            side: Side::Buy,
            volume,
            sl,
            tp: None,
            deviation_points: 10,
            magic: 0,
            comment: String::new(),
        };
        assert!(m(0.1, Some(1.05)).validate().is_ok());
        assert!(m(f64::NAN, None).validate().is_err());
        assert!(m(0.0, None).validate().is_err());
        assert!(m(0.1, Some(f64::NAN)).validate().is_err());
        assert!(
            m(0.1, Some(0.0)).validate().is_err(),
            "SL 0 would silently mean no stop"
        );
        assert!(Op::ClosePosition {
            ticket: 1,
            volume: Some(f64::INFINITY),
            deviation_points: 0
        }
        .validate()
        .is_err());
        assert!(Op::ClosePosition {
            ticket: 1,
            volume: None,
            deviation_points: 0
        }
        .validate()
        .is_ok());
        assert!(Op::ModifyPosition {
            ticket: 1,
            sl: Some(-1.0),
            tp: None
        }
        .validate()
        .is_err());
        assert!(Op::Tick { symbol: " ".into() }.validate().is_err());
    }

    #[test]
    fn trading_ops_are_flagged() {
        assert!(Op::CancelOrder { ticket: 1 }.is_trading());
        assert!(!Op::Snapshot.is_trading());
    }
}
