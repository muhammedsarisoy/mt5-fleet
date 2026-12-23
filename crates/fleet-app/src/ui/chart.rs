//! Candlestick chart with quick order buttons. Orders go to the selected accounts and
//! through the same plan and confirm dialog as every other order.

use std::time::{Duration, Instant};

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke,
};
use fleet_core::model::{Bar, Side, Timeframe};

use crate::actions::ConfirmSource;
use crate::app::FleetApp;
use crate::chart::{lines, Handle, Source};
use crate::orders::EntryChoice;
use crate::ui::chart_tools;

const UP: Color32 = Color32::from_rgb(38, 166, 154);
const DOWN: Color32 = Color32::from_rgb(239, 83, 80);
const ENTRY: Color32 = Color32::from_rgb(90, 150, 240);
const ORDER: Color32 = Color32::from_rgb(220, 170, 60);
const AXIS_W: f32 = 74.0;
const TIME_H: f32 = 18.0;
const QUOTE_EVERY: Duration = Duration::from_millis(500);

pub fn show(ui: &mut egui::Ui, app: &mut FleetApp) {
    let now = Instant::now();
    let source = pick_source(app, now);
    app.chart.show(source);
    toolbar(ui, app);
    order_bar(ui, app);
    let rect = ui.available_rect_before_wrap();
    let plot = Rect::from_min_max(rect.min, rect.max - vec2(AXIS_W, TIME_H));
    if plot.width() < 60.0 || plot.height() < 40.0 {
        return;
    }
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    interact(ui, app, &response, plot);
    request(app, plot, now);
    draw(ui, app, rect, plot, response.hover_pos());
}

/// The chosen account, or the first live one. None while nothing is live.
fn pick_source(app: &mut FleetApp, now: Instant) -> Option<Source> {
    let accounts = &app.state.accounts;
    let live = |k: &String| accounts.get(k).is_some_and(|a| a.is_live(now));
    // Stays on a chosen account that is offline, so the chart never switches by itself.
    if app
        .chart
        .key
        .as_ref()
        .is_some_and(|k| !accounts.contains_key(k))
    {
        app.chart.key = None;
    }
    if app.chart.key.is_none() {
        app.chart.key = accounts.keys().find(|k| live(k)).cloned();
    }
    let key = app.chart.key.clone().filter(live)?;
    let account = app.account_id(&key)?;
    app.request_symbols(std::slice::from_ref(&key));
    let a = &app.state.accounts[&key];
    if !a.symbols_loaded {
        // Keep the bars through the short reload after a reconnect.
        return app
            .chart
            .source
            .clone()
            .filter(|s| s.key == key && s.account == account);
    }
    if !a.symbols.contains(&app.chart.symbol) {
        // Brokers add suffixes: EURUSD can be EURUSD.a on this one.
        let wanted = &app.chart.symbol;
        let close = fleet_core::symbols::resolve_symbol(wanted, &a.symbols);
        app.chart.symbol = close.or_else(|| a.symbols.first().cloned())?;
    }
    Some(Source {
        key,
        account,
        symbol: app.chart.symbol.clone(),
        timeframe: app.chart.timeframe,
    })
}

fn toolbar(ui: &mut egui::Ui, app: &mut FleetApp) {
    ui.horizontal_wrapped(|ui| {
        let current = app.chart.key.clone();
        let label = current.as_ref().map_or("-".into(), |k| app.state.label(k));
        egui::ComboBox::from_id_salt("chart-account")
            .selected_text(label)
            .show_ui(ui, |ui| {
                for (k, a) in &app.state.accounts {
                    ui.selectable_value(&mut app.chart.key, Some(k.clone()), &a.terminal.label);
                }
            })
            .response
            .on_hover_text("Prices come from this account. Orders go to the selected accounts.");
        egui::ComboBox::from_id_salt("chart-symbol")
            .selected_text(RichText::new(&app.chart.symbol).strong())
            .show_ui(ui, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut app.chart.symbol_filter).hint_text("search"),
                );
                let needle = app.chart.symbol_filter.trim().to_uppercase();
                let symbols = current.as_ref().and_then(|k| app.state.accounts.get(k));
                for s in symbols.iter().flat_map(|a| &a.symbols) {
                    if s.to_uppercase().contains(&needle) {
                        ui.selectable_value(&mut app.chart.symbol, s.clone(), s);
                    }
                }
            });
        for tf in Timeframe::ALL {
            ui.selectable_value(&mut app.chart.timeframe, tf, format!("{tf:?}"));
        }
        if ui.button("Latest").clicked() {
            app.chart.scroll = -6.0;
        }
    });
}

