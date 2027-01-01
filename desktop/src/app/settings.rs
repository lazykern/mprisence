//! The Settings page.

use egui::Ui;
use mprisence::web_bridge::BridgeState;

use super::card::Part;
use super::rows::{label_width, Rows};
use crate::catalog::{Home, Kind, SETTINGS};
use crate::controls;
use crate::model::{AppSnapshot, UiAction};
use crate::store::key;
use crate::theme::{self, SPACE_12, SPACE_4, SPACE_8};

const WIDTH: f32 = 640.0;

fn section(ui: &mut Ui, rows: &Rows, title: &str, first: bool) {
    if !first {
        ui.add_space(SPACE_12 + SPACE_8);
    }
    theme::heading(ui, title, &rows.p);
    ui.add_space(SPACE_4);
}

/// Words on the left, buttons on the right.
fn labelled(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal_top(|ui| {
        let width = label_width(ui);
        ui.allocate_ui_with_layout(
            egui::Vec2::new(width, 28.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_width(width);
                ui.label(label);
            },
        );
        ui.vertical(|ui| ui.horizontal_wrapped(add));
    });
    ui.add_space(SPACE_4);
}

fn row(ui: &mut Ui, rows: &mut Rows, dotted: &str) {
    if let Some(setting) = SETTINGS.iter().find(|s| s.key == dotted) {
        rows.row(ui, setting, &key(dotted), setting.label);
    }
}

/// Where a button of this page goes.
pub enum Leads {
    /// A panel of the preview card.
    Card(Part),
    Every {
        website: bool,
    },
}

struct BrowserPresentation {
    text: String,
    error: bool,
    again: bool,
}

fn browser_presentation(snapshot: &AppSnapshot) -> BrowserPresentation {
    if let Some(reason) = &snapshot.bridge_setup_error {
        return BrowserPresentation {
            text: format!("Could not set up the browser connection: {reason}"),
            error: true,
            again: true,
        };
    }
    let status = snapshot.bridge.as_ref();
    if let Some(reason) = status.and_then(|status| status.error.as_ref()) {
        return BrowserPresentation {
            text: format!("Could not read the browser connection: {reason}"),
            error: true,
            again: true,
        };
    }
    let browsers = status.map_or(&[][..], |status| status.browsers.as_slice());
    if browsers
        .iter()
        .any(|browser| browser.state == BridgeState::Stale)
    {
        return BrowserPresentation {
            text: "The browser connection points to a missing file. Set it up again.".into(),
            error: true,
            again: true,
        };
    }
    if let Some(browser) = browsers
        .iter()
        .find(|browser| browser.state == BridgeState::Unreadable)
    {
        return BrowserPresentation {
            text: format!(
                "Could not read the browser connection for {}. Set it up again.",
                browser.browser
            ),
            error: true,
            again: true,
        };
    }
    if browsers
        .iter()
        .any(|browser| browser.state == BridgeState::Ready)
    {
        return BrowserPresentation {
            text: "Set up for Firefox, Chromium and Chrome. Restart your browser, then add the extension if you do not have it."
                .into(),
            error: false,
            again: true,
        };
    }
    BrowserPresentation {
        text: "Helps when a website is missing or shows the wrong title.".into(),
        error: false,
        again: false,
    }
}

