//! Interface between the UI and whatever runs the workers.
//!
//! `fleet-bridge` provides two implementations:
//! * `MockBackend`  – simulated accounts, no MT5 needed (UI development, demos).
//! * `ProcessBackend` – one Python worker process per terminal (real trading).
//!
//! The UI only talks to `dyn FleetBackend`, so it never knows which one runs.

use serde::{Deserialize, Serialize};

use crate::model::{
    AccountKey, AccountSnapshot, Rates, SymbolSpec, TerminalRef, Tick, Timeframe, TradeResult,
};
use crate::protocol::{Op, WorkerError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnState {
    Stopped,
    Starting,
    Connected,
    /// Worker alive but the terminal lost its trade server connection.
    TerminalOffline,
    /// Worker exited or handshake failed; `ConnStatus.detail` says why.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnStatus {
    pub state: ConnState,
    pub detail: String,
}

/// One confirmed trading op for one account.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecOp {
    pub key: AccountKey,
    /// Login the user saw and confirmed. The op is refused if the terminal is on another account.
    pub expected_login: u64,
    /// Trade server of that account; login + server identify an account.
    pub expected_server: String,
    pub op: Op,
}

/// UI -> backend.
#[derive(Debug, Clone, PartialEq)]
pub enum FleetCommand {
    /// Start managing this terminal (spawns its worker).
    AddTerminal(TerminalRef),
    /// Stop the worker and forget the terminal.
    RemoveTerminal(AccountKey),
    Reconnect(AccountKey),
    /// Fetch symbol list (answer: `FleetEvent::Symbols`).
    LoadSymbols(AccountKey),
    /// Fetch spec + tick for planning (answers: `SymbolSpec`, `Tick`).
    LoadMarketData {
        key: AccountKey,
        symbol: String,
    },
    /// Fetch price bars (answer: `Rates` or `RatesFailed`; none if the terminal is offline
    /// or its account changes meanwhile).
    LoadRates {
        key: AccountKey,
        symbol: String,
        timeframe: Timeframe,
        start: u32,
        count: u32,
    },
    /// Run already-confirmed ops. Ops for one account run sequentially in the
    /// given order; different accounts run in parallel. Each op yields exactly one
    /// `FleetEvent::OpResult` with the same `batch_id` and its index in `ops`.
    /// Invalid ops (`Op::validate`) and non-trading ops are rejected, never sent.
    Execute {
        batch_id: u64,
        ops: Vec<ExecOp>,
    },
    Shutdown,
}

/// Backend -> UI.
#[derive(Debug, Clone, PartialEq)]
pub enum FleetEvent {
    Status {
        key: AccountKey,
        status: ConnStatus,
    },
    Snapshot {
        key: AccountKey,
        snapshot: AccountSnapshot,
    },
    Symbols {
        key: AccountKey,
        symbols: Vec<String>,
    },
    SymbolSpec {
        key: AccountKey,
        spec: SymbolSpec,
    },
    Tick {
        key: AccountKey,
        tick: Tick,
    },
    Rates {
        key: AccountKey,
        rates: Rates,
    },
    /// `symbol` and `timeframe` as requested: one account can have several requests open.
    RatesFailed {
        key: AccountKey,
        symbol: String,
        timeframe: Timeframe,
        message: String,
    },
    OpResult {
        batch_id: u64,
        index: usize,
        key: AccountKey,
        result: Result<TradeResult, WorkerError>,
    },
    Log {
        key: Option<AccountKey>,
        message: String,
    },
}

pub trait FleetBackend: Send {
    fn send(&self, cmd: FleetCommand);
    /// Non-blocking; the UI drains this every frame.
    fn try_recv(&self) -> Option<FleetEvent>;
}
