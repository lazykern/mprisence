//! One setting as a row, the same on every page and in the search results.

use egui::{Align, Id, Layout, RichText, Shape, Ui, Vec2};
use serde_json::{json, Value};

use super::forms::{Ask, Forms};
use crate::catalog::{Kind, Needs, Setting};
use crate::controls::{self, Field, Mark};
use crate::model::{shorten_home, AppSnapshot, TrayStatus, UiAction};
use crate::store::{format_number, key, parse_number, Change, Settings};
use crate::theme::{self, Palette, SPACE_4, SPACE_8};

const PROVIDERS: [(&str, &str, &str); 3] = [
    ("catbox", "Catbox", "Uploads the cover from your music file"),
    (
        "musicbrainz",
        "MusicBrainz",
        "Finds the cover by artist and album",
    ),
    ("imgbb", "ImgBB", "Uploads the cover to your ImgBB account"),
];

/// Seconds in the file, minutes on screen.
const EXPIRY: (u64, u64, Option<u64>) = (60, 60, Some(15_552_000));

fn number_limits(setting: &Setting) -> Option<(u64, u64, Option<u64>)> {
    match setting.kind {
        Kind::Number {
            scale, min, max, ..
        } => Some((scale, min, max)),
        Kind::Expiry => Some(EXPIRY),
        _ => None,
    }
}

pub struct Rows<'a> {
    pub forms: &'a mut Forms,
    pub snapshot: &'a AppSnapshot,
    pub p: Palette,
    pub actions: &'a mut Vec<UiAction>,
}

/// Width of the label column at this width.
pub fn label_width(ui: &Ui) -> f32 {
    if ui.ctx().content_rect().width() <= 560.0 {
        150.0
    } else {
        210.0
    }
}

