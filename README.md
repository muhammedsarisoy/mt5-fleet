# mt5-fleet

Manage several MetaTrader 5 accounts from one native Rust desktop app. See every account's balance, equity,
drawdown and positions at a glance. Send one order to many accounts with per-account sizing. Run bulk actions
(flatten, close side, stop to breakeven). Enforce prop-style risk limits.

> **Status: v0.1, tested live only on two MetaQuotes demo accounts.** Use demo accounts first.
> This software can place real orders. You are responsible for every order and for following your broker's or
> prop firm's rules.

## How it works

```
mt5-fleet.exe (Rust, egui) ──JSON lines──► worker.py ──MetaTrader5 API──► terminal64.exe  (account 1)
                           ──JSON lines──► worker.py ──MetaTrader5 API──► terminal64.exe  (account 2)
                           ...
```

* One MT5 installation per account (MT5 logs into one account at a time).
* Uses only MetaQuotes' official [`MetaTrader5`](https://pypi.org/project/MetaTrader5/) Python package.
  No reverse-engineered protocols, no EAs, no DLL injection.
* Never stores or sends credentials. You log each terminal in yourself.
* Every order and bulk action is shown as a per-account plan you must confirm before anything is sent.

Details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) · wire format: [docs/PROTOCOL.md](docs/PROTOCOL.md)

## Features

- **Dashboard**: all accounts live, with totals per currency, daily-loss and drawdown bars, and stale/disconnect detection.
- **Broadcast orders**: market, limit or stop to selected accounts. Lot modes: fixed, equity-proportional, risk-% of
  equity. Broker symbol suffixes are mapped automatically (`EURUSD` → `EURUSD.r`).
- **Charts**: up to four side by side, each with its own account, symbol and timeframe. Drag SL, TP and pending orders;
  a drag changes only the account that chart shows. Buy, sell and right-click orders go to all selected accounts, or
  only to the chart's account if you choose that next to the order buttons. **Chart per account** opens one for each
  connected account. The layout is saved.
- **Bulk actions**: close all / buys / sells, cancel pending, flatten, SL to breakeven, filtered by symbol or magic.
- **Risk rules per account**: daily loss and max drawdown (static or trailing), max risk per trade, required SL.
  On breach: warn, block new orders, or (opt-in) flatten.

## Install

1. Install Python 3.10+ and run `pip install MetaTrader5`.
2. Unzip the release and keep `mt5-fleet.exe` and the `worker` folder together.
3. Set up one MT5 installation per account: [docs/MULTI-TERMINAL.md](docs/MULTI-TERMINAL.md).
4. Start `mt5-fleet.exe`, open **Terminals…** and add each terminal.

To look around without MT5, run `mt5-fleet.exe --mock` (simulated accounts, nothing is saved).

## Know the limits

- Risk rules only work while mt5-fleet is running and the terminal is connected. They do not replace a stop loss.
- Automatic flatten is attempted **once** per breach and never tried again, for example when the market is closed or
  Algo Trading is off at that moment. If something stays open, a red bar names the account, the position and the
  reason: close it yourself. The red bar is lost if you restart mt5-fleet.
- Market orders use the price at execution. The app re-checks price and risk when you press Send, but the allowed
  slippage is applied to the quote the terminal has a moment later, so a fast market can fill worse than shown.
- "State unknown" means an order may or may not have reached the terminal. Check the terminal before sending again.
- Automatic flatten only works on the account its rules were saved for. After logging a terminal into another
  account, review and save the rules again.
- The daily anchor is the higher of balance and equity at the first snapshot of the server day. If mt5-fleet starts
  later in the day, it cannot see losses from before that. Firms also define the daily limit differently.

## Build

Requirements: Windows, Rust (stable, MSVC), Python 3.10+ with `pip install MetaTrader5`, and one MT5 install per account.

```powershell
cargo test --workspace
cargo run -p fleet-app -- --mock   # simulated accounts, no MT5 needed
./scripts/package.ps1              # release zip in dist/
```

## Contributing

This project is developed by several AI coding agents coordinated through [AGENTS.md](AGENTS.md) and the
[task board](docs/tasks/README.md). Human contributions follow the same rules.

## License

MIT. See [LICENSE](LICENSE). Not affiliated with MetaQuotes. "MetaTrader" is a trademark of MetaQuotes Ltd.
