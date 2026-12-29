//! The panels that are not text lines: name, cover, player icon, time and the
//! friends list.

use egui::{Id, RichText, Sense, Ui, Vec2};

use super::lines::Line;
use super::{preview, Action, Editor, Panel};
use crate::bidi::reorder_for_display;
use crate::catalog;
use crate::controls::{self, Field, Mark};
use crate::cover::{is_web_url, CoverCache};
use crate::model::{ActivityInfo, UiAction};
use crate::store::{key, Change};
use crate::theme::{self, SPACE_4, SPACE_8};

/// Order and words of the cover sources.
const SOURCES: [(&str, &str, &str, &[&str]); 3] = [
    (
        "catbox",
        "Catbox",
        "Uploads the cover from your music file",
        &[
            "cover.provider.catbox.use_litter",
            "cover.provider.catbox.litter_hours",
            "cover.provider.catbox.user_hash",
        ],
    ),
    (
        "musicbrainz",
        "MusicBrainz",
        "Finds the cover by artist and album",
        &["cover.provider.musicbrainz.min_score"],
    ),
    (
        "imgbb",
        "ImgBB",
        "Uploads the cover to your ImgBB account",
        &[
            "cover.provider.imgbb.api_key",
            "cover.provider.imgbb.expiration",
        ],
    ),
];

/// A picture link being typed or checked.
#[derive(Debug, Clone, Default)]
pub struct PictureEdit {
    pub path: Vec<String>,
    pub text: String,
    pub error: Option<String>,
    /// The check could not tell, so the link may be saved all the same.
    pub can_force: bool,
    pub checking: bool,
    /// Checked and waiting to be written.
    pub accepted: bool,
}

impl PictureEdit {
    pub fn answer(&mut self, url: &str, result: Result<preview::Picture, String>) {
        if !self.checking || self.text.trim() != url {
            return;
        }
        self.checking = false;
        match result {
            Ok(picture) if picture.ok => self.accepted = true,
            Ok(picture) => {
                let reason = picture
                    .error
                    .unwrap_or_else(|| "This link cannot be used.".to_string());
                self.can_force = ["download", "timed out", "resolve", "HTTP"]
                    .iter()
                    .any(|word| reason.contains(word));
                self.error = Some(reason);
            }
            Err(reason) => {
                self.can_force = true;
                self.error = Some(reason);
            }
        }
    }
}

/// What is wrong with a link before anything is asked about it.
fn local_problem(link: &str) -> Option<&'static str> {
    let lower = link.to_ascii_lowercase();
    let drive =
        lower.len() > 2 && lower.as_bytes()[1] == b':' && lower.as_bytes()[0].is_ascii_alphabetic();
    let slash = matches!(lower.get(2..3), Some("/" | "\\"));
    if lower.starts_with("file:")
        || lower.starts_with(['~', '/', '\\'])
        || lower.starts_with("./")
        || lower.starts_with("../")
        || (drive && slash)
    {
        return Some("This is a file on this computer. Discord takes a public link.");
    }
    let end = lower.split(['?', '#']).next().unwrap_or_default();
    end.ends_with(".svg")
        .then_some("This is an SVG picture. Discord takes PNG, JPEG, WebP, GIF and AVIF.")
}

/// Where the settings of one player or website are.
pub(super) fn section_of(player_id: &str) -> Option<(&'static str, &str)> {
    match player_id.split_once(':')? {
        ("player", key) => Some(("player", key)),
        ("web", key) => Some(("web_player", key)),
        _ => None,
    }
}

const LABEL_COLUMN: f32 = 210.0;

