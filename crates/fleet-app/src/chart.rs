//! Chart data: which account, symbol and timeframe is shown, its bars, and what to ask
//! the backend for next. No egui here; drawing is in `ui/chart.rs`.

use std::time::{Duration, Instant};

use fleet_core::backend::FleetCommand;
use fleet_core::model::{AccountKey, AccountSnapshot, Bar, Rates, Side, Timeframe};
use fleet_core::plan::validate_stops;
use fleet_core::protocol::Op;

use crate::config::ChartPrefs;
use crate::orders::TicketForm;
use crate::risk_loop::AccountId;

/// Bars per history request.
const PAGE: u32 = 500;
/// Bars asked on every refresh: the current one and the ones that may just have closed.
const REFRESH: u32 = 3;
const REFRESH_EVERY: Duration = Duration::from_millis(500);
/// A request without an answer (terminal went offline) is given up after this time.
const GIVE_UP: Duration = Duration::from_secs(5);
/// Pause after a failed request.
const RETRY_AFTER: Duration = Duration::from_secs(3);
const MAX_BARS: usize = 20_000;
/// Most charts side by side.
pub const MAX_CHARTS: usize = 4;

/// What the bars belong to. Any change drops them.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub key: AccountKey,
    pub account: AccountId,
    pub symbol: String,
    pub timeframe: Timeframe,
}

/// What a line on the chart stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handle {
    /// Open price of a position. It cannot move: dragging it sets SL or TP.
    Entry,
    PositionSl,
    PositionTp,
    /// Price of a pending order.
    Order,
    OrderSl,
    OrderTp,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub ticket: u64,
    pub handle: Handle,
    pub price: f64,
}

/// The lines of one symbol that can be dragged.
pub fn lines(snap: &AccountSnapshot, symbol: &str) -> Vec<Line> {
    let mut out = Vec::new();
    let mut add = |ticket, handle, price: Option<f64>| {
        out.extend(price.map(|price| Line {
            ticket,
            handle,
            price,
        }));
    };
    for p in snap.positions.iter().filter(|p| p.symbol == symbol) {
        add(p.ticket, Handle::PositionSl, p.sl);
        add(p.ticket, Handle::PositionTp, p.tp);
        add(p.ticket, Handle::Entry, Some(p.price_open));
    }
    for o in snap.orders.iter().filter(|o| o.symbol == symbol) {
        add(o.ticket, Handle::OrderSl, o.sl);
        add(o.ticket, Handle::OrderTp, o.tp);
        add(o.ticket, Handle::Order, Some(o.price));
    }
    out
}

/// What dropping `line` at `price` asks for. The other stop keeps its live value.
pub fn drop_op(snap: &AccountSnapshot, line: &Line, price: f64) -> Result<Op, String> {
    let ticket = line.ticket;
    if matches!(
        line.handle,
        Handle::Order | Handle::OrderSl | Handle::OrderTp
    ) {
        let o = snap.orders.iter().find(|o| o.ticket == ticket);
        let o = o.ok_or("the order is gone")?;
        let (mut at, mut sl, mut tp) = (o.price, o.sl, o.tp);
        match line.handle {
            Handle::OrderSl => sl = Some(price),
            Handle::OrderTp => tp = Some(price),
            _ => at = price,
        }
        validate_stops(o.kind.side(), at, sl, tp)?;
        return Ok(Op::ModifyOrder {
            ticket,
            price: at,
            sl,
            tp,
        });
    }
    let p = snap.positions.iter().find(|p| p.ticket == ticket);
    let p = p.ok_or("the position is gone")?;
    // Compared with the current price, not the entry: a stop may lock in a profit.
    let losing = match p.side {
        Side::Buy => price < p.price_current,
        Side::Sell => price > p.price_current,
    };
    let is_sl = match line.handle {
        Handle::PositionSl => true,
        Handle::PositionTp => false,
        _ => losing,
    };
    if is_sl != losing || price == p.price_current {
        return Err(format!(
            "{} {price} is on the wrong side of the current price {}",
            if is_sl { "SL" } else { "TP" },
            p.price_current
        ));
    }
    let (sl, tp) = if is_sl {
        (Some(price), p.tp)
    } else {
        (p.sl, Some(price))
    };
    Ok(Op::ModifyPosition { ticket, sl, tp })
}

