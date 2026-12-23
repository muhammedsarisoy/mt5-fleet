//! Real backend: one Python worker process per MT5 terminal.
//!
//! Thread layout:
//! * `router` thread: receives `FleetCommand`s, validates ops, owns the per-terminal slots.
//! * one `slot` thread per terminal: owns the child process, request ids, the
//!   per-account trade queue, timeouts and restarts. It never blocks on IO.
//! * per child: a stdout reader, a stderr reader and a stdin **writer** thread.
//!   Readers only forward lines into the slot inbox; the writer drains a channel,
//!   so a hung worker can never block the slot (and with it timeouts or shutdown).
//!
//! Money-safety invariants (see AGENTS.md):
//! * only `Op::validate`-clean trading ops are sent, each bound to `expected_login`;
//! * trade ops for one account are sent one at a time, each waiting for its response,
//!   and only while the handshake is done **and** the terminal is online;
//! * a trade op is never re-sent. On crash, write failure or timeout the in-flight op
//!   is reported "state unknown, check terminal", everything queued "not sent", and the
//!   worker is killed and restarted (a timed-out worker may still be inside order_send).

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fleet_core::backend::{ConnState, ConnStatus, ExecOp, FleetBackend, FleetCommand, FleetEvent};
use fleet_core::model::{AccountKey, TerminalRef, Timeframe, TradeResult};
use fleet_core::protocol::{
    results, ErrorCode, Op, Request, WorkerError, WorkerMessage, PROTOCOL_VERSION,
};

#[derive(Debug, Clone)]
pub struct ProcessConfig {
    /// Interpreter command candidates, tried in order until one spawns.
    pub python: Vec<Vec<String>>,
    pub worker_script: PathBuf,
    pub interval_ms: u64,
    /// Time allowed from spawn to a successful `hello` (cold terminal start is slow).
    pub hello_timeout: Duration,
    /// Time allowed for one trade op's response. Exceeding it kills the worker.
    pub op_timeout: Duration,
    /// Time allowed for a read request (symbols/spec/tick). Exceeding it means the
    /// worker stopped reading stdin: it is restarted.
    pub read_timeout: Duration,
    /// Restart delays after a worker exits; the last value repeats.
    pub backoff: Vec<Duration>,
}

impl ProcessConfig {
    pub fn new(worker_script: PathBuf) -> Self {
        Self {
            python: vec![
                vec!["python".into(), "-u".into()],
                vec!["py".into(), "-3".into(), "-u".into()],
            ],
            worker_script,
            interval_ms: 500,
            hello_timeout: Duration::from_secs(45),
            op_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(20),
            backoff: [1, 2, 5, 10, 30].map(Duration::from_secs).to_vec(),
        }
    }
}

/// Finds `worker/mt5_worker.py` next to the executable (release layout) or at
/// the repository root (cargo `target/<profile>/` layout). Never extracts to %TEMP%.
pub fn locate_worker_script() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [
        dir.join("worker"),
        dir.join("../../worker"),
        dir.join("../../../worker"),
    ]
    .into_iter()
    .map(|d| d.join("mt5_worker.py"))
    .find(|p| p.is_file())
}

pub struct ProcessBackend {
    cmd_tx: Sender<FleetCommand>,
    evt_rx: Receiver<FleetEvent>,
    router: Option<JoinHandle<()>>,
}

impl ProcessBackend {
    pub fn start(cfg: ProcessConfig) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        let router = thread::Builder::new()
            .name("fleet-router".into())
            .spawn(move || run_router(cfg, cmd_rx, evt_tx))
            .expect("spawn router thread");
        Self {
            cmd_tx,
            evt_rx,
            router: Some(router),
        }
    }
}

impl FleetBackend for ProcessBackend {
    fn send(&self, cmd: FleetCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
    fn try_recv(&self) -> Option<FleetEvent> {
        self.evt_rx.try_recv().ok()
    }
}

impl Drop for ProcessBackend {
    /// Stops every worker (graceful `shutdown`, then kill) before returning.
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(FleetCommand::Shutdown);
        if let Some(h) = self.router.take() {
            let _ = h.join();
        }
    }
}

// ------------------------------------------------------------------ router

enum SlotMsg {
    Cmd(SlotCmd),
    Line(u64, String),
    Stderr(u64, String),
    Exited(u64),
    WriteFailed(u64),
}

