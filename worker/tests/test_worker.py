"""Worker tests against a fake MetaTrader5 module (no terminal needed).

Run: python -m unittest discover -s worker/tests -v
"""

from __future__ import annotations

import io
import json
import os
import subprocess
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORKER_DIR = HERE.parent
sys.path.insert(0, str(HERE / "fakes"))
sys.path.insert(0, str(WORKER_DIR))

import MetaTrader5 as fake  # noqa: E402  (the fake, via sys.path)
import mt5_worker  # noqa: E402


class WorkerTestCase(unittest.TestCase):
    def setUp(self) -> None:
        fake.reset()
        self.out = io.StringIO()
        self.w = mt5_worker.Worker(fake, self.out, r"C:\MT5\Demo1\terminal64.exe")
        self.w.start()
        self.out.seek(0)
        self.out.truncate()

    def messages(self) -> list[dict]:
        return [json.loads(line) for line in self.out.getvalue().splitlines()]

    def call(self, op: str, rid: int = 1, **params) -> dict:
        if op in mt5_worker.TRADING_OPS:
            params.setdefault("expected_login", 5000001)
            params.setdefault("expected_server", "Demo-Server")
        self.out.seek(0)
        self.out.truncate()
        self.w.handle_line(json.dumps({"id": rid, "op": op, **params}))
        responses = [m for m in self.messages() if m["type"] == "response"]
        self.assertEqual(len(responses), 1, self.messages())
        self.assertEqual(responses[0]["id"], rid)
        return responses[0]

    def ok(self, op: str, **params):
        r = self.call(op, **params)
        self.assertNotIn("error", r, r)
        return r["result"]

    def err(self, op: str, **params) -> str:
        r = self.call(op, **params)
        self.assertIn("error", r, r)
        return r["error"]["code"]


class StartupTests(unittest.TestCase):
    def setUp(self) -> None:
        fake.reset()

    def test_connection_message_and_no_credentials(self) -> None:
        out = io.StringIO()
        w = mt5_worker.Worker(fake, out, r"C:\X\terminal64.exe", portable=True)
        w.start()
        msg = json.loads(out.getvalue().splitlines()[0])
        self.assertEqual(msg, {"type": "connection", "connected": True, "reason": ""})
        self.assertEqual(fake.STATE.init_kwargs, {"path": r"C:\X\terminal64.exe", "portable": True})
        for k in ("login", "password", "server"):
            self.assertNotIn(k, fake.STATE.init_kwargs)

    def test_init_failure_reports_and_refuses_requests(self) -> None:
        fake.STATE.init_ok = False
        out = io.StringIO()
        w = mt5_worker.Worker(fake, out, "x")
        w.start()
        msg = json.loads(out.getvalue().splitlines()[0])
        self.assertFalse(msg["connected"])
        self.assertIn("Authorization failed", msg["reason"])
        w.handle_line('{"id":5,"op":"snapshot"}')
        resp = json.loads(out.getvalue().splitlines()[-1])
        self.assertEqual(resp["error"]["code"], "not_connected")

    def test_missing_package(self) -> None:
        out = io.StringIO()
        w = mt5_worker.Worker(None, out, "x")
        w.start()
        self.assertIn("pip install MetaTrader5", json.loads(out.getvalue())["reason"])


