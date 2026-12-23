# Architecture

```
┌──────────────────────── mt5-fleet.exe (Rust) ─────────────────────────┐
│  fleet-app (egui)                                                     │
│    state store · dashboard · order ticket · bulk actions · risk UI    │
│            │  FleetCommand ▼            ▲ FleetEvent                   │
│  fleet-bridge                                                         │
│    ProcessBackend (real)  |  MockBackend (simulated, no MT5)          │
│      one supervisor thread per terminal                               │
└──────┬───────────────┬───────────────┬───────────────┬────────────────┘
       │ JSON lines    │               │               │   (docs/PROTOCOL.md)
   worker.py       worker.py       worker.py       worker.py     Python + MetaTrader5
       │               │               │               │
  terminal64 #1   terminal64 #2   terminal64 #3   terminal64 #4  (one MT5 install per account)
```

## Crates

| Crate | Role | Rules |
|---|---|---|
| `fleet-core` | Models, protocol types, lot sizing, symbol mapping, risk engine, broadcast and bulk planning | Pure. No IO, threads, clocks or randomness. Every function unit-tested. |
| `fleet-bridge` | Implementations of `FleetBackend`: `MockBackend`, `ProcessBackend`, terminal discovery | Owns processes and threads. Never makes trading decisions. |
| `fleet-app` | UI, config persistence, risk enforcement loop | Talks only to `dyn FleetBackend`. |
| `worker/` | `mt5_worker.py`: thin MT5 adapter | No business logic. Maps protocol to MT5 calls 1:1. |

## Why these choices

* **One MT5 install per account.** A terminal is logged into one account at a time, and the `MetaTrader5`
  Python module holds one connection per process. So N accounts means N terminals and N workers.
* **Official `MetaTrader5` Python API**, not a reverse-engineered pipe protocol. It is slower (about 1 ms per call)
  but documented and supported. It survives terminal updates, and redistributing it raises no legal question.
* **Plan, then confirm, then execute.** Every order or bulk action is first expanded into a per-account plan
  (`fleet_core::plan`, `fleet_core::fleet::bulk_plan`). The user sees it in a dialog, and only the confirmed
  ops are sent. Risk blocks show up as skip reasons in the plan.
* **Safety invariants**
  1. No automatic retry of trade ops, with two exceptions: filling-mode fallback on retcode 10030 (see PROTOCOL), and
     auto-flatten ops refused with 10027 (Algo Trading off, so the terminal never sent them). The app sends those once
     more when Algo Trading is back, if the same account is still in breach (`flatten_watch.rs`).
  2. Ops that are in flight when a worker dies are reported as failed with "state unknown, check terminal".
     They are never re-sent.
  3. Lot sizes round down, never up.
  4. `FlattenAndBlock` is opt-in per account and fires at most once per breach, apart from that retry.
  5. No credentials are ever stored or sent; the user logs the terminals in.

## Data on disk

`%APPDATA%\mt5-fleet\config.json`: terminals (path, label, portable), risk rules per account,
the account those rules were saved for,
risk state (day anchor, peak equity, auto-flatten latch), UI preferences. Writes go to a temp file, then a rename.
