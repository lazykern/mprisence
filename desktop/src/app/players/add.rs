//! Adding a player or website, from what is open or by hand.

use egui::{Id, Sense, Ui, Vec2};

use super::fields::labelled;
use super::patterns::{self, host_of};
use super::sources::{sources, Source};
use super::{widgets, Action, PlayersPage, Sub};
use crate::app::rows::Rows;
use crate::controls::{self, Field};
use crate::theme::{self, SPACE_12, SPACE_4, SPACE_8};

const WIDTH: f32 = 640.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Name,
    Target,
}

#[derive(Debug)]
pub struct AddForm {
    website: bool,
    name: String,
    address: String,
    pattern: patterns::Editor,
    error: Option<(At, String)>,
    /// The entry that already covers what was typed.
    known: Option<(String, String)>,
    sending: bool,
    /// The name that went with the last request.
    pub(super) sent: String,
}

impl Default for AddForm {
    fn default() -> Self {
        Self {
            website: false,
            name: String::new(),
            address: String::new(),
            pattern: patterns::blank(),
            error: None,
            known: None,
            sending: false,
            sent: String::new(),
        }
    }
}

impl AddForm {
    pub fn refused(&mut self, reason: String) {
        self.sending = false;
        self.error = Some((At::Target, reason));
    }

    /// The typed name, else what was typed to recognise it by.
    fn chosen_name(&self) -> String {
        let name = self.name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
        if self.website {
            let host = host_of(&self.address);
            host.strip_prefix("www.").unwrap_or(&host).to_string()
        } else {
            self.pattern.parts.text.trim().to_string()
        }
    }

    fn target(&self) -> Result<String, String> {
        if self.website {
            if self.address.trim().is_empty() {
                return Err("Paste a link to the site.".into());
            }
            return mprisence::config::edit::parse_website_host(&self.address)
                .map_err(|_| "That is not a web address. Try something like nts.live.".into());
        }
        if self.pattern.parts.text.trim().is_empty() {
            return Err("Type the name of the player.".into());
        }
        patterns::written(&self.pattern).ok_or_else(String::new)
    }
}

fn submit(page: &mut PlayersPage, rows: &mut Rows, all: &[Source]) {
    let Sub::Add(form) = &mut page.sub else {
        return;
    };
    form.error = None;
    form.known = None;
    let target = match form.target() {
        Ok(target) => target,
        Err(reason) => {
            if !reason.is_empty() {
                form.error = Some((At::Target, reason));
            }
            return;
        }
    };
    let kind = if form.website { "website" } else { "player" };
    let covered = page.tests.get(kind, &target).and_then(|test| {
        let ids = test.matches.iter().map(|m| &m.id);
        ids.filter_map(|id| all.iter().find(|s| s.id == *id))
            .find(|s| s.key().is_some())
    });
    if let Some(found) = covered {
        form.known = Some((found.id.clone(), found.label.clone()));
        form.error = Some((At::Target, format!("{} already covers this.", found.label)));
        return;
    }
    let name = form.chosen_name();
    if !(2..=128).contains(&name.chars().count()) {
        form.error = Some((At::Name, "A name has 2 to 128 characters.".into()));
        return;
    }
    form.sending = true;
    form.sent = name.clone();
    let website = form.website;
    PlayersPage::ask(
        rows,
        Action::Add {
            name,
            website,
            target,
        },
    );
}

