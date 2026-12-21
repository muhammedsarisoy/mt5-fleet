# T01: Python MT5 worker

**Agent:** Codex · **Branch:** `agent/codex` · **Files:** `worker/mt5_worker.py`, `worker/tests/**`

## Goal
Implement `docs/PROTOCOL.md` exactly: a thin, stateless adapter between JSON lines and the `MetaTrader5`
module. No business logic.

## Requirements
1. CLI: `--path` (required), `--portable`, `--interval-ms` (default 500, minimum 100).
2. Startup: `mt5.initialize(path=..., portable=...)`, then emit one `connection` message. Never pass credentials.
3. Main thread: read stdin line by line and dispatch each op. Exit 0 on `shutdown` or stdin EOF.
4. Snapshot thread: every interval, while connected, emit a `snapshot` message. Watch `terminal_info().connected`
   and emit a `connection` message on every change.
5. One `threading.Lock` around **all** `mt5.*` calls. A separate lock around stdout writes. `flush()` after each line.
6. Every response carries the request `id`. Exceptions inside a handler become `internal` errors; the worker
   keeps running.
7. Filling-mode fallback exactly as specified. Retry **only** on 10030.
8. Field mapping exactly as specified (`0.0` SL/TP becomes `null`, order types, `server_time` rule).
9. `comment` truncated to 31 chars. `volume`/`price` sent as float.

## Tests (`worker/tests/test_worker.py`, `unittest`, no real MT5)
Build a fake `MetaTrader5` module (namedtuple results, configurable retcodes) and inject it into
`sys.modules` before importing the worker. Required cases:
* `hello`, `snapshot` mapping (buy/sell, SL `0.0` becomes `null`, stop-limit order skipped with a log line)
* `market_order` buy uses ask, sell uses bid; `comment` truncation; `magic`/`deviation` passed through
* filling fallback: 10030 then 10009, giving exactly 2 `order_send` calls; 10006 gives exactly 1 call and returns the retcode
* `order_send` returns `None`, giving a `trade_failed` error with the last_error text
* `close_position` sends the opposite side with `position=ticket`; partial volume
* bad JSON line gives `bad_request` with `id 0`; unknown op gives `bad_request` with the same id
* end-to-end: run the worker as a subprocess with the fake module on `PYTHONPATH`, send 3 lines, assert 3 responses plus the connection line

## Done when
`python -m py_compile worker/mt5_worker.py` passes, and `python -m unittest discover -s worker/tests -v` is green.
Then a manual check on a **demo** terminal (`hello`, `snapshot`, `list_symbols`) is described in the PR. If you
cannot run MT5, say so.
