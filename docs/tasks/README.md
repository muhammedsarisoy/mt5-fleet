# Task board

| ID | Title | Agent | Depends on | Status |
|---|---|---|---|---|
| T00 | Core contracts, risk engine, planner, mock backend | Claude | none | done |
| T01 | Python MT5 worker | Codex | T00 | todo |
| T02 | ProcessBackend (worker supervision) | Codex | T00 (spec), T01 for live test | todo |
| T03 | Terminal discovery + multi-install guide | Codex | T00 | todo |
| T04 | App shell, state store, config persistence | Neon | T00 | todo |
| T05 | Fleet dashboard | Neon | T04 | todo |
| T06 | Order ticket + plan confirmation dialog | Neon | T04 | todo |
| T07 | Risk enforcement loop | Claude | T04 | todo |
| T08 | Risk settings + bulk actions UI | Neon | T05, T07 | todo |
| T09 | Release packaging + README | Claude | T01-T08 | todo |

Parallel start: **T01 + T03 (Codex)** and **T04 (Neon)** begin immediately. Neon works only against
`MockBackend`, so it never needs MT5. Codex tests the worker with a fake `MetaTrader5` module and
`ProcessBackend` with a fake worker script.

Status updates belong in PR descriptions. Claude updates this table on merge.
