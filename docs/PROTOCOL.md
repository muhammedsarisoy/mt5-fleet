# Worker protocol v4 (normative)

One Python process ("worker") per MT5 terminal. The bridge talks to it over
**stdin/stdout, one JSON object per line** (UTF-8, `\n`-terminated, flushed
after every line). stderr is free-form diagnostics; the bridge forwards it as
log lines. The Rust types in `crates/fleet-core/src/protocol.rs` and
`crates/fleet-core/src/model.rs` are the source of truth. If this document and
those types disagree, that is a bug: open an issue, do not guess.

## Launch

```
python -u worker/mt5_worker.py --path "<abs path to terminal64.exe>" [--portable] [--interval-ms 500]
```

* Requires Python >= 3.10 and `pip install MetaTrader5`. No other third-party packages.
* The worker calls `mt5.initialize(path=..., portable=...)`. It **never** passes
  login, password or server. The terminal must already be logged in.
* After initialize, the worker writes exactly one `connection` message
  (`connected: true`, or `false` plus the `mt5.last_error()` text) and keeps
  running either way. Requests sent while not connected get `not_connected`.
* The worker exits with code 0 on `shutdown`, or when stdin reaches EOF (the parent died).

## Messages: bridge -> worker

`{"id": <u64>, "op": "<name>", "expected_login": <u64>?, "expected_server": <string>?, ...params}`. `id` is unique per worker session.

* **Trading ops** (`market_order`, `pending_order`, `modify_position`, `modify_order`, `close_position`,
  `cancel_order`) **must** carry `expected_login` and `expected_server`: the account the user confirmed the op
  for (logins are only unique per server). Without them the worker answers `bad_request`. Immediately before
  **every** `order_send` (including each filling fallback), under the mt5 lock, the worker checks
  `terminal_info().connected` (else `not_connected`) and that `account_info()` login and server match (else
  `account_mismatch`). Nothing is sent when a check fails. Error texts never contain account identifiers.
* Values the worker reads from MT5 and puts into a request (bid/ask, full-close position volume) must be
  finite and > 0, else `internal` and nothing is sent.
* Every listed parameter must be **present**. Nullable ones (`sl`, `tp`, close `volume`) take an explicit
  `null`. A missing key is `bad_request`, never read as null, because null means "no stop" or "close all".
* Numbers must be finite. `volume`, `price`, and non-null `sl`/`tp` must be > 0. MT5 reads 0 as "no stop".
  The bridge validates the same rules before sending (`Op::validate`).

| op | params | result |
|---|---|---|
| `hello` | none | `HelloResult` |
| `snapshot` | none | `AccountSnapshot` |
| `list_symbols` | none | `["EURUSD", ...]`: Market Watch (`symbols_get()` filtered by `visible`) |
| `symbol_spec` | `symbol` | `SymbolSpec`. Calls `symbol_select(symbol, True)` first. |
| `tick` | `symbol` | `Tick` |
| `rates` | `symbol, timeframe, start, count` | `Rates`: `count` bars ending `start` bars before the current one, oldest first |
| `market_order` | `symbol, side, volume, sl, tp, deviation_points, magic, comment` | `TradeResult` |
| `pending_order` | `symbol, kind, volume, price, sl, tp, magic, comment` | `TradeResult` |
| `modify_position` | `ticket, sl, tp` | `TradeResult` |
| `modify_order` | `ticket, price, sl, tp` | `TradeResult` |
| `close_position` | `ticket, volume (null = full), deviation_points` | `TradeResult` |
| `cancel_order` | `ticket` | `TradeResult` |
| `shutdown` | none | `null`, then `mt5.shutdown()` and exit 0 |

Enums on the wire: `side` = `"buy" | "sell"`; `kind` = `"buy_limit" | "sell_limit" | "buy_stop" | "sell_stop"`.
`timeframe` = `"m1" | "m5" | "m15" | "m30" | "h1" | "h4" | "d1"`; `count` = 1..2000.
`sl`/`tp` = number or `null`. `null` means "none" and maps to `0.0` in MT5 requests.

## Messages: worker -> bridge

Every message has `"type"`.

* `{"type":"response","id":N,"result":<value>}`: success. Exactly one response per request id.
* `{"type":"response","id":N,"error":{"code":"<code>","message":"..."}}`: failure.
  Codes: `not_connected`, `bad_request`, `unknown_symbol`, `unknown_ticket`, `trade_failed`, `account_mismatch`, `internal`.
  If a line cannot be parsed, or has no `id`, the worker replies with `id: 0` and `bad_request`.
