//! Simulated fleet for UI development and demos. No MT5, no Python.
//!
//! Every added terminal becomes a fake USD account. Prices random-walk, orders
//! fill instantly at the current price, PnL is recomputed every tick.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use fleet_core::backend::{ConnState, ConnStatus, ExecOp, FleetBackend, FleetCommand, FleetEvent};
use fleet_core::model::*;
use fleet_core::protocol::{ErrorCode, Op, WorkerError};

const MOCK_SERVER: &str = "Mock-Server";

const SYMBOLS: &[(&str, f64, u32, f64)] = &[
    // name, start price, digits, tick value per lot per point
    ("EURUSD", 1.08500, 5, 1.0),
    ("GBPUSD", 1.27000, 5, 1.0),
    ("USDJPY", 151.000, 3, 0.66),
    ("XAUUSD", 2350.00, 2, 1.0),
    ("US30", 39000.0, 1, 0.1),
];

pub struct MockBackend {
    cmd_tx: Sender<FleetCommand>,
    evt_rx: Receiver<FleetEvent>,
}

impl MockBackend {
    /// Starts the simulation thread. `tick_ms` = snapshot interval.
    pub fn start(tick_ms: u64) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        thread::Builder::new()
            .name("mock-fleet".into())
            .spawn(move || Sim::new(evt_tx).run(cmd_rx, tick_ms))
            .expect("spawn mock thread");
        Self { cmd_tx, evt_rx }
    }

    /// Convenience: mock with `n` pre-added accounts.
    pub fn with_accounts(n: usize, tick_ms: u64) -> Self {
        let b = Self::start(tick_ms);
        for i in 1..=n {
            b.send(FleetCommand::AddTerminal(TerminalRef::new(
                format!(r"C:\MT5\Demo{i}\terminal64.exe"),
                format!("Demo 100k #{i}"),
                true,
            )));
        }
        b
    }
}

impl FleetBackend for MockBackend {
    fn send(&self, cmd: FleetCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
    fn try_recv(&self) -> Option<FleetEvent> {
        self.evt_rx.try_recv().ok()
    }
}

struct MockAccount {
    login: u64,
    balance: f64,
    positions: Vec<Position>,
    orders: Vec<PendingOrder>,
}

struct Sim {
    tx: Sender<FleetEvent>,
    accounts: BTreeMap<AccountKey, MockAccount>,
    prices: BTreeMap<String, f64>,
    rng: u64,
    next_ticket: u64,
    time: i64,
}

impl Sim {
    fn new(tx: Sender<FleetEvent>) -> Self {
        Self {
            tx,
            accounts: BTreeMap::new(),
            prices: SYMBOLS
                .iter()
                .map(|(s, p, _, _)| (s.to_string(), *p))
                .collect(),
            rng: 0x9E37_79B9_7F4A_7C15,
            next_ticket: 1000,
            time: 1_766_000_000,
        }
    }

