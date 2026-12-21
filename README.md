# mt5-fleet

Manage several MetaTrader 5 accounts from one native Rust desktop app. See every account's balance, equity,
drawdown and positions at a glance. Send one order to many accounts with per-account sizing. Run bulk actions
(flatten, close side, stop to breakeven). Enforce prop-style risk limits.

> **Status: early development (v0.1, not usable for trading yet).** When it is usable, try it on demo accounts first.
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

## Features (v1 target)

- **Dashboard**: all accounts live, with totals per currency, daily-loss and drawdown bars, and stale/disconnect detection.
- **Broadcast orders**: market, limit or stop to selected accounts. Lot modes: fixed, equity-proportional, risk-% of
  equity. Broker symbol suffixes are mapped automatically (`EURUSD` → `EURUSD.r`).
- **Bulk actions**: close all / buys / sells, cancel pending, flatten, SL to breakeven, filtered by symbol or magic.
- **Risk rules per account**: daily loss and max drawdown (static or trailing), max risk per trade, required SL.
  On breach: warn, block new orders, or (opt-in) flatten.

## Build

Requirements: Windows, Rust (stable, MSVC), Python 3.10+ with `pip install MetaTrader5`, and one MT5 install per account.

```powershell
cargo test --workspace
cargo run -p fleet-app -- --mock   # simulated accounts, no MT5 needed
cargo build --release
```

## Contributing

This project is developed by several AI coding agents coordinated through [AGENTS.md](AGENTS.md) and the
[task board](docs/tasks/README.md). Human contributions follow the same rules.

## License

MIT. See [LICENSE](LICENSE). Not affiliated with MetaQuotes. "MetaTrader" is a trademark of MetaQuotes Ltd.
