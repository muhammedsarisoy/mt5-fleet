//! Lot sizing per account.
//!
//! Safety rule: normalization always rounds **down** to the volume step and
//! never bumps a too-small size up to `volume_min` (that would silently add risk).

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::SymbolSpec;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum LotMode {
    /// Same lot size on every account.
    Fixed { lots: f64 },
    /// `base_lots * equity / reference_equity` (e.g. 1.0 lot per 100k).
    EquityProportional {
        base_lots: f64,
        reference_equity: f64,
    },
    /// Risk `percent` of equity between entry and SL. Requires an SL.
    RiskPercent { percent: f64 },
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum SizingError {
    #[error("risk-based sizing needs a stop loss")]
    MissingStopLoss,
    #[error("stop loss equals entry price")]
    ZeroStopDistance,
    #[error("invalid input: {0}")]
    Invalid(&'static str),
    #[error("computed size {raw:.4} is below the symbol minimum {min}")]
    BelowMinimum { raw: f64, min: f64 },
}

/// Money lost by `lots` if price moves from `entry` to `stop`.
pub fn loss_at_stop(spec: &SymbolSpec, entry: f64, stop: f64, lots: f64) -> f64 {
    if spec.tick_size <= 0.0 {
        return 0.0;
    }
    (entry - stop).abs() / spec.tick_size * spec.tick_value * lots
}

/// Unrounded size for one account.
pub fn raw_lots(
    mode: LotMode,
    equity: f64,
    spec: &SymbolSpec,
    entry: f64,
    stop: Option<f64>,
) -> Result<f64, SizingError> {
    match mode {
        LotMode::Fixed { lots } => {
            if !positive(lots) {
                return Err(SizingError::Invalid("lots must be > 0"));
            }
            Ok(lots)
        }
        LotMode::EquityProportional {
            base_lots,
            reference_equity,
        } => {
            if !positive(base_lots) || !positive(reference_equity) || !positive(equity) {
                return Err(SizingError::Invalid(
                    "base lots, reference equity and equity must be > 0",
                ));
            }
            Ok(base_lots * equity / reference_equity)
        }
        LotMode::RiskPercent { percent } => {
            if !positive(percent) || !positive(equity) {
                return Err(SizingError::Invalid("percent and equity must be > 0"));
            }
            if spec.tick_size <= 0.0 || spec.tick_value <= 0.0 {
                return Err(SizingError::Invalid("symbol tick size/value unknown"));
            }
            let stop = stop.ok_or(SizingError::MissingStopLoss)?;
            let per_lot = loss_at_stop(spec, entry, stop, 1.0);
            if per_lot <= 0.0 {
                return Err(SizingError::ZeroStopDistance);
            }
            Ok(equity * percent / 100.0 / per_lot)
        }
    }
}

/// Floors to `volume_step`, clamps to `volume_max`, rejects below `volume_min`.
pub fn normalize_lots(raw: f64, spec: &SymbolSpec) -> Result<f64, SizingError> {
    if !positive(raw) {
        return Err(SizingError::Invalid("size must be a positive number"));
    }
    let step = if spec.volume_step > 0.0 {
        spec.volume_step
    } else {
        0.01
    };
    // Epsilon guards against 0.3/0.1 = 2.9999999.
    let steps = (raw / step + 1e-9).floor();
    let decimals = step_decimals(step);
    let mut lots = round_to(steps * step, decimals);
    if spec.volume_max > 0.0 && lots > spec.volume_max {
        lots = round_to((spec.volume_max / step + 1e-9).floor() * step, decimals);
    }
    if lots + 1e-12 < spec.volume_min || lots <= 0.0 {
        return Err(SizingError::BelowMinimum {
            raw,
            min: spec.volume_min,
        });
    }
    Ok(lots)
}

/// True for finite numbers > 0 (rejects NaN, which plain `!(x > 0.0)` relies on).
fn positive(x: f64) -> bool {
    x.is_finite() && x > 0.0
}

fn step_decimals(step: f64) -> i32 {
    let mut d = 0;
    let mut s = step;
    while d < 8 && (s - s.round()).abs() > 1e-9 {
        s *= 10.0;
        d += 1;
    }
    d
}

fn round_to(v: f64, decimals: i32) -> f64 {
    let f = 10f64.powi(decimals);
    (v * f).round() / f
}

#[cfg(test)]
pub(crate) fn test_spec() -> SymbolSpec {
    SymbolSpec {
        name: "EURUSD".into(),
        digits: 5,
        point: 0.00001,
        volume_min: 0.01,
        volume_max: 50.0,
        volume_step: 0.01,
        tick_value: 1.0,
        tick_size: 0.00001,
        contract_size: 100_000.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_percent_eurusd() {
        // 1% of 100k = 1000 USD; 50 pip stop = 500 points * $1/point/lot = $500/lot -> 2.0 lots
        let lots = raw_lots(
            LotMode::RiskPercent { percent: 1.0 },
            100_000.0,
            &test_spec(),
            1.10000,
            Some(1.09500),
        )
        .unwrap();
        assert!((lots - 2.0).abs() < 1e-9);
        assert_eq!(normalize_lots(lots, &test_spec()).unwrap(), 2.0);
    }

    #[test]
    fn risk_percent_requires_sl() {
        assert_eq!(
            raw_lots(
                LotMode::RiskPercent { percent: 1.0 },
                1e5,
                &test_spec(),
                1.1,
                None
            ),
            Err(SizingError::MissingStopLoss)
        );
        assert_eq!(
            raw_lots(
                LotMode::RiskPercent { percent: 1.0 },
                1e5,
                &test_spec(),
                1.1,
                Some(1.1)
            ),
            Err(SizingError::ZeroStopDistance)
        );
    }

    #[test]
    fn equity_proportional() {
        let l = raw_lots(
            LotMode::EquityProportional {
                base_lots: 1.0,
                reference_equity: 100_000.0,
            },
            50_000.0,
            &test_spec(),
            1.1,
            None,
        )
        .unwrap();
        assert!((l - 0.5).abs() < 1e-12);
    }

    #[test]
    fn normalize_floors_never_rounds_up() {
        let s = test_spec();
        assert_eq!(normalize_lots(0.019, &s).unwrap(), 0.01);
        assert_eq!(normalize_lots(0.3, &s).unwrap(), 0.3);
        assert_eq!(normalize_lots(1.239999, &s).unwrap(), 1.23);
        assert_eq!(normalize_lots(80.0, &s).unwrap(), 50.0);
        assert!(matches!(
            normalize_lots(0.004, &s),
            Err(SizingError::BelowMinimum { .. })
        ));
    }

    #[test]
    fn normalize_handles_coarse_steps() {
        let mut s = test_spec();
        s.volume_step = 0.1;
        s.volume_min = 0.1;
        assert_eq!(normalize_lots(0.35, &s).unwrap(), 0.3);
        s.volume_step = 1.0;
        s.volume_min = 1.0;
        assert_eq!(normalize_lots(2.7, &s).unwrap(), 2.0);
    }
}
