"""Fake mt5-fleet worker for ProcessBackend tests (stdlib only, no MT5).

Behaviour is selected by the name of the directory that contains --path:
  normal       answers everything, trade ops succeed after 150 ms
  slowhello    never answers hello
  badversion   reports protocol_version 99
  v2           reports protocol_version 2 (ignores expected_server; must be refused)
  crash2       exits(1) on receiving the 2nd trade op (without answering it)
  hangtrade    never answers trade ops (simulates a stuck order_send)
  offline      terminal initialized but not connected to the trade server
  latespec     first spec answer is old data that arrives after a reconnect
  switchspec   first spec answer is old data that arrives after an account switch
  deafreads    stops answering read requests (list_symbols/spec/tick)
On clean exit (shutdown or EOF) it creates "<dir of --path>/exited" so tests can
prove no orphan process was left behind. Each received trade op is appended to
"<dir>/trades.log" so tests can count sends across restarts.
"""

import argparse
import json
import os
import sys
import threading
import time

ap = argparse.ArgumentParser()
ap.add_argument("--path", required=True)
ap.add_argument("--portable", action="store_true")
ap.add_argument("--interval-ms", type=int, default=500)
args = ap.parse_args()

base = os.path.dirname(args.path)
mode = os.path.basename(base)
lock = threading.Lock()
stop = threading.Event()


def emit(msg):
    with lock:
        sys.stdout.write(json.dumps(msg) + "\n")
        sys.stdout.flush()


ACCOUNT = {
    "login": 5000001, "server": "Demo-Server", "name": "Fake", "currency": "USD", "leverage": 100,
    "balance": 100000.0, "equity": 100000.0, "profit": 0.0, "margin": 0.0, "margin_free": 100000.0,
    "margin_level": 0.0, "trade_allowed": True, "trade_expert": True,
}


def snapshots():
    while not stop.wait(args.interval_ms / 1000.0):
        emit({"type": "snapshot", "snapshot": {"account": ACCOUNT, "positions": [], "orders": [], "server_time": int(time.time())}})


emit({"type": "connection", "connected": mode != "offline", "reason": "offline" if mode == "offline" else ""})
threading.Thread(target=snapshots, daemon=True).start()
print(f"fake worker mode={mode}", file=sys.stderr, flush=True)

trades = 0
specs = 0
for line in sys.stdin:
    req = json.loads(line)
    rid, op = req["id"], req["op"]
    if op == "shutdown":
        emit({"type": "response", "id": rid, "result": None})
        break
    if op == "hello":
        if mode == "slowhello":
            continue
        emit({"type": "response", "id": rid, "result": {
            "protocol_version": {"badversion": 99, "v2": 2}.get(mode, 4),
            "worker_version": "fake", "mt5_version": "500.1", "terminal_path": args.path, "account": ACCOUNT}})
    elif mode == "deafreads" and op in ("list_symbols", "symbol_spec", "tick"):
        continue
    elif op == "list_symbols":
        emit({"type": "response", "id": rid, "result": ["EURUSD", "XAUUSD"]})
    elif op == "symbol_spec":
        specs += 1
        old = specs == 1 and mode in ("latespec", "switchspec")
        if old and mode == "latespec":
            emit({"type": "connection", "connected": False, "reason": "lost"})
            emit({"type": "connection", "connected": True, "reason": ""})
        elif old:
            time.sleep(0.5)  # at least one snapshot of the first account went out
            ACCOUNT["login"] = 5000002
            time.sleep(0.5)  # and one of the second
        emit({"type": "response", "id": rid, "result": {
            "name": req["symbol"], "digits": 5, "point": 1e-5, "volume_min": 0.01, "volume_max": 100.0,
            "volume_step": 0.01, "tick_value": 999.0 if old else 1.0, "tick_size": 1e-5, "contract_size": 100000.0}})
    elif op == "tick":
        emit({"type": "response", "id": rid, "result": {"symbol": req["symbol"], "bid": 1.1, "ask": 1.1002, "time_msc": 1}})
    elif op == "rates":
        if req["symbol"] == "NOPE":
            emit({"type": "response", "id": rid, "error": {"code": "unknown_symbol", "message": "NOPE"}})
        else:
            emit({"type": "response", "id": rid, "result": {
                "symbol": req["symbol"], "timeframe": req["timeframe"], "start": req["start"],
                "bars": [[60 * i, 1.1, 1.2, 1.0, 1.15, i] for i in range(req["count"])]}})
    else:  # trade ops
        if not isinstance(req.get("expected_login"), int) or not req.get("expected_server"):
            emit({"type": "response", "id": rid, "error": {"code": "bad_request", "message": "missing expected account"}})
            continue
        trades += 1
        with open(os.path.join(base, "trades.log"), "a") as f:
            f.write(f"{op} {req.get('comment', '')}\n")
        if mode == "crash2" and trades == 2:
            os._exit(1)
        if mode == "hangtrade":
            continue
        time.sleep(0.15)
        emit({"type": "response", "id": rid, "result": {
            "retcode": 10009, "order": 1000 + trades, "deal": 2000 + trades, "volume": req.get("volume", 0.0),
            "price": 1.1, "comment": req.get("comment", "")}})

stop.set()
open(os.path.join(base, "exited"), "w").close()