* `{"type":"snapshot","snapshot":<AccountSnapshot>}`: pushed every `--interval-ms` while connected.
* `{"type":"connection","connected":bool,"reason":"..."}`: sent on every change of
  `terminal_info().connected`, and once after startup.
* `{"type":"log","level":"debug|info|warn|error","message":"..."}`

## Field mapping (MT5 -> protocol)

* `AccountInfo`: `login, server, name, currency, leverage, balance, equity, profit, margin, margin_free, margin_level`;
  `trade_allowed` = `account_info().trade_allowed`; `trade_expert` = `terminal_info().trade_allowed` (the Algo Trading button).
* `Position`: `type` 0 maps to `"buy"`, 1 maps to `"sell"`; `sl`/`tp` of `0.0` map to `null`; `time` = `position.time`.
* `PendingOrder`: from `orders_get()`. `type` 2/3/4/5 map to `buy_limit/sell_limit/buy_stop/sell_stop`.
  Skip other types (stop-limit) and send one `log` warning per ticket.
* `SymbolSpec`: `digits, point, volume_min, volume_max, volume_step, trade_tick_value -> tick_value, trade_tick_size -> tick_size, trade_contract_size -> contract_size`.
* `Tick`: `bid, ask, time_msc`.
* `Rates`: `symbol, timeframe, start` as requested, `bars` from `copy_rates_from_pos` as
  `[time, open, high, low, close, tick_volume]`. Fewer bars than asked means the history ends there.
* A read that returns `None` (`positions_get`, `orders_get`, `symbols_get`, `account_info`, and the per-ticket
  lookups) is an **error** (`internal` + `last_error()`), never an empty list or `unknown_ticket`. The snapshot
  timer skips that tick and logs it, so an API hiccup can never look like "no open positions".
* The snapshot timer publishes `connection` changes **before** and independently of building a snapshot.
* A snapshot is built from one account: `account_info()` is re-read after positions and orders, and the snapshot
  is discarded (`internal`) if login or server changed in between.
* Close fallback: before a 10030 fallback send, the position is re-read and must have the same side, symbol and
  volume. Otherwise nothing more is sent (`internal`).
* Version history: v2 added `expected_login`; v3 added `expected_server`; v4 added `rates`. A v2 worker must be refused.
* `AccountSnapshot.server_time`: `symbol_info_tick(s).time` for the first visible Market Watch symbol (cache the
  name). If that is unavailable, use the newest position time, else `int(time.time())`.
* `TradeResult`: `retcode, order, deal, volume, price, comment` from the `order_send` result.
  `retcode` success = 10008/10009/10010. A non-success retcode is still a **result**, not an error.
  `order_send` returning `None` is an error `trade_failed` carrying `mt5.last_error()`.

## Trade request rules

* Market: `action=TRADE_ACTION_DEAL`, `price` = current ask (buy) / bid (sell) read immediately before sending,
  `deviation`, `magic`, `comment[:31]`, `type_time=ORDER_TIME_GTC`.
* Close: opposite-side DEAL with `position=ticket`, `volume` = requested volume or the full position volume.
* Modify position: `TRADE_ACTION_SLTP` with `position`, `symbol`, `sl`, `tp`.
  Modify order: `TRADE_ACTION_MODIFY` with `order`, `price`, `sl`, `tp`, and the order's **existing** `type_time`
  (plus `expiration` when set). The lifetime is never changed silently. Cancel: `TRADE_ACTION_REMOVE` with `order`.
* Filling mode for market and close: derive candidates from `symbol_info().filling_mode` (bit 1 = FOK, bit 2 = IOC),
  then RETURN. Pending orders: RETURN first (MQL5 docs), then FOK/IOC.
  Retry with the next candidate **only** on retcode `10030` (TRADE_RETCODE_INVALID_FILL), because that code
  guarantees nothing was placed. **Never retry on any other code.** A duplicate order is the worst bug this
  project can have.
* The worker never sends a trade request that it did not receive as a request.

## Concurrency

The `MetaTrader5` module is not documented as thread-safe. All `mt5.*` calls go
through **one lock**: the request loop and the snapshot timer share it. Stdout
writes go through a second lock so lines never interleave.
