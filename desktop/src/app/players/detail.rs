//! Every setting of one player or website, or of all of them.

use egui::{Ui, Vec2};

use super::sources::{sources, Block, Source};
use super::{allow, before, fields, patterns, widgets, Action, PlayersPage, Sub};
use crate::app::rows::Rows;
use crate::catalog::{lookup, Setting};
use crate::controls;
use crate::cover::CoverCache;
use crate::model::UiAction;
use crate::store::{key, Change};
use crate::theme::{SPACE_12, SPACE_4};

const WIDTH: f32 = 640.0;

fn path(section: &str, name: &str, field: &str) -> Vec<String> {
    vec![section.to_string(), name.to_string(), field.to_string()]
}

/// The catalog's row for one field, under its own label.
fn row(ui: &mut Ui, rows: &mut Rows, path: &[String], name: &str) {
    if let Some(setting) = lookup(path) {
        rows.row(ui, setting, path, name);
    }
}

fn label_of(path: &[String]) -> &'static str {
    lookup(path).map_or("", |s: &Setting| s.label)
}

fn rows_of(ui: &mut Ui, rows: &mut Rows, section: &str, name: &str, fields: &[&str]) {
    for field in fields {
        let path = path(section, name, field);
        row(ui, rows, &path, label_of(&path));
    }
}

/// The fields both scopes share, in the order of the page.
fn shared(
    ui: &mut Ui,
    page: &mut PlayersPage,
    rows: &mut Rows,
    covers: &mut CoverCache,
    source: &Source,
    name: &str,
) {
    let section = source.section();
    fields::name(ui, rows, source, &path(section, name, "name"), "Name");
    let middle = ["override_activity_type", "status_display_type", "show_icon"];
    rows_of(ui, rows, section, name, &middle);
    let icon = path(section, name, "icon");
    fields::picture(ui, page, rows, covers, source, &icon, label_of(&icon));
    if !source.website {
        rows_of(ui, rows, section, name, &["allow_streaming"]);
    }
    widgets::section(ui, "Discord app", &rows.p);
    rows_of(ui, rows, section, name, &["app_id"]);
    if !source.website {
        rows_of(ui, rows, section, name, &["use_app_name"]);
    }
}

fn every(
    ui: &mut Ui,
    page: &mut PlayersPage,
    rows: &mut Rows,
    covers: &mut CoverCache,
    website: bool,
) {
    let word = if website { "website" } else { "player" };
    let note = format!("A {word} with its own setting keeps it.");
    controls::hint(ui, &note, &rows.p);
    ui.add_space(SPACE_4);
    if rows.snapshot.settings.is_none() {
        controls::hint(ui, "Loading…", &rows.p);
        return;
    }
    let all = Source {
        id: format!("{}:default", if website { "web" } else { "player" }),
        label: format!("Every {word}"),
        spoken: format!("Every {word}"),
        website,
        running: false,
        title: None,
        shown: true,
        blocked: None,
        built_in: true,
        unseen: false,
    };
    if !website {
        rows_of(ui, rows, "player", "default", &["ignore_unmatched"]);
    }
    shared(ui, page, rows, covers, &all, "default");
}

fn notes(ui: &mut Ui, page: &mut PlayersPage, rows: &mut Rows, source: &Source) {
    let p = rows.p;
    if let Some(error) = &page.error {
        controls::error_line(ui, error, &p);
    }
    let writable = !rows.readonly();
    match source.blocked {
        Some(Block::AllowedList) => {
            let name = format!("Allow {}", source.label);
            let button = ("Allow and show", name.as_str(), writable);
            if widgets::note(ui, "Not on your allowed list", Some(button), &p) {
                allow(rows, source);
            }
        }
        Some(Block::WebsitesOff) => {
            let button = ("Turn on", "Turn website detection on", writable);
            if widgets::note(ui, "Website detection is off.", Some(button), &p) {
                if let Some(settings) = rows.snapshot.settings.as_ref() {
                    let change = vec![Change::set(&key("web_player_enabled"), true)];
                    let action = rows.forms.submit(settings, change, "Setting changed", true);
                    rows.actions.push(action);
                }
            }
        }
        None => {}
    }
    if source.unseen && source.website {
        let button = ("Set up", "Set up the browser extension", true);
        let text = "Not seen yet. Turn on Other websites in the browser extension, then play something there.";
        if widgets::note(ui, text, Some(button), &p) {
            rows.actions.push(UiAction::OpenBrowserHelp);
        }
    }
}