impl Rows<'_> {
    pub fn readonly(&self) -> bool {
        !self.snapshot.config.writable || self.snapshot.config.unreadable()
    }

    fn needs_met(&self, settings: &Settings, needs: Needs, path: &[String]) -> bool {
        let (other, wanted, equal) = match needs {
            Needs::Nothing => return true,
            Needs::Is(other, wanted) => (other, wanted, true),
            Needs::IsNot(other, wanted) => (other, wanted, false),
        };
        let mut other = key(other);
        if other.len() == path.len() && other.get(1).is_some_and(|k| k == "*") {
            other[1] = path[1].clone();
        }
        let wanted: Value = serde_json::from_str(wanted).unwrap_or_default();
        (self.forms.value(settings, &other) == wanted) == equal
    }

    pub fn enabled(&self, setting: &Setting, path: &[String]) -> bool {
        if setting.is_app() {
            return true;
        }
        !self.readonly()
            && self
                .snapshot
                .settings
                .as_ref()
                .is_some_and(|s| self.needs_met(s, setting.needs, path))
    }

    fn submit(&mut self, changes: Vec<Change>, text: &str, undoable: bool) {
        if let Some(settings) = self.snapshot.settings.as_ref() {
            let action = self.forms.submit(settings, changes, text, undoable);
            self.actions.push(action);
        }
    }

    fn set(&mut self, path: &[String], value: impl Into<Value>) {
        self.submit(vec![Change::set(path, value)], "Setting changed", true);
    }

    /// A row a search result can lead to.
    pub fn landing(&mut self, ui: &mut Ui, path: &[String], add: impl FnOnce(&mut Self, &mut Ui)) {
        let backdrop = ui.painter().add(Shape::Noop);
        let rect = ui.scope(|ui| add(self, ui)).response.rect;
        if self.forms.hit.as_deref() == Some(path) {
            ui.painter().set(
                backdrop,
                Shape::rect_filled(rect.expand(3.0), 4, self.p.sel),
            );
        }
        if self.forms.reveal.take_if(|p| p == path).is_some() {
            ui.scroll_to_rect(rect, Some(Align::Center));
        }
    }

    /// The whole row: words, control, help and what went wrong.
    pub fn row(&mut self, ui: &mut Ui, setting: &Setting, path: &[String], name: &str) {
        self.landing(ui, path, |rows, ui| rows.bare_row(ui, setting, path, name));
        ui.add_space(SPACE_4);
    }

    fn bare_row(&mut self, ui: &mut Ui, setting: &Setting, path: &[String], name: &str) {
        let p = self.p;
        match setting.kind {
            Kind::Bool | Kind::Shown | Kind::Login | Kind::Tray => {
                let size = Vec2::new(ui.available_width(), 28.0);
                ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                    self.reset_button(ui, setting, path, name);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        self.check(ui, setting, path, name, Some(setting.label));
                    });
                });
                self.under(ui, setting, path, 16.0 + SPACE_8);
            }
            _ => {
                ui.horizontal_top(|ui| {
                    ui.set_min_height(32.0);
                    let width = label_width(ui);
                    ui.allocate_ui_with_layout(
                        Vec2::new(width, 28.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(width);
                            ui.add_space(5.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(setting.label)
                                        .font(theme::font_regular(14.0))
                                        .color(p.ink),
                                )
                                .wrap(),
                            );
                        },
                    );
                    ui.vertical(|ui| {
                        self.control(ui, setting, path, name);
                        self.under(ui, setting, path, 0.0);
                    });
                });
            }
        }
    }

    /// Help, notes and errors below a control.
    pub fn under(&mut self, ui: &mut Ui, setting: &Setting, path: &[String], indent: f32) {
        let p = self.p;
        let mut lines: Vec<String> = Vec::new();
        if !setting.help.is_empty() {
            lines.push(setting.help.to_string());
        }
        if let Some(settings) = self.snapshot.settings.as_ref() {
            let value = self.forms.value(settings, path);
            if setting.key == "cover.file_names" && value == json!([]) {
                lines
                    .push("While this is empty, cover files in music folders are not used.".into());
            }
            if setting.key == "cover.provider.catbox.use_litter" && value == json!(true) {
                lines
                    .push("Litterbox can be unstable. Covers are missing while it is down.".into());
            }
        }
        let error = self.forms.errors.get(path).cloned();
        let tray_note = setting.kind == Kind::Tray
            && self.snapshot.tray_wanted
            && self.snapshot.tray != TrayStatus::Available;
        if lines.is_empty() && error.is_none() && !tray_note {
            return;
        }
        ui.horizontal_top(|ui| {
            ui.add_space(indent);
            ui.vertical(|ui| {
                for line in &lines {
                    controls::hint(ui, line, &p);
                }
                if tray_note {
                    if self.snapshot.tray == TrayStatus::UnavailableGnome {
                        controls::hint(
                            ui,
                            "This desktop needs an extension to show tray icons.",
                            &p,
                        );
                        let label = "Get the extension";
                        if controls::button(ui, label, label, true, &p) {
                            self.actions.push(UiAction::OpenExtensionUrl);
                        }
                    } else {
                        controls::hint(ui, "This desktop does not show tray icons.", &p);
                    }
                }
                if let Some(error) = error {
                    controls::error_line(ui, &error, &p);
                }
            });
        });
    }

    pub fn check(
        &mut self,
        ui: &mut Ui,
        setting: &Setting,
        path: &[String],
        name: &str,
        text: Option<&str>,
    ) {
        let p = self.p;
        match setting.kind {
            Kind::Login => {
                let on = self.snapshot.login;
                let enabled = on.is_some();
                if controls::check(ui, on == Some(true), enabled, name, text, &p) {
                    self.forms.errors.remove(path);
                    self.actions.push(UiAction::SetLogin(on != Some(true)));
                }
            }
            Kind::Tray => {
                let on = self.snapshot.tray_wanted;
                if controls::check(ui, on, true, name, text, &p) {
                    self.forms.errors.remove(path);
                    self.actions.push(UiAction::SetTray(!on));
                }
            }
            _ => {
                let Some(settings) = self.snapshot.settings.as_ref() else {
                    return;
                };
                let on = self.forms.value(settings, path).as_bool() == Some(true);
                let shown = if setting.kind == Kind::Shown { !on } else { on };
                let enabled = self.enabled(setting, path);
                if controls::check(ui, shown, enabled, name, text, &p) {
                    self.set(path, !on);
                }
            }
        }
    }

    pub fn reset_button(&mut self, ui: &mut Ui, setting: &Setting, path: &[String], name: &str) {
        let modified = self
            .snapshot
            .settings
            .as_ref()
            .and_then(|s| s.entry(path))
            .is_some_and(|e| e.modified && !e.secret);
        if !modified || setting.is_app() || self.readonly() {
            return;
        }
        let p = self.p;
        if controls::button(ui, "Reset", &format!("Reset {name}"), true, &p) {
            self.forms.drafts.remove(path);
            self.submit(vec![Change::reset(path)], "Reset", true);
        }
    }

    /// Everything but the words naming the setting.
    pub fn control(&mut self, ui: &mut Ui, setting: &Setting, path: &[String], name: &str) {
        match setting.kind {
            Kind::Bool | Kind::Shown | Kind::Login | Kind::Tray => {
                self.check(ui, setting, path, name, None)
            }
            Kind::Restore => self.restore(ui),
            _ if self.snapshot.settings.is_none() => {
                controls::hint(ui, "Loading…", &self.p);
            }
            Kind::Choice(options) => self.choice(ui, setting, path, name, options),
            Kind::Number {
                unit,
                scale,
                min,
                max,
            } => {
                ui.horizontal_wrapped(|ui| {
                    self.number(ui, setting, path, name, (unit, scale, min, max));
                    self.reset_button(ui, setting, path, name);
                });
            }
            Kind::Expiry => self.expiry(ui, setting, path, name),
            Kind::Text => self.text(ui, setting, path, name, 1),
            Kind::Template => self.text(ui, setting, path, name, 2),
            Kind::Secret => self.secret(ui, setting, path, name),
            Kind::Names => self.list(ui, setting, path, name, "Add a name"),
            Kind::Patterns => self.list(ui, setting, path, name, "Add a pattern"),
            Kind::Providers => self.providers(ui, setting, path, name),
        }
    }

    fn restore(&mut self, ui: &mut Ui) {
        let p = self.p;
        if self.forms.ask == Some(Ask::RestoreDefaults) {
            controls::hint(
                ui,
                "This removes your settings and the players you added. A backup is saved first.",
                &p,
            );
            ui.horizontal_wrapped(|ui| {
                let label = "Restore defaults";
                if controls::primary(ui, label, "Yes, restore defaults", !self.readonly(), &p) {
                    self.forms.ask = None;
                    self.actions.push(UiAction::RestoreDefaults);
                }
                if controls::button(ui, "Cancel", "Cancel restoring defaults", true, &p) {
                    self.forms.ask = None;
                }
            });
        } else {
            let label = "Restore defaults";
            if controls::button(ui, label, label, !self.readonly(), &p) {
                self.forms.errors.remove(&key("app.restore"));
                self.forms.ask = Some(Ask::RestoreDefaults);
            }
        }
    }

    fn choice(
        &mut self,
        ui: &mut Ui,
        setting: &Setting,
        path: &[String],
        name: &str,
        options: &[(&str, &str)],
    ) {
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return;
        };
        let current = self.forms.value(settings, path);
        let values: Vec<Option<Value>> = options
            .iter()
            .map(|(json, _)| serde_json::from_str(json).ok())
            .collect();
        let selected = values
            .iter()
            .position(|v| v.as_ref() == Some(&current))
            .or_else(|| values.iter().position(Option::is_none));
        let labels: Vec<&str> = options.iter().map(|(_, label)| *label).collect();
        let enabled = self.enabled(setting, path);
        let p = self.p;
        ui.horizontal_wrapped(|ui| {
            let id = Id::unique(("choice", path));
            if let Some(i) = controls::choice(ui, id, name, &labels, selected, enabled, &p) {
                match &values[i] {
                    Some(value) => self.set(path, value.clone()),
                    None => self.submit(vec![Change::reset(path)], "Setting changed", true),
                }
            }
            self.reset_button(ui, setting, path, name);
        });
    }

    fn number(
        &mut self,
        ui: &mut Ui,
        setting: &Setting,
        path: &[String],
        name: &str,
        (unit, scale, min, max): (&str, u64, u64, Option<u64>),
    ) {
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return;
        };
        let now = self.forms.value(settings, path).as_u64();
        let stored = now.map(|v| format_number(v, scale)).unwrap_or_default();
        let mut text = self
            .forms
            .drafts
            .get(path)
            .cloned()
            .unwrap_or_else(|| stored.clone());
        let enabled = self.enabled(setting, path);
        let p = self.p;
        let edited = Field {
            id: Id::unique(("number", path)),
            name,
            hint: "",
            width: 70.0,
            enabled,
            password: false,
            lines: 1,
        }
        .show(ui, &mut text);
        ui.label(
            RichText::new(unit)
                .font(theme::font_regular(14.0))
                .color(p.dim),
        );
        if edited.changed {
            self.forms.drafts.insert(path.to_vec(), text.clone());
        }
        if edited.escaped {
            self.forms.drafts.remove(path);
            self.forms.errors.remove(path);
        } else if edited.response.lost_focus() && self.forms.drafts.contains_key(path) {
            self.commit_number(path, &text, scale, min, max);
        }
    }

    /// A number saves when its field loses the keyboard, which a field that is
    /// about to disappear never reports.
    pub fn commit_numbers(&mut self) {
        let typed: Vec<_> = self.forms.drafts.clone().into_iter().collect();
        for (path, text) in typed {
            let Some((scale, min, max)) = crate::catalog::lookup(&path).and_then(number_limits)
            else {
                continue;
            };
            self.commit_number(&path, &text, scale, min, max);
        }
    }

    fn commit_number(
        &mut self,
        path: &[String],
        text: &str,
        scale: u64,
        min: u64,
        max: Option<u64>,
    ) {
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return;
        };
        if self.forms.is_sending(path) {
            return;
        }
        let now = self.forms.value(settings, path).as_u64();
        match parse_number(text, scale, min, max) {
            Ok(value) if Some(value) == now => {
                self.forms.drafts.remove(path);
                self.forms.errors.remove(path);
            }
            Ok(value) => self.set(path, value),
            Err(reason) => {
                self.forms
                    .errors
                    .insert(path.to_vec(), format!("Not saved. {reason}"));
            }
        }
    }

    fn expiry(&mut self, ui: &mut Ui, setting: &Setting, path: &[String], name: &str) {
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return;
        };
        let on = self.forms.value(settings, path).as_u64() != Some(0);
        let enabled = self.enabled(setting, path);
        let p = self.p;
        ui.horizontal_wrapped(|ui| {
            if controls::check(ui, on, enabled, name, None, &p) {
                self.forms.drafts.remove(path);
                if on {
                    self.set(path, 0);
                } else {
                    self.submit(vec![Change::reset(path)], "Setting changed", true);
                }
            }
            if on {
                let (scale, min, max) = EXPIRY;
                let minutes = ("minutes", scale, min, max);
                self.number(ui, setting, path, &format!("Minutes until {name}"), minutes);
            }
            self.reset_button(ui, setting, path, name);
        });
    }

    fn text(&mut self, ui: &mut Ui, setting: &Setting, path: &[String], name: &str, lines: usize) {
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return;
        };
        let field = path.last().map(String::as_str).unwrap_or_default();
        let current = self.forms.value(settings, path);
        let current = current.as_str().unwrap_or_default();
        let modified = settings.entry(path).is_some_and(|e| e.modified);
        // Optional names show what applies instead, as a hint.
        let optional = matches!(field, "name" | "app_id" | "icon");
        let stored = if optional && !modified {
            String::new()
        } else {
            current.to_string()
        };
        let placeholder = match (field, current) {
            ("icon", "") => "https://".to_string(),
            _ => current.to_string(),
        };
        let mut text = self
            .forms
            .drafts
            .get(path)
            .cloned()
            .unwrap_or_else(|| stored.clone());
        let enabled = self.enabled(setting, path);
        let p = self.p;
        let mut save = false;
        let mut cancel = false;
        ui.horizontal_wrapped(|ui| {
            let edited = Field {
                id: Id::unique(("text", path)),
                name,
                hint: &placeholder,
                width: ui.available_width().min(380.0),
                enabled,
                password: false,
                lines,
            }
            .show(ui, &mut text);
            if edited.changed {
                self.forms.drafts.insert(path.to_vec(), text.clone());
            }
            save = edited.entered;
            cancel = edited.escaped;
        });
        let unsaved = self.forms.drafts.get(path).is_some_and(|d| *d != stored);
        if unsaved || modified {
            ui.horizontal_wrapped(|ui| {
                if unsaved {
                    save |= controls::primary(ui, "Save", &format!("Save {name}"), enabled, &p);
                    cancel |= controls::button(ui, "Cancel", &format!("Cancel {name}"), true, &p);
                }
                self.reset_button(ui, setting, path, name);
            });
        }
        if cancel {
            self.forms.drafts.remove(path);
            self.forms.errors.remove(path);
        } else if save && unsaved && enabled && !self.forms.is_sending(path) {
            let typed = if lines > 1 || field == "title_suffix" {
                text
            } else {
                text.trim().to_string()
            };
            let text = format!("{} saved", setting.label);
            if optional && typed.is_empty() {
                self.submit(vec![Change::reset(path)], &text, true);
            } else {
                self.submit(vec![Change::set(path, typed)], &text, true);
            }
        }
    }

    fn secret(&mut self, ui: &mut Ui, setting: &Setting, path: &[String], name: &str) {
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return;
        };
        let is_set = settings.entry(path).and_then(|e| e.is_set) == Some(true);
        let enabled = self.enabled(setting, path);
        let p = self.p;
        let open = self.forms.open_editor.as_deref() == Some(path);
        if is_set && self.forms.ask == Some(Ask::RemoveSecret(path.to_vec())) {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("Remove the {}?", setting.label));
                if controls::primary(ui, "Remove", &format!("Yes, remove {name}"), enabled, &p) {
                    self.forms.ask = None;
                    self.submit(vec![Change::reset(path)], "Removed", false);
                }
                if controls::button(ui, "Keep", &format!("Keep {name}"), true, &p) {
                    self.forms.ask = None;
                }
            });
        } else if open {
            let mut text = self.forms.drafts.get(path).cloned().unwrap_or_default();
            ui.horizontal_wrapped(|ui| {
                let edited = Field {
                    id: Id::unique(("secret", path)),
                    name,
                    hint: "",
                    width: ui.available_width().min(260.0),
                    enabled,
                    password: true,
                    lines: 1,
                }
                .show(ui, &mut text);
                if self.forms.take_focus(path) {
                    edited.response.request_focus();
                }
                if edited.changed {
                    self.forms.drafts.insert(path.to_vec(), text.clone());
                }
                let typed = !text.trim().is_empty();
                let save =
                    controls::primary(ui, "Save", &format!("Save {name}"), enabled && typed, &p);
                if (save || edited.entered) && typed && enabled {
                    let text = format!("{} saved", setting.label);
                    self.submit(
                        vec![Change::set(path, text_value(self.forms, path))],
                        &text,
                        false,
                    );
                }
                if controls::button(ui, "Cancel", &format!("Cancel {name}"), true, &p)
                    || edited.escaped
                {
                    self.forms.open_editor = None;
                    self.forms.drafts.remove(path);
                    self.forms.errors.remove(path);
                }
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                if is_set {
                    ui.label(RichText::new("Saved").color(p.dim));
                    if controls::button(ui, "Replace", &format!("Replace {name}"), enabled, &p) {
                        self.forms.open(path);
                    }
                    if controls::button(ui, "Remove", &format!("Remove {name}"), enabled, &p) {
                        self.forms.ask = Some(Ask::RemoveSecret(path.to_vec()));
                    }
                } else {
                    let add = match path.last().map(String::as_str) {
                        Some("api_key") => "+ Add a key",
                        Some("user_hash") => "+ Add a user hash",
                        _ => "Add",
                    };
                    if controls::button(ui, add, &format!("Add {name}"), enabled, &p) {
                        self.forms.open(path);
                    }
                }
            });
        }
    }

    fn list(
        &mut self,
        ui: &mut Ui,
        setting: &Setting,
        path: &[String],
        name: &str,
        add_hint: &str,
    ) {
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return;
        };
        let items: Vec<String> =
            serde_json::from_value(self.forms.value(settings, path)).unwrap_or_default();
        // A single bundled `match_pattern` is replaced by the list once it is edited.
        let single = path
            .last()
            .filter(|f| *f == "match_patterns")
            .map(|_| [&path[..2], &["match_pattern".to_string()]].concat())
            .filter(|p| settings.entry(p).is_some_and(|e| e.modified));
        let enabled = self.enabled(setting, path);
        let allowed = setting.key == "allowed_players";
        let p = self.p;
        if allowed && items.is_empty() && self.forms.open_editor.as_deref() != Some(path) {
            ui.horizontal_wrapped(|ui| {
                ui.label("All players and websites");
                let label = "Allow only some";
                if controls::button(ui, label, label, enabled, &p) {
                    self.forms.open(path);
                }
                self.reset_button(ui, setting, path, name);
            });
            return;
        }
        let mut next = None;
        let chips = |ui: &mut Ui| {
            for (i, item) in items.iter().enumerate() {
                // A wrapped layout does not move a whole frame to the next line by itself.
                let text =
                    ui.painter()
                        .layout_no_wrap(item.clone(), theme::font_regular(14.0), p.ink);
                let width = text.size().x + 24.0 + SPACE_4 + 12.0;
                if ui.cursor().left() > ui.max_rect().left()
                    && width > ui.available_size_before_wrap().x
                {
                    ui.end_row();
                }
                egui::Frame::new()
                    .fill(p.fill)
                    .corner_radius(egui::CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(6, 0))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = SPACE_4;
                            ui.add(egui::Label::new(item).truncate());
                            let remove = format!("Remove {item} from {name}");
                            if controls::mark_button(ui, Mark::Remove, &remove, enabled, &p) {
                                let mut left = items.clone();
                                left.remove(i);
                                next = Some(left);
                            }
                        });
                    });
            }
        };
        if !items.is_empty() {
            ui.horizontal_wrapped(chips);
        }
        let mut text = self.forms.drafts.get(path).cloned().unwrap_or_default();
        let mut add = false;
        ui.horizontal_wrapped(|ui| {
            let edited = Field {
                id: Id::unique(("list", path)),
                name,
                hint: add_hint,
                width: (ui.available_width() - 60.0).min(260.0),
                enabled,
                password: false,
                lines: 1,
            }
            .show(ui, &mut text);
            if self.forms.take_focus(path) {
                edited.response.request_focus();
            }
            if edited.changed {
                self.forms.drafts.insert(path.to_vec(), text.clone());
            }
            if edited.escaped {
                self.forms.drafts.remove(path);
                self.forms.errors.remove(path);
            }
            let typed = !text.trim().is_empty();
            add = edited.entered;
            add |= controls::button(ui, "Add", &format!("Add to {name}"), enabled && typed, &p);
            add &= typed && enabled;
            self.reset_button(ui, setting, path, name);
        });
        if add {
            let mut more = items.clone();
            more.push(text.trim().to_string());
            next = Some(more);
        }
        if allowed && self.forms.ask == Some(Ask::AllowAll) {
            controls::hint(ui, "With no names left, every player is allowed.", &p);
            ui.horizontal_wrapped(|ui| {
                if controls::primary(ui, "Allow all", "Allow all players", enabled, &p) {
                    self.forms.ask = None;
                    self.submit(vec![Change::reset(path)], "Allowed players changed", true);
                }
                if controls::button(ui, "Keep", "Keep the allowed players", true, &p) {
                    self.forms.ask = None;
                }
            });
        }
        let Some(next) = next else {
            return;
        };
        if allowed && next.is_empty() {
            self.forms.ask = Some(Ask::AllowAll);
            return;
        }
        let mut changes = vec![Change::set(path, next)];
        if let Some(single) = single {
            changes.push(Change::reset(&single));
        }
        let text = format!("{} changed", setting.label);
        self.submit(changes, &text, true);
    }

    fn providers(&mut self, ui: &mut Ui, setting: &Setting, path: &[String], name: &str) {
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return;
        };
        let on: Vec<String> =
            serde_json::from_value(self.forms.value(settings, path)).unwrap_or_default();
        let order = &mut self.forms.provider_order;
        let kept: Vec<&String> = order.iter().filter(|id| on.contains(id)).collect();
        if order.len() != PROVIDERS.len() || !kept.into_iter().eq(on.iter()) {
            *order = on.clone();
            for (id, ..) in PROVIDERS {
                if !order.iter().any(|o| o == id) {
                    order.push(id.to_string());
                }
            }
        }
        let order = order.clone();
        let enabled = self.enabled(setting, path);
        let p = self.p;
        let mut next_order = order.clone();
        let mut next_on = on.clone();
        for (i, id) in order.iter().enumerate() {
            let Some((_, label, about)) = PROVIDERS.iter().find(|(p, ..)| p == id) else {
                continue;
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = SPACE_4;
                let up = format!("Try {label} earlier");
                if controls::mark_button(ui, Mark::Up, &up, enabled && i > 0, &p) {
                    next_order.swap(i, i - 1);
                }
                let down = format!("Try {label} later");
                let last = i + 1 == order.len();
                if controls::mark_button(ui, Mark::Down, &down, enabled && !last, &p) {
                    next_order.swap(i, i + 1);
                }
                ui.add_space(SPACE_4);
                let checked = on.contains(id);
                if controls::check(ui, checked, enabled, label, Some(label), &p) {
                    if checked {
                        next_on.retain(|o| o != id);
                    } else {
                        next_on.push(id.clone());
                    }
                }
            });
            ui.horizontal(|ui| {
                // In line with the name, past the two arrows.
                ui.add_space(2.0 * 24.0 + 3.0 * SPACE_4 + 16.0 + SPACE_8);
                ui.vertical(|ui| controls::hint(ui, about, &p));
            });
        }
        ui.horizontal(|ui| self.reset_button(ui, setting, path, name));
        let filtered: Vec<String> = next_order
            .iter()
            .filter(|id| next_on.contains(id))
            .cloned()
            .collect();
        self.forms.provider_order = next_order;
        if filtered != on {
            self.submit(
                vec![Change::set(path, filtered)],
                "Cover sources changed",
                true,
            );
        }
    }

    /// The settings file and the button that opens it.
    pub fn file_row(&mut self, ui: &mut Ui) {
        let p = self.p;
        let path = shorten_home(&self.snapshot.config.path);
        ui.horizontal_top(|ui| {
            let width = label_width(ui);
            ui.allocate_ui_with_layout(
                Vec2::new(width, 28.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_width(width);
                    ui.label("Settings file");
                },
            );
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::Label::new(RichText::new(path).color(p.dim)).wrap());
                if controls::button(ui, "Open", "Open the settings file", true, &p) {
                    self.actions.push(UiAction::OpenConfigFile);
                }
            });
        });
        ui.add_space(SPACE_4);
    }
}

fn text_value(forms: &Forms, path: &[String]) -> String {
    forms
        .drafts
        .get(path)
        .map(|d| d.trim().to_string())
        .unwrap_or_default()
}