class ReadOpsTests(WorkerTestCase):
    def test_hello(self) -> None:
        r = self.ok("hello")
        self.assertEqual(r["protocol_version"], mt5_worker.PROTOCOL_VERSION)
        self.assertEqual(r["mt5_version"], "500.5120")
        self.assertEqual(r["account"]["login"], 5000001)
        self.assertTrue(r["account"]["trade_expert"])

    def test_rates(self) -> None:
        r = self.ok("rates", symbol="EURUSD", timeframe="h4", start=1, count=2)
        self.assertEqual(fake.STATE.rates_args, ("EURUSD", fake.TIMEFRAME_H4, 1, 2))
        self.assertEqual([b[5] for b in r["bars"]], [7, 8])
        self.assertEqual(r["bars"][0], [1700000420, 1.1, 1.2, 1.0, 1.15, 7])
        self.assertEqual((r["timeframe"], r["start"]), ("h4", 1))

    def test_rates_errors(self) -> None:
        ok = {"symbol": "EURUSD", "timeframe": "m1", "start": 0, "count": 5}
        for bad in ({"timeframe": "m2"}, {"count": 0}, {"count": 2001}, {"start": -1}):
            self.assertEqual(self.err("rates", **{**ok, **bad}), "bad_request")
        self.assertEqual(self.err("rates", **{**ok, "symbol": "NOPE"}), "unknown_symbol")
        fake.STATE.rates = None
        self.assertEqual(self.err("rates", **ok), "internal")

    def test_snapshot_mapping(self) -> None:
        s = self.ok("snapshot")
        p1, p2 = s["positions"]
        self.assertEqual((p1["side"], p1["sl"], p1["tp"], p1["magic"]), ("buy", None, 1.12, 7))
        self.assertEqual((p2["side"], p2["sl"], p2["tp"]), ("sell", 1.11, None))
        self.assertEqual(len(s["orders"]), 2, "stop-limit order must be skipped")
        self.assertEqual(s["orders"][0]["kind"], "buy_limit")
        self.assertEqual(s["orders"][0]["volume"], 0.2)
        self.assertEqual(s["server_time"], 1700001000)
        warns = [m for m in self.messages() if m["type"] == "log" and m["level"] == "warn"]
        self.assertEqual(len(warns), 1)
        self.ok("snapshot")
        self.assertFalse([m for m in self.messages() if m["type"] == "log"], "warn only once per ticket")

    def test_server_time_fallbacks(self) -> None:
        fake.STATE.ticks = {}
        self.assertEqual(self.ok("snapshot")["server_time"], 1700000100)

    def test_symbols_spec_tick(self) -> None:
        self.assertEqual(self.ok("list_symbols"), ["EURUSD"])
        spec = self.ok("symbol_spec", symbol="EURUSD")
        self.assertEqual((spec["tick_value"], spec["tick_size"], spec["volume_step"]), (1.0, 0.00001, 0.01))
        t = self.ok("tick", symbol="EURUSD")
        self.assertEqual((t["bid"], t["ask"], t["time_msc"]), (1.1, 1.1002, 1700001000123))
        self.assertEqual(self.err("symbol_spec", symbol="NOPE"), "unknown_symbol")