pub struct Chart {
    /// The account chosen by the user; None = first live one.
    pub key: Option<AccountKey>,
    pub symbol: String,
    pub symbol_filter: String,
    pub timeframe: Timeframe,
    /// Orders go to this chart's account only, not to the selected accounts.
    pub only_this: bool,
    pub source: Option<Source>,
    pub bars: Vec<Bar>,
    /// There may be older bars than the first one.
    pub more: bool,
    pub error: Option<String>,
    /// Start and time of the request that is still open.
    pending: Option<(u32, Instant)>,
    next_at: Option<Instant>,
    pub quote_at: Option<Instant>,
    /// Bars between the right edge and the newest bar (negative = empty space).
    pub scroll: f32,
    pub bar_width: f32,
    pub quick: TicketForm,
    /// The line being dragged and where it is now.
    pub drag: Option<(Line, f64)>,
    /// Price under the last right click.
    pub menu_price: Option<f64>,
    /// Why the last dropped line was refused.
    pub note: Option<String>,
    /// Buttons pressed in this frame, handled after all charts are drawn.
    pub add: bool,
    pub close: bool,
}

impl Default for Chart {
    fn default() -> Self {
        Self {
            key: None,
            symbol: "EURUSD".into(),
            symbol_filter: String::new(),
            timeframe: Timeframe::M15,
            only_this: false,
            source: None,
            bars: Vec::new(),
            more: true,
            error: None,
            pending: None,
            next_at: None,
            quote_at: None,
            scroll: -6.0,
            bar_width: 8.0,
            quick: TicketForm {
                lots: "0.01".into(),
                ..Default::default()
            },
            drag: None,
            menu_price: None,
            note: None,
            add: false,
            close: false,
        }
    }
}

impl Chart {
    /// A new chart next to this one: same market, own view and order fields.
    pub fn another(&self) -> Self {
        Self {
            key: self.key.clone(),
            symbol: self.symbol.clone(),
            timeframe: self.timeframe,
            only_this: self.only_this,
            ..Default::default()
        }
    }

    pub fn from_prefs(p: &ChartPrefs) -> Self {
        Self {
            key: p.key.clone(),
            symbol: p.symbol.clone(),
            timeframe: p.timeframe,
            only_this: p.only_this,
            ..Default::default()
        }
    }

    pub fn prefs(&self) -> ChartPrefs {
        ChartPrefs {
            key: self.key.clone(),
            symbol: self.symbol.clone(),
            timeframe: self.timeframe,
            only_this: self.only_this,
        }
    }

    /// Switches to `source`, or to nothing while no live account is there.
    pub fn show(&mut self, source: Option<Source>) {
        if self.source != source {
            self.source = source;
            self.scroll = -6.0;
            // Both belong to the old account and symbol.
            self.drag = None;
            self.menu_price = None;
            self.note = None;
            self.quick.sl.clear();
            self.quick.tp.clear();
            self.reload();
        }
    }

    fn reload(&mut self) {
        self.bars.clear();
        self.more = true;
        self.error = None;
        self.pending = None;
        self.next_at = None;
    }

    /// The next request, if one is due. `want_older`: the view is near the oldest bar.
    pub fn next_request(&mut self, want_older: bool, now: Instant) -> Option<FleetCommand> {
        let s = self.source.clone()?;
        if let Some((_, at)) = self.pending {
            if now.saturating_duration_since(at) < GIVE_UP {
                return None;
            }
            self.pending = None;
        }
        let older = want_older && self.more && self.bars.len() < MAX_BARS;
        if !(older && self.error.is_none()) && self.next_at.is_some_and(|t| now < t) {
            return None;
        }
        let (start, count) = if self.bars.is_empty() {
            (0, PAGE)
        } else if older {
            // Overlaps by one bar or more, so a bar that opens meanwhile leaves no gap.
            (self.bars.len() as u32 - 1, PAGE)
        } else {
            (0, REFRESH)
        };
        self.pending = Some((start, now));
        Some(FleetCommand::LoadRates {
            key: s.key,
            symbol: s.symbol,
            timeframe: s.timeframe,
            start,
            count,
        })
    }

