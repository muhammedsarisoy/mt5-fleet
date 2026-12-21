# T06: Order ticket + plan confirmation

**Agent:** Neon · **Files:** `crates/fleet-app/src/ui/ticket.rs`, `crates/fleet-app/src/ui/confirm.rs`

## Ticket
Inputs: symbol (with autocomplete from the selected accounts' symbol lists), Buy/Sell, entry (Market / Limit /
Stop + price), SL, TP, lot mode (`Fixed`, `EquityProportional`, `RiskPercent`) with its parameters, deviation,
comment. The magic number comes from config (default 0). The target accounts are the dashboard selection.
Show the target count prominently.

## Flow (must follow exactly)
1. On ticket open or symbol change: send `LoadSymbols` for selected accounts that lack symbols, then
   `LoadMarketData{key, resolved_symbol}` per account (use `fleet_core::plan::resolved_symbol`).
2. "Preview" builds `AccountContext`s from `FleetState` and the risk config, then calls
   `fleet_core::plan::plan_broadcast`. The confirm dialog opens with the plan.
3. **Confirm dialog** (a shared component, also used by T05/T08): table per account with label, resolved symbol,
   lots, entry, SL risk money and % of equity, plus status (Ready, or the skip reason in plain words). Footer:
   number of accounts that will receive the order, total SL risk per currency. Buttons: **Send to N accounts**
   and Cancel. If any line is `MissingMarketData`, disable Send and show "loading..." (re-plan when data arrives).
4. Market entries: on Send, if any used tick is older than 2 s, re-request ticks and re-plan **before** sending.
   If any volume or price changed, show the dialog again. Never send a plan the user did not see.
5. Send = `FleetCommand::Execute { batch_id, ops }` with the `Ready` lines only. `batch_id` increments.
6. **Results view:** per op, show success or failure with retcode, plus a plain-language meaning for common codes
   (10004 requote, 10006 rejected, 10013 invalid request, 10014 invalid volume, 10016 invalid stops, 10018 market
   closed, 10019 no money, 10027 algo trading disabled in terminal, 10030 invalid fill). Results also go to the log
   panel.
7. Double-click protection: Send is disabled while a batch is in flight.

## Tests
Unit-test the retcode text table and the "plan changed, re-confirm" comparison function (pure).