class TradeOpsTests(WorkerTestCase):
    def market(self, **over):
        params = dict(symbol="EURUSD", side="buy", volume=0.5, sl=1.09, tp=None, deviation_points=20, magic=42, comment="x" * 40)
        params.update(over)
        return self.call("market_order", **params)

    def test_market_buy_uses_ask_and_maps_fields(self) -> None:
        r = self.market()
        self.assertEqual(r["result"]["retcode"], 10009)
        req = fake.STATE.sent[0]
        self.assertEqual(req["price"], 1.1002)
        self.assertEqual(req["type"], fake.ORDER_TYPE_BUY)
        self.assertEqual((req["sl"], req["tp"]), (1.09, 0.0))
        self.assertEqual((req["magic"], req["deviation"]), (42, 20))
        self.assertEqual(len(req["comment"]), 31)
        self.assertEqual(req["type_filling"], fake.ORDER_FILLING_FOK)

    def test_market_sell_uses_bid(self) -> None:
        self.market(side="sell", sl=None)
        self.assertEqual(fake.STATE.sent[0]["price"], 1.1)
        self.assertEqual(fake.STATE.sent[0]["type"], fake.ORDER_TYPE_SELL)

    def test_filling_fallback_only_on_10030(self) -> None:
        fake.STATE.send_results = [10030, 10009]
        r = self.market()
        self.assertEqual(r["result"]["retcode"], 10009)
        self.assertEqual(len(fake.STATE.sent), 2)
        self.assertEqual([s["type_filling"] for s in fake.STATE.sent], [fake.ORDER_FILLING_FOK, fake.ORDER_FILLING_IOC])

    def test_no_retry_on_other_failures(self) -> None:
        for code in (10006, 10004, 10031, 10018):
            fake.reset()
            fake.STATE.send_results = [code, 10009]
            r = self.market()
            self.assertEqual(r["result"]["retcode"], code, "non-success retcode is a result, not an error")
            self.assertEqual(len(fake.STATE.sent), 1, f"must not resend after {code}")

    def test_fallback_exhausted_returns_last_10030(self) -> None:
        fake.STATE.send_results = [10030, 10030, 10030, 10009]
        r = self.market()
        self.assertEqual(r["result"]["retcode"], 10030)
        self.assertEqual(len(fake.STATE.sent), 3, "FOK, IOC, RETURN then stop")

    def test_order_send_none_is_trade_failed(self) -> None:
        fake.STATE.send_results = [None]
        r = self.market()
        self.assertEqual(r["error"]["code"], "trade_failed")
        self.assertIn("Invalid arguments", r["error"]["message"])
        self.assertEqual(len(fake.STATE.sent), 1)

    def test_pending_order_uses_return_filling_first(self) -> None:
        r = self.ok("pending_order", symbol="EURUSD", kind="sell_stop", volume=0.1, price=1.09, sl=None, tp=1.08, magic=0, comment="")
        self.assertEqual(r["retcode"], 10009)
        req = fake.STATE.sent[0]
        self.assertEqual((req["action"], req["type"], req["price"]), (fake.TRADE_ACTION_PENDING, fake.ORDER_TYPE_SELL_STOP, 1.09))
        self.assertEqual(req["type_filling"], fake.ORDER_FILLING_RETURN)

    def test_close_full_and_partial(self) -> None:
        self.ok("close_position", ticket=11, volume=None, deviation_points=10)
        req = fake.STATE.sent[0]
        self.assertEqual((req["type"], req["position"], req["volume"], req["price"]), (fake.ORDER_TYPE_SELL, 11, 1.0, 1.1))
        self.ok("close_position", ticket=12, volume=0.2, deviation_points=10)
        req = fake.STATE.sent[1]
        self.assertEqual((req["type"], req["volume"], req["price"]), (fake.ORDER_TYPE_BUY, 0.2, 1.1002))
        self.assertEqual(self.err("close_position", ticket=12, volume=0.9, deviation_points=10), "bad_request")
        self.assertEqual(self.err("close_position", ticket=999, volume=None, deviation_points=10), "unknown_ticket")

    def test_modify_and_cancel(self) -> None:
        self.ok("modify_position", ticket=11, sl=1.095, tp=None)
        self.assertEqual(fake.STATE.sent[-1], {"action": fake.TRADE_ACTION_SLTP, "position": 11, "symbol": "EURUSD", "sl": 1.095, "tp": 0.0})
        self.ok("modify_order", ticket=21, price=1.091, sl=None, tp=None)
        self.assertEqual(fake.STATE.sent[-1]["action"], fake.TRADE_ACTION_MODIFY)
        self.assertNotIn("expiration", fake.STATE.sent[-1])
        self.ok("cancel_order", ticket=21)
        self.assertEqual(fake.STATE.sent[-1], {"action": fake.TRADE_ACTION_REMOVE, "order": 21})
        self.assertEqual(self.err("cancel_order", ticket=5), "unknown_ticket")
        self.assertNotIn("type_filling", fake.STATE.sent[0])

    def test_param_validation(self) -> None:
        self.assertEqual(self.market(side="long")["error"]["code"], "bad_request")
        self.assertEqual(self.market(volume=0)["error"]["code"], "bad_request")
        self.assertEqual(self.market(volume="1")["error"]["code"], "bad_request")
        self.assertEqual(self.market(magic=True)["error"]["code"], "bad_request")
        self.assertEqual(fake.STATE.sent, [], "invalid requests must never reach order_send")