fn order_bar(ui: &mut egui::Ui, app: &mut FleetApp) {
    let targets = app.state.selected_keys();
    let mut side = None;
    ui.horizontal_wrapped(|ui| {
        let ready = !targets.is_empty()
            && app.chart.source.is_some()
            && !app.busy()
            && app.confirm.is_none();
        let (bid, ask) = match quote(app) {
            Some((b, a, digits)) => (format!("{b:.digits$}"), format!("{a:.digits$}")),
            None => ("-".into(), "-".into()),
        };
        for (s, name, price, color) in
            [(Side::Sell, "SELL", bid, DOWN), (Side::Buy, "BUY", ask, UP)]
        {
            let text = RichText::new(format!("{name}  {price}"))
                .strong()
                .color(Color32::WHITE);
            if ui
                .add_enabled(ready, egui::Button::new(text).fill(color))
                .clicked()
            {
                side = Some(s);
            }
        }
        let f = &mut app.chart.quick;
        for (name, value, hint) in [
            ("Lots", &mut f.lots, ""),
            ("SL", &mut f.sl, "none"),
            ("TP", &mut f.tp, "none"),
        ] {
            ui.label(name);
            ui.add(
                egui::TextEdit::singleline(value)
                    .hint_text(hint)
                    .desired_width(64.0),
            );
        }
        ui.label(if targets.is_empty() {
            "Select accounts in the list below to trade.".to_string()
        } else {
            format!(
                "to {} selected account(s), asks before sending",
                targets.len()
            )
        });
    });
    if let Some(side) = side {
        order(app, side, None);
    }
}

/// Opens the confirm dialog for an order on the selected accounts: at the market, or a
/// pending one at a price.
pub fn order(app: &mut FleetApp, side: Side, pending: Option<(EntryChoice, f64)>) {
    let targets = app.state.selected_keys();
    let Some(source) = &app.chart.source else {
        return;
    };
    let mut form = app.chart.quick.clone();
    form.symbol = source.symbol.clone();
    form.side = side;
    if let Some((entry, price)) = pending {
        form.entry = entry;
        form.price = price.to_string();
    }
    match form.to_intent(app.cfg.magic, app.cfg.deviation_points) {
        Ok(intent) => {
            let at = pending.map_or(String::new(), |(e, p)| format!(" {e:?} {p}"));
            let title = format!(
                "{side:?}{at} {} on {} account(s)",
                intent.symbol,
                targets.len()
            );
            app.open_confirm(title, ConfirmSource::Order(intent, targets));
        }
        Err(e) => app.state.push_log(None, format!("chart order: {e}"), true),
    }
}

/// Bid, ask and digits of the shown symbol, only while the quote is fresh.
pub(super) fn quote(app: &FleetApp) -> Option<(f64, f64, usize)> {
    let s = app.chart.source.as_ref()?;
    let a = app.state.accounts.get(&s.key)?;
    let (t, at) = a.ticks.get(&s.symbol)?;
    let digits = a.specs.get(&s.symbol)?.digits as usize;
    (at.elapsed() < Duration::from_secs(3)).then_some((t.bid, t.ask, digits))
}

fn view(app: &FleetApp, plot: Rect) -> Option<View> {
    let c = &app.chart;
    let range = visible(c.bars.len(), c.scroll, c.bar_width, plot.width());
    let (low, high) = price_range(&c.bars[range])?;
    Some(View {
        plot,
        low,
        high,
        count: c.bars.len(),
        scroll: c.scroll,
        bar_width: c.bar_width,
    })
}

