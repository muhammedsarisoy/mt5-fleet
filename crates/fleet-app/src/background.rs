//! Keeps the fleet running when the window is not drawn.
//!
//! egui only calls `update` for a frame, and Windows can stop asking for frames (minimized
//! window, locked screen). Risk rules must not depend on that, so a thread takes over the
//! event handling whenever no frame came for a while.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use eframe::egui;

use crate::app::FleetApp;

const TICK: Duration = Duration::from_millis(250);
/// Frames normally come every 200 ms.
const NO_FRAME: Duration = Duration::from_millis(700);

/// The app as eframe sees it: every frame and the background thread share one lock.
pub struct Shared(Arc<Mutex<FleetApp>>);

fn lock(app: &Mutex<FleetApp>) -> MutexGuard<'_, FleetApp> {
    app.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// `wake` asks for a frame; it runs after each tick the thread had to do.
    pub fn start(app: FleetApp, wake: impl Fn() + Send + 'static) -> Self {
        let app = Arc::new(Mutex::new(app));
        let weak = Arc::downgrade(&app);
        thread::Builder::new()
            .name("fleet-background".into())
            .spawn(move || loop {
                thread::sleep(TICK);
                let Some(app) = weak.upgrade() else { return };
                let mut app = lock(&app);
                if app.closed {
                    return;
                }
                if app.last_tick.elapsed() > NO_FRAME {
                    app.tick();
                    drop(app);
                    wake();
                }
            })
            .expect("spawn background thread");
        Self(app)
    }
}

impl eframe::App for Shared {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        lock(&self.0).frame(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        lock(&self.0).close();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::time::Instant;

    use super::*;
    use crate::app::Mode;
    use crate::config::AppConfig;
    use crate::risk_loop::AccountId;
    use fleet_core::backend::{ConnState, ConnStatus, FleetBackend, FleetCommand, FleetEvent};
    use fleet_core::model::{AccountInfo, AccountSnapshot, PendingKind, PendingOrder, TerminalRef};
    use fleet_core::risk::{BreachAction, Limit, RiskRules};

    #[derive(Clone, Default)]
    struct Fake {
        events: Arc<Mutex<VecDeque<FleetEvent>>>,
        sent: Arc<Mutex<Vec<FleetCommand>>>,
    }

    impl FleetBackend for Fake {
        fn send(&self, cmd: FleetCommand) {
            self.sent.lock().unwrap().push(cmd);
        }
        fn try_recv(&self) -> Option<FleetEvent> {
            self.events.lock().unwrap().pop_front()
        }
    }

    fn snapshot(equity: f64) -> AccountSnapshot {
        AccountSnapshot {
            account: AccountInfo {
                login: 1,
                server: "Demo-Server".into(),
                balance: 100_000.0,
                equity,
                ..Default::default()
            },
            orders: vec![PendingOrder {
                ticket: 9,
                symbol: "EURUSD".into(),
                kind: PendingKind::BuyLimit,
                volume: 1.0,
                price: 1.0,
                sl: None,
                tp: None,
                magic: 0,
                comment: String::new(),
                time_setup: 0,
            }],
            server_time: 1_000,
            ..Default::default()
        }
    }

    #[test]
    fn auto_flatten_works_without_a_single_frame() {
        let fake = Fake::default();
        let t = TerminalRef::new(r"C:\MT5\A\terminal64.exe", "A", true);
        let key = t.key.clone();
        let mut cfg = AppConfig {
            terminals: vec![t],
            ..Default::default()
        };
        cfg.ui.hide_mt5 = false;
        let rules = RiskRules {
            daily_loss: Some(Limit::Percent(5.0)),
            on_breach: BreachAction::FlattenAndBlock,
            ..RiskRules::new(100_000.0)
        };
        cfg.risk.insert(key.clone(), rules);
        let owner = AccountId {
            login: 1,
            server: "Demo-Server".into(),
        };
        cfg.risk_owner.insert(key.clone(), owner);
        let status = ConnStatus {
            state: ConnState::Connected,
            detail: String::new(),
        };
        let mut events = VecDeque::from([FleetEvent::Status {
            key: key.clone(),
            status,
        }]);
        for equity in [100_000.0, 94_000.0, 93_000.0] {
            events.push_back(FleetEvent::Snapshot {
                key: key.clone(),
                snapshot: snapshot(equity),
            });
        }
        *fake.events.lock().unwrap() = events;
        let app = FleetApp::new(Mode::Live, Box::new(fake.clone()), cfg, None, None);
        let woken = Arc::new(Mutex::new(0));
        let count = woken.clone();
        let shared = Shared::start(app, move || *count.lock().unwrap() += 1);

        let end = Instant::now() + Duration::from_secs(5);
        while *woken.lock().unwrap() == 0 && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
        }
        let flattens = || {
            let sent = fake.sent.lock().unwrap();
            let f = |c: &&FleetCommand| matches!(c, FleetCommand::Execute { .. });
            sent.iter().filter(f).count()
        };
        assert_eq!(flattens(), 1, "flattened once, with no frame drawn");
        lock(&shared.0).close();
        let after = *woken.lock().unwrap();
        thread::sleep(NO_FRAME + TICK * 2);
        assert_eq!(*woken.lock().unwrap(), after, "stops after closing");
    }
}