class SafetyGateTests(WorkerTestCase):
    """Findings from the independent review of PR #1 (account, connectivity, malformed input)."""

    def market(self, **over):
        params = dict(symbol="EURUSD", side="buy", volume=0.5, sl=None, tp=None, deviation_points=20, magic=0, comment="")
        params.update(over)
        return self.call("market_order", **params)

    def test_account_mismatch_is_refused_before_order_send(self) -> None:
        r = self.market(expected_login=5000002)
        self.assertEqual(r["error"]["code"], "account_mismatch")
        self.assertEqual(fake.STATE.sent, [])

    def test_trading_requires_expected_login_and_server(self) -> None:
        self.w.handle_line(json.dumps({"id": 3, "op": "cancel_order", "ticket": 21}))
        self.assertEqual(self.messages()[-1]["error"]["code"], "bad_request")
        self.w.handle_line(json.dumps({"id": 4, "op": "cancel_order", "ticket": 21, "expected_login": 5000001}))
        self.assertEqual(self.messages()[-1]["error"]["code"], "bad_request")
        self.assertEqual(fake.STATE.sent, [])

    def test_same_login_on_another_server_is_refused(self) -> None:
        r = self.market(expected_server="Other-Server")
        self.assertEqual(r["error"]["code"], "account_mismatch")
        self.assertNotIn("5000001", r["error"]["message"], "no account ids in error text")
        self.assertEqual(fake.STATE.sent, [])

    def test_account_switch_between_fallback_sends_is_refused(self) -> None:
        def switch(state):
            state.account = state.account._replace(login=7777777)
        fake.STATE.send_results = [10030, 10009]
        fake.STATE.on_send = switch
        r = self.market()
        self.assertEqual(r["error"]["code"], "account_mismatch")
        self.assertEqual(len(fake.STATE.sent), 1, "the fallback send must not reach the other account")

    def test_disconnect_between_fallback_sends_is_refused(self) -> None:
        def drop(state):
            state.connected = False
        fake.STATE.send_results = [10030, 10009]
        fake.STATE.on_send = drop
        r = self.market()
        self.assertEqual(r["error"]["code"], "not_connected")
        self.assertEqual(len(fake.STATE.sent), 1)

    def test_invalid_terminal_prices_are_never_sent(self) -> None:
        fake.STATE.ticks["EURUSD"] = fake.Tick(1, float("nan"), float("nan"), 1)
        self.assertEqual(self.market()["error"]["code"], "internal")
        self.assertEqual(self.err("close_position", ticket=11, volume=None, deviation_points=0), "internal")
        fake.STATE.ticks["EURUSD"] = fake.Tick(1, 0.0, 0.0, 1)
        self.assertEqual(self.market()["error"]["code"], "internal")
        self.assertEqual(fake.STATE.sent, [])

    def test_failed_ticket_lookup_is_not_unknown_ticket(self) -> None:
        fake.STATE.positions_none = True
        self.assertEqual(self.err("close_position", ticket=11, volume=None, deviation_points=0), "internal")
        fake.STATE.positions_none = False
        fake.STATE.orders_none = True
        self.assertEqual(self.err("cancel_order", ticket=21), "internal")
        self.assertEqual(fake.STATE.sent, [])

    def test_disconnected_terminal_refuses_trades_but_allows_reads(self) -> None:
        fake.STATE.connected = False
        for op, params in [
            ("market_order", dict(symbol="EURUSD", side="buy", volume=0.1, sl=None, tp=None, deviation_points=0, magic=0, comment="")),
            ("close_position", dict(ticket=11, volume=None, deviation_points=0)),
            ("cancel_order", dict(ticket=21)),
        ]:
            self.assertEqual(self.err(op, **params), "not_connected", op)
        self.assertEqual(fake.STATE.sent, [])
        self.ok("snapshot")

    def test_missing_nullable_fields_are_rejected(self) -> None:
        self.assertEqual(self.err("close_position", ticket=11, deviation_points=0), "bad_request")
        self.assertEqual(self.err("modify_position", ticket=11), "bad_request")
        self.assertEqual(self.err("modify_position", ticket=11, sl=None), "bad_request")
        self.assertEqual(fake.STATE.sent, [], "a missing field must never mean 'close all' or 'remove stop'")

    def test_non_finite_and_zero_values_are_rejected(self) -> None:
        line = '{"id":4,"op":"market_order","expected_login":5000001,"symbol":"EURUSD","side":"buy","volume":NaN,"sl":null,"tp":null,"deviation_points":0,"magic":0,"comment":""}'
        self.w.handle_line(line)
        self.assertEqual(self.messages()[-1]["error"]["code"], "bad_request")
        self.assertEqual(self.market(sl=0.0)["error"]["code"], "bad_request")
        self.assertEqual(self.market(volume=float("inf"))["error"]["code"], "bad_request")
        self.assertEqual(self.err("close_position", ticket=11, volume=-1.0, deviation_points=0), "bad_request")
        self.assertEqual(fake.STATE.sent, [])

    def test_failed_reads_are_errors_not_empty_accounts(self) -> None:
        fake.STATE.positions_none = True
        self.assertEqual(self.err("snapshot"), "internal")
        fake.STATE.positions_none = False
        fake.STATE.orders_none = True
        self.assertEqual(self.err("snapshot"), "internal")

    def test_modify_order_keeps_expiration(self) -> None:
        self.ok("modify_order", ticket=23, price=1.121, sl=None, tp=None)
        req = fake.STATE.sent[-1]
        self.assertEqual((req["type_time"], req["expiration"]), (fake.ORDER_TIME_SPECIFIED, 1700086400))


