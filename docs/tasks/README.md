# Task board

| ID | Title | Agent | Depends on | Status |
|---|---|---|---|---|
| T00 | Core contracts, risk engine, planner, mock backend | Claude | none | done |
| T01 | Python MT5 worker | Claude | T00 | done |
| T02 | ProcessBackend (worker supervision) | Claude | T00 (spec), T01 for live test | done |
| T03 | Terminal discovery + multi-install guide | Codex | T00 | done |
| T04 | App shell, state store, config persistence | Claude | T00 | done |
| T05 | Fleet dashboard | Claude | T04 | done |
| T06 | Order ticket + plan confirmation dialog | Claude | T04 | done |
| T07 | Risk enforcement loop | Claude | T04 | done |
| T08 | Risk settings + bulk actions UI | Claude | T05, T07 | done |
| T09 | Release packaging + README | Claude | T01-T08 | done |

Plan (2026-12-21): Claude writes the money-critical path and integration. Codex takes T03 and independently
reviews critical PRs (`codex exec review`).

Status updates belong in PR descriptions. Claude updates this table on merge.