    fn is_mine(&self, key: &AccountKey) -> bool {
        self.pending.is_some() && self.source.as_ref().is_some_and(|s| s.key == *key)
    }

    pub fn on_rates(&mut self, key: &AccountKey, rates: &Rates, now: Instant) {
        let Some(s) = &self.source else { return };
        // An answer to a request from before the last switch.
        let wanted = self.pending.map(|(start, _)| start);
        if !self.is_mine(key)
            || rates.symbol != s.symbol
            || rates.timeframe != s.timeframe
            || wanted != Some(rates.start)
        {
            return;
        }
        self.pending = None;
        self.error = None;
        self.next_at = Some(now + REFRESH_EVERY);
        let (Some(first), Some(last)) = (rates.bars.first(), rates.bars.last()) else {
            if rates.start > 0 {
                self.more = false;
            } else if self.bars.is_empty() {
                self.fail("no price history".into(), now);
            }
            return;
        };
        let connects = match (self.bars.first(), self.bars.last()) {
            (Some(a), Some(b)) => first.time <= b.time && last.time >= a.time,
            _ => true,
        };
        if !connects {
            // Bars were missed, for example while the terminal was offline.
            self.reload();
            return;
        }
        let before = self.bars.first().map(|b| b.time);
        let newest = self.bars.last().map(|b| b.time);
        merge(&mut self.bars, &rates.bars);
        if rates.start > 0 && self.bars.first().map(|b| b.time) == before {
            self.more = false;
        }
        // Keep the same bars in view while the user looks at older ones.
        if let Some(t) = newest.filter(|_| self.scroll > 0.0) {
            self.scroll += self.bars.iter().rev().take_while(|b| b.time > t).count() as f32;
        }
    }

    pub fn on_failed(
        &mut self,
        key: &AccountKey,
        symbol: &str,
        timeframe: Timeframe,
        message: &str,
        now: Instant,
    ) {
        let s = self.source.as_ref();
        let asked = s.is_some_and(|s| s.symbol == symbol && s.timeframe == timeframe);
        if asked && self.is_mine(key) {
            self.fail(message.into(), now);
        }
    }

    fn fail(&mut self, message: String, now: Instant) {
        self.pending = None;
        self.error = Some(message);
        self.next_at = Some(now + RETRY_AFTER);
    }

    /// Moves the view, but always keeps some bars in it.
    pub fn scroll_by(&mut self, bars: f32, visible: f32) {
        let oldest = (self.bars.len() as f32 - visible * 0.5).max(0.0);
        self.scroll = (self.scroll + bars).clamp(-visible * 0.5, oldest);
    }
}