fn interact(ui: &egui::Ui, app: &mut FleetApp, r: &egui::Response, plot: Rect) {
    let mut held = false;
    if let Some(v) = view(app, plot) {
        held = chart_tools::drag_line(ui, app, r, &v);
        chart_tools::menu(app, r, &v);
    }
    let c = &mut app.chart;
    if !held && r.dragged_by(egui::PointerButton::Primary) {
        c.scroll_by(r.drag_delta().x / c.bar_width, plot.width() / c.bar_width);
    }
    if r.hovered() {
        let wheel = ui.input(|i| i.smooth_scroll_delta.y);
        if wheel != 0.0 {
            // Zooms around the right edge, so the newest bars stay where they are.
            c.bar_width = (c.bar_width * (wheel * 0.003).exp()).clamp(1.5, 40.0);
            c.scroll_by(0.0, plot.width() / c.bar_width);
        }
    }
}

fn request(app: &mut FleetApp, plot: Rect, now: Instant) {
    let c = &mut app.chart;
    let visible = plot.width() / c.bar_width;
    let want_older = !c.bars.is_empty() && c.scroll + visible + 50.0 > c.bars.len() as f32;
    if let Some(cmd) = c.next_request(want_older, now) {
        app.backend.send(cmd);
    }
    let due = c.quote_at.is_none_or(|t| now - t >= QUOTE_EVERY);
    if let Some(s) = c.source.as_ref().filter(|_| due) {
        c.quote_at = Some(now);
        app.backend
            .send(fleet_core::backend::FleetCommand::LoadMarketData {
                key: s.key.clone(),
                symbol: s.symbol.clone(),
            });
    }
}

/// Maps bars and prices to the screen.
pub(super) struct View {
    pub plot: Rect,
    low: f64,
    high: f64,
    count: usize,
    scroll: f32,
    bar_width: f32,
}

impl View {
    fn x(&self, index: usize) -> f32 {
        let from_newest = (self.count - 1 - index) as f32;
        self.plot.right() - (from_newest - self.scroll + 0.5) * self.bar_width
    }
    fn index_at(&self, x: f32) -> Option<usize> {
        let from_newest = ((self.plot.right() - x) / self.bar_width - 0.5 + self.scroll).round();
        let i = self.count as f32 - 1.0 - from_newest;
        (i >= 0.0 && i < self.count as f32).then_some(i as usize)
    }
    pub fn y(&self, price: f64) -> f32 {
        let share = (price - self.low) / (self.high - self.low);
        self.plot.bottom() - share as f32 * self.plot.height()
    }
    pub fn price(&self, y: f32) -> f64 {
        let share = f64::from((self.plot.bottom() - y) / self.plot.height());
        self.low + share * (self.high - self.low)
    }
}

/// Indices of the bars on screen.
fn visible(count: usize, scroll: f32, bar_width: f32, width: f32) -> std::ops::Range<usize> {
    let end = (count as f32 - scroll.floor()).clamp(0.0, count as f32) as usize;
    let shown = (width / bar_width).ceil() as usize + 2;
    let hidden = (count as f32 - scroll - shown as f32).max(0.0) as usize;
    hidden.min(end)..end
}

fn price_range(bars: &[Bar]) -> Option<(f64, f64)> {
    let low = bars.iter().map(|b| b.low).fold(f64::INFINITY, f64::min);
    let high = bars
        .iter()
        .map(|b| b.high)
        .fold(f64::NEG_INFINITY, f64::max);
    if !(low.is_finite() && high.is_finite()) {
        return None;
    }
    let pad = ((high - low) * 0.08).max(high.abs() * 1e-5).max(1e-9);
    Some((low - pad, high + pad))
}

/// A round price step (1, 2 or 5 times a power of ten) near `raw`.
fn nice_step(raw: f64) -> f64 {
    let base = 10f64.powf(raw.log10().floor());
    let factor = [1.0, 2.0, 5.0].into_iter().find(|f| f * base >= raw);
    factor.unwrap_or(10.0) * base
}

