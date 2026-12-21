//! Real backend: one Python worker process per MT5 terminal.
//!
//! Thread layout:
//! * `router` thread: receives `FleetCommand`s, owns the per-terminal slots.
//! * one `slot` thread per terminal: owns the child process, its request ids,
//!   the per-account trade queue, timeouts and restarts.
//! * two reader threads per child (stdout JSON lines, stderr text) that only
//!   forward lines into the slot's inbox.
//!
//! Money-safety invariants (see AGENTS.md):
//! * trade ops for one account are sent one at a time, each waiting for its response;
//! * a trade op is never re-sent: on timeout, crash or restart it is reported as failed
//!   ("state unknown" if it may have reached the terminal, "not sent" if it did not);
//! * after a timeout or crash, the rest of that batch for that account is not sent.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fleet_core::backend::{ConnState, ConnStatus, FleetBackend, FleetCommand, FleetEvent};
use fleet_core::model::{AccountKey, TerminalRef, TradeResult};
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
    /// Time allowed for one trade op's response.
    pub op_timeout: Duration,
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
}

enum SlotCmd {
    Execute {
        batch_id: u64,
        items: Vec<(usize, Op)>,
    },
    LoadSymbols,
    LoadMarketData(String),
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
            FleetCommand::Execute { batch_id, ops } => {
                let mut per_key: HashMap<AccountKey, Vec<(usize, Op)>> = HashMap::new();
                for (index, (key, op)) in ops.into_iter().enumerate() {
                    if !op.is_trading() {
                        let _ = evt.send(op_error(
                            batch_id,
                            index,
                            &key,
                            ErrorCode::BadRequest,
                            "not a trading op; not sent",
                        ));
                    } else if slots.contains_key(&key) {
                        per_key.entry(key).or_default().push((index, op));
                    } else {
                        let _ = evt.send(op_error(
                            batch_id,
                            index,
                            &key,
                            ErrorCode::NotConnected,
                            "unknown account; not sent",
                        ));
                    }
                }
                for (key, items) in per_key {
                    send_slot(&slots, &key, SlotCmd::Execute { batch_id, items });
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
    /// The trade op currently in flight.
    Trade {
        batch_id: u64,
        index: usize,
    },
}

struct QueuedOp {
    batch_id: u64,
    index: usize,
    op: Op,
}

struct Running {
    generation: u64,
    child: Child,
    stdin: ChildStdin,
    started: Instant,
    hello_done: bool,
    hello_sent: bool,
}

struct Slot {
    term: TerminalRef,
    cfg: ProcessConfig,
    evt: Sender<FleetEvent>,
    inbox_tx: Sender<SlotMsg>,
    running: Option<Running>,
    generation: u64,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    queue: VecDeque<QueuedOp>,
    in_flight: Option<(u64, Instant)>,
    restart_at: Option<Instant>,
    attempts: usize,
    /// Set after a permanent failure (bad protocol version); only `Reconnect` clears it.
    halted: bool,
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
            match inbox.recv_timeout(Duration::from_millis(100)) {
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
                    self.on_exit("worker process exited")
                }
                Ok(_) => {} // message from an old child generation
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.stop_child("backend dropped");
                    return;
                }
            }
            self.check_timeouts();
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
                    let stdin = child.stdin.take().expect("piped stdin");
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
                    self.running = Some(Running {
                        generation: gen,
                        child,
                        stdin,
                        started: Instant::now(),
                        hello_done: false,
                        hello_sent: false,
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

    fn write(&mut self, req: &Request) -> bool {
        let Some(r) = self.running.as_mut() else {
            return false;
        };
        let mut line = serde_json::to_string(req).expect("request serializes");
        line.push('\n');
        r.stdin
            .write_all(line.as_bytes())
            .and_then(|_| r.stdin.flush())
            .is_ok()
    }

    fn request(&mut self, op: Op, pending: Pending) -> Option<u64> {
        let id = self.next_id;
        self.next_id += 1;
        if self.write(&Request { id, op }) {
            self.pending.insert(id, pending);
            Some(id)
        } else {
            None
        }
    }

    fn on_cmd(&mut self, cmd: SlotCmd) {
        match cmd {
            SlotCmd::Execute { batch_id, items } => {
                for (index, op) in items {
                    self.queue.push_back(QueuedOp {
                        batch_id,
                        index,
                        op,
                    });
                }
                self.pump();
            }
            SlotCmd::LoadSymbols => {
                if self.ready() {
                    self.request(Op::ListSymbols, Pending::Symbols);
                }
            }
            SlotCmd::LoadMarketData(symbol) => {
                if self.ready() {
                    self.request(
                        Op::SymbolSpec {
                            symbol: symbol.clone(),
                        },
                        Pending::Spec,
                    );
                    self.request(Op::Tick { symbol }, Pending::Tick);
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

    fn ready(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.hello_done)
    }

    /// Sends the next queued trade op if none is in flight.
    fn pump(&mut self) {
        if self.in_flight.is_some() {
            return;
        }
        if !self.ready() {
            if self.running.is_none() {
                self.fail_queue("not sent: worker not running");
            }
            return; // queued ops wait for the handshake of a starting worker
        }
        let Some(q) = self.queue.pop_front() else {
            return;
        };
        match self.request(
            q.op,
            Pending::Trade {
                batch_id: q.batch_id,
                index: q.index,
            },
        ) {
            Some(id) => self.in_flight = Some((id, Instant::now())),
            None => {
                // The write failed: the line may be partially written. Treat as unknown.
                let _ = self.evt.send(op_error(
                    q.batch_id,
                    q.index,
                    &self.key(),
                    ErrorCode::Internal,
                    "write to worker failed; state unknown, check terminal",
                ));
                self.fail_batch(q.batch_id, "not sent: previous op failed");
                self.on_exit("write to worker failed");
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

    fn fail_batch(&mut self, batch_id: u64, why: &str) {
        let key = self.key();
        let (drop, keep): (VecDeque<_>, VecDeque<_>) =
            self.queue.drain(..).partition(|q| q.batch_id == batch_id);
        self.queue = keep;
        for q in drop {
            let _ = self.evt.send(op_error(
                q.batch_id,
                q.index,
                &key,
                ErrorCode::Internal,
                why,
            ));
        }
    }

    fn on_line(&mut self, line: &str) {
        let msg: WorkerMessage = match serde_json::from_str(line) {
            Ok(m) => m,
            Err(e) => {
                self.log(format!(
                    "unparseable worker line ({e}): {}",
                    truncate(line, 200)
                ));
                return;
            }
        };
        match msg {
            WorkerMessage::Connection { connected, reason } => {
                let needs_hello = self.running.as_ref().is_some_and(|r| !r.hello_sent);
                if needs_hello {
                    if let Some(r) = self.running.as_mut() {
                        r.hello_sent = true;
                    }
                    if self.request(Op::Hello, Pending::Hello).is_none() {
                        self.on_exit("write to worker failed");
                    }
                    if !connected {
                        self.log(format!("terminal: {reason}"));
                    }
                } else if self.ready() {
                    if connected {
                        self.status(ConnState::Connected, "");
                    } else {
                        self.status(ConnState::TerminalOffline, reason);
                    }
                }
            }
            WorkerMessage::Snapshot { snapshot } => {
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

    fn on_response(
        &mut self,
        id: u64,
        result: Option<serde_json::Value>,
        error: Option<WorkerError>,
    ) {
        let Some(pending) = self.pending.remove(&id) else {
            if id == 0 {
                self.log(format!("worker rejected a request: {error:?}"));
            }
            return; // late answer to a timed-out request; already reported
        };
        let key = self.key();
        let outcome: Result<serde_json::Value, WorkerError> = match (result, error) {
            (_, Some(e)) => Err(e),
            (Some(v), None) => Ok(v),
            (None, None) => Ok(serde_json::Value::Null),
        };
        match pending {
            Pending::Hello => self.on_hello(outcome),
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
                    format!("worker protocol v{} but app expects v{PROTOCOL_VERSION}; update worker/mt5_worker.py", h.protocol_version),
                );
            }
            Ok(h) => {
                if let Some(r) = self.running.as_mut() {
                    r.hello_done = true;
                }
                self.attempts = 0;
                self.log(format!(
                    "worker {} connected: MT5 {}, account {} on {}",
                    h.worker_version, h.mt5_version, h.account.login, h.account.server
                ));
                self.status(
                    ConnState::Connected,
                    format!("{} {}", h.account.login, h.account.server),
                );
                self.pump();
            }
            Err(e) => {
                self.stop_child("handshake failed");
                self.status(
                    ConnState::Failed,
                    format!("handshake failed: {}", e.message),
                );
                self.fail_queue("not sent: worker not connected");
                self.schedule_restart();
            }
        }
    }

    fn check_timeouts(&mut self) {
        if let Some(r) = &self.running {
            if !r.hello_done && r.started.elapsed() > self.cfg.hello_timeout {
                self.stop_child("handshake timeout");
                self.status(
                    ConnState::Failed,
                    format!("no handshake within {:?}", self.cfg.hello_timeout),
                );
                self.fail_queue("not sent: worker not connected");
                self.schedule_restart();
                return;
            }
        }
        if let Some((id, since)) = self.in_flight {
            if since.elapsed() > self.cfg.op_timeout {
                self.in_flight = None;
                if let Some(Pending::Trade { batch_id, index }) = self.pending.remove(&id) {
                    let _ = self.evt.send(op_error(
                        batch_id,
                        index,
                        &self.key(),
                        ErrorCode::Internal,
                        "timeout; order state unknown, check terminal",
                    ));
                    self.fail_batch(batch_id, "not sent: previous op timed out");
                }
                self.pump();
            }
        }
    }

    /// Worker died or became unusable: report every trade op honestly, then restart later.
    fn on_exit(&mut self, why: &str) {
        let key = self.key();
        if let Some((id, _)) = self.in_flight.take() {
            if let Some(Pending::Trade { batch_id, index }) = self.pending.remove(&id) {
                let _ = self.evt.send(op_error(
                    batch_id,
                    index,
                    &key,
                    ErrorCode::Internal,
                    &format!("{why}; order state unknown, check terminal"),
                ));
            }
        }
        self.fail_queue(&format!("not sent: {why}"));
        self.pending.clear();
        if let Some(mut r) = self.running.take() {
            let _ = r.child.kill();
            let _ = r.child.wait();
        }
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

    /// Graceful stop: `shutdown`, wait up to 3 s, then kill. Fails pending trade ops honestly.
    fn stop_child(&mut self, why: &str) {
        let key = self.key();
        if let Some((id, _)) = self.in_flight.take() {
            if let Some(Pending::Trade { batch_id, index }) = self.pending.remove(&id) {
                let _ = self.evt.send(op_error(
                    batch_id,
                    index,
                    &key,
                    ErrorCode::Internal,
                    &format!("{why}; order state unknown, check terminal"),
                ));
            }
        }
        self.fail_queue(&format!("not sent: {why}"));
        self.pending.clear();
        if let Some(mut r) = self.running.take() {
            let mut line = serde_json::to_string(&Request {
                id: 0,
                op: Op::Shutdown,
            })
            .expect("serializes");
            line.push('\n');
            let _ = r
                .stdin
                .write_all(line.as_bytes())
                .and_then(|_| r.stdin.flush());
            drop(r.stdin);
            let deadline = Instant::now() + Duration::from_secs(3);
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

fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

#[cfg(windows)]
fn hide_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_: &mut Command) {}

/// Exposed for tests and the app's "worker found at ..." diagnostics.
pub fn describe_script(path: &Path) -> String {
    format!(
        "{} ({})",
        path.display(),
        if path.is_file() { "found" } else { "missing" }
    )
}
