#!/usr/bin/env python3
"""mt5-fleet worker: JSON-lines adapter between mt5-fleet and ONE MetaTrader 5 terminal.

Normative spec: docs/PROTOCOL.md. This module holds no business logic. It maps
protocol requests 1:1 to calls into the official ``MetaTrader5`` package.

Safety rules implemented here:
* credentials are never passed to ``mt5.initialize`` (the terminal must already be logged in);
* a trade request is only ever sent in response to an explicit request line;
* the only automatic resend is the filling-mode fallback on retcode 10030
  (TRADE_RETCODE_INVALID_FILL), which guarantees nothing was placed.
"""

from __future__ import annotations

import argparse
import json
import math
import sys
import threading
import time
from typing import Any, Callable, TextIO

PROTOCOL_VERSION = 4
WORKER_VERSION = "0.2.0"
MAX_RATES = 2000
TIMEFRAMES = {"m1", "m5", "m15", "m30", "h1", "h4", "d1"}
RETCODE_INVALID_FILL = 10030
COMMENT_MAX = 31
TRADING_OPS = frozenset(
    {"market_order", "pending_order", "modify_position", "modify_order", "close_position", "cancel_order"}
)


class ProtocolError(Exception):
    """A request failure reported to the bridge as ``{"error": {...}}``."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code
        self.message = message


def _none_if_zero(v: Any) -> float | None:
    return float(v) if v else None


def _zero_if_none(v: float | None) -> float:
    return float(v) if v is not None else 0.0


# ---------------------------------------------------------------- params


def _req(params: dict[str, Any], name: str, kind: type) -> Any:
    if name not in params or params[name] is None:
        raise ProtocolError("bad_request", f"missing parameter '{name}'")
    v = params[name]
    if kind is float and isinstance(v, (int, float)) and not isinstance(v, bool):
        if not math.isfinite(v):
            raise ProtocolError("bad_request", f"parameter '{name}' must be finite")
        return float(v)
    if kind is int and isinstance(v, int) and not isinstance(v, bool) and v >= 0:
        return v
    if kind is str and isinstance(v, str):
        return v
    raise ProtocolError("bad_request", f"parameter '{name}' has the wrong type")


def _opt_positive(params: dict[str, Any], name: str) -> float | None:
    """Nullable price/volume. The key MUST be present: a missing key must never be
    read as null, because null means "no stop" or "close everything"."""
    if name not in params:
        raise ProtocolError("bad_request", f"missing parameter '{name}' (send null explicitly)")
    v = params[name]
    if v is None:
        return None
    if isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v) and v > 0:
        return float(v)
    raise ProtocolError("bad_request", f"parameter '{name}' must be a finite number > 0 or null")


def _positive(params: dict[str, Any], name: str) -> float:
    v = _req(params, name, float)
    if not v > 0:
        raise ProtocolError("bad_request", f"parameter '{name}' must be > 0")
    return v


class Worker:
    def __init__(
        self,
        mt5: Any,
        out: TextIO,
        path: str,
        portable: bool = False,
        interval_ms: int = 500,
    ) -> None:
        self.mt5 = mt5
        self.out = out
        self.path = path
        self.portable = portable
        self.interval = max(interval_ms, 100) / 1000.0
        self.mt5_lock = threading.Lock()  # every mt5.* call goes through this
        self.out_lock = threading.Lock()
        self.initialized = False
        self.connected = False
        self.stop = threading.Event()
        self._ref_symbol: str | None = None
        self._warned_orders: set[int] = set()
        self.handlers: dict[str, Callable[[dict[str, Any]], Any]] = {
            "hello": self.op_hello,
            "snapshot": self.op_snapshot,
            "list_symbols": self.op_list_symbols,
            "symbol_spec": self.op_symbol_spec,
            "tick": self.op_tick,
            "rates": self.op_rates,
            "market_order": self.op_market_order,
            "pending_order": self.op_pending_order,
            "modify_position": self.op_modify_position,
            "modify_order": self.op_modify_order,
            "close_position": self.op_close_position,
            "cancel_order": self.op_cancel_order,
        }

    # ------------------------------------------------------------ output

    def emit(self, msg: dict[str, Any]) -> None:
        line = json.dumps(msg, separators=(",", ":"), ensure_ascii=False)
        with self.out_lock:
            self.out.write(line + "\n")
            self.out.flush()

    def log(self, level: str, message: str) -> None:
        self.emit({"type": "log", "level": level, "message": message})

    def _last_error(self) -> str:
        try:
            code, text = self.mt5.last_error()
            return f"{code}: {text}"
        except Exception:  # last_error itself must never break error reporting
            return "unknown error"

    # ------------------------------------------------------------ lifecycle

    def start(self) -> None:
        if self.mt5 is None:
            self.emit({"type": "connection", "connected": False, "reason": "MetaTrader5 package not installed (pip install MetaTrader5)"})
            return
        with self.mt5_lock:
            kwargs: dict[str, Any] = {"path": self.path}
            if self.portable:
                kwargs["portable"] = True
            ok = bool(self.mt5.initialize(**kwargs))
            reason = "" if ok else self._last_error()
            if ok:
                ti = self.mt5.terminal_info()
                self.connected = bool(ti and ti.connected)
                if not self.connected:
                    reason = "terminal is not connected to the trade server"
        self.initialized = ok
        self.emit({"type": "connection", "connected": ok and self.connected, "reason": reason})

    def shutdown(self) -> None:
        self.stop.set()
        if self.initialized:
            with self.mt5_lock:
                try:
                    self.mt5.shutdown()
                except Exception:
                    pass
            self.initialized = False

    def snapshot_loop(self) -> None:
        while not self.stop.wait(self.interval):
            if not self.initialized:
                continue
            try:
                with self.mt5_lock:
                    ti = self.mt5.terminal_info()
                now_connected = bool(ti and ti.connected)
                # Publish connectivity first and independently: a failing snapshot read
                # must never hide that the terminal came back (or went away).
                if now_connected != self.connected:
                    self.connected = now_connected
                    reason = "" if now_connected else "terminal lost the trade server connection"
                    self.emit({"type": "connection", "connected": now_connected, "reason": reason})
                if not now_connected:
                    continue
                with self.mt5_lock:
                    snap = self._snapshot_locked()
                self.emit({"type": "snapshot", "snapshot": snap})
            except ProtocolError as exc:
                self.log("error", f"snapshot skipped: {exc.message}")
            except Exception as exc:  # keep the timer alive; report and continue
                self.log("error", f"snapshot failed: {exc!r}")

    # ------------------------------------------------------------ dispatch

    def handle_line(self, line: str) -> bool:
        """Processes one request line. Returns False when the worker must exit."""
        try:
            req = json.loads(line)
        except ValueError as exc:
            self._respond_error(0, "bad_request", f"invalid JSON: {exc}")
            return True
        if not isinstance(req, dict):
            self._respond_error(0, "bad_request", "request must be a JSON object")
            return True
        rid = req.get("id")
        if not isinstance(rid, int) or isinstance(rid, bool) or rid < 0:
            self._respond_error(0, "bad_request", "missing or invalid 'id'")
            return True
        op = req.get("op")
        if op == "shutdown":
            self.emit({"type": "response", "id": rid, "result": None})
            return False
        handler = self.handlers.get(op) if isinstance(op, str) else None
        if handler is None:
            self._respond_error(rid, "bad_request", f"unknown op {op!r}")
            return True
        if not self.initialized:
            self._respond_error(rid, "not_connected", "terminal not initialized")
            return True
        if op in TRADING_OPS:
            el = req.get("expected_login")
            es = req.get("expected_server")
            if not isinstance(el, int) or isinstance(el, bool) or el <= 0 or not isinstance(es, str) or not es:
                self._respond_error(rid, "bad_request", "trading ops require 'expected_login' and 'expected_server'")
                return True
        try:
            result = handler(req)
        except ProtocolError as exc:
            self._respond_error(rid, exc.code, exc.message)
        except Exception as exc:
            self._respond_error(rid, "internal", f"{type(exc).__name__}: {exc}")
        else:
            self.emit({"type": "response", "id": rid, "result": result})
        return True

    def _respond_error(self, rid: int, code: str, message: str) -> None:
        self.emit({"type": "response", "id": rid, "error": {"code": code, "message": message}})

    # ------------------------------------------------------------ mapping (call with lock held)

    def _account_locked(self) -> dict[str, Any]:
        a = self.mt5.account_info()
        if a is None:
            raise ProtocolError("internal", f"account_info failed: {self._last_error()}")
        ti = self.mt5.terminal_info()
        return {
            "login": int(a.login),
            "server": str(a.server),
            "name": str(a.name),
            "currency": str(a.currency),
            "leverage": int(a.leverage),
            "balance": float(a.balance),
            "equity": float(a.equity),
            "profit": float(a.profit),
            "margin": float(a.margin),
            "margin_free": float(a.margin_free),
            "margin_level": float(a.margin_level or 0.0),
            "trade_allowed": bool(a.trade_allowed),
            "trade_expert": bool(ti.trade_allowed) if ti is not None else False,
        }

    def _position(self, p: Any) -> dict[str, Any]:
        return {
            "ticket": int(p.ticket),
            "symbol": str(p.symbol),
            "side": "buy" if p.type == self.mt5.POSITION_TYPE_BUY else "sell",
            "volume": float(p.volume),
            "price_open": float(p.price_open),
            "price_current": float(p.price_current),
            "sl": _none_if_zero(p.sl),
            "tp": _none_if_zero(p.tp),
            "profit": float(p.profit),
            "swap": float(p.swap),
            "magic": int(p.magic),
            "comment": str(p.comment),
            "time": int(p.time),
        }

    def _pending_kind(self, order_type: int) -> str | None:
        m = self.mt5
        return {
            m.ORDER_TYPE_BUY_LIMIT: "buy_limit",
            m.ORDER_TYPE_SELL_LIMIT: "sell_limit",
            m.ORDER_TYPE_BUY_STOP: "buy_stop",
            m.ORDER_TYPE_SELL_STOP: "sell_stop",
        }.get(order_type)

    def _orders_locked(self) -> list[dict[str, Any]]:
        out = []
        orders = self.mt5.orders_get()
        if orders is None:
            raise ProtocolError("internal", f"orders_get failed: {self._last_error()}")
        for o in orders:
            kind = self._pending_kind(o.type)
            if kind is None:
                if o.ticket not in self._warned_orders:
                    self._warned_orders.add(o.ticket)
                    self.log("warn", f"order {o.ticket} has unsupported type {o.type}; not shown")
                continue
            out.append(
                {
                    "ticket": int(o.ticket),
                    "symbol": str(o.symbol),
                    "kind": kind,
                    "volume": float(o.volume_current),
                    "price": float(o.price_open),
                    "sl": _none_if_zero(o.sl),
                    "tp": _none_if_zero(o.tp),
                    "magic": int(o.magic),
                    "comment": str(o.comment),
                    "time_setup": int(o.time_setup),
                }
            )
        return out

    def _server_time_locked(self, positions: list[dict[str, Any]]) -> int:
        if self._ref_symbol is None:
            for s in self.mt5.symbols_get() or ():  # None here only loses the time source
                if s.visible:
                    self._ref_symbol = str(s.name)
                    break
        if self._ref_symbol is not None:
            t = self.mt5.symbol_info_tick(self._ref_symbol)
            if t is not None and t.time:
                return int(t.time)
        if positions:
            return max(p["time"] for p in positions)
        return int(time.time())

    def _snapshot_locked(self) -> dict[str, Any]:
        """All parts must come from one account: if the terminal switched accounts
        while we were reading, the snapshot is discarded."""
        account = self._account_locked()
        raw_positions = self.mt5.positions_get()
        if raw_positions is None:
            raise ProtocolError("internal", f"positions_get failed: {self._last_error()}")
        positions = [self._position(p) for p in raw_positions]
        orders = self._orders_locked()
        after = self.mt5.account_info()
        if after is None or int(after.login) != account["login"] or str(after.server) != account["server"]:
            raise ProtocolError("internal", "account changed while reading the snapshot; discarded")
        return {
            "account": account,
            "positions": positions,
            "orders": orders,
            "server_time": self._server_time_locked(positions),
        }

    def _guard_trade_locked(self, p: dict[str, Any]) -> None:
        """Checked under the mt5 lock immediately before any order_send."""
        ti = self.mt5.terminal_info()
        if ti is None or not ti.connected:
            raise ProtocolError("not_connected", "terminal is not connected to the trade server; not sent")
        a = self.mt5.account_info()
        if a is None:
            raise ProtocolError("internal", f"account_info failed, not sent: {self._last_error()}")
        if int(a.login) != int(p["expected_login"]) or str(a.server) != str(p["expected_server"]):
            raise ProtocolError(
                "account_mismatch",
                "terminal is logged into a different account than the one confirmed; not sent",
            )

    def _symbol_info_locked(self, symbol: str) -> Any:
        if not self.mt5.symbol_select(symbol, True):
            raise ProtocolError("unknown_symbol", f"{symbol}: {self._last_error()}")
        info = self.mt5.symbol_info(symbol)
        if info is None:
            raise ProtocolError("unknown_symbol", symbol)
        return info

    def _tick_locked(self, symbol: str) -> Any:
        t = self.mt5.symbol_info_tick(symbol)
        if t is None:
            raise ProtocolError("unknown_symbol", f"no tick for {symbol}")
        return t

    @staticmethod
    def _market_value(v: Any, what: str) -> float:
        """Values read from MT5 that go into a trade request must be finite and > 0."""
        try:
            f = float(v)
        except (TypeError, ValueError):
            f = math.nan
        if not (math.isfinite(f) and f > 0):
            raise ProtocolError("internal", f"invalid {what} from terminal ({v!r}); not sent")
        return f

    def _filling_candidates(self, info: Any) -> list[int]:
        m = self.mt5
        modes = int(getattr(info, "filling_mode", 0) or 0)
        out = []
        if modes & 1:
            out.append(m.ORDER_FILLING_FOK)
        if modes & 2:
            out.append(m.ORDER_FILLING_IOC)
        out.append(m.ORDER_FILLING_RETURN)
        return out

    def _send_locked(
        self,
        p: dict[str, Any],
        request: dict[str, Any],
        fillings: list[int] | None,
        before_retry: Callable[[dict[str, Any]], None] | None = None,
    ) -> dict[str, Any]:
        """Sends one trade request. Resends ONLY on 10030 with the next filling mode.

        The account/connectivity guard runs immediately before EVERY order_send,
        including fallbacks: the terminal can switch accounts between two sends."""
        candidates: list[int | None] = list(fillings) if fillings else [None]
        for i, filling in enumerate(candidates):
            if i > 0 and before_retry is not None:
                before_retry(request)  # may raise: nothing more is sent
            # Last thing before order_send: nothing may run between this guard and the send.
            self._guard_trade_locked(p)
            req = dict(request)
            if filling is not None:
                req["type_filling"] = filling
            res = self.mt5.order_send(req)
            if res is None:
                raise ProtocolError("trade_failed", f"order_send returned None: {self._last_error()}")
            if res.retcode == RETCODE_INVALID_FILL and i + 1 < len(candidates):
                self.log("info", f"filling mode {filling} rejected (10030), trying next")
                continue
            return {
                "retcode": int(res.retcode),
                "order": int(res.order),
                "deal": int(res.deal),
                "volume": float(res.volume),
                "price": float(res.price),
                "comment": str(res.comment),
            }
        raise AssertionError("unreachable")

    def _position_by_ticket_locked(self, ticket: int) -> Any:
        found = self.mt5.positions_get(ticket=ticket)
        if found is None:
            raise ProtocolError("internal", f"positions_get failed: {self._last_error()}")
        if not found:
            raise ProtocolError("unknown_ticket", f"position {ticket} not found")
        return found[0]

    def _order_by_ticket_locked(self, ticket: int) -> Any:
        found = self.mt5.orders_get(ticket=ticket)
        if found is None:
            raise ProtocolError("internal", f"orders_get failed: {self._last_error()}")
        if not found:
            raise ProtocolError("unknown_ticket", f"order {ticket} not found")
        return found[0]

    # ------------------------------------------------------------ ops

    def op_hello(self, _: dict[str, Any]) -> dict[str, Any]:
        with self.mt5_lock:
            v = self.mt5.version()
            account = self._account_locked()
        mt5_version = f"{v[0]}.{v[1]}" if v else "unknown"
        return {
            "protocol_version": PROTOCOL_VERSION,
            "worker_version": WORKER_VERSION,
            "mt5_version": mt5_version,
            "terminal_path": self.path,
            "account": account,
        }

    def op_snapshot(self, _: dict[str, Any]) -> dict[str, Any]:
        with self.mt5_lock:
            return self._snapshot_locked()

    def op_list_symbols(self, _: dict[str, Any]) -> list[str]:
        with self.mt5_lock:
            symbols = self.mt5.symbols_get()
            if symbols is None:
                raise ProtocolError("internal", f"symbols_get failed: {self._last_error()}")
            return [str(s.name) for s in symbols if s.visible]

    def op_symbol_spec(self, p: dict[str, Any]) -> dict[str, Any]:
        symbol = _req(p, "symbol", str)
        with self.mt5_lock:
            i = self._symbol_info_locked(symbol)
        return {
            "name": str(i.name),
            "digits": int(i.digits),
            "point": float(i.point),
            "volume_min": float(i.volume_min),
            "volume_max": float(i.volume_max),
            "volume_step": float(i.volume_step),
            "tick_value": float(i.trade_tick_value),
            "tick_size": float(i.trade_tick_size),
            "contract_size": float(i.trade_contract_size),
        }

    def op_tick(self, p: dict[str, Any]) -> dict[str, Any]:
        symbol = _req(p, "symbol", str)
        with self.mt5_lock:
            self._symbol_info_locked(symbol)
            t = self._tick_locked(symbol)
        return {"symbol": symbol, "bid": float(t.bid), "ask": float(t.ask), "time_msc": int(t.time_msc)}

    def op_rates(self, p: dict[str, Any]) -> dict[str, Any]:
        symbol = _req(p, "symbol", str)
        timeframe = _req(p, "timeframe", str)
        start = _req(p, "start", int)
        count = _req(p, "count", int)
        if timeframe not in TIMEFRAMES:
            raise ProtocolError("bad_request", f"unknown timeframe '{timeframe}'")
        if not 1 <= count <= MAX_RATES:
            raise ProtocolError("bad_request", f"count must be 1..{MAX_RATES}")
        with self.mt5_lock:
            self._symbol_info_locked(symbol)
            rows = self.mt5.copy_rates_from_pos(symbol, getattr(self.mt5, f"TIMEFRAME_{timeframe.upper()}"), start, count)
            if rows is None:
                raise ProtocolError("internal", f"no price history for {symbol}: {self._last_error()}")
        bars = [
            [int(r["time"]), float(r["open"]), float(r["high"]), float(r["low"]), float(r["close"]), int(r["tick_volume"])]
            for r in rows
        ]
        return {"symbol": symbol, "timeframe": timeframe, "start": start, "bars": bars}

    def op_market_order(self, p: dict[str, Any]) -> dict[str, Any]:
        m = self.mt5
        symbol = _req(p, "symbol", str)
        side = _req(p, "side", str)
        if side not in ("buy", "sell"):
            raise ProtocolError("bad_request", "side must be 'buy' or 'sell'")
        volume = _positive(p, "volume")
        sl, tp = _opt_positive(p, "sl"), _opt_positive(p, "tp")
        deviation = _req(p, "deviation_points", int)
        magic = _req(p, "magic", int)
        comment = _req(p, "comment", str)[:COMMENT_MAX]
        with self.mt5_lock:
            self._guard_trade_locked(p)
            info = self._symbol_info_locked(symbol)
            tick = self._tick_locked(symbol)
            request = {
                "action": m.TRADE_ACTION_DEAL,
                "symbol": symbol,
                "volume": volume,
                "type": m.ORDER_TYPE_BUY if side == "buy" else m.ORDER_TYPE_SELL,
                "price": self._market_value(tick.ask if side == "buy" else tick.bid, "price"),
                "sl": _zero_if_none(sl),
                "tp": _zero_if_none(tp),
                "deviation": deviation,
                "magic": magic,
                "comment": comment,
                "type_time": m.ORDER_TIME_GTC,
            }
            return self._send_locked(p, request, self._filling_candidates(info))

    def op_pending_order(self, p: dict[str, Any]) -> dict[str, Any]:
        m = self.mt5
        symbol = _req(p, "symbol", str)
        kinds = {
            "buy_limit": m.ORDER_TYPE_BUY_LIMIT,
            "sell_limit": m.ORDER_TYPE_SELL_LIMIT,
            "buy_stop": m.ORDER_TYPE_BUY_STOP,
            "sell_stop": m.ORDER_TYPE_SELL_STOP,
        }
        kind = _req(p, "kind", str)
        if kind not in kinds:
            raise ProtocolError("bad_request", f"unknown kind {kind!r}")
        volume = _positive(p, "volume")
        price = _positive(p, "price")
        sl, tp = _opt_positive(p, "sl"), _opt_positive(p, "tp")
        magic = _req(p, "magic", int)
        comment = _req(p, "comment", str)[:COMMENT_MAX]
        with self.mt5_lock:
            self._guard_trade_locked(p)
            info = self._symbol_info_locked(symbol)
            request = {
                "action": m.TRADE_ACTION_PENDING,
                "symbol": symbol,
                "volume": volume,
                "type": kinds[kind],
                "price": price,
                "sl": _zero_if_none(sl),
                "tp": _zero_if_none(tp),
                "magic": magic,
                "comment": comment,
                "type_time": m.ORDER_TIME_GTC,
            }
            # MQL5 docs: pending orders use RETURN. FOK/IOC only as a 10030 fallback.
            fillings = [m.ORDER_FILLING_RETURN] + [f for f in self._filling_candidates(info) if f != m.ORDER_FILLING_RETURN]
            return self._send_locked(p, request, fillings)

    def op_modify_position(self, p: dict[str, Any]) -> dict[str, Any]:
        ticket = _req(p, "ticket", int)
        sl, tp = _opt_positive(p, "sl"), _opt_positive(p, "tp")
        with self.mt5_lock:
            self._guard_trade_locked(p)
            pos = self._position_by_ticket_locked(ticket)
            request = {
                "action": self.mt5.TRADE_ACTION_SLTP,
                "position": ticket,
                "symbol": str(pos.symbol),
                "sl": _zero_if_none(sl),
                "tp": _zero_if_none(tp),
            }
            return self._send_locked(p, request, None)

    def op_modify_order(self, p: dict[str, Any]) -> dict[str, Any]:
        ticket = _req(p, "ticket", int)
        price = _positive(p, "price")
        sl, tp = _opt_positive(p, "sl"), _opt_positive(p, "tp")
        with self.mt5_lock:
            self._guard_trade_locked(p)
            order = self._order_by_ticket_locked(ticket)
            request = {
                "action": self.mt5.TRADE_ACTION_MODIFY,
                "order": ticket,
                "symbol": str(order.symbol),
                "price": price,
                "sl": _zero_if_none(sl),
                "tp": _zero_if_none(tp),
                # Keep the order's lifetime exactly as it is; never extend it silently.
                "type_time": int(order.type_time),
            }
            if int(getattr(order, "time_expiration", 0) or 0):
                request["expiration"] = int(order.time_expiration)
            return self._send_locked(p, request, None)

    def op_close_position(self, p: dict[str, Any]) -> dict[str, Any]:
        m = self.mt5
        ticket = _req(p, "ticket", int)
        volume = _opt_positive(p, "volume")
        deviation = _req(p, "deviation_points", int)
        if volume is not None and not volume > 0:
            raise ProtocolError("bad_request", "volume must be > 0 or null")
        with self.mt5_lock:
            self._guard_trade_locked(p)
            pos = self._position_by_ticket_locked(ticket)
            pos_volume = self._market_value(pos.volume, "position volume")
            if volume is not None and volume > pos_volume + 1e-9:
                raise ProtocolError("bad_request", f"volume {volume} exceeds position volume {pos_volume}")
            info = self._symbol_info_locked(str(pos.symbol))
            tick = self._tick_locked(str(pos.symbol))
            is_buy = pos.type == m.POSITION_TYPE_BUY
            request = {
                "action": m.TRADE_ACTION_DEAL,
                "position": ticket,
                "symbol": str(pos.symbol),
                "volume": volume if volume is not None else pos_volume,
                "type": m.ORDER_TYPE_SELL if is_buy else m.ORDER_TYPE_BUY,
                "price": self._market_value(tick.bid if is_buy else tick.ask, "price"),
                "deviation": deviation,
                "magic": int(pos.magic),
                "comment": "mt5-fleet close",
                "type_time": m.ORDER_TIME_GTC,
            }

            def unchanged(_: dict[str, Any]) -> None:
                # Before a fallback send, the position must still be exactly what we priced.
                now = self._position_by_ticket_locked(ticket)
                if now.type != pos.type or str(now.symbol) != str(pos.symbol) or abs(self._market_value(now.volume, "position volume") - pos_volume) > 1e-9:
                    raise ProtocolError("internal", "position changed between attempts; not sent")

            return self._send_locked(p, request, self._filling_candidates(info), before_retry=unchanged)

    def op_cancel_order(self, p: dict[str, Any]) -> dict[str, Any]:
        ticket = _req(p, "ticket", int)
        with self.mt5_lock:
            self._guard_trade_locked(p)
            self._order_by_ticket_locked(ticket)
            return self._send_locked(p, {"action": self.mt5.TRADE_ACTION_REMOVE, "order": ticket}, None)


def _load_mt5() -> Any:
    try:
        import MetaTrader5  # type: ignore[import-not-found]
    except ImportError:
        return None
    return MetaTrader5


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="mt5-fleet worker (one per MT5 terminal)")
    ap.add_argument("--path", required=True, help="absolute path to terminal64.exe")
    ap.add_argument("--portable", action="store_true")
    ap.add_argument("--interval-ms", type=int, default=500)
    args = ap.parse_args(argv)

    for stream in (sys.stdin, sys.stdout):
        try:
            stream.reconfigure(encoding="utf-8")  # type: ignore[attr-defined]
        except (AttributeError, ValueError):
            pass

    worker = Worker(_load_mt5(), sys.stdout, args.path, args.portable, args.interval_ms)
    worker.start()
    timer = threading.Thread(target=worker.snapshot_loop, name="snapshot", daemon=True)
    timer.start()
    try:
        for line in sys.stdin:
            if not line.strip():
                continue
            if not worker.handle_line(line):
                break
    finally:
        worker.shutdown()
        timer.join(timeout=2)
    return 0


if __name__ == "__main__":
    sys.exit(main())