class Round3Tests(WorkerTestCase):
    def test_close_fallback_aborts_if_position_changed(self) -> None:
        def shrink(state):
            state.positions = [p._replace(volume=0.1) if p.ticket == 11 else p for p in state.positions]
        fake.STATE.send_results = [10030, 10009]
        fake.STATE.on_send = shrink
        r = self.call("close_position", ticket=11, volume=None, deviation_points=0)
        self.assertEqual(r["error"]["code"], "internal")
        self.assertIn("changed", r["error"]["message"])
        self.assertEqual(len(fake.STATE.sent), 1)

    def test_close_fallback_proceeds_if_position_unchanged(self) -> None:
        fake.STATE.send_results = [10030, 10009]
        r = self.ok("close_position", ticket=11, volume=None, deviation_points=0)
        self.assertEqual(r["retcode"], 10009)
        self.assertEqual([s["volume"] for s in fake.STATE.sent], [1.0, 1.0])

    def test_account_switch_during_fallback_reread_is_refused(self) -> None:
        original = fake.positions_get
        calls = {"n": 0}

        def switching_positions_get(ticket=None, **kw):
            calls["n"] += 1
            if calls["n"] == 2:  # the re-read before the fallback send
                fake.STATE.account = fake.STATE.account._replace(login=7777777)
            return original(ticket=ticket, **kw)

        fake.positions_get = switching_positions_get
        fake.STATE.send_results = [10030, 10009]
        try:
            r = self.call("close_position", ticket=11, volume=None, deviation_points=0)
        finally:
            fake.positions_get = original
        self.assertEqual(r["error"]["code"], "account_mismatch")
        self.assertEqual(len(fake.STATE.sent), 1)

    def test_nan_position_volume_blocks_partial_close(self) -> None:
        fake.STATE.positions = [p._replace(volume=float("nan")) if p.ticket == 11 else p for p in fake.STATE.positions]
        self.assertEqual(self.err("close_position", ticket=11, volume=0.1, deviation_points=0), "internal")
        self.assertEqual(fake.STATE.sent, [])

    def test_snapshot_discarded_if_account_switches_mid_read(self) -> None:
        original = fake.orders_get
        def switching_orders_get(ticket=None, **kw):
            fake.STATE.account = fake.STATE.account._replace(login=7777777)
            return original(ticket=ticket, **kw)
        fake.orders_get = switching_orders_get
        try:
            self.assertEqual(self.err("snapshot"), "internal")
        finally:
            fake.orders_get = original


class DispatchTests(WorkerTestCase):
    def test_bad_json_and_unknown_op(self) -> None:
        self.w.handle_line("{nope")
        self.assertEqual(self.messages()[-1]["id"], 0)
        self.assertEqual(self.messages()[-1]["error"]["code"], "bad_request")
        self.assertEqual(self.err("explode"), "bad_request")
        self.w.handle_line('{"op":"hello"}')
        self.assertEqual(self.messages()[-1]["id"], 0)

    def test_internal_error_keeps_worker_alive(self) -> None:
        original = fake.account_info
        fake.account_info = lambda: (_ for _ in ()).throw(RuntimeError("boom"))
        try:
            self.assertEqual(self.err("snapshot"), "internal")
        finally:
            fake.account_info = original
        self.ok("snapshot")

    def test_shutdown_returns_false(self) -> None:
        self.assertFalse(self.w.handle_line('{"id":9,"op":"shutdown"}'))
        self.assertEqual(self.messages()[-1], {"type": "response", "id": 9, "result": None})


