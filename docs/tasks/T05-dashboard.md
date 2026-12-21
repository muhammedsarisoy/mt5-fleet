# T05: Fleet dashboard

**Agent:** Neon · **Files:** `crates/fleet-app/src/ui/dashboard.rs` (+ helpers)

## Accounts table (main view)
Columns: select checkbox · label · login · server · connection badge · Algo Trading indicator · balance · equity ·
floating PnL (green/red) · daily-loss bar · max-DD bar · positions · pending · last update age.
* The bars use `fleet_core::risk::evaluate` output (`Usage::ratio`). Green below the warn ratio, amber at warning,
  red when breached. Tooltip: used / limit / remaining money. Show an empty bar when no rule is configured.
* Header row: "select all / none / connected only".
* Totals strip above the table, from `fleet_core::fleet::totals`, **one block per currency**: accounts, balance,
  equity, floating, net lots per symbol.
* A stale or disconnected row is greyed out, and its numbers show `-` once the snapshot is older than 10 s.

## Account detail (click a row)
Right-side panel: positions table (symbol, side, lots, open, current, SL, TP, profit, magic, comment) and pending
orders table. Row actions: close position, cancel order, edit SL/TP. **Every action goes through the same
confirmation dialog component as T06** (a single-account plan). Do not send ops directly.

## Performance
Snapshots arrive every 500 ms per account. Do not allocate per frame per row when avoidable. 10 accounts with 50
positions each must stay above 60 fps in release builds.

## Tests
Pure formatting helpers (money formatting, age formatting, bar colour selection) get unit tests. UI behaviour is
described in the PR with screenshots, using mock accounts that have open positions (use the T06 ticket or a
debug "seed positions" button in mock mode).
