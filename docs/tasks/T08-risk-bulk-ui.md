# T08: Risk settings + bulk actions UI

**Agent:** Neon · **Files:** `crates/fleet-app/src/ui/risk.rs`, `crates/fleet-app/src/ui/bulk.rs`

## Risk settings (per account, with "apply to selected")
Form for `RiskRules`: initial balance, daily loss (% or money), max drawdown (% or money) plus a trailing checkbox,
max risk per trade %, require SL, warn ratio, on-breach action. Presets: "Generic 2-step prop (5% daily / 10% max)"
and "None". `FlattenAndBlock` needs an extra confirmation checkbox: "I understand mt5-fleet will close all
positions on this account automatically when the limit is hit."
Show the current `RiskState` (day anchor, peak equity) and a "Reset anchor to now" button (with confirm).

## Bulk actions bar (acts on the dashboard selection)
Buttons: Close all · Close buys · Close sells · Cancel pending · Flatten · SL to breakeven. Optional filter by symbol
and magic. Each button builds `fleet_core::fleet::bulk_plan` and opens the **shared confirm dialog** (T06), listing
every op per account. Never send without the dialog.

## Tests
Form-to-`RiskRules` conversion (pure) with validation: no negative values, percent at most 100, initial balance
greater than 0.