fn open_now(ui: &mut Ui, page: &mut PlayersPage, rows: &mut Rows, fresh: &[&Source]) {
    let p = rows.p;
    theme::heading(ui, "Open now", &p);
    for source in fresh {
        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            ui.set_max_width(ui.available_width().min(480.0));
            ui.spacing_mut().item_spacing.x = 9.0;
            let (icon, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
            theme::draw_player_icon(ui, icon, &source.id, &source.label);
            let room = ui.available_width() - 60.0;
            ui.allocate_ui_with_layout(
                Vec2::new(room, 34.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(room);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.add(egui::Label::new(&source.label).truncate());
                    if let Some(title) = &source.title {
                        let title = egui::RichText::new(title)
                            .font(theme::font_regular(13.0))
                            .color(p.dim);
                        ui.add(egui::Label::new(title).truncate());
                    }
                },
            );
            let name = format!("Add {}", source.label);
            if controls::button(ui, "Add", &name, !rows.readonly(), &p) {
                let id = source.id.clone();
                page.adding = Some(source.label.clone());
                PlayersPage::ask(rows, Action::TurnOn { id });
            }
        });
    }
    widgets::section(ui, "Not open", &p);
}

pub fn show(ui: &mut Ui, page: &mut PlayersPage, rows: &mut Rows) {
    let p = rows.p;
    ui.set_max_width(ui.available_width().min(WIDTH));
    if widgets::page_head(ui, "Add a player or website", &p) {
        page.leave();
        return;
    }
    if let Some(error) = &page.error {
        controls::error_line(ui, error, &p);
    }
    let all = sources(rows.snapshot);
    let fresh: Vec<&Source> = all
        .iter()
        .filter(|s| s.running && s.key().is_none())
        .collect();
    if !fresh.is_empty() {
        open_now(ui, page, rows, &fresh);
    }
    let Sub::Add(form) = &mut page.sub else {
        return;
    };
    let kinds = [("Player", "Add a player"), ("Website", "Add a website")];
    if let Some(i) = widgets::segments(ui, &kinds, usize::from(form.website), &p) {
        **form = AddForm {
            website: i == 1,
            name: std::mem::take(&mut form.name),
            ..Default::default()
        };
    }
    ui.add_space(SPACE_8);
    let can = !rows.readonly();
    let mut entered = false;
    let mut open = None;
    let placeholder = if form.name.trim().is_empty() {
        form.chosen_name()
    } else {
        String::new()
    };
    let placeholder = match (placeholder.is_empty(), form.website) {
        (false, _) => placeholder,
        (true, true) => "Such as NTS Radio".into(),
        (true, false) => "Such as Tauon".into(),
    };
    labelled(ui, "Name on Discord", |ui| {
        let edited = Field {
            id: Id::unique("add_name"),
            name: "Name on Discord",
            hint: &placeholder,
            width: ui.available_width().min(380.0),
            enabled: can,
            password: false,
            lines: 1,
        }
        .show(ui, &mut form.name);
        entered |= edited.entered;
        if let Some((At::Name, error)) = &form.error {
            controls::error_line(ui, error, &p);
        }
    });
    let label = if form.website {
        "Web address"
    } else {
        "Recognise it by"
    };
    labelled(ui, label, |ui| {
        if form.website {
            let edited = Field {
                id: Id::unique("add_address"),
                name: "Web address",
                hint: "Paste a link to the site",
                width: ui.available_width().min(380.0),
                enabled: can,
                password: false,
                lines: 1,
            }
            .show(ui, &mut form.address);
            entered |= edited.entered;
            if edited.changed {
                form.error = None;
                form.known = None;
            }
        } else {
            entered |= patterns::inputs(ui, rows, &mut page.tests, &mut form.pattern, false, can);
        }
        if let Some((At::Target, error)) = &form.error {
            widgets::warning(ui, error, &p);
        }
        if let Some((id, label)) = &form.known {
            let name = format!("Open {label}");
            if controls::button(ui, &name, &name, true, &p) {
                open = Some(id.clone());
            }
        }
    });
    ui.add_space(SPACE_4);
    let ready = can && !form.sending;
    let pressed = controls::primary(ui, "Add", "Add", ready, &p);
    ui.add_space(SPACE_12);
    if let Some(id) = open {
        page.open_source(&id);
    } else if (pressed || entered) && ready {
        submit(page, rows, &all);
    }
}
