//! Persistent app configuration (`%APPDATA%\mt5-fleet\config.json`).
//!
//! Writes are atomic (temp file + rename). A corrupt file is never overwritten:
//! it is renamed to `config.json.corrupt-<unix time>.bak` and defaults are used.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use fleet_core::model::{AccountKey, TerminalRef, Timeframe};
use fleet_core::risk::RiskRules;

use crate::risk_loop::{AccountId, RiskStateEntry};
use serde::{Deserialize, Serialize};

pub const CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub version: u32,
    pub terminals: Vec<TerminalRef>,
    pub risk: BTreeMap<AccountKey, RiskRules>,
    /// Which account each terminal's rules were saved for.
    pub risk_owner: BTreeMap<AccountKey, AccountId>,
    /// Risk state per account on a terminal (`AccountId::state_key`).
    pub risk_state: BTreeMap<String, RiskStateEntry>,
    /// Magic number put on orders sent by mt5-fleet.
    pub magic: u64,
    /// Max slippage for market orders, in points.
    pub deviation_points: u32,
    pub ui: UiPrefs,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            terminals: Vec::new(),
            risk: BTreeMap::new(),
            risk_owner: BTreeMap::new(),
            risk_state: BTreeMap::new(),
            magic: 0,
            deviation_points: 20,
            ui: UiPrefs::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPrefs {
    pub dark: bool,
    pub show_log: bool,
    /// Hide the MT5 windows of connected terminals.
    pub hide_mt5: bool,
    /// Open charts, in screen order.
    pub charts: Vec<ChartPrefs>,
}

/// What a chart shows and where its orders go. Lots and stops are never saved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartPrefs {
    pub key: Option<AccountKey>,
    pub symbol: String,
    pub timeframe: Timeframe,
    pub only_this: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            dark: true,
            show_log: false,
            hide_mt5: true,
            charts: Vec::new(),
        }
    }
}

pub fn default_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("mt5-fleet").join("config.json"))
}

/// Loads the config. Returns defaults plus a warning when the file is missing
/// (no warning) or unreadable/corrupt (warning, file preserved as `.bak`).
pub fn load(path: &Path) -> (AppConfig, Option<String>) {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (AppConfig::default(), None),
        Err(e) => {
            return (
                AppConfig::default(),
                Some(format!("cannot read {}: {e}", path.display())),
            )
        }
    };
    match serde_json::from_str::<AppConfig>(&text) {
        Ok(cfg) => (cfg, None),
        Err(e) => {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let bak = path.with_extension(format!("json.corrupt-{stamp}.bak"));
            let moved = fs::rename(path, &bak).is_ok();
            let where_ = if moved {
                format!("saved as {}", bak.display())
            } else {
                "left in place".into()
            };
            (
                AppConfig::default(),
                Some(format!(
                    "config was corrupt ({e}); {where_}; using defaults"
                )),
            )
        }
    }
}

/// Atomic save: write `config.json.tmp`, then rename over the original.
pub fn save(path: &Path, cfg: &AppConfig) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(cfg).map_err(io::Error::other)?;
    fs::write(&tmp, json)?;
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet_core::risk::{BreachAction, Limit};

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mt5fleet-cfg-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn missing_file_gives_defaults_without_warning() {
        let (cfg, warn) = load(&dir("missing").join("config.json"));
        assert_eq!(cfg, AppConfig::default());
        assert!(warn.is_none());
    }

    #[test]
    fn round_trip() {
        let p = dir("rt").join("sub").join("config.json");
        let mut cfg = AppConfig::default();
        let t = TerminalRef::new(r"C:\MT5\A\terminal64.exe", "A", true);
        cfg.risk.insert(
            t.key.clone(),
            RiskRules {
                daily_loss: Some(Limit::Percent(5.0)),
                on_breach: BreachAction::BlockNewOrders,
                ..RiskRules::new(100_000.0)
            },
        );
        cfg.terminals.push(t);
        cfg.magic = 77;
        cfg.ui.charts.push(ChartPrefs {
            key: Some("k".into()),
            symbol: "EURUSD".into(),
            timeframe: Timeframe::H4,
            only_this: true,
        });
        save(&p, &cfg).unwrap();
        assert!(!p.with_extension("json.tmp").exists());
        assert_eq!(load(&p), (cfg, None));
    }

    #[test]
    fn corrupt_file_is_preserved_not_overwritten() {
        let d = dir("corrupt");
        let p = d.join("config.json");
        fs::write(&p, "{ not json").unwrap();
        let (cfg, warn) = load(&p);
        assert_eq!(cfg, AppConfig::default());
        assert!(warn.unwrap().contains("corrupt"));
        let baks: Vec<_> = fs::read_dir(&d)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".bak"))
            .collect();
        assert_eq!(baks.len(), 1);
        assert_eq!(fs::read_to_string(baks[0].path()).unwrap(), "{ not json");
    }

    #[test]
    fn unknown_and_missing_fields_tolerated() {
        let p = dir("partial").join("config.json");
        fs::write(&p, r#"{"magic": 5, "future_field": true}"#).unwrap();
        let (cfg, warn) = load(&p);
        assert!(warn.is_none());
        assert_eq!(cfg.magic, 5);
        assert_eq!(cfg.deviation_points, 20);
    }
}