class EndToEndTests(unittest.TestCase):
    def test_subprocess_round_trip(self) -> None:
        env = dict(os.environ, PYTHONPATH=str(HERE / "fakes"), PYTHONIOENCODING="utf-8")
        lines = [
            {"id": 1, "op": "hello"},
            {"id": 2, "op": "list_symbols"},
            {"id": 3, "op": "tick", "symbol": "EURUSD"},
            {"id": 4, "op": "shutdown"},
        ]
        proc = subprocess.run(
            [sys.executable, "-u", str(WORKER_DIR / "mt5_worker.py"), "--path", r"C:\MT5\Demo1\terminal64.exe", "--interval-ms", "5000"],
            input="".join(json.dumps(l) + "\n" for l in lines),
            capture_output=True,
            text=True,
            encoding="utf-8",
            env=env,
            timeout=30,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        msgs = [json.loads(l) for l in proc.stdout.splitlines()]
        self.assertEqual(msgs[0]["type"], "connection")
        responses = [m for m in msgs if m["type"] == "response"]
        self.assertEqual([r["id"] for r in responses], [1, 2, 3, 4])
        self.assertEqual(responses[1]["result"], ["EURUSD"])

    def test_exits_on_stdin_eof(self) -> None:
        env = dict(os.environ, PYTHONPATH=str(HERE / "fakes"))
        proc = subprocess.run(
            [sys.executable, "-u", str(WORKER_DIR / "mt5_worker.py"), "--path", "x"],
            input="",
            capture_output=True,
            text=True,
            env=env,
            timeout=30,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)


class SnapshotLoopFailureTests(unittest.TestCase):
    def test_failed_read_pushes_no_snapshot(self) -> None:
        import threading
        import time

        fake.reset()
        fake.STATE.positions_none = True
        out = io.StringIO()
        w = mt5_worker.Worker(fake, out, "x", interval_ms=100)
        w.start()
        t = threading.Thread(target=w.snapshot_loop, daemon=True)
        t.start()
        time.sleep(0.35)
        w.stop.set()
        t.join(2)
        msgs = [json.loads(l) for l in out.getvalue().splitlines()]
        self.assertFalse([m for m in msgs if m["type"] == "snapshot"])
        self.assertTrue([m for m in msgs if m["type"] == "log" and "positions_get failed" in m["message"]])


class ReconnectWithFailingReadsTests(unittest.TestCase):
    def test_reconnect_is_published_even_if_snapshot_reads_fail(self) -> None:
        import threading
        import time

        fake.reset()
        fake.STATE.connected = False
        out = io.StringIO()
        w = mt5_worker.Worker(fake, out, "x", interval_ms=100)
        w.start()
        fake.STATE.positions_none = True
        t = threading.Thread(target=w.snapshot_loop, daemon=True)
        t.start()
        time.sleep(0.15)
        fake.STATE.connected = True
        time.sleep(0.35)
        w.stop.set()
        t.join(2)
        msgs = [json.loads(l) for l in out.getvalue().splitlines()]
        self.assertEqual([m["connected"] for m in msgs if m["type"] == "connection"], [False, True])
        self.assertFalse([m for m in msgs if m["type"] == "snapshot"])


class SnapshotLoopTests(unittest.TestCase):
    def test_pushes_snapshots_and_connection_changes(self) -> None:
        import threading
        import time

        fake.reset()
        out = io.StringIO()
        w = mt5_worker.Worker(fake, out, "x", interval_ms=100)
        w.start()
        t = threading.Thread(target=w.snapshot_loop, daemon=True)
        t.start()
        time.sleep(0.35)
        fake.STATE.connected = False
        time.sleep(0.3)
        w.stop.set()
        t.join(2)
        msgs = [json.loads(l) for l in out.getvalue().splitlines()]
        snaps = [m for m in msgs if m["type"] == "snapshot"]
        conns = [m for m in msgs if m["type"] == "connection"]
        self.assertGreaterEqual(len(snaps), 2)
        self.assertEqual([c["connected"] for c in conns], [True, False])
        last_snap_index = max(i for i, m in enumerate(msgs) if m["type"] == "snapshot")
        disconnect_index = max(i for i, m in enumerate(msgs) if m["type"] == "connection")
        self.assertLess(last_snap_index, disconnect_index, "no snapshots while disconnected")


if __name__ == "__main__":
    unittest.main()