enum SlotCmd {
    Execute {
        items: Vec<QueuedOp>,
    },
    LoadSymbols,
    LoadMarketData(String),
    LoadRates {
        symbol: String,
        timeframe: Timeframe,
        op: Op,
    },
    Reconnect,
    Stop,
}

struct SlotHandle {
    tx: Sender<SlotMsg>,
    join: JoinHandle<()>,
}

fn run_router(cfg: ProcessConfig, rx: Receiver<FleetCommand>, evt: Sender<FleetEvent>) {
    let mut slots: HashMap<AccountKey, SlotHandle> = HashMap::new();
    let stop_slot = |h: SlotHandle| {
        let _ = h.tx.send(SlotMsg::Cmd(SlotCmd::Stop));
        let _ = h.join.join();
    };
    while let Ok(cmd) = rx.recv() {
        match cmd {
            FleetCommand::AddTerminal(t) => {
                if let Some(old) = slots.remove(&t.key) {
                    stop_slot(old);
                }
                let key = t.key.clone();
                let (tx, srx) = mpsc::channel();
                let (cfg2, evt2, tx2) = (cfg.clone(), evt.clone(), tx.clone());
                let join = thread::Builder::new()
                    .name(format!("slot-{}", t.label))
                    .spawn(move || Slot::new(t, cfg2, evt2, tx2).run(srx))
                    .expect("spawn slot thread");
                slots.insert(key, SlotHandle { tx, join });
            }
            FleetCommand::RemoveTerminal(key) => {
                if let Some(h) = slots.remove(&key) {
                    stop_slot(h);
                }
            }
            FleetCommand::Reconnect(key) => send_slot(&slots, &key, SlotCmd::Reconnect),
            FleetCommand::LoadSymbols(key) => send_slot(&slots, &key, SlotCmd::LoadSymbols),
            FleetCommand::LoadMarketData { key, symbol } => {
                send_slot(&slots, &key, SlotCmd::LoadMarketData(symbol))
            }
            FleetCommand::LoadRates {
                key,
                symbol,
                timeframe,
                start,
                count,
            } => {
                let op = Op::Rates {
                    symbol: symbol.clone(),
                    timeframe,
                    start,
                    count,
                };
                match op.validate() {
                    Ok(()) => {
                        let cmd = SlotCmd::LoadRates {
                            symbol,
                            timeframe,
                            op,
                        };
                        send_slot(&slots, &key, cmd)
                    }
                    Err(message) => drop(evt.send(FleetEvent::RatesFailed {
                        key,
                        symbol,
                        timeframe,
                        message,
                    })),
                }
            }
            FleetCommand::Execute { batch_id, ops } => {
                let mut per_key: HashMap<AccountKey, Vec<QueuedOp>> = HashMap::new();
                for (
                    index,
                    ExecOp {
                        key,
                        expected_login,
                        expected_server,
                        op,
                    },
                ) in ops.into_iter().enumerate()
                {
                    let reject = |code, msg: String| {
                        let _ = evt.send(op_error(batch_id, index, &key, code, &msg));
                    };
                    if !op.is_trading() {
                        reject(ErrorCode::BadRequest, "not a trading op; not sent".into());
                    } else if let Err(e) = op.validate() {
                        reject(ErrorCode::BadRequest, format!("invalid op, not sent: {e}"));
                    } else if expected_login == 0 || expected_server.is_empty() {
                        reject(
                            ErrorCode::BadRequest,
                            "no expected account; not sent".into(),
                        );
                    } else if !slots.contains_key(&key) {
                        reject(ErrorCode::NotConnected, "unknown account; not sent".into());
                    } else {
                        per_key.entry(key).or_default().push(QueuedOp {
                            batch_id,
                            index,
                            expected_login,
                            expected_server,
                            op,
                        });
                    }
                }
                for (key, items) in per_key {
                    send_slot(&slots, &key, SlotCmd::Execute { items });
                }
            }
            FleetCommand::Shutdown => break,
        }
    }
    // Stop all slots in parallel so shutdown takes max(3 s), not 3 s x N.
    for h in slots.values() {
        let _ = h.tx.send(SlotMsg::Cmd(SlotCmd::Stop));
    }
    for (_, h) in slots {
        let _ = h.join.join();
    }
}