fn one(
    ui: &mut Ui,
    page: &mut PlayersPage,
    rows: &mut Rows,
    covers: &mut CoverCache,
    source: &Source,
) {
    let p = rows.p;
    notes(ui, page, rows, source);
    let Some(name) = source.key().map(str::to_string) else {
        if source.blocked.is_none() {
            let text = format!("Turn on {} to change its settings.", source.label);
            let spoken = format!("Turn on {}", source.label);
            let button = ("Turn on", spoken.as_str(), !rows.readonly());
            if widgets::note(ui, &text, Some(button), &p) {
                let id = source.id.clone();
                page.adding = Some(source.label.clone());
                PlayersPage::ask(rows, Action::TurnOn { id });
            }
        }
        return;
    };
    if rows.snapshot.settings.is_none() {
        controls::hint(ui, "Loading…", &p);
        return;
    }
    let section = source.section();
    let ignore = path(section, &name, "ignore");
    if source.blocked.is_some() {
        let label = label_of(&ignore);
        ui.horizontal(|ui| {
            controls::check(ui, false, false, label, Some(label), &p);
        });
        ui.add_space(SPACE_4);
    } else {
        row(ui, rows, &ignore, label_of(&ignore));
    }
    shared(ui, page, rows, covers, source, &name);

    widgets::section(ui, "How mprisence finds it", &p);
    let patterns_path = path(section, &name, "match_patterns");
    patterns::row(ui, page, rows, source, &patterns_path);
    if source.website {
        let suffix = path(section, &name, "title_suffix");
        fields::title(ui, page, rows, source, &suffix, label_of(&suffix));
        fields::lost(ui, page, rows, &patterns_path, &suffix);
    }
    if source.is_added() {
        remove(ui, page, rows, source);
    }
}

fn remove(ui: &mut Ui, page: &mut PlayersPage, rows: &mut Rows, source: &Source) {
    let p = rows.p;
    let enabled = !rows.readonly();
    ui.add_space(SPACE_12);
    let label = format!("Remove {}", source.label);
    if !page.ask_remove {
        if controls::button(ui, &label, &label, enabled, &p) {
            page.ask_remove = true;
        }
        return;
    }
    widgets::words(ui, &format!("{label} and its settings?"), 14.0, p.ink);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(8.0);
        let spoken = format!("Yes, remove {}", source.label);
        if controls::primary(ui, "Remove", &spoken, enabled, &p) {
            page.ask_remove = false;
            let paths: Vec<Vec<String>> = rows
                .snapshot
                .settings
                .iter()
                .flat_map(|s| s.entries())
                .filter(|e| e.modified && !e.secret)
                .filter(|e| {
                    e.path.len() == 3
                        && e.path[0] == source.section()
                        && Some(e.path[1].as_str()) == source.key()
                })
                .map(|e| e.path.clone())
                .collect();
            let undo = before(rows, &paths);
            PlayersPage::ask(
                rows,
                Action::Remove {
                    id: source.id.clone(),
                    label: source.label.clone(),
                    undo,
                },
            );
        }
        let spoken = format!("Keep {}", source.label);
        if controls::button(ui, "Keep", &spoken, true, &p) {
            page.ask_remove = false;
        }
    });
}

pub fn show(ui: &mut Ui, page: &mut PlayersPage, rows: &mut Rows, covers: &mut CoverCache) {
    let p = rows.p;
    let Sub::Source {
        id,
        website,
        every: all_of_them,
    } = &page.sub
    else {
        return;
    };
    let (id, website, all_of_them) = (id.clone(), *website, *all_of_them);
    ui.set_max_width(ui.available_width().min(WIDTH));
    let source = id
        .as_ref()
        .and_then(|id| sources(rows.snapshot).into_iter().find(|s| s.id == *id));
    let word = if website { "Website" } else { "Player" };
    let title = if all_of_them && id.is_none() {
        format!("Every {}", word.to_lowercase())
    } else {
        format!("{word} settings")
    };
    if widgets::page_head(ui, &title, &p) {
        rows.commit_numbers();
        page.leave();
        return;
    }
    if let Some(source) = &source {
        let only = format!("Only {}", source.label);
        let each = format!("Every {}", source.word());
        let options = [(only.as_str(), only.as_str()), (&each, &each)];
        if let Some(i) = widgets::segments(ui, &options, usize::from(all_of_them), &p) {
            page.sub = Sub::Source {
                id: id.clone(),
                website,
                every: i == 1,
            };
            page.editor = None;
            page.field = None;
            page.ask_remove = false;
            return;
        }
        ui.add_space(SPACE_4);
    }
    if all_of_them {
        every(ui, page, rows, covers, website);
    } else if let Some(source) = source {
        one(ui, page, rows, covers, &source);
    } else {
        // What was just added shows once the list is read again.
        controls::hint(ui, "Loading…", &p);
    }
}