/// Merges sorted `new` into sorted `bars`; on the same time the new bar wins.
fn merge(bars: &mut Vec<Bar>, new: &[Bar]) {
    let (Some(first), Some(last)) = (new.first(), new.last()) else {
        return;
    };
    let from = bars.partition_point(|b| b.time < first.time);
    let to = bars.partition_point(|b| b.time <= last.time);
    let mut middle: Vec<Bar> = bars[from..to]
        .iter()
        .filter(|b| new.binary_search_by_key(&b.time, |n| n.time).is_err())
        .chain(new)
        .copied()
        .collect();
    middle.sort_by_key(|b| b.time);
    bars.splice(from..to, middle);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(n: i64, close: f64) -> Bar {
        Bar {
            time: n * 60,
            open: 1.0,
            high: 2.0,
            low: 0.5,
            close,
            volume: 1,
        }
    }

    fn source(symbol: &str) -> Source {
        Source {
            key: "k".into(),
            account: AccountId {
                login: 1,
                server: "Demo-Server".into(),
            },
            symbol: symbol.into(),
            timeframe: Timeframe::M1,
        }
    }

    fn answer(c: &mut Chart, start: u32, range: std::ops::Range<i64>, close: f64, now: Instant) {
        let rates = Rates {
            symbol: "EURUSD".into(),
            timeframe: Timeframe::M1,
            start,
            bars: range.map(|n| bar(n, close)).collect(),
        };
        c.on_rates(&"k".into(), &rates, now);
    }

    fn start_count(c: Option<FleetCommand>) -> Option<(u32, u32)> {
        match c {
            Some(FleetCommand::LoadRates { start, count, .. }) => Some((start, count)),
            _ => None,
        }
    }

    fn loaded(now: Instant) -> Chart {
        let mut c = Chart::default();
        c.show(Some(source("EURUSD")));
        assert_eq!(start_count(c.next_request(false, now)), Some((0, PAGE)));
        assert!(c.next_request(false, now).is_none(), "one at a time");
        answer(&mut c, 0, 100..200, 1.0, now);
        c
    }

    fn contiguous(c: &Chart) -> bool {
        c.bars.windows(2).all(|w| w[1].time - w[0].time == 60)
    }

    fn snap(side: Side, current: f64) -> AccountSnapshot {
        AccountSnapshot {
            positions: vec![fleet_core::model::Position {
                ticket: 7,
                symbol: "EURUSD".into(),
                side,
                volume: 1.0,
                price_open: 1.10,
                price_current: current,
                sl: None,
                tp: Some(if side == Side::Buy { 1.2 } else { 1.0 }),
                profit: 0.0,
                swap: 0.0,
                magic: 0,
                comment: String::new(),
                time: 0,
            }],
            orders: vec![fleet_core::model::PendingOrder {
                ticket: 9,
                symbol: "EURUSD".into(),
                kind: fleet_core::model::PendingKind::BuyLimit,
                volume: 1.0,
                price: 1.05,
                sl: Some(1.04),
                tp: None,
                magic: 0,
                comment: String::new(),
                time_setup: 0,
            }],
            ..Default::default()
        }
    }

    fn drop(s: &AccountSnapshot, handle: Handle, price: f64) -> Result<Op, String> {
        let l = lines(s, "EURUSD").into_iter().find(|l| l.handle == handle);
        drop_op(s, &l.expect("line"), price)
    }

    #[test]
    fn dragging_position_lines() {
        let s = snap(Side::Buy, 1.12);
        assert!(lines(&s, "GBPUSD").is_empty());
        let modify = |sl, tp| Ok(Op::ModifyPosition { ticket: 7, sl, tp });
        assert_eq!(drop(&s, Handle::Entry, 1.09), modify(Some(1.09), Some(1.2)));
        // Above the entry but below the market: locks in a profit.
        assert_eq!(drop(&s, Handle::Entry, 1.11), modify(Some(1.11), Some(1.2)));
        assert_eq!(drop(&s, Handle::Entry, 1.15), modify(None, Some(1.15)));
        assert_eq!(drop(&s, Handle::PositionTp, 1.3), modify(None, Some(1.3)));
        assert!(
            drop(&s, Handle::PositionTp, 1.11).is_err(),
            "never becomes an SL"
        );
        let s = snap(Side::Sell, 1.08);
        assert_eq!(drop(&s, Handle::Entry, 1.09), modify(Some(1.09), Some(1.0)));
        assert_eq!(drop(&s, Handle::Entry, 1.02), modify(None, Some(1.02)));
        let line = lines(&s, "EURUSD").remove(0);
        assert!(drop_op(&AccountSnapshot::default(), &line, 1.0).is_err());
    }

    #[test]
    fn dragging_order_lines() {
        let s = snap(Side::Buy, 1.12);
        let modify = |price, sl| {
            Ok(Op::ModifyOrder {
                ticket: 9,
                price,
                sl: Some(sl),
                tp: None,
            })
        };
        assert_eq!(drop(&s, Handle::Order, 1.06), modify(1.06, 1.04));
        assert_eq!(drop(&s, Handle::OrderSl, 1.03), modify(1.05, 1.03));
        assert!(drop(&s, Handle::Order, 1.03).is_err(), "price below its SL");
    }

    #[test]
    fn loads_refreshes_and_pages_back() {
        let t = Instant::now();
        let mut c = loaded(t);
        assert_eq!(c.bars.len(), 100);
        assert!(c.next_request(false, t).is_none(), "refresh is not due yet");
        let t = t + REFRESH_EVERY;
        assert_eq!(start_count(c.next_request(false, t)), Some((0, REFRESH)));
        answer(&mut c, 0, 198..201, 1.5, t);
        assert_eq!((c.bars.len(), c.bars[100].close), (101, 1.5));
        assert_eq!((c.bars[98].close, c.bars[97].close), (1.5, 1.0));
        assert_eq!(start_count(c.next_request(true, t)), Some((100, PAGE)));
        answer(&mut c, 100, 50..102, 1.0, t);
        assert_eq!(c.bars.len(), 151);
        assert!(contiguous(&c) && c.more);
        assert_eq!(start_count(c.next_request(true, t)), Some((150, PAGE)));
        answer(&mut c, 150, 50..51, 1.0, t);
        assert!(!c.more, "nothing older came back");
        assert!(c.next_request(true, t).is_none());
    }

    #[test]
    fn a_gap_reloads_everything() {
        let t = Instant::now();
        let mut c = loaded(t);
        let t = t + REFRESH_EVERY;
        c.next_request(false, t);
        answer(&mut c, 0, 300..303, 1.0, t);
        assert!(c.bars.is_empty());
        assert_eq!(start_count(c.next_request(false, t)), Some((0, PAGE)));
    }

    #[test]
    fn answers_for_another_source_are_ignored() {
        let t = Instant::now();
        let mut c = Chart::default();
        c.show(Some(source("EURUSD")));
        c.next_request(false, t);
        c.show(Some(source("GBPUSD")));
        c.next_request(false, t);
        answer(&mut c, 0, 0..5, 1.0, t);
        assert!(c.bars.is_empty());
        let mut other = source("GBPUSD");
        other.account.login = 2;
        c.show(Some(other));
        assert!(c.next_request(false, t).is_some(), "a new account reloads");
    }

    #[test]
    fn failures_wait_and_lost_answers_time_out() {
        let t = Instant::now();
        let mut c = Chart::default();
        c.show(Some(source("EURUSD")));
        c.next_request(false, t);
        // Other accounts, and other charts of the same account.
        c.on_failed(&"other".into(), "EURUSD", Timeframe::M1, "x", t);
        c.on_failed(&"k".into(), "GBPUSD", Timeframe::M1, "x", t);
        c.on_failed(&"k".into(), "EURUSD", Timeframe::H1, "x", t);
        assert!(c.error.is_none());
        c.on_failed(&"k".into(), "EURUSD", Timeframe::M1, "x", t);
        assert!(c.error.is_some() && c.next_request(true, t).is_none());
        assert!(c.next_request(false, t + RETRY_AFTER).is_some());
        assert!(c.next_request(false, t + RETRY_AFTER * 2).is_none());
        assert!(c.next_request(false, t + RETRY_AFTER + GIVE_UP).is_some());
    }

    #[test]
    fn a_new_bar_does_not_move_an_old_view() {
        let t = Instant::now();
        let mut c = loaded(t);
        c.scroll = 40.0;
        let t = t + REFRESH_EVERY;
        c.next_request(false, t);
        answer(&mut c, 0, 198..201, 1.0, t);
        assert_eq!(c.scroll, 41.0);
        c.scroll_by(10_000.0, 50.0);
        assert!(c.scroll < c.bars.len() as f32);
    }
}
