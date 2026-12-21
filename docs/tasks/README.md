# Task board

| ID | Title | Agent | Depends on | Status |
|---|---|---|---|---|
| T00 | Core contracts, risk engine, planner, mock backend | Claude | none | done |
| T01 | Python MT5 worker | Claude | T00 | todo |
| T02 | ProcessBackend (worker supervision) | Claude | T00 (spec), T01 for live test | todo |
| T03 | Terminal discovery + multi-install guide | Codex | T00 | todo |
| T04 | App shell, state store, config persistence | Claude | T00 | todo |
| T05 | Fleet dashboard | Claude | T04 | todo |
| T06 | Order ticket + plan confirmation dialog | Claude | T04 | todo |
| T07 | Risk enforcement loop | Claude | T04 | todo |
| T08 | Risk settings + bulk actions UI | Claude (Neon: visual polish after) | T05, T07 | todo |
| T09 | Release packaging + README | Claude | T01-T08 | todo |

Plan (2026-12-21): Claude writes the money-critical path and integration. Codex takes T03 and independently
reviews critical PRs (`codex exec review`). Neon does UI polish after T08 and gives a second opinion on design.

Status updates belong in PR descriptions. Claude updates this table on merge.
