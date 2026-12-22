//! Plain-language meaning of common MT5 trade return codes.

pub fn retcode_text(code: u32) -> &'static str {
    match code {
        10004 => "requote",
        10006 => "rejected by server",
        10007 => "cancelled by trader",
        10008 => "order placed",
        10009 => "done",
        10010 => "partially done",
        10011 => "processing error",
        10012 => "cancelled by timeout",
        10013 => "invalid request",
        10014 => "invalid volume",
        10015 => "invalid price",
        10016 => "invalid stops (SL/TP too close or wrong side)",
        10017 => "trading disabled for this account",
        10018 => "market closed",
        10019 => "not enough money",
        10020 => "prices changed",
        10021 => "no quotes",
        10022 => "invalid expiration",
        10023 => "order state changed",
        10024 => "too many requests",
        10026 => "autotrading disabled by server",
        10027 => "Algo Trading disabled in terminal",
        10028 => "request locked for processing",
        10029 => "order or position frozen",
        10030 => "unsupported filling mode",
        10031 => "no connection to trade server",
        10033 => "pending order limit reached",
        10034 => "volume limit for symbol reached",
        10036 => "position already closed",
        10038 => "close volume exceeds position",
        10040 => "position limit reached",
        10044 => "only closing allowed",
        10045 => "FIFO rule: close older position first",
        10046 => "hedging prohibited",
        _ => "see MT5 trade server return codes",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_unknown_codes() {
        assert_eq!(retcode_text(10009), "done");
        assert_eq!(retcode_text(10027), "Algo Trading disabled in terminal");
        assert!(retcode_text(12345).contains("see MT5"));
    }
}
