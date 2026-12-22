//! Pure formatting helpers for the screens.

use std::time::Duration;

use eframe::egui::Color32;
use fleet_core::risk::{RiskLevel, Usage};

pub const GREEN: Color32 = Color32::from_rgb(60, 180, 90);
pub const AMBER: Color32 = Color32::from_rgb(225, 160, 40);
pub const RED: Color32 = Color32::from_rgb(220, 60, 60);

/// `1234567.891` -> `1,234,567.89`; negative keeps the sign.
pub fn money(v: f64) -> String {
    if !v.is_finite() {
        return "-".into();
    }
    let neg = v < 0.0;
    let s = format!("{:.2}", v.abs());
    let (int, frac) = s.split_once('.').unwrap_or((&s, "00"));
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}{out}.{frac}", if neg { "-" } else { "" })
}

pub fn signed_money(v: f64) -> String {
    if v > 0.0 {
        format!("+{}", money(v))
    } else {
        money(v)
    }
}

pub fn pnl_color(v: f64) -> Color32 {
    if v > 0.0 {
        GREEN
    } else if v < 0.0 {
        RED
    } else {
        Color32::GRAY
    }
}

pub fn age(d: Option<Duration>) -> String {
    match d {
        None => "never".into(),
        Some(d) if d.as_secs() < 1 => "now".into(),
        Some(d) if d.as_secs() < 60 => format!("{}s", d.as_secs()),
        Some(d) if d.as_secs() < 3600 => format!("{}m", d.as_secs() / 60),
        Some(d) => format!("{}h", d.as_secs() / 3600),
    }
}

/// Bar colour for a risk usage, given the rule's warn ratio.
pub fn usage_color(u: &Usage, warn_ratio: f64) -> Color32 {
    let r = u.ratio();
    if r >= 1.0 {
        RED
    } else if r >= warn_ratio {
        AMBER
    } else {
        GREEN
    }
}

pub fn level_color(l: RiskLevel) -> Color32 {
    match l {
        RiskLevel::Ok => GREEN,
        RiskLevel::Warning => AMBER,
        RiskLevel::Breached => RED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_formatting() {
        assert_eq!(money(0.0), "0.00");
        assert_eq!(money(1234567.891), "1,234,567.89");
        assert_eq!(money(-999.5), "-999.50");
        assert_eq!(money(100000.0), "100,000.00");
        assert_eq!(money(f64::NAN), "-");
        assert_eq!(signed_money(12.0), "+12.00");
        assert_eq!(signed_money(-12.0), "-12.00");
    }

    #[test]
    fn ages() {
        assert_eq!(age(None), "never");
        assert_eq!(age(Some(Duration::from_millis(300))), "now");
        assert_eq!(age(Some(Duration::from_secs(42))), "42s");
        assert_eq!(age(Some(Duration::from_secs(125))), "2m");
        assert_eq!(age(Some(Duration::from_secs(7300))), "2h");
    }

    #[test]
    fn bar_colors() {
        let u = |used| Usage { used, limit: 100.0 };
        assert_eq!(usage_color(&u(10.0), 0.8), GREEN);
        assert_eq!(usage_color(&u(85.0), 0.8), AMBER);
        assert_eq!(usage_color(&u(100.0), 0.8), RED);
    }
}
