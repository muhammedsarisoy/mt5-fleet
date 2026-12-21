# T04: App shell, state store, config

**Agent:** Neon · **Files:** `crates/fleet-app/src/**`

## Goal
Replace the placeholder `main.rs` with a real app structure that later tasks plug into.

## Structure (suggested)
```
src/main.rs          // args, backend choice, eframe::run_native
src/app.rs           // FleetApp: top bar, left account list, central panel router, bottom log
src/state.rs         // FleetState: applies FleetEvents, holds per-account data
src/config.rs        // AppConfig load/save (%APPDATA%\mt5-fleet\config.json, atomic write)
src/ui/              // one module per screen; T05/T06/T08 add files here
```

## Requirements
1. **Backend choice:** `--mock` flag uses `MockBackend::with_accounts(4, 500)`. Without the flag, use the
   `ProcessBackend` once T02 lands. Until then, fall back to mock and show a top-bar badge `MOCK`. Mock mode
   must always be visibly marked (a coloured badge), so nobody confuses demo numbers with real money.
2. **FleetState** (pure, unit-tested, no egui types): per `AccountKey` it holds `TerminalRef`, `ConnStatus`, latest
   `AccountSnapshot` plus a receive `Instant`, symbols, `SymbolSpec` and `Tick` caches, and a `selected: bool`.
   `fn apply(&mut self, e: FleetEvent)`. A stale flag is set when the snapshot is older than 3 s.
3. **Log panel:** bottom, collapsible, last 500 `Log`/`OpResult` lines with timestamps and an account label.
4. **Config:** terminals (path, label, portable), `risk: BTreeMap<AccountKey, RiskRules>`,
   `risk_state: BTreeMap<AccountKey, RiskState>`, UI prefs (theme, column widths). Load on start; on start, send
   `AddTerminal` for each configured terminal. Save on change, debounced to 1 s. Atomic: write `.tmp`, then rename.
5. **Terminals dialog:** list configured terminals; "Add terminal..." (file picker for `terminal64.exe`, label,
   portable checkbox); remove; reconnect. If T03 is merged, add "Discover" (`discover_terminals()`).
   File picker: use the `rfd` crate if Claude approves; until then, a text field for the path.
6. Dark theme by default, readable at 1366x768. No horizontal scrolling at 1366 px wide.

## Tests
`state.rs` and `config.rs` unit tests: apply event sequences, stale detection (inject the time), config round-trip,
and a corrupt config file falling back to defaults without overwriting the corrupt file (rename it to `.bak`).

## Done when
`cargo run -p fleet-app -- --mock` shows 4 live mock accounts, the log panel, and the terminals dialog. Include
screenshots in the PR.
