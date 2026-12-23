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
//! positions or orders. Run with `--test-threads=1`: the tests share the accounts.

use std::collections::BTreeMap;

use fleet_core::fleet::{BulkAction, BulkFilter};
use fleet_core::model::{AccountSnapshot, TradeResult};
use fleet_core::risk::{BreachAction, Limit, RiskLevel, RiskRules};

use super::*;
use crate::actions::ConfirmSource;
use crate::orders::EntryChoice;

const SERVER: &str = "MetaQuotes-Demo";
const MAGIC: u64 = 990_012;
type Res<T = ()> = Result<T, String>;

thread_local! {
    /// The demo accounts this test run started with, checked to be empty.
    static START: std::cell::RefCell<BTreeMap<AccountKey, AccountId>> = Default::default();
    /// Set once the test sent any close or cancel itself.
    static CLOSING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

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

/// Checked right before every send and before rules are saved, without reading new
/// events in between, so nothing can bind to an account that logged in meanwhile.
fn demo_only(app: &FleetApp, keys: &[AccountKey]) -> Res {
    let start = START.with_borrow(Clone::clone);
    let ok = keys.iter().all(|k| {
        let id = app.account_id(k);
        id.as_ref().is_some_and(|i| i.server == SERVER) && id.as_ref() == start.get(k)
    });
    if ok {
        Ok(())
    } else {
        Err("a terminal is on another account than at the start; stopping".into())
    }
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
        let all: Vec<AccountKey> = app.state.accounts.keys().cloned().collect();
        demo_only(app, &all)?;
        if !matches!(
            app.confirm.as_ref().map(|c| &c.source),
            Some(ConfirmSource::Order(..))
        ) {
            CLOSING.set(true);
        }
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

/// Saves a one cent daily loss limit with auto-flatten for every account.
fn arm(app: &mut FleetApp, keys: &[AccountKey]) -> Res {
    demo_only(app, keys)?;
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
    Ok(())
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
    arm(app, keys)?;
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

/// Presses the Algo Trading button of one demo terminal and waits until it took effect.
fn set_algo(app: &mut FleetApp, key: &AccountKey, on: bool) -> Res {
    let is = |a: &FleetApp| snap(a, key).is_some_and(|s| s.account.trade_expert == on);
    if is(app) {
        return Ok(());
    }
    let script = r#"
$p = Get-Process terminal64 | Where-Object { $_.Path -eq $env:FLEET_EXE }
if (@($p).Count -ne 1 -or $p.MainWindowTitle -notmatch 'MetaQuotes-Demo') { exit 1 }
Add-Type -Namespace W -Name U -MemberDefinition '[DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);'
if (-not [W.U]::PostMessage($p.MainWindowHandle, 0x0111, [IntPtr]32851, [IntPtr]::Zero)) { exit 1 }
"#;
    let status = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", script])
        .env("FLEET_EXE", &app.state.accounts[key].terminal.exe_path)
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("could not press Algo Trading".into());
    }
    wait(app, 10, "Algo Trading switch", is)
}

/// Algo Trading is off on the first terminal when its limit is breached.
fn algo_off_scenario(app: &mut FleetApp, keys: &[AccountKey]) -> Res {
    app.request_symbols(keys);
    wait(app, 20, "symbols", |a| {
        keys.iter().all(|k| a.state.accounts[k].symbols_loaded)
    })?;
    order(app, keys, EntryChoice::Market, "")?;
    wait(app, 10, "positions open", |a| counts(a, keys, 1, 0))?;
    let off = &keys[0];
    set_algo(app, off, false)?;
    // The spread is already lost, so these rules are breached at once.
    app.cfg.risk_state.clear();
    let first = app.next_batch + 1;
    arm(app, keys)?;
    wait(app, 20, "flatten results", |a| !a.busy())?;
    wait(app, 10, "alert", |a| {
        a.flattens
            .iter()
            .any(|w| w.key == *off && w.alert(Instant::now()).is_some())
    })?;
    for text in app.flattens.iter().filter_map(|w| w.alert(Instant::now())) {
        // Without the account, which must not end up in logs.
        println!("alert: {}", text.split_once(". ").map_or("", |t| t.1));
    }
    wait(app, 10, "other accounts flat", |a| {
        counts(a, &keys[1..], 0, 0)
    })?;
    set_algo(app, off, true)?;
    let _ = wait(app, 4, "", |_| false);
    let sent = first + keys.len() as u64 - 1;
    if app.next_batch != sent || !counts(app, &keys[..1], 1, 0) {
        return Err("a failed flatten must not be sent again".into());
    }
    println!("nothing was sent again after Algo Trading came back");
    // Only a refusal by the terminal itself is known to have sent nothing.
    let refused = app
        .state
        .results
        .iter()
        .filter(|r| r.key == *off && r.batch_id >= first)
        .all(|r| matches!(&r.result, Ok(t) if t.retcode == 10027));
    if !refused {
        return Err("expected 10027; the close may have been sent".into());
    }
    // What the user does now: close it with the bulk action.
    confirm_and_send(
        app,
        "bulk flatten",
        bulk(BulkAction::Flatten, &keys[..1]),
        1,
    )?;
    wait(app, 10, "flat and alert gone", |a| {
        counts(a, keys, 0, 0) && a.flattens.is_empty()
    })
}

/// Sends what a chart action put into the confirm dialog.
fn send_chart_dialog(app: &mut FleetApp, title: &str, ops: usize) -> Res {
    let c = app.confirm.take();
    let c = c.ok_or(format!("{title}: no dialog: {:?}", app.charts[0].note))?;
    confirm_and_send(app, title, c.source, ops)
}

/// The chart: price history, buy button, dragged stop, right-click order, dragged order.
fn chart_scenario(app: &mut FleetApp, keys: &[AccountKey]) -> Res {
    use crate::chart::{lines, Handle, Source};
    use crate::ui::{chart, chart_tools};
    app.cfg.magic = MAGIC;
    app.request_symbols(keys);
    wait(app, 20, "symbols", |a| {
        keys.iter().all(|k| a.state.accounts[k].symbols_loaded)
    })?;
    let key = &keys[0];
    let account = app.account_id(key).ok_or("no account")?;
    let timeframe = app.charts[0].timeframe;
    app.charts[0].show(Some(Source {
        key: key.clone(),
        account,
        symbol: "EURUSD".into(),
        timeframe,
    }));
    let cmd = app.charts[0].next_request(false, Instant::now());
    app.backend.send(cmd.ok_or("no history request")?);
    wait(app, 20, "price history", |a| a.charts[0].bars.len() > 100)?;
    println!("{} bars", app.charts[0].bars.len());

    for k in keys {
        app.state.accounts.get_mut(k).unwrap().selected = true;
    }
    chart::order(app, 0, fleet_core::model::Side::Buy, None);
    send_chart_dialog(app, "chart buy", keys.len())?;
    wait(app, 10, "positions open", |a| counts(a, keys, 1, 0))?;

    let round = |p: f64| (p * 1e5).round() / 1e5;
    let drag = |app: &mut FleetApp, handle: Handle, price: f64| -> Res {
        let s = snap(app, key).ok_or("no snapshot")?;
        let line = lines(s, "EURUSD").into_iter().find(|l| l.handle == handle);
        chart_tools::drop_line(app, 0, &line.ok_or("no line")?, price);
        send_chart_dialog(app, &format!("drag {handle:?}"), 1)
    };
    let now = snap(app, key).unwrap().positions[0].price_current;
    let (sl, tp) = (round(now - 0.003), round(now + 0.003));
    drag(app, Handle::Entry, sl)?;
    // The next drag keeps the live SL, so it has to be in the snapshot first.
    wait(app, 10, "SL", |a| {
        snap(a, key).is_some_and(|s| s.positions.first().is_some_and(|p| p.sl == Some(sl)))
    })?;
    drag(app, Handle::Entry, tp)?;
    wait(app, 10, "SL and TP", |a| {
        let p = snap(a, key).and_then(|s| s.positions.first().cloned());
        p.is_some_and(|p| p.sl == Some(sl) && p.tp == Some(tp))
    })?;
    let moved = round(now - 0.004);
    drag(app, Handle::PositionSl, moved)?;
    wait(app, 10, "moved SL, same TP", |a| {
        let p = snap(a, key).and_then(|s| s.positions.first().cloned());
        p.is_some_and(|p| p.sl == Some(moved) && p.tp == Some(tp))
    })?;

    let limit = round(now - 0.01);
    let pending = Some((EntryChoice::Limit, limit));
    chart::order(app, 0, fleet_core::model::Side::Buy, pending);
    send_chart_dialog(app, "right-click buy limit", keys.len())?;
    wait(app, 10, "pending orders", |a| counts(a, keys, 1, 1))?;
    let lower = round(now - 0.011);
    drag(app, Handle::Order, lower)?;
    wait(app, 10, "moved order", |a| {
        snap(a, key).is_some_and(|s| s.orders.first().is_some_and(|o| o.price == lower))
    })?;
    confirm_and_send(
        app,
        "bulk flatten",
        bulk(BulkAction::Flatten, keys),
        2 * keys.len(),
    )?;
    wait(app, 10, "flat", |a| counts(a, keys, 0, 0))
}

#[test]
#[ignore = "sends orders to live MetaQuotes demo accounts"]
fn live_demo_chart_tools() {
    run(chart_scenario);
}

#[test]
#[ignore = "sends orders to live MetaQuotes demo accounts"]
fn live_demo_orders_bulk_and_auto_flatten() {
    run(scenario);
}

#[test]
#[ignore = "sends orders to live MetaQuotes demo accounts and toggles Algo Trading"]
fn live_demo_flatten_alert_when_algo_is_off() {
    run(algo_off_scenario);
}

fn run(scenario: fn(&mut FleetApp, &[AccountKey]) -> Res) {
    // The tests share the accounts, so they never run at the same time.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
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
    let unique: std::collections::BTreeSet<_> = keys.iter().collect();
    assert_eq!(unique.len(), keys.len(), "each terminal only once");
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
        // Not assert_eq: it would print the real server name.
        assert!(a.server == SERVER, "demo server only");
        assert!(a.trade_allowed && a.trade_expert, "Algo Trading is off");
    }
    assert!(counts(&app, &keys, 0, 0), "accounts must start empty");
    // Snapshots leave out stop-limit orders; the worker only logs them.
    assert!(
        !app.state
            .log
            .iter()
            .any(|l| l.message.contains("unsupported type")),
        "accounts must start empty: there is a stop-limit order"
    );
    assert!(
        app.state.duplicates(&keys, Instant::now()).is_empty(),
        "each terminal needs its own account"
    );

    let ids = keys.iter().map(|k| (k.clone(), app.account_id(k).unwrap()));
    START.set(ids.collect());

    let result = scenario(&mut app, &keys);
    if result.is_err() {
        for r in &app.state.results {
            match &r.result {
                Ok(t) => println!("  op #{} {}: retcode {}", r.batch_id, r.index, t.retcode),
                Err(e) => println!(
                    "  op #{} {}: {:?} {}",
                    r.batch_id, r.index, e.code, e.message
                ),
            }
        }
        // One cleanup pass over our own orders, from a fresh snapshot.
        app.confirm = None;
        app.flattens.clear();
        for k in &keys {
            println!("Algo Trading back on: {:?}", set_algo(&mut app, k, true));
        }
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
        // Only opening orders happened so far? Then closing them here is a first attempt.
        // Otherwise an earlier close may still execute, so a human has to look.
        let clean = !CLOSING.get()
            && app.cfg.risk.is_empty()
            && app
                .state
                .results
                .iter()
                .all(|r| matches!(&r.result, Ok(t) if t.is_success()));
        if ours > 0 && !clean {
            println!("{ours} test position(s)/order(s) left open: close them in MT5");
        } else if ours > 0 {
            let r = confirm_and_send(&mut app, "cleanup", bulk(BulkAction::Flatten, &keys), ours);
            println!("cleanup: {r:?}");
        }
    }
    let _ = wait(&mut app, 3, "", |a| counts(a, &keys, 0, 0));
    let flat = demo_only(&app, &keys).is_ok() && counts(&app, &keys, 0, 0);
    println!("flat at the end: {flat}");
    result.unwrap();
    assert!(flat, "not flat, or a terminal is on another account now");
}
