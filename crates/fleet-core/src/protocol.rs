//! JSON-lines protocol between the bridge and one Python worker.
//!
//! The normative spec is `docs/PROTOCOL.md`; these types must match it exactly
//! and `worker/mt5_worker.py` must produce/accept the same shapes.
//! One JSON object per line, UTF-8, `\n` terminated, on the worker's stdin/stdout.

use serde::{Deserialize, Serialize};

use crate::model::{
    AccountInfo, AccountSnapshot, PendingKind, Side, SymbolSpec, Tick, TradeResult,
};

pub const PROTOCOL_VERSION: u32 = 1;

/// Bridge -> worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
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
        assert!(v["tp"].is_null());
        let back: Request = serde_json::from_value(v).unwrap();
        assert_eq!(back, r);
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
    fn trading_ops_are_flagged() {
        assert!(Op::CancelOrder { ticket: 1 }.is_trading());
        assert!(!Op::Snapshot.is_trading());
    }
}
