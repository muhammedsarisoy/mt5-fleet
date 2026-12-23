//! Terminals window: list, add, remove, reconnect.

use eframe::egui;
use fleet_core::backend::FleetCommand;
use fleet_core::model::TerminalRef;

use crate::app::{state_color, FleetApp, Mode};

#[derive(Default)]
pub struct AddForm {
    pub path: String,
    pub label: String,
    pub portable: bool,
    pub error: Option<String>,
    /// Installed terminals found on this PC, after a scan.
    pub found: Option<Vec<TerminalRef>>,
}

impl AddForm {
    /// Looks for installed terminals. Nothing is started or connected.
    pub fn scan(&mut self) {
        self.found = Some(fleet_bridge::discovery::discover_terminals());
    }
}

/// Validates the add form; returns the terminal to add or a user-facing error.
pub fn validate(form: &AddForm) -> Result<TerminalRef, String> {
    let path = form.path.trim().trim_matches('"');
    if path.is_empty() {
        return Err("enter the full path to terminal64.exe".into());
    }
    if !path.to_ascii_lowercase().ends_with("terminal64.exe") {
        return Err("path must point to terminal64.exe".into());
    }
    let label = if form.label.trim().is_empty() {
        std::path::Path::new(path)
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "MT5".into())
    } else {
        form.label.trim().to_string()
    };
    Ok(TerminalRef::new(path, label, form.portable))
}

pub fn show(ctx: &egui::Context, app: &mut FleetApp) {
    let mut open = app.show_terminals;
    let mut remove: Option<String> = None;
    let mut reconnect: Option<String> = None;
    let mut add: Option<TerminalRef> = None;
    let mut show_mt5: Option<String> = None;
    let mut hide = app.cfg.ui.hide_mt5;
    egui::Window::new("Terminals")
        .open(&mut open)
        .default_width(620.0)
        .show(ctx, |ui| {
            if app.mode == Mode::Mock {
                ui.label("Mock mode: terminals here are simulated and nothing is saved.");
                ui.separator();
            }
            egui::Grid::new("terms")
                .striped(true)
                .num_columns(4)
                .show(ui, |ui| {
                    for a in app.state.accounts.values() {
                        ui.label(&a.terminal.label);
                        ui.label(&a.terminal.exe_path)
                            .on_hover_text(if a.terminal.portable { "portable" } else { "" });
                        ui.colored_label(
                            state_color(a.status.state),
                            format!("{:?}", a.status.state),
                        )
                        .on_hover_text(&a.status.detail);
                        ui.horizontal(|ui| {
                            if ui.small_button("Show MT5").clicked() {
                                show_mt5 = Some(a.terminal.key.clone());
                            }
                            if ui.small_button("Reconnect").clicked() {
                                reconnect = Some(a.terminal.key.clone());
                            }
                            if ui.small_button("Remove").clicked() {
                                remove = Some(a.terminal.key.clone());
                            }
                        });
                        ui.end_row();
                    }
                });
            ui.checkbox(&mut hide, "Hide MT5 windows while connected")
                .on_hover_text(
                "MT5 keeps running in the background. The windows come back when mt5-fleet closes.",
            );
            ui.separator();
            ui.strong("Add terminal");
            let f = &mut app.terminals_form;
            if ui.button("Find terminals on this PC").clicked() {
                f.scan();
            }
            if let Some(found) = &f.found {
                let new: Vec<_> = found
                    .iter()
                    .filter(|t| !app.state.accounts.contains_key(&t.key))
                    .collect();
                if new.is_empty() {
                    ui.label("No other terminals found.");
                } else {
                    ui.label(
                        "Adding a terminal connects to the account it is logged into. Check \
                         your prop firm's rules first.",
                    );
                }
                for t in new {
                    ui.horizontal(|ui| {
                        if ui.button("Add").clicked() {
                            add = Some(t.clone());
                        }
                        ui.label(&t.label);
                        ui.weak(&t.exe_path);
                        if t.portable {
                            ui.weak("portable");
                        }
                    });
                }
            }
            ui.add_space(6.0);
            ui.label("Or enter the path:");
            ui.horizontal(|ui| {
                ui.label("terminal64.exe");
                ui.add(
                    egui::TextEdit::singleline(&mut f.path)
                        .hint_text(r"C:\MT5\Account2\terminal64.exe")
                        .desired_width(380.0),
                );
            });
            ui.horizontal(|ui| {
                ui.label("Label");
                ui.add(
                    egui::TextEdit::singleline(&mut f.label)
                        .hint_text("e.g. Prop 100k #2")
                        .desired_width(200.0),
                );
                ui.checkbox(&mut f.portable, "portable").on_hover_text(
                    "Launch with /portable. Use this for extra copies installed side by side.",
                );
            });
            if ui.button("Add this path").clicked() {
                match validate(f) {
                    Ok(t) => {
                        add = Some(t);
                        let found = f.found.take();
                        *f = AddForm {
                            found,
                            ..Default::default()
                        };
                    }
                    Err(e) => f.error = Some(e),
                }
            }
            if let Some(e) = &f.error {
                ui.colored_label(egui::Color32::from_rgb(230, 90, 80), e);
            }
        });
    app.show_terminals = open;
    if hide != app.cfg.ui.hide_mt5 {
        app.cfg.ui.hide_mt5 = hide;
        app.mt5_shown.clear();
        if !hide {
            app.restore_mt5_windows();
        }
        app.touch_config();
    }
    if let Some(k) = show_mt5 {
        app.show_mt5(&k);
    }
    if let Some(t) = add {
        app.add_terminal(t);
    }
    if let Some(k) = reconnect {
        app.backend.send(FleetCommand::Reconnect(k));
    }
    if let Some(k) = remove {
        app.remove_terminal(&k);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(path: &str, label: &str) -> AddForm {
        AddForm {
            path: path.into(),
            label: label.into(),
            ..Default::default()
        }
    }

    #[test]
    fn validates_paths_and_derives_label() {
        assert!(validate(&form("", "")).is_err());
        assert!(validate(&form(r"C:\MT5\terminal.exe", "")).is_err());
        let t = validate(&form(r#""C:\MT5\Prop A\terminal64.exe""#, "")).unwrap();
        assert_eq!(t.label, "Prop A");
        assert_eq!(t.exe_path, r"C:\MT5\Prop A\terminal64.exe");
        assert_eq!(
            validate(&form(r"C:\x\TERMINAL64.EXE", " Mine "))
                .unwrap()
                .label,
            "Mine"
        );
    }
}
