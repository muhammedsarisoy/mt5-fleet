//! Live end-to-end test on MetaQuotes demo accounts. It sends real demo orders, so it
//! is ignored by default and needs an explicit list of terminals:
//!
//! ```text
//! MT5_FLEET_LIVE_DEMO="C:\MT5\A\terminal64.exe|0;C:\MT5\B\terminal64.exe|1" \
//!     cargo test -p fleet-app live_demo -- --ignored --nocapture
//! ```
//!
//! The number after `|` is 1 for portable terminals. Start the terminals first.
//! Nothing is sent unless every account is on `MetaQuotes-Demo` and has no open
//! positions or orders. No trade is ever retried.

use fleet_core::fleet::{BulkAction, BulkFilter};
use fleet_core::model::{AccountSnapshot, TradeResult};
use fleet_core::risk::{BreachAction, Limit, RiskLevel, RiskRules};

use super::*;
use crate::actions::ConfirmSource;
use crate::orders::EntryChoice;

const SERVER: &str = "MetaQuotes-Demo";
const MAGIC: u64 = 990_012;
type Res<T = ()> = Result<T, String>;

fn wait(app: &mut FleetApp, secs: u64, what: &str, f: impl Fn(&FleetApp) -> bool) -> Res {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        app.drain_events();
        app.tick_confirm();
        if f(app) {
            return Ok(());
        }
        if Instant::now() > end {
            return Err(format!("timeout: {what}"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn snap<'a>(app: &'a FleetApp, key: &AccountKey) -> Option<&'a AccountSnapshot> {
    app.state.accounts.get(key)?.snapshot.as_ref()
}

fn counts(app: &FleetApp, keys: &[AccountKey], positions: usize, orders: usize) -> bool {
    keys.iter().all(|k| {
        snap(app, k).is_some_and(|s| s.positions.len() == positions && s.orders.len() == orders)
    })
}

/// Waits for a batch and requires `ops` successful results.
fn finish(app: &mut FleetApp, batch: u64, ops: usize) -> Res {
    wait(app, 30, "batch results", |a| {
        a.batches.iter().any(|b| b.id == batch && b.waiting == 0)
    })?;
    let rows: Vec<Result<TradeResult, _>> = app
        .state
        .results
        .iter()
        .filter(|r| r.batch_id == batch)
        .map(|r| r.result.clone())
        .collect();
    for r in &rows {
        match r {
            Ok(t) => println!("  #{batch} retcode {} price {}", t.retcode, t.price),
            Err(e) => println!("  #{batch} error {:?}: {}", e.code, e.message),
        }
    }
    let good = rows
        .iter()
        .filter(|r| matches!(r, Ok(t) if [10008, 10009, 10010].contains(&t.retcode)))
        .count();
    if good == ops && rows.len() == ops {
        Ok(())
    } else {
        Err(format!("batch {batch}: {good}/{ops} succeeded"))
    }
}

/// Opens the dialog and presses Send, like the user would. Send can ask for another
/// review (nothing was sent then), so it is pressed again until one batch goes out.
fn confirm_and_send(app: &mut FleetApp, title: &str, source: ConfirmSource, ops: usize) -> Res {
    println!("{title}");
    app.open_confirm(title, source);
    wait(app, 20, "complete plan", |a| {
        a.confirm.as_ref().is_some_and(|c| c.exec.len() == ops)
    })
    .map_err(|e| format!("{e}; rows {:?}", row_texts(app)))?;
    let before = app.next_batch;
    for _ in 0..40 {
        app.send_confirmed();
        if app.next_batch != before {
            return finish(app, app.next_batch, ops);
        }
        let _ = wait(app, 0, "", |_| false);
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Send never went through".into())
}

/// Dialog rows without the account column (it shows the login).
fn row_texts(app: &FleetApp) -> Vec<String> {
    let rows = app.confirm.iter().flat_map(|c| &c.rows);
    rows.map(|r| r.text.clone()).collect()
}

fn order(app: &mut FleetApp, keys: &[AccountKey], entry: EntryChoice, price: &str) -> Res {
    app.ticket.entry = entry;
    app.ticket.price = price.into();
    app.ticket.lots = "0.01".into();
    app.ticket.comment = "fleet-live-test".into();
    let intent = app.ticket.to_intent(MAGIC, 20)?;
    let title = format!("order {entry:?}");
    confirm_and_send(
        app,
        &title,
        ConfirmSource::Order(intent, keys.to_vec()),
        keys.len(),
    )
}

fn bulk(action: BulkAction, keys: &[AccountKey]) -> ConfirmSource {
    ConfirmSource::Bulk {
        action,
        filter: BulkFilter {
            magic: Some(MAGIC),
            ..Default::default()
        },
        keys: keys.to_vec(),
    }
}

fn scenario(app: &mut FleetApp, keys: &[AccountKey]) -> Res {
    let n = keys.len();
    // Symbols are loaded by the UI while the ticket is open.
    app.request_symbols(keys);
    wait(app, 20, "symbols", |a| {
        keys.iter().all(|k| a.state.accounts[k].symbols_loaded)
    })?;

    order(app, keys, EntryChoice::Market, "")?;
    wait(app, 10, "positions open", |a| counts(a, keys, 1, 0))?;
    let price = snap(app, &keys[0]).unwrap().positions[0].price_open;
    let limit = format!("{:.5}", price - 0.01);
    order(app, keys, EntryChoice::Limit, &limit)?;
    wait(app, 10, "pending orders", |a| counts(a, keys, 1, 1))?;
    confirm_and_send(app, "bulk flatten", bulk(BulkAction::Flatten, keys), 2 * n)?;
    wait(app, 10, "flat after bulk", |a| counts(a, keys, 0, 0))?;

    // Auto-flatten: a one cent daily loss limit, measured from now. The spread breaches it.
    order(app, keys, EntryChoice::Limit, &limit)?;
    wait(app, 10, "pending orders", |a| counts(a, keys, 0, 1))?;
    app.cfg.risk_state.clear();
    for k in keys {
        let s = snap(app, k).unwrap();
        let rules = RiskRules {
            daily_loss: Some(Limit::Money(0.01)),
            on_breach: BreachAction::FlattenAndBlock,
            ..RiskRules::new(s.account.balance)
        };
        let id = app.account_id(k).unwrap();
        app.cfg.risk.insert(k.clone(), rules);
        app.cfg.risk_owner.insert(k.clone(), id);
        app.refresh_risk(k);
    }
    let manual = app.next_batch + 1;
    order(app, keys, EntryChoice::Market, "")?;
    wait(app, 30, "auto-flatten", |a| {
        a.next_batch == manual + n as u64 && counts(a, keys, 0, 0) && !a.busy()
    })?;
    for b in manual + 1..=manual + n as u64 {
        finish(app, b, 2)?;
    }
    println!("auto-flatten closed everything on {n} account(s)");

    // Still breached: no second flatten, and new orders are refused.
    let _ = wait(app, 4, "", |_| false);
    if app.next_batch != manual + n as u64 {
        return Err("auto-flatten fired more than once".into());
    }
    if !keys.iter().all(|k| {
        app.risk
            .report(k)
            .is_some_and(|r| r.level == RiskLevel::Breached)
    }) {
        return Err("expected every account to stay breached".into());
    }
    app.ticket.entry = EntryChoice::Market;
    let intent = app.ticket.to_intent(MAGIC, 20)?;
    app.open_confirm("blocked", ConfirmSource::Order(intent, keys.to_vec()));
    wait(app, 10, "plan", |a| {
        a.confirm.as_ref().is_some_and(|c| !c.loading())
    })?;
    println!("after breach: {:?}", row_texts(app));
    let blocked = app.confirm.as_ref().is_some_and(|c| c.exec.is_empty());
    app.confirm = None;
    if blocked {
        Ok(())
    } else {
        Err("a breached account still accepts orders".into())
    }
}

#[test]
#[ignore = "sends orders to live MetaQuotes demo accounts"]
fn live_demo_orders_bulk_and_auto_flatten() {
    let list = std::env::var("MT5_FLEET_LIVE_DEMO").expect("set MT5_FLEET_LIVE_DEMO");
    let terminals: Vec<TerminalRef> = list
        .split(';')
        .enumerate()
        .map(|(i, t)| {
            let (path, portable) = t.split_once('|').expect("path|0 or path|1");
            TerminalRef::new(path, format!("T{}", i + 1), portable == "1")
        })
        .collect();
    let keys: Vec<AccountKey> = terminals.iter().map(|t| t.key.clone()).collect();
    let script = fleet_bridge::locate_worker_script().expect("worker script");
    let backend = fleet_bridge::ProcessBackend::start(fleet_bridge::ProcessConfig::new(script));
    let cfg = AppConfig {
        terminals,
        ..Default::default()
    };
    // No config path: the user's real config is never touched.
    let mut app = FleetApp::new(Mode::Live, Box::new(backend), cfg, None, None);

    let now_live = |a: &FleetApp| {
        let now = Instant::now();
        keys.iter().all(|k| a.state.accounts[k].is_live(now))
    };
    wait(&mut app, 60, "all terminals live", now_live).unwrap();
    println!("{} terminal(s) live", keys.len());
    for k in &keys {
        let a = &snap(&app, k).unwrap().account;
        assert_eq!(a.server, SERVER, "demo server only");
        assert!(a.trade_allowed && a.trade_expert, "Algo Trading is off");
    }
    assert!(counts(&app, &keys, 0, 0), "accounts must start empty");
    assert!(
        app.state.duplicates(&keys, Instant::now()).is_empty(),
        "each terminal needs its own account"
    );

    let result = scenario(&mut app, &keys);
    if result.is_err() {
        // One cleanup pass over our own orders, from a fresh snapshot.
        app.confirm = None;
        let _ = wait(&mut app, 20, "", |a| !a.busy());
        let _ = wait(&mut app, 2, "", |_| false);
        let ours: usize = keys
            .iter()
            .filter_map(|k| snap(&app, k))
            .map(|s| {
                s.positions.iter().filter(|p| p.magic == MAGIC).count()
                    + s.orders.iter().filter(|o| o.magic == MAGIC).count()
            })
            .sum();
        if ours > 0 {
            let r = confirm_and_send(&mut app, "cleanup", bulk(BulkAction::Flatten, &keys), ours);
            println!("cleanup: {r:?}");
        }
    }
    let _ = wait(&mut app, 3, "", |a| counts(a, &keys, 0, 0));
    println!("flat at the end: {}", counts(&app, &keys, 0, 0));
    result.unwrap();
    assert!(counts(&app, &keys, 0, 0));
}