fn time_text(time: i64, tf: Timeframe) -> String {
    let format = if tf == Timeframe::D1 {
        "%d %b %Y"
    } else {
        "%d %b %H:%M"
    };
    chrono::DateTime::from_timestamp(time, 0)
        .map(|t| t.format(format).to_string())
        .unwrap_or_default()
}

fn draw(ui: &egui::Ui, app: &FleetApp, rect: Rect, plot: Rect, pointer: Option<Pos2>) {
    let c = &app.chart;
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    let (text, grid) = (visuals.text_color(), visuals.faint_bg_color);
    let font = FontId::monospace(11.0);
    painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);
    let message = |m: &str| {
        painter.text(
            plot.center(),
            Align2::CENTER_CENTER,
            m,
            FontId::proportional(15.0),
            text,
        );
    };
    let Some(source) = &c.source else {
        return message("Waiting for an account to connect…");
    };
    let range = visible(c.bars.len(), c.scroll, c.bar_width, plot.width());
    let Some(v) = view(app, plot) else {
        return message(c.error.as_deref().unwrap_or("Loading prices…"));
    };
    let (low, high) = (v.low, v.high);
    let account = &app.state.accounts[&source.key];
    let digits = account
        .specs
        .get(&source.symbol)
        .map_or(5, |s| s.digits as usize);

    let step = nice_step((high - low) / f64::from((plot.height() / 50.0).max(2.0)));
    let mut price = (low / step).ceil() * step;
    while price < high {
        let y = v.y(price);
        painter.hline(plot.x_range(), y, Stroke::new(1.0_f32, grid));
        let at = pos2(plot.right() + 5.0, y);
        painter.text(
            at,
            Align2::LEFT_CENTER,
            format!("{price:.digits$}"),
            font.clone(),
            text,
        );
        price += step;
    }
    let every = ((110.0 / c.bar_width).ceil() as usize).max(1);
    for i in range
        .clone()
        .filter(|i| (c.bars.len() - 1 - i) % every == 0)
    {
        let x = v.x(i);
        painter.vline(x, plot.y_range(), Stroke::new(1.0_f32, grid));
        let at = pos2(x, plot.bottom() + 3.0);
        let label = time_text(c.bars[i].time, source.timeframe);
        painter.text(at, Align2::CENTER_TOP, label, font.clone(), text);
    }

    let bars = painter.with_clip_rect(plot);
    let half = (c.bar_width * 0.35).max(0.5);
    for i in range {
        let b = &c.bars[i];
        let color = if b.close >= b.open { UP } else { DOWN };
        let x = v.x(i);
        bars.vline(x, v.y(b.high)..=v.y(b.low), Stroke::new(1.0_f32, color));
        if c.bar_width >= 3.0 {
            let (top, bottom) = (v.y(b.open.max(b.close)), v.y(b.open.min(b.close)));
            let body =
                Rect::from_min_max(pos2(x - half, top), pos2(x + half, bottom.max(top + 1.0)));
            bars.rect_filled(body, 0.0, color);
        }
    }

    let level = |price: f64, color: Color32, label: String| {
        if price <= low || price >= high {
            return;
        }
        let y = v.y(price);
        let ends = [pos2(plot.left(), y), pos2(plot.right(), y)];
        bars.extend(egui::Shape::dashed_line(
            &ends,
            Stroke::new(1.0_f32, color),
            6.0,
            4.0,
        ));
        if !label.is_empty() {
            let at = pos2(plot.left() + 6.0, y - 1.0);
            bars.text(at, Align2::LEFT_BOTTOM, label, font.clone(), color);
        }
    };
    let tag = |y: f32, label: String, color: Color32| {
        let r = Rect::from_min_size(pos2(plot.right(), y - 8.0), vec2(AXIS_W, 16.0));
        painter.rect_filled(r, 2.0, color);
        let at = pos2(plot.right() + 5.0, y);
        painter.text(at, Align2::LEFT_CENTER, label, font.clone(), Color32::WHITE);
    };
    if let Some(s) = &account.snapshot {
        for p in s.positions.iter().filter(|p| p.symbol == source.symbol) {
            let label = format!("{:?} {}  {:+.2}", p.side, p.volume, p.profit);
            level(p.price_open, ENTRY, label);
        }
        for o in s.orders.iter().filter(|o| o.symbol == source.symbol) {
            level(o.price, ORDER, format!("{:?} {}", o.kind, o.volume));
        }
        for l in lines(s, &source.symbol) {
            match l.handle {
                Handle::PositionSl | Handle::OrderSl => level(l.price, DOWN, "SL".into()),
                Handle::PositionTp | Handle::OrderTp => level(l.price, UP, "TP".into()),
                Handle::Entry | Handle::Order => {}
            }
        }
    }
    for (name, value) in [("next SL", &c.quick.sl), ("next TP", &c.quick.tp)] {
        if let Ok(price) = value.trim().replace(',', ".").parse::<f64>() {
            level(price, Color32::GRAY, name.into());
        }
    }
    if let Some((line, price)) = &c.drag {
        let what = match line.handle {
            Handle::Entry => "set SL / TP",
            Handle::PositionSl | Handle::OrderSl => "move SL",
            Handle::PositionTp | Handle::OrderTp => "move TP",
            Handle::Order => "move order",
        };
        level(*price, Color32::WHITE, format!("{what}: {price:.digits$}"));
        tag(v.y(*price), format!("{price:.digits$}"), ENTRY);
    }
    if let Some((bid, _, _)) = quote(app).filter(|q| q.0 > low && q.0 < high) {
        level(bid, Color32::GRAY, String::new());
        tag(v.y(bid), format!("{bid:.digits$}"), Color32::from_gray(90));
    }

    let mut shown = c.bars.len() - 1;
    if let Some(p) = pointer.filter(|p| plot.contains(*p)) {
        let line = Stroke::new(1.0_f32, Color32::from_gray(120));
        bars.hline(plot.x_range(), p.y, line);
        tag(
            p.y,
            format!("{:.digits$}", v.price(p.y)),
            Color32::from_gray(60),
        );
        if let Some(i) = v.index_at(p.x) {
            shown = i;
            bars.vline(v.x(i), plot.y_range(), line);
        }
    }
    let b = &c.bars[shown];
    let head = format!(
        "{} {:?}  {}  O {:.digits$}  H {:.digits$}  L {:.digits$}  C {:.digits$}  Vol {}",
        source.symbol,
        source.timeframe,
        time_text(b.time, source.timeframe),
        b.open,
        b.high,
        b.low,
        b.close,
        b.volume
    );
    painter.text(
        plot.min + vec2(6.0, 4.0),
        Align2::LEFT_TOP,
        head,
        font.clone(),
        text,
    );
    if let Some(n) = &c.note {
        let at = plot.min + vec2(6.0, 36.0);
        painter.text(at, Align2::LEFT_TOP, n, font.clone(), ORDER);
    }
    if let Some(e) = &c.error {
        let at = plot.min + vec2(6.0, 20.0);
        painter.text(
            at,
            Align2::LEFT_TOP,
            format!("not updating: {e}"),
            font,
            DOWN,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_round() {
        assert!((nice_step(0.00031) - 0.0005).abs() < 1e-12);
        assert!((nice_step(13.0) - 20.0).abs() < 1e-9);
        assert!((nice_step(7.0) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn screen_and_data_round_trip() {
        let v = View {
            plot: Rect::from_min_size(pos2(10.0, 20.0), vec2(800.0, 400.0)),
            low: 1.0,
            high: 2.0,
            count: 300,
            scroll: 12.5,
            bar_width: 8.0,
        };
        for i in [200, 250, 280] {
            assert_eq!(v.index_at(v.x(i)), Some(i));
        }
        assert!((v.price(v.y(1.25)) - 1.25).abs() < 1e-5);
        assert_eq!(v.index_at(-10_000.0), None);
    }

    #[test]
    fn visible_range_covers_the_screen() {
        assert_eq!(visible(300, 0.0, 10.0, 500.0), 248..300);
        assert_eq!(visible(300, 100.0, 10.0, 500.0), 148..200);
        assert_eq!(visible(10, -6.0, 10.0, 500.0), 0..10);
        assert_eq!(visible(0, 0.0, 10.0, 500.0), 0..0);
    }
}
