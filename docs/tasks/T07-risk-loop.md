# T07: Risk enforcement loop

**Agent:** Claude · **Files:** `crates/fleet-app/src/risk_loop.rs`, small hooks in `state.rs`

* On every `Snapshot`: `RiskState::update`, then `evaluate`. Keep the `RiskReport` in `FleetState` and persist the
  state through the config.
* First snapshot of an account without a saved state: `RiskState::start`.
* Level transitions produce log lines (Ok to Warning, Warning to Breached, and recovery).
* `FlattenAndBlock`: on the transition into Breached, build `bulk_plan(Flatten)` for that account and execute it
  **without** a dialog (that is the point of the rule; it is opt-in and labelled clearly in the T08 settings).
  Do this once per breach, latched until the server day changes or the user re-arms it. Log every op result.
* `BlockNewOrders` is enforced by the planner (`pre_trade_check`). The loop only exposes the report.
* Tests: transition detection, the latch, and a day rollover un-latching it.