impl Editor<'_> {
    fn path(section: &str, name: &str, field: &str) -> Vec<String> {
        vec![section.to_string(), name.to_string(), field.to_string()]
    }

    /// A row of the catalog, the same as on the other pages.
    fn row(&mut self, ui: &mut Ui, path: &[String]) {
        if let Some(setting) = catalog::lookup(path) {
            let known = self.settings().is_some_and(|s| s.entry(path).is_some());
            if known {
                self.rows.row(ui, setting, path, setting.label);
            }
        }
    }

    fn rows(&mut self, ui: &mut Ui, dotted: &[&str]) {
        for dotted in dotted {
            self.row(ui, &key(dotted));
        }
    }

    fn subtitle(&self, ui: &mut Ui, text: &str) {
        ui.add(
            egui::Label::new(
                RichText::new(reorder_for_display(text).as_ref())
                    .font(theme::font_regular(13.0))
                    .color(self.rows.p.dim),
            )
            .truncate(),
        );
        ui.add_space(SPACE_4);
    }

    /// The config section of the panel's player, or a way to get one.
    fn own_section<'a>(
        &mut self,
        ui: &mut Ui,
        panel: &'a Panel,
    ) -> Option<(&'static str, &'a str)> {
        let found = section_of(&panel.player_id).filter(|(section, name)| {
            self.settings().is_some_and(|s| {
                s.entries()
                    .any(|e| e.path.len() == 3 && e.path[0] == *section && e.path[1] == *name)
            })
        });
        if found.is_none() {
            controls::hint(
                ui,
                &format!("Turn on {} to change its settings.", panel.player_name),
                &self.rows.p,
            );
            let writable = !self.rows.readonly();
            let name = format!("Turn on {}", panel.player_name);
            if self.button(ui, "Turn on", &name, writable) {
                self.rows.actions.push(UiAction::TogglePlayer {
                    id: panel.player_id.clone(),
                    shown: true,
                });
            }
        }
        found
    }

    pub(super) fn name_panel(&mut self, ui: &mut Ui, panel: &Panel) {
        self.heading(ui, &format!("Only {}", panel.player_name));
        if let Some((section, name)) = self.own_section(ui, panel) {
            for field in ["name", "override_activity_type"] {
                self.row(ui, &Self::path(section, name, field));
            }
        }
        self.heading(ui, "Automatic activity, for every player");
        self.rows(
            ui,
            &["activity_type.use_content_type", "activity_type.default"],
        );
    }

    pub(super) fn time_panel(&mut self, ui: &mut Ui) {
        self.subtitle(ui, "For every player");
        self.rows(ui, &["time.show", "time.as_elapsed"]);
    }

    pub(super) fn icon_panel(&mut self, ui: &mut Ui, panel: &Panel, covers: &mut CoverCache) {
        self.heading(ui, &format!("Only {}", panel.player_name));
        if let Some((section, name)) = self.own_section(ui, panel) {
            self.row(ui, &Self::path(section, name, "show_icon"));
            self.picture(ui, Self::path(section, name, "icon"), panel, covers);
        }
        self.heading(ui, "Text when someone points at the icon");
        self.line_panel(ui, Line::Icon, panel);
    }

    fn picture(&mut self, ui: &mut Ui, path: Vec<String>, panel: &Panel, covers: &mut CoverCache) {
        let p = self.rows.p;
        let Some(entry) = self.settings().and_then(|s| s.entry(&path)) else {
            return;
        };
        let modified = entry.modified;
        let writable = !self.rows.readonly();
        let value = self
            .settings()
            .map(|s| self.rows.forms.value(s, &path))
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        let value = if modified || self.rows.forms.is_sending(&path) {
            value
        } else {
            String::new()
        };
        ui.add_space(SPACE_4);
        let editing = self.card.picture.as_ref().is_some_and(|e| e.path == path);
        if !editing && value.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = SPACE_8;
                let height = ui.spacing().interact_size.y;
                ui.allocate_ui_with_layout(
                    Vec2::new(LABEL_COLUMN, height),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_width(LABEL_COLUMN);
                        ui.label(RichText::new("Player icon").color(p.ink));
                    },
                );
                let (icon, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                theme::draw_player_icon(ui, icon, &panel.player_id, &panel.player_name);
                let label = "Add a picture link";
                if self.button(ui, label, label, writable) {
                    self.edit_picture(path.clone(), String::new());
                }
            });
        } else {
            ui.label(RichText::new("Player icon").color(p.ink));
        }
        if editing {
            self.picture_form(ui, &value);
        } else if value.is_empty() {
        } else {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = SPACE_8;
                if is_web_url(&value) {
                    if let Some(texture) = covers.get_or_load(ui.ctx(), &value) {
                        ui.add(egui::Image::new(&texture).fit_to_exact_size(Vec2::splat(26.0)));
                    }
                }
                ui.add(egui::Label::new(&value).truncate())
                    .on_hover_text(&value);
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = SPACE_8;
                if controls::button(ui, "Change", "Change player icon link", writable, &p) {
                    self.edit_picture(path.clone(), value.clone());
                }
                if controls::button(ui, "Remove", "Remove player icon link", writable, &p) {
                    self.write_picture(&path, None);
                }
            });
            if let Some(problem) = local_problem(&value) {
                controls::error_line(ui, problem, &p);
            }
        }
        if let Some(error) = self.rows.forms.errors.get(&path) {
            controls::error_line(ui, error, &p);
        }
        ui.add_space(SPACE_4);
    }

    fn edit_picture(&mut self, path: Vec<String>, text: String) {
        self.card.focus_picture = true;
        self.card.picture = Some(PictureEdit {
            path,
            text,
            ..Default::default()
        });
    }

    pub(super) fn write_picture(&mut self, path: &[String], link: Option<String>) {
        let Some(settings) = self.rows.snapshot.settings.as_ref() else {
            return;
        };
        let change = match link {
            Some(link) => Change::set(path, link),
            None => Change::reset(path),
        };
        let action = self
            .rows
            .forms
            .submit(settings, vec![change], "Player icon changed", true);
        self.rows.actions.push(action);
    }

    fn picture_form(&mut self, ui: &mut Ui, saved: &str) {
        let p = self.rows.p;
        let writable = !self.rows.readonly();
        let Some(mut edit) = self.card.picture.clone() else {
            return;
        };
        let field = Field {
            id: Id::unique("card_picture"),
            name: "Picture link",
            hint: "https://",
            width: ui.available_width(),
            enabled: writable,
            password: false,
            lines: 1,
        }
        .show(ui, &mut edit.text);
        if std::mem::take(&mut self.card.focus_picture) {
            field.response.request_focus();
        }
        if field.changed {
            edit.error = None;
            edit.can_force = false;
            edit.checking = false;
        }
        match &edit.error {
            Some(error) => controls::error_line(ui, error, &p),
            None => controls::hint(
                ui,
                "A public link. Discord cannot use a file on this computer.",
                &p,
            ),
        }
        let link = edit.text.trim().to_string();
        let mut save = field.entered;
        let mut cancel = field.escaped;
        let mut force = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = SPACE_8;
            let ready = writable && !link.is_empty() && !edit.checking;
            let label = if saved.is_empty() { "Add" } else { "Save" };
            save |= controls::primary(ui, label, "Save picture link", ready, &p);
            cancel |= controls::button(ui, "Cancel", "Cancel picture link", true, &p);
            if edit.can_force {
                force = controls::button(ui, "Use anyway", "Use anyway", writable, &p);
            }
            if edit.checking {
                controls::hint(ui, "Checking…", &p);
            }
        });
        if cancel {
            self.card.picture = None;
            return;
        }
        if force {
            self.card.picture = None;
            self.write_picture(&edit.path, Some(link));
            return;
        }
        if save && writable && !link.is_empty() && !edit.checking {
            if let Some(problem) = local_problem(&link) {
                edit.error = Some(problem.to_string());
            } else if is_web_url(&link) {
                edit.checking = true;
                edit.error = None;
                self.rows
                    .actions
                    .push(UiAction::Card(Action::CheckPicture { url: link }));
            } else {
                // The name of a picture uploaded to the person's own Discord app.
                self.card.picture = None;
                self.write_picture(&edit.path, Some(link));
                return;
            }
        }
        self.card.picture = Some(edit);
    }

    /// Returns true when the button leading to the cover files was clicked.
    pub(super) fn cover_panel(&mut self, ui: &mut Ui) -> bool {
        let p = self.rows.p;
        self.subtitle(ui, "For every player");
        self.heading(ui, "Sources, tried from the top");
        controls::hint(
            ui,
            "A cover that is already online is used without a source.",
            &p,
        );
        controls::hint(
            ui,
            "Uploaded covers are public. Anyone with the link can open them.",
            &p,
        );
        ui.add_space(SPACE_4);
        self.sources(ui);
        ui.add_space(SPACE_8);
        self.rows(
            ui,
            &["cover.while_artwork_loads", "cover.artwork_timeout_ms"],
        );
        let label = "Music folders and saved covers";
        self.button(ui, label, label, true)
    }

    fn sources(&mut self, ui: &mut Ui) {
        let p = self.rows.p;
        let path = key("cover.provider.provider");
        let Some(settings) = self.settings() else {
            return;
        };
        let on: Vec<String> =
            serde_json::from_value(self.rows.forms.value(settings, &path)).unwrap_or_default();
        let order = &mut self.rows.forms.provider_order;
        let kept: Vec<&String> = order.iter().filter(|id| on.contains(id)).collect();
        if order.len() != SOURCES.len() || !kept.into_iter().eq(on.iter()) {
            *order = on.clone();
            for (id, ..) in SOURCES {
                if !order.iter().any(|o| o == id) {
                    order.push(id.to_string());
                }
            }
        }
        let order = order.clone();
        let writable = !self.rows.readonly();
        let mut next_order = order.clone();
        let mut next_on = on.clone();
        for (i, id) in order.iter().enumerate() {
            let Some((_, label, about, keys)) = SOURCES.iter().find(|s| s.0 == id) else {
                continue;
            };
            let checked = on.contains(id);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = SPACE_4;
                if controls::check(ui, checked, writable, label, Some(label), &p) {
                    if checked {
                        next_on.retain(|o| o != id);
                    } else {
                        next_on.push(id.clone());
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let down = format!("Try {label} later");
                    let last = i + 1 == order.len();
                    if controls::mark_button(ui, Mark::Down, &down, writable && !last, &p) {
                        next_order.swap(i, i + 1);
                    }
                    let up = format!("Try {label} earlier");
                    if controls::mark_button(ui, Mark::Up, &up, writable && i > 0, &p) {
                        next_order.swap(i, i - 1);
                    }
                });
            });
            controls::hint(ui, about, &p);
            let shown: Vec<&str> = keys
                .iter()
                .copied()
                .filter(|dotted| checked || dotted.ends_with("api_key"))
                .filter(|dotted| !dotted.ends_with("litter_hours") || self.litter())
                .collect();
            if !shown.is_empty() {
                ui.indent(("card_source", id), |ui| {
                    for dotted in shown {
                        self.row(ui, &key(dotted));
                    }
                    if checked && id == "imgbb" && !self.has_key() {
                        controls::hint(ui, "ImgBB is skipped until you add a key.", &p);
                    }
                });
            }
            ui.add_space(SPACE_4);
        }
        let filtered: Vec<String> = next_order
            .iter()
            .filter(|id| next_on.contains(id))
            .cloned()
            .collect();
        self.rows.forms.provider_order = next_order;
        if filtered != on {
            let Some(settings) = self.rows.snapshot.settings.as_ref() else {
                return;
            };
            let changes = vec![Change::set(&path, filtered)];
            let action = self
                .rows
                .forms
                .submit(settings, changes, "Cover sources changed", true);
            self.rows.actions.push(action);
        }
    }

    fn litter(&self) -> bool {
        self.settings().is_some_and(|s| {
            let path = key("cover.provider.catbox.use_litter");
            self.rows.forms.value(s, &path) == true
        })
    }

    fn has_key(&self) -> bool {
        self.settings()
            .and_then(|s| s.entry(&key("cover.provider.imgbb.api_key")))
            .and_then(|e| e.is_set)
            == Some(true)
    }

    pub(super) fn friends_panel(&mut self, ui: &mut Ui, panel: &Panel, act: &ActivityInfo) {
        let Some(own) = self.own_section(ui, panel) else {
            return;
        };
        let every = self.card.friends_every;
        let (section, name) = if every { (own.0, "default") } else { own };
        let path = Self::path(section, name, "status_display_type");
        let scope = if every {
            let kind = if section == "web_player" {
                "website"
            } else {
                "player"
            };
            format!("Every {kind}")
        } else {
            format!("Only {}", panel.player_name)
        };
        self.subtitle(ui, &scope);
        let Some(settings) = self.settings() else {
            return;
        };
        let current = self.rows.forms.value(settings, &path);
        let current = current.as_str().unwrap_or("name").to_string();
        let writable = !self.rows.readonly();
        let line = |text: &str| {
            if text.is_empty() {
                format!("Empty on this track. Discord gets {}.", act.player_name)
            } else {
                text.to_string()
            }
        };
        let options = [
            ("name", "Player name", act.player_name.clone()),
            ("details", "First line", line(&act.details)),
            ("state", "Second line", line(&act.state)),
        ];
        for (value, label, sample) in options {
            let chosen = current == value;
            if self.option(ui, label, &sample, chosen, writable) && !chosen {
                if let Some(settings) = self.rows.snapshot.settings.as_ref() {
                    let changes = vec![Change::set(&path, value)];
                    let said = "Friends list text changed";
                    let action = self.rows.forms.submit(settings, changes, said, true);
                    self.rows.actions.push(action);
                }
            }
        }
        ui.add_space(SPACE_8);
        if let Some(setting) = catalog::lookup(&path) {
            self.rows.reset_button(ui, setting, &path, setting.label);
        }
        let label = if every {
            format!("Change it for {} only", panel.player_name)
        } else if own.0 == "web_player" {
            "Change it for every website".to_string()
        } else {
            "Change it for every player".to_string()
        };
        if self.button(ui, &label, &label, true) {
            self.card.friends_every = !every;
        }
    }
}