    fn run(mut self, rx: Receiver<FleetCommand>, tick_ms: u64) {
        loop {
            loop {
                match rx.try_recv() {
                    Ok(FleetCommand::Shutdown) | Err(mpsc::TryRecvError::Disconnected) => return,
                    Ok(cmd) => self.handle(cmd),
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            self.step();
            thread::sleep(Duration::from_millis(tick_ms.max(50)));
        }
    }

    fn emit(&self, e: FleetEvent) {
        let _ = self.tx.send(e);
    }

    fn rand(&mut self) -> f64 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        let v = self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (v >> 11) as f64 / (1u64 << 53) as f64
    }

    fn spec(name: &str) -> Option<SymbolSpec> {
        SYMBOLS
            .iter()
            .find(|(s, ..)| *s == name)
            .map(|(s, _, digits, tv)| {
                let point = 10f64.powi(-(*digits as i32));
                SymbolSpec {
                    name: s.to_string(),
                    digits: *digits,
                    point,
                    volume_min: 0.01,
                    volume_max: 100.0,
                    volume_step: 0.01,
                    tick_value: *tv,
                    tick_size: point,
                    contract_size: 100_000.0,
                }
            })
    }

    fn tick(&self, sym: &str) -> Option<Tick> {
        let mid = *self.prices.get(sym)?;
        let spec = Self::spec(sym)?;
        let half = spec.point * 5.0;
        Some(Tick {
            symbol: sym.into(),
            bid: mid - half,
            ask: mid + half,
            time_msc: self.time * 1000,
        })
    }

    /// History is a fixed curve over time; the current bar ends at the live price.
    fn rates(&self, sym: &str, tf: Timeframe, start: u32, count: u32) -> Option<Rates> {
        const HISTORY: i64 = 3_000;
        let (_, base, ..) = SYMBOLS.iter().find(|(s, ..)| *s == sym)?;
        let live = self.tick(sym)?.bid;
        let curve = |t: i64| {
            let x = t as f64 / tf.seconds() as f64;
            base * (1.0
                + 0.002 * (x / 47.0).sin()
                + 0.0008 * (x / 7.3).sin()
                + 0.0004 * (x * 1.7).sin())
        };
        let now = self.time / tf.seconds();
        let last = now - i64::from(start);
        let first = (last - i64::from(count) + 1).max(now - HISTORY);
        let bars = (first..=last)
            .map(|n| {
                let time = n * tf.seconds();
                let open = curve(time);
                let close = if n == now {
                    live
                } else {
                    curve(time + tf.seconds())
                };
                let wick = base * 0.0003 * (1.0 + (n as f64 * 2.3).sin().abs());
                Bar {
                    time,
                    open,
                    high: open.max(close) + wick,
                    low: open.min(close) - wick,
                    close,
                    volume: 100 + n.unsigned_abs() % 400,
                }
            })
            .collect();
        Some(Rates {
            symbol: sym.into(),
            timeframe: tf,
            start,
            bars,
        })
    }

    fn handle(&mut self, cmd: FleetCommand) {
        match cmd {
            FleetCommand::AddTerminal(t) => {
                let login = 5_000_000 + self.accounts.len() as u64 + 1;
                self.accounts.insert(
                    t.key.clone(),
                    MockAccount {
                        login,
                        balance: 100_000.0,
                        positions: vec![],
                        orders: vec![],
                    },
                );
                self.emit(FleetEvent::Status {
                    key: t.key.clone(),
                    status: ConnStatus {
                        state: ConnState::Connected,
                        detail: "mock".into(),
                    },
                });
                self.emit(FleetEvent::Log {
                    key: Some(t.key),
                    message: format!("mock account {login} added"),
                });
            }
            FleetCommand::RemoveTerminal(k) => {
                self.accounts.remove(&k);
                self.emit(FleetEvent::Status {
                    key: k,
                    status: ConnStatus {
                        state: ConnState::Stopped,
                        detail: String::new(),
                    },
                });
            }
            FleetCommand::Reconnect(k) => {
                if self.accounts.contains_key(&k) {
                    self.emit(FleetEvent::Status {
                        key: k,
                        status: ConnStatus {
                            state: ConnState::Connected,
                            detail: "mock".into(),
                        },
                    });
                }
            }
            FleetCommand::LoadSymbols(k) => {
                let symbols = SYMBOLS.iter().map(|(s, ..)| s.to_string()).collect();
                self.emit(FleetEvent::Symbols { key: k, symbols });
            }
            FleetCommand::LoadMarketData { key, symbol } => {
                if let (Some(spec), Some(tick)) = (Self::spec(&symbol), self.tick(&symbol)) {
                    self.emit(FleetEvent::SymbolSpec {
                        key: key.clone(),
                        spec,
                    });
                    self.emit(FleetEvent::Tick { key, tick });
                }
            }
            FleetCommand::LoadRates {
                key,
                symbol,
                timeframe,
                start,
                count,
            } => {
                let e = match self.rates(&symbol, timeframe, start, count) {
                    Some(rates) => FleetEvent::Rates { key, rates },
                    None => FleetEvent::RatesFailed {
                        key,
                        message: format!("unknown symbol {symbol}"),
                        symbol,
                        timeframe,
                    },
                };
                self.emit(e);
            }
            FleetCommand::Execute { batch_id, ops } => {
                for (
                    index,
                    ExecOp {
                        key,
                        expected_login,
                        expected_server,
                        op,
                    },
                ) in ops.into_iter().enumerate()
                {
                    let result = self
                        .check(&key, expected_login, &expected_server, &op)
                        .and_then(|_| self.exec(&key, op));
                    self.emit(FleetEvent::OpResult {
                        batch_id,
                        index,
                        key,
                        result,
                    });
                }
            }
            FleetCommand::Shutdown => {}
        }
    }

    /// Same gatekeeping as the real backend: trading ops only, valid values, right account.
    fn check(
        &self,
        key: &AccountKey,
        expected_login: u64,
        expected_server: &str,
        op: &Op,
    ) -> Result<(), WorkerError> {
        let err = |code, message: String| WorkerError { code, message };
        if !op.is_trading() {
            return Err(err(
                ErrorCode::BadRequest,
                "not a trading op; not sent".into(),
            ));
        }
        op.validate()
            .map_err(|e| err(ErrorCode::BadRequest, format!("invalid op, not sent: {e}")))?;
        let acct = self
            .accounts
            .get(key)
            .ok_or_else(|| err(ErrorCode::NotConnected, "unknown account; not sent".into()))?;
        if acct.login != expected_login || expected_server != MOCK_SERVER {
            return Err(err(
                ErrorCode::AccountMismatch,
                "terminal is logged into a different account than the one confirmed; not sent"
                    .into(),
            ));
        }
        Ok(())
    }

    fn exec(&mut self, key: &AccountKey, op: Op) -> Result<TradeResult, WorkerError> {
        let err = |code, m: &str| WorkerError {
            code,
            message: m.to_string(),
        };
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        let time = self.time;
        let done = |price: f64, volume: f64| TradeResult {
            retcode: 10009,
            order: ticket,
            deal: ticket,
            volume,
            price,
            comment: "mock done".into(),
        };
        let tick_of = |s: &Sim, sym: &str| {
            s.tick(sym)
                .ok_or_else(|| err(ErrorCode::UnknownSymbol, sym))
        };

        match op {
            Op::MarketOrder {
                symbol,
                side,
                volume,
                sl,
                tp,
                magic,
                comment,
                ..
            } => {
                let t = tick_of(self, &symbol)?;
                let price = t.entry_for(side);
                let acct = self
                    .accounts
                    .get_mut(key)
                    .ok_or_else(|| err(ErrorCode::NotConnected, "unknown account"))?;
                acct.positions.push(Position {
                    ticket,
                    symbol,
                    side,
                    volume,
                    price_open: price,
                    price_current: price,
                    sl,
                    tp,
                    profit: 0.0,
                    swap: 0.0,
                    magic,
                    comment,
                    time,
                });
                Ok(done(price, volume))
            }
            Op::PendingOrder {
                symbol,
                kind,
                volume,
                price,
                sl,
                tp,
                magic,
                comment,
            } => {
                tick_of(self, &symbol)?;
                let acct = self
                    .accounts
                    .get_mut(key)
                    .ok_or_else(|| err(ErrorCode::NotConnected, "unknown account"))?;
                acct.orders.push(PendingOrder {
                    ticket,
                    symbol,
                    kind,
                    volume,
                    price,
                    sl,
                    tp,
                    magic,
                    comment,
                    time_setup: time,
                });
                Ok(TradeResult {
                    retcode: 10008,
                    ..done(price, volume)
                })
            }
            Op::ClosePosition {
                ticket: t, volume, ..
            } => {
                let prices = self.prices.clone();
                let acct = self
                    .accounts
                    .get_mut(key)
                    .ok_or_else(|| err(ErrorCode::NotConnected, "unknown account"))?;
                let i = acct
                    .positions
                    .iter()
                    .position(|p| p.ticket == t)
                    .ok_or_else(|| err(ErrorCode::UnknownTicket, "no such position"))?;
                let p = &mut acct.positions[i];
                let close_vol = volume.unwrap_or(p.volume).min(p.volume);
                let frac = close_vol / p.volume;
                let realized = p.profit * frac;
                let price = prices.get(&p.symbol).copied().unwrap_or(p.price_current);
                p.volume -= close_vol;
                if p.volume <= 1e-9 {
                    acct.positions.remove(i);
                }
                acct.balance += realized;
                Ok(done(price, close_vol))
            }
            Op::CancelOrder { ticket: t } => {
                let acct = self
                    .accounts
                    .get_mut(key)
                    .ok_or_else(|| err(ErrorCode::NotConnected, "unknown account"))?;
                let before = acct.orders.len();
                acct.orders.retain(|o| o.ticket != t);
                if acct.orders.len() == before {
                    return Err(err(ErrorCode::UnknownTicket, "no such order"));
                }
                Ok(done(0.0, 0.0))
            }
            Op::ModifyPosition { ticket: t, sl, tp } => {
                let acct = self
                    .accounts
                    .get_mut(key)
                    .ok_or_else(|| err(ErrorCode::NotConnected, "unknown account"))?;
                let p = acct
                    .positions
                    .iter_mut()
                    .find(|p| p.ticket == t)
                    .ok_or_else(|| err(ErrorCode::UnknownTicket, "no such position"))?;
                p.sl = sl;
                p.tp = tp;
                Ok(done(p.price_current, p.volume))
            }
            Op::ModifyOrder {
                ticket: t,
                price,
                sl,
                tp,
            } => {
                let acct = self
                    .accounts
                    .get_mut(key)
                    .ok_or_else(|| err(ErrorCode::NotConnected, "unknown account"))?;
                let o = acct
                    .orders
                    .iter_mut()
                    .find(|o| o.ticket == t)
                    .ok_or_else(|| err(ErrorCode::UnknownTicket, "no such order"))?;
                o.price = price;
                o.sl = sl;
                o.tp = tp;
                Ok(done(price, o.volume))
            }
            other => Err(err(
                ErrorCode::BadRequest,
                &format!("mock does not execute {other:?} via Execute"),
            )),
        }
    }

    fn step(&mut self) {
        self.time += 1;
        let syms: Vec<String> = self.prices.keys().cloned().collect();
        for s in syms {
            let r = self.rand() - 0.5;
            let p = self.prices.get_mut(&s).unwrap();
            *p *= 1.0 + r * 0.0006;
        }
        let keys: Vec<AccountKey> = self.accounts.keys().cloned().collect();
        for key in keys {
            let snapshot = {
                let prices = &self.prices;
                let acct = self.accounts.get_mut(&key).unwrap();
                let mut floating = 0.0;
                for p in &mut acct.positions {
                    let spec = Self::spec(&p.symbol).unwrap();
                    let mid = prices[&p.symbol];
                    p.price_current = mid;
                    p.profit = (mid - p.price_open) * p.side.sign() / spec.tick_size
                        * spec.tick_value
                        * p.volume;
                    floating += p.profit;
                }
                let equity = acct.balance + floating;
                let margin: f64 = acct.positions.iter().map(|p| p.volume * 1000.0).sum();
                AccountSnapshot {
                    account: AccountInfo {
                        login: acct.login,
                        server: MOCK_SERVER.into(),
                        name: "Mock Trader".into(),
                        currency: "USD".into(),
                        leverage: 100,
                        balance: acct.balance,
                        equity,
                        profit: floating,
                        margin,
                        margin_free: equity - margin,
                        margin_level: if margin > 0.0 {
                            equity / margin * 100.0
                        } else {
                            0.0
                        },
                        trade_allowed: true,
                        trade_expert: true,
                    },
                    positions: acct.positions.clone(),
                    orders: acct.orders.clone(),
                    server_time: self.time,
                }
            };
            self.emit(FleetEvent::Snapshot { key, snapshot });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn wait_for<F: Fn(&FleetEvent) -> bool>(b: &MockBackend, f: F) -> FleetEvent {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if let Some(e) = b.try_recv() {
                if f(&e) {
                    return e;
                }
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        panic!("timeout waiting for event");
    }

    #[test]
    fn mock_executes_and_reports_positions() {
        let b = MockBackend::with_accounts(2, 50);
        let key = account_key(r"C:\MT5\Demo1\terminal64.exe");
        b.send(FleetCommand::Execute {
            batch_id: 1,
            ops: vec![ExecOp {
                key: key.clone(),
                expected_login: 5_000_001,
                expected_server: MOCK_SERVER.into(),
                op: Op::MarketOrder {
                    symbol: "EURUSD".into(),
                    side: Side::Buy,
                    volume: 0.5,
                    sl: None,
                    tp: None,
                    deviation_points: 10,
                    magic: 7,
                    comment: "t".into(),
                },
            }],
        });
        match wait_for(&b, |e| matches!(e, FleetEvent::OpResult { .. })) {
            FleetEvent::OpResult {
                batch_id: 1,
                index: 0,
                result: Ok(r),
                ..
            } => assert!(r.is_success()),
            e => panic!("{e:?}"),
        }
        let k2 = key.clone();
        match wait_for(
            &b,
            move |e| matches!(e, FleetEvent::Snapshot { key, snapshot } if *key == k2 && !snapshot.positions.is_empty()),
        ) {
            FleetEvent::Snapshot { snapshot, .. } => assert_eq!(snapshot.positions[0].magic, 7),
            _ => unreachable!(),
        }
        b.send(FleetCommand::Shutdown);
    }

    #[test]
    fn mock_serves_history_up_to_the_live_price() {
        let (tx, _rx) = mpsc::channel();
        let sim = Sim::new(tx);
        let r = sim.rates("EURUSD", Timeframe::M5, 0, 100).unwrap();
        assert_eq!(r.bars.len(), 100);
        assert!(r.bars.windows(2).all(|w| w[1].time - w[0].time == 300));
        assert_eq!(r.bars[99].close, sim.tick("EURUSD").unwrap().bid);
        assert!(r.bars.iter().all(|b| b.low <= b.open.min(b.close)));
        assert!(sim
            .rates("EURUSD", Timeframe::M5, 5_000, 100)
            .unwrap()
            .bars
            .is_empty());
        assert!(sim.rates("NOPE", Timeframe::M5, 0, 1).is_none());
    }

    #[test]
    fn mock_refuses_wrong_account_and_invalid_ops() {
        let b = MockBackend::with_accounts(1, 50);
        let key = account_key(r"C:\MT5\Demo1\terminal64.exe");
        let close = |login, volume| ExecOp {
            key: key.clone(),
            expected_login: login,
            expected_server: MOCK_SERVER.into(),
            op: Op::ClosePosition {
                ticket: 1,
                volume,
                deviation_points: 0,
            },
        };
        b.send(FleetCommand::Execute {
            batch_id: 2,
            ops: vec![close(999, None), close(5_000_001, Some(f64::NAN))],
        });
        let mut codes = Vec::new();
        while codes.len() < 2 {
            if let FleetEvent::OpResult { result: Err(e), .. } =
                wait_for(&b, |e| matches!(e, FleetEvent::OpResult { .. }))
            {
                codes.push(e.code);
            }
        }
        assert_eq!(
            codes,
            vec![ErrorCode::AccountMismatch, ErrorCode::BadRequest]
        );
        b.send(FleetCommand::Shutdown);
    }
}