pub fn show(ui: &mut Ui, rows: &mut Rows) -> Option<Leads> {
    let mut leads = None;
    ui.set_max_width(ui.available_width().min(WIDTH));
    ui.spacing_mut().item_spacing = egui::Vec2::new(SPACE_8, SPACE_4);
    let p = rows.p;

    section(ui, rows, "General", true);
    row(ui, rows, "app.login");
    row(ui, rows, "app.tray");
    let app_menu = rows.snapshot.app_menu.clone();
    if let Some(app_menu) = app_menu {
        labelled(ui, "App menu", |ui| {
            ui.vertical(|ui| {
                if app_menu.foreign && app_menu.error.is_none() {
                    controls::hint(ui, "Your app menu already has another mprisence entry.", &p);
                    return;
                }
                let label = if app_menu.installed {
                    "Remove from app menu"
                } else {
                    "Add mprisence"
                };
                if controls::button(ui, label, label, true, &p) {
                    rows.actions.push(UiAction::SetAppMenu(!app_menu.installed));
                }
                if let Some(error) = &app_menu.error {
                    controls::error_line(
                        ui,
                        &format!("Could not change the app menu: {error}"),
                        &p,
                    );
                } else if app_menu.installed {
                    controls::hint(ui, "mprisence is in your app menu.", &p);
                } else {
                    controls::hint(ui, "Lets you open mprisence from your app menu.", &p);
                }
            });
        });
    }
    rows.file_row(ui);
    if let Some(restore) = SETTINGS.iter().find(|s| s.kind == Kind::Restore) {
        let path = key(restore.key);
        rows.landing(ui, &path, |rows, ui| {
            labelled(ui, "All settings", |ui| {
                ui.vertical(|ui| {
                    rows.control(ui, restore, &path, restore.label);
                    if let Some(error) = rows.forms.errors.get(&path) {
                        controls::error_line(ui, error, &p);
                    }
                });
            });
        });
    }

    section(ui, rows, "Card", false);
    labelled(ui, "Text", |ui| {
        for (label, part) in [
            ("First line", Part::First),
            ("Second line", Part::Second),
            ("Third line", Part::Third),
        ] {
            if controls::button(ui, label, &format!("Text: {label}"), true, &p) {
                leads = Some(Leads::Card(part));
            }
        }
    });
    labelled(ui, "Cover", |ui| {
        if controls::button(ui, "Cover sources", "Cover sources", true, &p) {
            leads = Some(Leads::Card(Part::Cover));
        }
    });

    section(ui, rows, "Players and websites", false);
    row(ui, rows, "player.default.ignore_unmatched");
    row(ui, rows, "web_player_enabled");
    row(ui, rows, "allowed_players");
    labelled(ui, "Defaults", |ui| {
        for (label, website) in [("Every player", false), ("Every website", true)] {
            if controls::button(ui, label, label, true, &p) {
                leads = Some(Leads::Every { website });
            }
        }
    });
    let browser = browser_presentation(rows.snapshot);
    labelled(ui, "Browser extension", |ui| {
        ui.vertical(|ui| {
            ui.horizontal_wrapped(|ui| {
                let setup_label = if browser.again {
                    "Set up again"
                } else {
                    "Set up"
                };
                if controls::button(ui, setup_label, setup_label, true, &p) {
                    rows.actions.push(UiAction::SetUpBrowser);
                }
                if controls::button(ui, "Get the extension", "Get the extension", true, &p) {
                    rows.actions.push(UiAction::OpenBrowserHelp);
                }
            });
            if browser.error {
                controls::error_line(ui, &browser.text, &p);
            } else {
                controls::hint(ui, &browser.text, &p);
            }
        });
    });

    section(ui, rows, "Cover files", false);
    for setting in SETTINGS.iter().filter(|s| s.home == Home::CoverFiles) {
        rows.row(ui, setting, &key(setting.key), setting.label);
    }

    section(ui, rows, "Updates", false);
    row(ui, rows, "event_driven");
    let events = rows
        .snapshot
        .settings
        .as_ref()
        .is_none_or(|s| rows.forms.value(s, &key("event_driven")) != false);
    let (used, unused) = if events {
        ("fallback_poll_interval", "interval")
    } else {
        ("interval", "fallback_poll_interval")
    };
    // The unused interval has no row, so a result for it lands on the choice.
    if rows.forms.hit == Some(key(unused)) {
        rows.forms.hit = Some(key("event_driven"));
        rows.forms.reveal = rows.forms.hit.clone();
    }
    row(ui, rows, used);

    section(ui, rows, "Help", false);
    labelled(ui, "Report a problem", |ui| {
        if controls::button(ui, "Make a report", "Make a report", true, &p) {
            rows.actions.push(UiAction::MakeProblemReport);
        }
    });
    if rows.snapshot.appimage.is_some() {
        labelled(ui, "Uninstall mprisence", |ui| {
            if controls::button(ui, "Uninstall", "Uninstall mprisence", true, &p) {
                rows.actions.push(UiAction::OpenUninstall);
            }
        });
    }
    leads
}