fn send_slot(slots: &HashMap<AccountKey, SlotHandle>, key: &AccountKey, cmd: SlotCmd) {
    if let Some(h) = slots.get(key) {
        let _ = h.tx.send(SlotMsg::Cmd(cmd));
    }
}

/// Read requests allowed in flight per worker before new ones are dropped.
const MAX_PENDING_READS: usize = 32;

fn op_error(
    batch_id: u64,
    index: usize,
    key: &AccountKey,
    code: ErrorCode,
    message: &str,
) -> FleetEvent {
    FleetEvent::OpResult {
        batch_id,
        index,
        key: key.clone(),
        result: Err(WorkerError {
            code,
            message: message.to_string(),
        }),
    }
}

// ------------------------------------------------------------------ slot

enum Pending {
    Hello,
    Symbols,
    Spec,
    Tick,
    Rates {
        symbol: String,
        timeframe: Timeframe,
    },
    /// A read asked before the connection or account changed. Its answer may be old
    /// data, so it is ignored. Kept for the read timeout.
    VoidRead,
    /// The trade op currently in flight.
    Trade {
        batch_id: u64,
        index: usize,
    },
}

struct QueuedOp {
    batch_id: u64,
    index: usize,
    expected_login: u64,
    expected_server: String,
    op: Op,
}

struct Running {
    generation: u64,
    child: Child,
    /// Lines for the stdin writer thread. Dropping it ends the writer.
    writer: Sender<String>,
    started: Instant,
    hello_sent: bool,
    hello_done: bool,
    /// Last `connection.connected` from the worker (trade server reachable).
    online: bool,
}

struct Slot {
    term: TerminalRef,
    cfg: ProcessConfig,
    evt: Sender<FleetEvent>,
    inbox_tx: Sender<SlotMsg>,
    running: Option<Running>,
    generation: u64,
    next_id: u64,
    pending: HashMap<u64, (Pending, Instant)>,
    queue: VecDeque<QueuedOp>,
    in_flight: Option<(u64, Instant)>,
    restart_at: Option<Instant>,
    attempts: usize,
    /// Set after a permanent failure (bad protocol version); only `Reconnect` clears it.
    halted: bool,
    /// Login and server of the last snapshot.
    account: Option<(u64, String)>,
}

impl Slot {
    fn new(
        term: TerminalRef,
        cfg: ProcessConfig,
        evt: Sender<FleetEvent>,
        inbox_tx: Sender<SlotMsg>,
    ) -> Self {
        Self {
            term,
            cfg,
            evt,
            inbox_tx,
            running: None,
            generation: 0,
            next_id: 1,
            pending: HashMap::new(),
            queue: VecDeque::new(),
            in_flight: None,
            restart_at: Some(Instant::now()),
            attempts: 0,
            halted: false,
            account: None,
        }
    }

    fn key(&self) -> AccountKey {
        self.term.key.clone()
    }

    fn status(&self, state: ConnState, detail: impl Into<String>) {
        let _ = self.evt.send(FleetEvent::Status {
            key: self.key(),
            status: ConnStatus {
                state,
                detail: detail.into(),
            },
        });
    }

    fn log(&self, message: impl Into<String>) {
        let _ = self.evt.send(FleetEvent::Log {
            key: Some(self.key()),
            message: message.into(),
        });
    }

