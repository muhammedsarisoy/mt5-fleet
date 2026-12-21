# T02: ProcessBackend

**Agent:** Codex · **Files:** `crates/fleet-bridge/src/process.rs` (+ submodules), `crates/fleet-bridge/src/lib.rs` (export only), `crates/fleet-bridge/tests/**`

## Goal
A `FleetBackend` (see `fleet_core::backend`) that runs one worker process per terminal.

## API
```rust
pub struct ProcessConfig {
    pub python: Vec<String>,        // e.g. ["python", "-u"]; fallback ["py", "-3", "-u"]
    pub worker_script: PathBuf,
    pub interval_ms: u64,
    pub hello_timeout: Duration,    // default 45 s (terminal cold start is slow)
}
impl ProcessBackend { pub fn start(cfg: ProcessConfig) -> Self }
impl FleetBackend for ProcessBackend { ... }
pub fn locate_worker_script() -> Option<PathBuf>
```
`locate_worker_script` checks `<exe dir>/worker/mt5_worker.py`, then `<exe dir>/../../worker/mt5_worker.py`
(cargo target layout). Never extract a script to `%TEMP%` (security; see ARCHITECTURE).

## Behaviour
1. One supervisor thread per terminal. It owns the `Child`, a stdin writer, and a stdout reader thread.
   stderr lines become `FleetEvent::Log`. Use `CREATE_NO_WINDOW` on Windows.
2. Startup: spawn, wait for `connection`, send `hello`, check `protocol_version == PROTOCOL_VERSION`.
   On mismatch or timeout: `Status Failed` with a clear message.
3. Map worker messages to `FleetEvent` (`Snapshot`, `Status` from `connection`, `Log`). Answers to
   `LoadSymbols`/`LoadMarketData` become `Symbols`/`SymbolSpec`/`Tick` events.
4. `Execute`: ops for one account run **sequentially**, each waiting for its response (timeout 15 s, then
   `OpResult` error `internal` with "timeout, order state unknown"). Different accounts run in parallel.
   Exactly one `OpResult` per op.
5. Worker exits unexpectedly: every in-flight or queued trade op gets an `OpResult` error "worker exited,
   state unknown, check terminal". **Never re-send.** Restart with backoff 1, 2, 5, 10 s (capped), unless
   the terminal was removed.
6. `RemoveTerminal`/`Shutdown`/`Drop`: send `shutdown`, wait 3 s, then kill. No orphan processes.
7. Never block the UI thread: `send` and `try_recv` are channel operations only.

## Tests
`crates/fleet-bridge/tests/` with a **fake worker** (`tests/fixtures/fake_worker.py`, stdlib only) that speaks
the protocol, with switches for: slow hello, crash after N requests, wrong protocol version. Cover: handshake,
sequential per-account execution order, parallel across accounts, crash mid-batch (no re-send, error results),
restart, clean shutdown (no child left). Skip tests gracefully when `python` is not on PATH.

## Done when
clippy, fmt and tests are green. The PR states clearly whether a live MT5 demo run was done.
