//! ProcessBackend integration tests against `tests/fixtures/fake_worker.py`.
//! Skipped (pass with a note) when no `python` is on PATH.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use fleet_bridge::{ProcessBackend, ProcessConfig};
use fleet_core::backend::{ConnState, ExecOp, FleetBackend, FleetCommand, FleetEvent};
use fleet_core::model::{Side, TerminalRef};
use fleet_core::protocol::Op;

fn python_available() -> bool {
    Command::new("python")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

macro_rules! require_python {
    () => {
        if !python_available() {
            eprintln!("skipping: python not on PATH");
            return;
        }
    };
}

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_worker.py")
}

fn temp_root(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mt5fleet-bridge-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A fake terminal whose behaviour is chosen by `mode` (see fake_worker.py).
fn terminal(root: &Path, mode: &str, label: &str) -> TerminalRef {
    let dir = root.join(label).join(mode);
    std::fs::create_dir_all(&dir).unwrap();
    TerminalRef::new(
        dir.join("terminal64.exe").to_string_lossy().to_string(),
        label,
        false,
    )
}

fn exec(key: &str, op: Op) -> ExecOp {
    ExecOp {
        key: key.to_string(),
        expected_login: 5_000_001,
        expected_server: "Demo-Server".into(),
        op,
    }
}

fn backend() -> ProcessBackend {
    backend_with(Duration::from_secs(5))
}

fn backend_with(op_timeout: Duration) -> ProcessBackend {
    let mut cfg = ProcessConfig::new(fixture());
    cfg.python = vec![vec!["python".into(), "-u".into()]];
    cfg.interval_ms = 200;
    cfg.hello_timeout = Duration::from_secs(3);
    cfg.op_timeout = op_timeout;
    cfg.backoff = vec![Duration::from_millis(300)];
    cfg.read_timeout = Duration::from_secs(20);
    ProcessBackend::start(cfg)
}

fn market(comment: &str) -> Op {
    Op::MarketOrder {
        symbol: "EURUSD".into(),
        side: Side::Buy,
        volume: 0.1,
        sl: None,
        tp: None,
        deviation_points: 10,
        magic: 0,
        comment: comment.into(),
    }
}

/// Collects events until `done` returns true or the timeout passes.
fn collect(
    b: &ProcessBackend,
    timeout: Duration,
    mut done: impl FnMut(&[FleetEvent]) -> bool,
) -> Vec<FleetEvent> {
    let start = Instant::now();
    let mut events = Vec::new();
    while start.elapsed() < timeout {
        while let Some(e) = b.try_recv() {
            events.push(e);
        }
        if done(&events) {
            return events;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    events
}

fn connected(events: &[FleetEvent], key: &str) -> bool {
    events.iter().any(|e| matches!(e, FleetEvent::Status { key: k, status } if k == key && status.state == ConnState::Connected))
}

fn op_results(events: &[FleetEvent], batch: u64) -> Vec<(usize, Result<String, String>)> {
    events
        .iter()
        .filter_map(|e| match e {
            FleetEvent::OpResult {
                batch_id,
                index,
                result,
                ..
            } if *batch_id == batch => Some((
                *index,
                result
                    .as_ref()
                    .map(|r| r.comment.clone())
                    .map_err(|e| e.message.clone()),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn handshake_snapshots_and_market_data() {
    require_python!();
    let root = temp_root("hs");
    let t = terminal(&root, "normal", "a");
    let b = backend();
    b.send(FleetCommand::AddTerminal(t.clone()));
    let ev = collect(&b, Duration::from_secs(10), |ev| {
        connected(ev, &t.key) && ev.iter().any(|e| matches!(e, FleetEvent::Snapshot { .. }))
    });
    assert!(connected(&ev, &t.key), "{ev:#?}");
    b.send(FleetCommand::LoadSymbols(t.key.clone()));
    b.send(FleetCommand::LoadMarketData {
        key: t.key.clone(),
        symbol: "EURUSD".into(),
    });
    let ev = collect(&b, Duration::from_secs(5), |ev| {
        ev.iter().any(|e| matches!(e, FleetEvent::Symbols { .. }))
            && ev
                .iter()
                .any(|e| matches!(e, FleetEvent::SymbolSpec { .. }))
            && ev.iter().any(|e| matches!(e, FleetEvent::Tick { .. }))
    });
    assert!(
        ev.iter()
            .any(|e| matches!(e, FleetEvent::Symbols { symbols, .. } if symbols.len() == 2)),
        "{ev:#?}"
    );
}

#[test]
fn price_history_and_its_errors_arrive() {
    require_python!();
    let root = temp_root("rates");
    let t = terminal(&root, "normal", "a");
    let b = backend();
    b.send(FleetCommand::AddTerminal(t.clone()));
    collect(&b, Duration::from_secs(10), |ev| connected(ev, &t.key));
    for (symbol, count) in [("EURUSD", 5), ("NOPE", 5), ("EURUSD", 0)] {
        b.send(FleetCommand::LoadRates {
            key: t.key.clone(),
            symbol: symbol.into(),
            timeframe: fleet_core::model::Timeframe::H1,
            start: 0,
            count,
        });
    }
    let failed = |ev: &[FleetEvent]| {
        let f = |e: &&FleetEvent| matches!(e, FleetEvent::RatesFailed { timeframe, .. } if *timeframe == fleet_core::model::Timeframe::H1);
        ev.iter().filter(f).count()
    };
    let got = |ev: &[FleetEvent]| {
        ev.iter()
            .any(|e| matches!(e, FleetEvent::Rates { rates, .. } if rates.bars.len() == 5))
    };
    let ev = collect(&b, Duration::from_secs(5), |ev| got(ev) && failed(ev) == 2);
    assert!(got(&ev) && failed(&ev) == 2, "{ev:#?}");
    let nope =
        |e: &FleetEvent| matches!(e, FleetEvent::RatesFailed { symbol, .. } if symbol == "NOPE");
    assert!(ev.iter().any(nope), "a failure names its symbol: {ev:#?}");
}

#[test]
fn ops_sequential_per_account_parallel_across() {
    require_python!();
    let root = temp_root("seq");
    let (a, c) = (
        terminal(&root, "normal", "a"),
        terminal(&root, "normal", "c"),
    );
    let b = backend();
    b.send(FleetCommand::AddTerminal(a.clone()));
    b.send(FleetCommand::AddTerminal(c.clone()));
    collect(&b, Duration::from_secs(10), |ev| {
        connected(ev, &a.key) && connected(ev, &c.key)
    });

    let ops = vec![
        exec(&a.key, market("a1")),
        exec(&c.key, market("c1")),
        exec(&a.key, market("a2")),
        exec(&c.key, market("c2")),
        exec(&a.key, market("a3")),
        exec(&c.key, market("c3")),
    ];
    let start = Instant::now();
    b.send(FleetCommand::Execute { batch_id: 7, ops });
    let ev = collect(&b, Duration::from_secs(10), |ev| {
        op_results(ev, 7).len() == 6
    });
    let elapsed = start.elapsed();
    let res = op_results(&ev, 7);
    assert_eq!(res.len(), 6, "{ev:#?}");
    assert!(res.iter().all(|(_, r)| r.is_ok()));
    // Per-account order preserved: indexes 0,2,4 for a arrive in that order.
    let a_order: Vec<usize> = res
        .iter()
        .filter(|(i, _)| i % 2 == 0)
        .map(|(i, _)| *i)
        .collect();
    assert_eq!(a_order, vec![0, 2, 4]);
    let log = std::fs::read_to_string(root.join("a/normal/trades.log")).unwrap();
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        ["market_order a1", "market_order a2", "market_order a3"]
    );
    // 3 ops x 150 ms per account; in parallel well under 6 x 150 ms.
    assert!(
        elapsed < Duration::from_millis(850),
        "accounts did not run in parallel: {elapsed:?}"
    );
}

#[test]
fn crash_mid_batch_never_resends() {
    require_python!();
    let root = temp_root("crash");
    let t = terminal(&root, "crash2", "a");
    let b = backend();
    b.send(FleetCommand::AddTerminal(t.clone()));
    collect(&b, Duration::from_secs(10), |ev| connected(ev, &t.key));
    b.send(FleetCommand::Execute {
        batch_id: 1,
        ops: vec![
            exec(&t.key, market("x1")),
            exec(&t.key, market("x2")),
            exec(&t.key, market("x3")),
        ],
    });
    let ev = collect(&b, Duration::from_secs(10), |ev| {
        op_results(ev, 1).len() == 3
    });
    let res = op_results(&ev, 1);
    assert_eq!(res.len(), 3, "{ev:#?}");
    assert!(res[0].1.is_ok());
    assert!(
        res[1].1.as_ref().unwrap_err().contains("state unknown"),
        "{res:?}"
    );
    assert!(
        res[2].1.as_ref().unwrap_err().contains("not sent"),
        "{res:?}"
    );

    // Worker restarts and reconnects, but nothing from batch 1 is sent again.
    let ev = collect(&b, Duration::from_secs(10), |ev| connected(ev, &t.key));
    assert!(connected(&ev, &t.key), "worker did not restart: {ev:#?}");
    std::thread::sleep(Duration::from_millis(500));
    let log = std::fs::read_to_string(root.join("a/crash2/trades.log")).unwrap();
    assert_eq!(
        log.lines().count(),
        2,
        "x1 and x2 only, x2 must not be resent: {log}"
    );
    assert!(op_results(&collect(&b, Duration::from_millis(300), |_| false), 1).is_empty());
}

#[test]
fn protocol_mismatch_fails_permanently() {
    require_python!();
    let root = temp_root("ver");
    let t = terminal(&root, "badversion", "a");
    let b = backend();
    b.send(FleetCommand::AddTerminal(t.clone()));
    let ev = collect(&b, Duration::from_secs(10), |ev| {
        ev.iter().any(
            |e| matches!(e, FleetEvent::Status { status, .. } if status.state == ConnState::Failed),
        )
    });
    let detail = ev
        .iter()
        .find_map(|e| match e {
            FleetEvent::Status { status, .. } if status.state == ConnState::Failed => {
                Some(status.detail.clone())
            }
            _ => None,
        })
        .expect("failed status");
    assert!(detail.contains("protocol v99"), "{detail}");
    // No restart loop after a permanent failure.
    let later = collect(&b, Duration::from_millis(1200), |_| false);
    assert!(!later.iter().any(
        |e| matches!(e, FleetEvent::Status { status, .. } if status.state == ConnState::Starting)
    ));
}

#[test]
fn handshake_timeout_fails_queued_ops_and_retries() {
    require_python!();
    let root = temp_root("slow");
    let t = terminal(&root, "slowhello", "a");
    let b = backend();
    b.send(FleetCommand::AddTerminal(t.clone()));
    b.send(FleetCommand::Execute {
        batch_id: 3,
        ops: vec![exec(&t.key, market("q"))],
    });
    let ev = collect(&b, Duration::from_secs(8), |ev| {
        op_results(ev, 3).len() == 1
    });
    let res = op_results(&ev, 3);
    assert!(
        res[0].1.as_ref().unwrap_err().contains("not sent"),
        "{res:?}"
    );
    assert!(
        !root.join("a/slowhello/trades.log").exists(),
        "nothing may be sent before the handshake"
    );
}

#[test]
fn unknown_account_and_non_trading_ops_are_rejected() {
    require_python!();
    let b = backend();
    b.send(FleetCommand::Execute {
        batch_id: 9,
        ops: vec![exec("nope", market("z")), exec("nope", Op::Snapshot)],
    });
    let ev = collect(&b, Duration::from_secs(3), |ev| {
        op_results(ev, 9).len() == 2
    });
    let res = op_results(&ev, 9);
    assert!(
        res.iter()
            .all(|(_, r)| r.as_ref().is_err_and(|m| m.contains("not sent"))),
        "{res:?}"
    );
}

#[test]
fn shutdown_leaves_no_orphans() {
    require_python!();
    let root = temp_root("shut");
    let (a, c) = (
        terminal(&root, "normal", "a"),
        terminal(&root, "normal", "c"),
    );
    {
        let b = backend();
        b.send(FleetCommand::AddTerminal(a.clone()));
        b.send(FleetCommand::AddTerminal(c.clone()));
        collect(&b, Duration::from_secs(10), |ev| {
            connected(ev, &a.key) && connected(ev, &c.key)
        });
    } // Drop -> graceful shutdown of both workers
    assert!(
        root.join("a/normal/exited").exists(),
        "worker a did not exit cleanly"
    );
    assert!(
        root.join("c/normal/exited").exists(),
        "worker c did not exit cleanly"
    );
}

fn state_seen(events: &[FleetEvent], key: &str, state: ConnState) -> bool {
    events.iter().any(
        |e| matches!(e, FleetEvent::Status { key: k, status } if k == key && status.state == state),
    )
}

#[test]
fn invalid_ops_are_rejected_before_reaching_a_worker() {
    require_python!();
    let root = temp_root("invalid");
    let t = terminal(&root, "normal", "a");
    let b = backend();
    b.send(FleetCommand::AddTerminal(t.clone()));
    collect(&b, Duration::from_secs(10), |ev| connected(ev, &t.key));
    let nan_close = Op::ClosePosition {
        ticket: 1,
        volume: Some(f64::NAN),
        deviation_points: 0,
    };
    let no_login = ExecOp {
        key: t.key.clone(),
        expected_login: 0,
        expected_server: "Demo-Server".into(),
        op: market("y"),
    };
    b.send(FleetCommand::Execute {
        batch_id: 5,
        ops: vec![exec(&t.key, nan_close), no_login],
    });
    let ev = collect(&b, Duration::from_secs(3), |ev| {
        op_results(ev, 5).len() == 2
    });
    let res = op_results(&ev, 5);
    assert!(
        res.iter()
            .all(|(_, r)| r.as_ref().is_err_and(|m| m.contains("not sent"))),
        "{res:?}"
    );
    std::thread::sleep(Duration::from_millis(300));
    assert!(!root.join("a/normal/trades.log").exists());
}

#[test]
fn offline_terminal_is_not_reported_connected_and_gets_no_trades() {
    require_python!();
    let root = temp_root("offline");
    let t = terminal(&root, "offline", "a");
    let b = backend();
    b.send(FleetCommand::AddTerminal(t.clone()));
    let ev = collect(&b, Duration::from_secs(10), |ev| {
        state_seen(ev, &t.key, ConnState::TerminalOffline)
    });
    assert!(
        state_seen(&ev, &t.key, ConnState::TerminalOffline),
        "{ev:#?}"
    );
    assert!(!connected(&ev, &t.key));
    b.send(FleetCommand::Execute {
        batch_id: 6,
        ops: vec![exec(&t.key, market("o"))],
    });
    let ev = collect(&b, Duration::from_secs(3), |ev| {
        op_results(ev, 6).len() == 1
    });
    assert!(op_results(&ev, 6)[0]
        .1
        .as_ref()
        .unwrap_err()
        .contains("terminal offline"));
    assert!(!root.join("a/offline/trades.log").exists());
}

#[test]
fn timed_out_trade_quarantines_worker_and_never_sends_the_rest() {
    require_python!();
    let root = temp_root("hang");
    let t = terminal(&root, "hangtrade", "a");
    let b = backend_with(Duration::from_millis(800));
    b.send(FleetCommand::AddTerminal(t.clone()));
    collect(&b, Duration::from_secs(10), |ev| connected(ev, &t.key));
    b.send(FleetCommand::Execute {
        batch_id: 8,
        ops: vec![exec(&t.key, market("h1")), exec(&t.key, market("h2"))],
    });
    b.send(FleetCommand::Execute {
        batch_id: 9,
        ops: vec![exec(&t.key, market("h3"))],
    });
    let ev = collect(&b, Duration::from_secs(8), |ev| {
        op_results(ev, 8).len() == 2 && op_results(ev, 9).len() == 1
    });
    let (r8, r9) = (op_results(&ev, 8), op_results(&ev, 9));
    assert!(
        r8[0].1.as_ref().unwrap_err().contains("state unknown"),
        "{r8:?}"
    );
    assert!(r8[1].1.as_ref().unwrap_err().contains("not sent"), "{r8:?}");
    assert!(
        r9[0].1.as_ref().unwrap_err().contains("not sent"),
        "other batches must not run on a stuck worker: {r9:?}"
    );
    let log = std::fs::read_to_string(root.join("a/hangtrade/trades.log")).unwrap();
    assert_eq!(
        log.lines().count(),
        1,
        "only h1 may ever reach the worker: {log}"
    );
}

#[test]
fn drop_does_not_hang_on_a_stuck_worker() {
    require_python!();
    let root = temp_root("stuckdrop");
    let t = terminal(&root, "hangtrade", "a");
    let b = backend_with(Duration::from_secs(60));
    b.send(FleetCommand::AddTerminal(t.clone()));
    collect(&b, Duration::from_secs(10), |ev| connected(ev, &t.key));
    b.send(FleetCommand::Execute {
        batch_id: 1,
        ops: vec![exec(&t.key, market("s"))],
    });
    std::thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    drop(b);
    assert!(
        start.elapsed() < Duration::from_secs(6),
        "drop took {:?}",
        start.elapsed()
    );
}

#[test]
fn unanswered_reads_restart_the_worker_without_growing_forever() {
    require_python!();
    let root = temp_root("deaf");
    let t = terminal(&root, "deafreads", "a");
    let mut cfg = ProcessConfig::new(fixture());
    cfg.python = vec![vec!["python".into(), "-u".into()]];
    cfg.interval_ms = 200;
    cfg.hello_timeout = Duration::from_secs(3);
    cfg.read_timeout = Duration::from_millis(700);
    cfg.backoff = vec![Duration::from_millis(300)];
    let b = ProcessBackend::start(cfg);
    b.send(FleetCommand::AddTerminal(t.clone()));
    collect(&b, Duration::from_secs(10), |ev| connected(ev, &t.key));
    for _ in 0..100 {
        b.send(FleetCommand::LoadMarketData {
            key: t.key.clone(),
            symbol: "EURUSD".into(),
        });
    }
    let ev = collect(&b, Duration::from_secs(5), |ev| {
        ev.iter().any(|e| matches!(e, FleetEvent::Status { status, .. } if status.detail.contains("unresponsive")))
    });
    assert!(
        ev.iter().any(
            |e| matches!(e, FleetEvent::Log { message, .. } if message.contains("request dropped"))
        ),
        "reads were not bounded"
    );
    assert!(ev.iter().any(|e| matches!(e, FleetEvent::Status { status, .. } if status.detail.contains("unresponsive"))), "{ev:#?}");
}

#[test]
fn ops_for_an_offline_terminal_fail_immediately_even_behind_nothing() {
    require_python!();
    let root = temp_root("offline2");
    let t = terminal(&root, "offline", "a");
    let b = backend();
    b.send(FleetCommand::AddTerminal(t.clone()));
    collect(&b, Duration::from_secs(10), |ev| {
        state_seen(ev, &t.key, ConnState::TerminalOffline)
    });
    let start = Instant::now();
    b.send(FleetCommand::Execute {
        batch_id: 11,
        ops: vec![exec(&t.key, market("a")), exec(&t.key, market("b"))],
    });
    let ev = collect(&b, Duration::from_secs(3), |ev| {
        op_results(ev, 11).len() == 2
    });
    assert_eq!(op_results(&ev, 11).len(), 2);
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn v2_worker_that_ignores_server_identity_is_refused() {
    require_python!();
    let root = temp_root("v2");
    let t = terminal(&root, "v2", "a");
    let b = backend();
    b.send(FleetCommand::AddTerminal(t.clone()));
    let ev = collect(&b, Duration::from_secs(10), |ev| {
        state_seen(ev, &t.key, ConnState::Failed)
    });
    assert!(ev.iter().any(|e| matches!(e, FleetEvent::Status { status, .. } if status.detail.contains("protocol v2"))), "{ev:#?}");
    assert!(!connected(&ev, &t.key));
}

#[test]
fn answers_read_before_a_reconnect_or_account_switch_are_dropped() {
    require_python!();
    let root = temp_root("oldspec");
    for mode in ["latespec", "switchspec"] {
        let b = backend();
        let t = terminal(&root, mode, "A");
        b.send(FleetCommand::AddTerminal(t.clone()));
        let up = collect(&b, Duration::from_secs(8), |e| {
            connected(e, &t.key) && e.iter().any(|x| matches!(x, FleetEvent::Snapshot { .. }))
        });
        assert!(connected(&up, &t.key), "{mode}: {up:?}");
        let load = || FleetCommand::LoadMarketData {
            key: t.key.clone(),
            symbol: "EURUSD".into(),
        };
        // First answer is old data (tick value 999); the second request gets fresh data.
        b.send(load());
        let ev = collect(&b, Duration::from_millis(1_800), |_| false);
        b.send(load());
        let more = collect(&b, Duration::from_secs(8), |e| {
            e.iter().any(|x| matches!(x, FleetEvent::SymbolSpec { .. }))
        });
        let values: Vec<f64> = ev
            .iter()
            .chain(&more)
            .filter_map(|x| match x {
                FleetEvent::SymbolSpec { spec, .. } => Some(spec.tick_value),
                _ => None,
            })
            .collect();
        assert!(!values.is_empty(), "{mode}: fresh data still arrives");
        assert!(values.iter().all(|v| *v == 1.0), "{mode}: {values:?}");
    }
}