    fn run(mut self, inbox: Receiver<SlotMsg>) {
        loop {
            if self.running.is_none() && !self.halted {
                if let Some(at) = self.restart_at {
                    if Instant::now() >= at {
                        self.restart_at = None;
                        self.spawn();
                    }
                }
            }
            let msg = inbox.recv_timeout(Duration::from_millis(100));
            // Deadlines first: a response that arrives after its deadline must not
            // let the next trade be pumped to a worker that should be quarantined.
            self.check_timeouts();
            match msg {
                Ok(SlotMsg::Cmd(SlotCmd::Stop)) => {
                    self.stop_child("terminal removed");
                    self.status(ConnState::Stopped, "");
                    return;
                }
                Ok(SlotMsg::Cmd(cmd)) => self.on_cmd(cmd),
                Ok(SlotMsg::Line(gen, line)) if self.is_current(gen) => self.on_line(&line),
                Ok(SlotMsg::Stderr(gen, line)) if self.is_current(gen) => {
                    self.log(format!("worker stderr: {line}"))
                }
                Ok(SlotMsg::Exited(gen)) if self.is_current(gen) => {
                    self.on_failure("worker process exited")
                }
                Ok(SlotMsg::WriteFailed(gen)) if self.is_current(gen) => {
                    self.on_failure("write to worker failed")
                }
                Ok(_) => {} // message from an old child generation
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.stop_child("backend dropped");
                    return;
                }
            }
        }
    }

    fn is_current(&self, gen: u64) -> bool {
        self.running.as_ref().is_some_and(|r| r.generation == gen)
    }

    fn spawn(&mut self) {
        self.status(ConnState::Starting, "starting worker");
        self.generation += 1;
        let gen = self.generation;
        let mut last_err = String::from("no python command configured");
        for py in &self.cfg.python {
            let Some((prog, pre)) = py.split_first() else {
                continue;
            };
            let mut cmd = Command::new(prog);
            cmd.args(pre)
                .arg(&self.cfg.worker_script)
                .arg("--path")
                .arg(&self.term.exe_path)
                .arg("--interval-ms")
                .arg(self.cfg.interval_ms.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if self.term.portable {
                cmd.arg("--portable");
            }
            hide_console(&mut cmd);
            match cmd.spawn() {
                Ok(mut child) => {
                    let mut stdin = child.stdin.take().expect("piped stdin");
                    let stdout = child.stdout.take().expect("piped stdout");
                    let stderr = child.stderr.take().expect("piped stderr");

                    let tx = self.inbox_tx.clone();
                    thread::spawn(move || {
                        for line in BufReader::new(stdout).lines() {
                            match line {
                                Ok(l) if !l.trim().is_empty() => {
                                    if tx.send(SlotMsg::Line(gen, l)).is_err() {
                                        return;
                                    }
                                }
                                Ok(_) => {}
                                Err(_) => break,
                            }
                        }
                        let _ = tx.send(SlotMsg::Exited(gen));
                    });

                    let tx = self.inbox_tx.clone();
                    thread::spawn(move || {
                        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                            if tx.send(SlotMsg::Stderr(gen, line)).is_err() {
                                return;
                            }
                        }
                    });

                    let (writer, lines) = mpsc::channel::<String>();
                    let tx = self.inbox_tx.clone();
                    thread::spawn(move || {
                        for line in lines {
                            if stdin
                                .write_all(line.as_bytes())
                                .and_then(|_| stdin.flush())
                                .is_err()
                            {
                                let _ = tx.send(SlotMsg::WriteFailed(gen));
                                return;
                            }
                        }
                        // Channel closed: dropping stdin sends EOF, which also stops the worker.
                    });

                    self.running = Some(Running {
                        generation: gen,
                        child,
                        writer,
                        started: Instant::now(),
                        hello_sent: false,
                        hello_done: false,
                        online: false,
                    });
                    return;
                }
                Err(e) => last_err = format!("{prog}: {e}"),
            }
        }
        self.status(
            ConnState::Failed,
            format!("cannot start python ({last_err})"),
        );
        self.schedule_restart();
    }

    /// Queues one request for the writer thread. Write errors arrive later as `WriteFailed`.
    fn request(
        &mut self,
        op: Op,
        identity: Option<(u64, String)>,
        pending: Pending,
    ) -> Option<u64> {
        let r = self.running.as_ref()?;
        let id = self.next_id;
        self.next_id += 1;
        let (expected_login, expected_server) = match identity {
            Some((l, s)) => (Some(l), Some(s)),
            None => (None, None),
        };
        let mut line = serde_json::to_string(&Request {
            id,
            expected_login,
            expected_server,
            op,
        })
        .expect("request serializes");
        line.push('\n');
        if r.writer.send(line).is_ok() {
            self.pending.insert(id, (pending, Instant::now()));
            Some(id)
        } else {
            None
        }
    }

    fn reads_pending(&self) -> usize {
        self.pending
            .values()
            .filter(|(p, _)| !matches!(p, Pending::Trade { .. }))
            .count()
    }

    fn on_cmd(&mut self, cmd: SlotCmd) {
        match cmd {
            SlotCmd::Execute { items, .. } => {
                self.queue.extend(items);
                if self
                    .running
                    .as_ref()
                    .is_some_and(|r| r.hello_done && !r.online)
                {
                    self.fail_queue("not sent: terminal offline");
                }
                self.pump();
            }
            SlotCmd::LoadSymbols | SlotCmd::LoadMarketData(_) | SlotCmd::LoadRates { .. }
                if self.reads_pending() + 2 > MAX_PENDING_READS =>
            {
                self.log("worker is slow to answer; market data request dropped");
            }
            // An offline terminal would answer from its cache, so reads need it online.
            SlotCmd::LoadSymbols => {
                if self.is_online() {
                    self.request(Op::ListSymbols, None, Pending::Symbols);
                }
            }
            SlotCmd::LoadMarketData(symbol) => {
                if self.is_online() {
                    self.request(
                        Op::SymbolSpec {
                            symbol: symbol.clone(),
                        },
                        None,
                        Pending::Spec,
                    );
                    self.request(Op::Tick { symbol }, None, Pending::Tick);
                }
            }
            SlotCmd::LoadRates {
                symbol,
                timeframe,
                op,
            } => {
                if self.is_online() {
                    self.request(op, None, Pending::Rates { symbol, timeframe });
                }
            }
            SlotCmd::Reconnect => {
                self.stop_child("reconnect requested");
                self.halted = false;
                self.attempts = 0;
                self.restart_at = Some(Instant::now());
            }
            SlotCmd::Stop => unreachable!("handled in run"),
        }
    }

    /// Handshake done and terminal connected to its trade server.
    fn is_online(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.hello_done && r.online)
    }

    /// Sends the next queued trade op if none is in flight and trading is possible.
    fn pump(&mut self) {
        if self.in_flight.is_some() || self.queue.is_empty() {
            return;
        }
        match &self.running {
            None => return self.fail_queue("not sent: worker not running"),
            Some(r) if !r.hello_done => return, // waits for the handshake (or its timeout)
            Some(r) if !r.online => return self.fail_queue("not sent: terminal offline"),
            Some(_) => {}
        }
        debug_assert!(self.is_online());
        let q = self.queue.pop_front().expect("non-empty");
        match self.request(
            q.op,
            Some((q.expected_login, q.expected_server)),
            Pending::Trade {
                batch_id: q.batch_id,
                index: q.index,
            },
        ) {
            Some(id) => self.in_flight = Some((id, Instant::now())),
            None => {
                let _ = self.evt.send(op_error(
                    q.batch_id,
                    q.index,
                    &self.key(),
                    ErrorCode::NotConnected,
                    "not sent: worker writer closed",
                ));
                self.on_failure("worker writer closed");
            }
        }
    }

    fn fail_queue(&mut self, why: &str) {
        let key = self.key();
        for q in self.queue.drain(..) {
            let _ = self.evt.send(op_error(
                q.batch_id,
                q.index,
                &key,
                ErrorCode::NotConnected,
                why,
            ));
        }
    }

    fn fail_in_flight(&mut self, why: &str) {
        if let Some((id, _)) = self.in_flight.take() {
            if let Some((Pending::Trade { batch_id, index }, _)) = self.pending.remove(&id) {
                let msg = format!("{why}; order state unknown, check terminal");
                let _ = self.evt.send(op_error(
                    batch_id,
                    index,
                    &self.key(),
                    ErrorCode::Internal,
                    &msg,
                ));
            }
        }
    }

    fn on_line(&mut self, line: &str) {
        let msg: WorkerMessage = match serde_json::from_str(line) {
            Ok(m) => m,
            Err(e) => {
                // Never log the raw payload: it can contain account details.
                self.log(format!(
                    "unparseable worker line ({} bytes): {e}",
                    line.len()
                ));
                return;
            }
        };
        match msg {
            WorkerMessage::Connection { connected, reason } => {
                self.on_connection(connected, reason)
            }
            WorkerMessage::Snapshot { snapshot } => {
                let id = (snapshot.account.login, snapshot.account.server.clone());
                if self.account.as_ref() != Some(&id) {
                    self.void_reads();
                    self.account = Some(id);
                }
                let _ = self.evt.send(FleetEvent::Snapshot {
                    key: self.key(),
                    snapshot,
                });
            }
            WorkerMessage::Log { level, message } => {
                self.log(format!("worker {level:?}: {message}"))
            }
            WorkerMessage::Response { id, result, error } => self.on_response(id, result, error),
        }
    }

    /// The worker reads and answers in separate steps, so an answer can arrive after a
    /// reconnect or account switch although it was read before. Never forward those.
    fn void_reads(&mut self) {
        for (p, _) in self.pending.values_mut() {
            if matches!(
                p,
                Pending::Symbols | Pending::Spec | Pending::Tick | Pending::Rates { .. }
            ) {
                *p = Pending::VoidRead;
            }
        }
    }

    fn on_connection(&mut self, connected: bool, reason: String) {
        self.void_reads();
        let (first, hello_done) = match self.running.as_mut() {
            None => return,
            Some(r) => {
                r.online = connected;
                let first = !r.hello_sent;
                r.hello_sent = true;
                (first, r.hello_done)
            }
        };
        if first {
            if !connected && !reason.is_empty() {
                self.log(format!("terminal: {reason}"));
            }
            if self.request(Op::Hello, None, Pending::Hello).is_none() {
                self.on_failure("worker writer closed");
            }
            return;
        }
        if !hello_done {
            return;
        }
        if connected {
            self.status(ConnState::Connected, "");
            self.pump();
        } else {
            self.status(ConnState::TerminalOffline, reason);
            self.fail_queue("not sent: terminal offline");
        }
    }

    fn on_response(
        &mut self,
        id: u64,
        result: Option<serde_json::Value>,
        error: Option<WorkerError>,
    ) {
        let Some((pending, _)) = self.pending.remove(&id) else {
            if id == 0 {
                if let Some(e) = error {
                    self.log(format!("worker rejected a request: {}", e.message));
                }
            }
            return;
        };
        let key = self.key();
        let outcome: Result<serde_json::Value, WorkerError> = match (result, error) {
            (_, Some(e)) => Err(e),
            (Some(v), None) => Ok(v),
            (None, None) => Ok(serde_json::Value::Null),
        };
        match pending {
            Pending::Hello => self.on_hello(outcome),
            Pending::VoidRead => {}
            Pending::Symbols => match outcome.and_then(|v| decode(results::symbols(v))) {
                Ok(symbols) => drop(self.evt.send(FleetEvent::Symbols { key, symbols })),
                Err(e) => self.log(format!("list_symbols failed: {}", e.message)),
            },
            Pending::Spec => match outcome.and_then(|v| decode(results::symbol_spec(v))) {
                Ok(spec) => drop(self.evt.send(FleetEvent::SymbolSpec { key, spec })),
                Err(e) => self.log(format!("symbol_spec failed: {}", e.message)),
            },
            Pending::Tick => match outcome.and_then(|v| decode(results::tick(v))) {
                Ok(tick) => drop(self.evt.send(FleetEvent::Tick { key, tick })),
                Err(e) => self.log(format!("tick failed: {}", e.message)),
            },
            Pending::Rates { symbol, timeframe } => {
                let e = match outcome.and_then(|v| decode(results::rates(v))) {
                    Ok(rates) => FleetEvent::Rates { key, rates },
                    Err(e) => FleetEvent::RatesFailed {
                        key,
                        symbol,
                        timeframe,
                        message: e.message,
                    },
                };
                let _ = self.evt.send(e);
            }
            Pending::Trade { batch_id, index } => {
                if self.in_flight.is_some_and(|(fid, _)| fid == id) {
                    self.in_flight = None;
                }
                let result: Result<TradeResult, WorkerError> =
                    outcome.and_then(|v| decode(results::trade(v)));
                let _ = self.evt.send(FleetEvent::OpResult {
                    batch_id,
                    index,
                    key,
                    result,
                });
                self.pump();
            }
        }
    }

    fn on_hello(&mut self, outcome: Result<serde_json::Value, WorkerError>) {
        match outcome.and_then(|v| decode(results::hello(v))) {
            Ok(h) if h.protocol_version != PROTOCOL_VERSION => {
                self.halted = true;
                self.stop_child("protocol mismatch");
                self.status(
                    ConnState::Failed,
                    format!(
                        "worker protocol v{} but app expects v{PROTOCOL_VERSION}; update worker/mt5_worker.py",
                        h.protocol_version
                    ),
                );
            }
            Ok(h) => {
                let online = match self.running.as_mut() {
                    Some(r) => {
                        r.hello_done = true;
                        r.online
                    }
                    None => return,
                };
                self.attempts = 0;
                // Labels only: account numbers stay out of logs (AGENTS.md privacy rule).
                self.log(format!(
                    "worker {} ready (MT5 {})",
                    h.worker_version, h.mt5_version
                ));
                if online {
                    self.status(ConnState::Connected, "");
                } else {
                    self.status(
                        ConnState::TerminalOffline,
                        "terminal not connected to trade server",
                    );
                }
                self.pump();
            }
            Err(e) => {
                self.stop_child("handshake failed");
                self.status(
                    ConnState::Failed,
                    format!("handshake failed: {}", e.message),
                );
                self.schedule_restart();
            }
        }
    }

    fn check_timeouts(&mut self) {
        if let Some(r) = &self.running {
            if !r.hello_done && r.started.elapsed() > self.cfg.hello_timeout {
                let t = self.cfg.hello_timeout;
                self.stop_child("handshake timeout");
                self.status(ConnState::Failed, format!("no handshake within {t:?}"));
                self.schedule_restart();
                return;
            }
        }
        let read_deadline = self.cfg.read_timeout;
        if self.pending.values().any(|(p, at)| {
            !matches!(p, Pending::Trade { .. } | Pending::Hello) && at.elapsed() > read_deadline
        }) {
            self.on_failure("worker unresponsive");
            return;
        }
        if self
            .in_flight
            .is_some_and(|(_, since)| since.elapsed() > self.cfg.op_timeout)
        {
            // The worker may still be inside order_send: anything written now could execute
            // much later. Quarantine: report honestly, kill, restart. Never resend.
            self.on_failure("trade timed out");
        }
    }

    /// Worker unusable: report every trade op honestly, kill it, restart later.
    fn on_failure(&mut self, why: &str) {
        // Kill first, report second: once we tell the UI "state unknown"/"not sent",
        // nothing buffered may still reach the terminal.
        if let Some(mut r) = self.running.take() {
            drop(r.writer);
            let _ = r.child.kill();
            let _ = r.child.wait();
        }
        self.fail_in_flight(why);
        self.fail_queue(&format!("not sent: {why}"));
        self.pending.clear();
        self.status(ConnState::Failed, why.to_string());
        self.schedule_restart();
    }

    fn schedule_restart(&mut self) {
        if self.halted {
            return;
        }
        let delay = self
            .cfg
            .backoff
            .get(self.attempts)
            .or(self.cfg.backoff.last())
            .copied()
            .unwrap_or(Duration::from_secs(5));
        self.attempts += 1;
        self.restart_at = Some(Instant::now() + delay);
        self.log(format!("restarting worker in {delay:?}"));
    }

    /// Graceful stop: queue `shutdown`, wait up to 3 s, then kill. The deadline starts
    /// before anything is written, and writes happen on the writer thread, so this
    /// cannot hang on a full pipe.
    fn stop_child(&mut self, why: &str) {
        if self.in_flight.is_some() {
            // The trade line may still sit in the writer buffer. A graceful stop would
            // give it a chance to execute after we reported it: kill first, then report.
            if let Some(mut r) = self.running.take() {
                drop(r.writer);
                let _ = r.child.kill();
                let _ = r.child.wait();
            }
        }
        self.fail_in_flight(why);
        self.fail_queue(&format!("not sent: {why}"));
        self.pending.clear();
        if let Some(mut r) = self.running.take() {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut line = serde_json::to_string(&Request {
                id: 0,
                expected_login: None,
                expected_server: None,
                op: Op::Shutdown,
            })
            .expect("serializes");
            line.push('\n');
            let _ = r.writer.send(line);
            drop(r.writer); // writer thread ends after the shutdown line -> EOF
            loop {
                match r.child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(30))
                    }
                    _ => {
                        let _ = r.child.kill();
                        let _ = r.child.wait();
                        break;
                    }
                }
            }
        }
    }
}

fn decode<T>(r: serde_json::Result<T>) -> Result<T, WorkerError> {
    r.map_err(|e| WorkerError {
        code: ErrorCode::Internal,
        message: format!("unexpected worker result: {e}"),
    })
}

#[cfg(windows)]
fn hide_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_: &mut Command) {}
