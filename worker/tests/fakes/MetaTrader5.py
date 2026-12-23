"""Fake ``MetaTrader5`` module for worker tests. Never talks to a terminal.

Tests mutate ``STATE`` (call ``reset()`` first). Constants use the real MT5 values.
"""

from __future__ import annotations

from collections import namedtuple
from typing import Any

POSITION_TYPE_BUY, POSITION_TYPE_SELL = 0, 1
ORDER_TYPE_BUY, ORDER_TYPE_SELL = 0, 1
ORDER_TYPE_BUY_LIMIT, ORDER_TYPE_SELL_LIMIT = 2, 3
ORDER_TYPE_BUY_STOP, ORDER_TYPE_SELL_STOP = 4, 5
ORDER_TYPE_BUY_STOP_LIMIT, ORDER_TYPE_SELL_STOP_LIMIT = 6, 7
TRADE_ACTION_DEAL, TRADE_ACTION_PENDING, TRADE_ACTION_SLTP = 1, 5, 6
TRADE_ACTION_MODIFY, TRADE_ACTION_REMOVE = 7, 8
ORDER_FILLING_FOK, ORDER_FILLING_IOC, ORDER_FILLING_RETURN = 0, 1, 2
ORDER_TIME_GTC, ORDER_TIME_DAY, ORDER_TIME_SPECIFIED = 0, 1, 2
TIMEFRAME_M1, TIMEFRAME_M5, TIMEFRAME_M15, TIMEFRAME_M30 = 1, 5, 15, 30
TIMEFRAME_H1, TIMEFRAME_H4, TIMEFRAME_D1 = 16385, 16388, 16408

AccountInfo = namedtuple(
    "AccountInfo",
    "login server name currency leverage balance equity profit margin margin_free margin_level trade_allowed",
)
TerminalInfo = namedtuple("TerminalInfo", "connected trade_allowed path")
TradePosition = namedtuple(
    "TradePosition",
    "ticket symbol type volume price_open price_current sl tp profit swap magic comment time",
)
TradeOrder = namedtuple(
    "TradeOrder",
    "ticket symbol type volume_current price_open sl tp magic comment time_setup type_time time_expiration",
)
SymbolInfo = namedtuple(
    "SymbolInfo",
    "name visible digits point volume_min volume_max volume_step trade_tick_value trade_tick_size trade_contract_size filling_mode",
)
Tick = namedtuple("Tick", "time bid ask time_msc")
OrderSendResult = namedtuple("OrderSendResult", "retcode deal order volume price comment")


class _State:
    def __init__(self) -> None:
        self.init_ok = True
        self.init_kwargs: dict[str, Any] = {}
        self.connected = True
        self.algo = True
        self.account = AccountInfo(5000001, "Demo-Server", "Test", "USD", 100, 100000.0, 100050.0, 50.0, 0.0, 100050.0, 0.0, True)
        self.positions = [
            TradePosition(11, "EURUSD", POSITION_TYPE_BUY, 1.0, 1.1, 1.1005, 0.0, 1.12, 50.0, 0.0, 7, "a", 1700000000),
            TradePosition(12, "EURUSD", POSITION_TYPE_SELL, 0.5, 1.1, 1.1005, 1.11, 0.0, -25.0, -1.0, 0, "b", 1700000100),
        ]
        self.orders = [
            TradeOrder(21, "EURUSD", ORDER_TYPE_BUY_LIMIT, 0.2, 1.09, 1.08, 0.0, 0, "p", 1700000200, ORDER_TIME_GTC, 0),
            TradeOrder(22, "EURUSD", ORDER_TYPE_BUY_STOP_LIMIT, 0.2, 1.12, 0.0, 0.0, 0, "sl", 1700000300, ORDER_TIME_GTC, 0),
            TradeOrder(23, "EURUSD", ORDER_TYPE_SELL_LIMIT, 0.1, 1.12, 0.0, 0.0, 0, "exp", 1700000400, ORDER_TIME_SPECIFIED, 1700086400),
        ]
        self.symbols = {
            "EURUSD": SymbolInfo("EURUSD", True, 5, 0.00001, 0.01, 100.0, 0.01, 1.0, 0.00001, 100000.0, 3),
            "HIDDEN": SymbolInfo("HIDDEN", False, 2, 0.01, 0.01, 10.0, 0.01, 1.0, 0.01, 1.0, 0),
        }
        self.ticks = {"EURUSD": Tick(1700001000, 1.1000, 1.1002, 1700001000123)}
        self.rates: list[dict[str, Any]] | None = [
            {"time": 1700000000 + 60 * i, "open": 1.1, "high": 1.2, "low": 1.0, "close": 1.15, "tick_volume": i}
            for i in range(10)
        ]
        self.rates_args: tuple[Any, ...] = ()
        self.positions_none = False
        self.orders_none = False
        self.on_send: Any = None  # callable(state) run after each order_send
        self.send_results: list[Any] = []  # retcodes or None; default 10009
        self.sent: list[dict[str, Any]] = []
        self.last_error = (1, "Success")


STATE = _State()


def reset() -> None:
    global STATE
    STATE = _State()


def initialize(path: str | None = None, **kwargs: Any) -> bool:
    STATE.init_kwargs = {"path": path, **kwargs}
    if not STATE.init_ok:
        STATE.last_error = (-6, "Terminal: Authorization failed")
    return STATE.init_ok


def shutdown() -> None:
    pass


def version() -> tuple[int, int, str]:
    return (500, 5120, "01 Dec 2026")


def last_error() -> tuple[int, str]:
    return STATE.last_error


def terminal_info() -> TerminalInfo:
    return TerminalInfo(STATE.connected, STATE.algo, r"C:\MT5\Demo1")


def account_info() -> AccountInfo:
    return STATE.account


def positions_get(ticket: int | None = None, **_: Any) -> tuple | None:
    if STATE.positions_none:
        STATE.last_error = (-10001, "IPC send failed")
        return None
    return tuple(p for p in STATE.positions if ticket is None or p.ticket == ticket)


def orders_get(ticket: int | None = None, **_: Any) -> tuple | None:
    if STATE.orders_none:
        STATE.last_error = (-10001, "IPC send failed")
        return None
    return tuple(o for o in STATE.orders if ticket is None or o.ticket == ticket)


def symbols_get(*_: Any, **__: Any) -> tuple:
    return tuple(STATE.symbols.values())


def symbol_select(symbol: str, enable: bool = True) -> bool:
    return symbol in STATE.symbols


def symbol_info(symbol: str) -> SymbolInfo | None:
    return STATE.symbols.get(symbol)


def symbol_info_tick(symbol: str) -> Tick | None:
    return STATE.ticks.get(symbol)


def copy_rates_from_pos(symbol: str, timeframe: int, start: int, count: int) -> list[dict[str, Any]] | None:
    STATE.rates_args = (symbol, timeframe, start, count)
    if STATE.rates is None:
        STATE.last_error = (-4, "No history")
        return None
    end = len(STATE.rates) - start
    return STATE.rates[max(end - count, 0) : max(end, 0)]


def order_send(request: dict[str, Any]) -> OrderSendResult | None:
    STATE.sent.append(dict(request))
    code = STATE.send_results.pop(0) if STATE.send_results else 10009
    if STATE.on_send is not None:
        STATE.on_send(STATE)
    if code is None:
        STATE.last_error = (-2, "Invalid arguments")
        return None
    return OrderSendResult(code, 900 + len(STATE.sent), 800 + len(STATE.sent), request.get("volume", 0.0), request.get("price", 0.0), "fake")
