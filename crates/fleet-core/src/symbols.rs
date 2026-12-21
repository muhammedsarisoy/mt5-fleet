//! Maps a requested symbol to the broker-specific name on each account
//! (`EURUSD` -> `EURUSD.r`, `EURUSDm`, `EURUSD.pro`, ...).

/// Returns the account's symbol name for `requested`, or `None` if there is
/// no match or the match is ambiguous. Order of preference:
/// 1. exact, 2. case-insensitive, 3. unique shortest name that starts with
///    the requested name followed by a short broker suffix (<= 5 chars).
pub fn resolve_symbol(requested: &str, available: &[String]) -> Option<String> {
    let req = requested.trim();
    if req.is_empty() {
        return None;
    }
    if let Some(s) = available.iter().find(|s| s.as_str() == req) {
        return Some(s.clone());
    }
    let req_up = req.to_uppercase();
    if let Some(s) = available.iter().find(|s| s.to_uppercase() == req_up) {
        return Some(s.clone());
    }
    // Strip the requester's own suffix too, so "EURUSD.r" can find "EURUSDm".
    let core = core_name(&req_up);
    let mut candidates: Vec<&String> = available
        .iter()
        .filter(|s| {
            s.is_ascii()
                && s.len() >= core.len()
                && s.len() - core.len() <= 5
                && s[..core.len()].eq_ignore_ascii_case(&core)
                && suffix_ok(&s[core.len()..])
        })
        .collect();
    candidates.sort_by_key(|s| s.len());
    match candidates.as_slice() {
        [] => None,
        [one] => Some((*one).clone()),
        [a, b, ..] if a.len() < b.len() => Some((*a).clone()),
        _ => None,
    }
}

/// Leading run of ASCII letters/digits, e.g. "EURUSD.R" -> "EURUSD", "US30CASH" stays.
fn core_name(up: &str) -> String {
    up.chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// A suffix (original case) must not continue the instrument name: "BTCUSD" must
/// not match "BTCUSDT". Broker suffixes either start with a separator (".r", "_i",
/// "-ecn", "#") or are short and lower-case ("m", "c", "pro").
fn suffix_ok(suffix: &str) -> bool {
    match suffix.chars().next() {
        None => true,
        Some(c) if !c.is_ascii_alphanumeric() => true,
        Some(c) if c.is_ascii_lowercase() => {
            suffix.len() <= 3 && suffix.chars().all(|c| c.is_ascii_lowercase())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn exact_and_case_insensitive() {
        assert_eq!(
            resolve_symbol("EURUSD", &v(&["EURUSD", "EURUSD.r"])).as_deref(),
            Some("EURUSD")
        );
        assert_eq!(
            resolve_symbol("eurusd", &v(&["GBPUSD", "EURUSD"])).as_deref(),
            Some("EURUSD")
        );
    }

    #[test]
    fn broker_suffixes() {
        assert_eq!(
            resolve_symbol("EURUSD", &v(&["EURUSD.r", "GBPUSD.r"])).as_deref(),
            Some("EURUSD.r")
        );
        assert_eq!(
            resolve_symbol("EURUSD", &v(&["EURUSDm"])).as_deref(),
            Some("EURUSDm")
        );
        assert_eq!(
            resolve_symbol("EURUSD.r", &v(&["EURUSD.pro"])).as_deref(),
            Some("EURUSD.pro")
        );
        assert_eq!(
            resolve_symbol("XAUUSD", &v(&["XAUUSD_i", "XAUUSD_i.mini"])).as_deref(),
            Some("XAUUSD_i")
        );
    }

    #[test]
    fn rejects_different_instruments_and_ambiguity() {
        assert_eq!(resolve_symbol("BTCUSD", &v(&["BTCUSDT"])), None);
        assert_eq!(
            resolve_symbol("EURUSD", &v(&["EURUSD.a", "EURUSD.b"])),
            None
        );
        assert_eq!(resolve_symbol("", &v(&["EURUSD"])), None);
    }
}
