//! Every player and website in four groups, with the filter over them.

use egui::{Align, Frame, Layout, Margin, Sense, Ui, Vec2};

use super::sources::{sources, Block, Source};
use super::{fields, widgets, Filter, PlayersPage, Sub};
use crate::app::rows::Rows;
use crate::catalog::SETTINGS;
use crate::controls;
use crate::cover::CoverCache;
use crate::model::UiAction;
use crate::store::{key, Change};
use crate::theme::{self, SPACE_12, SPACE_4};

const CELL: f32 = 190.0;
const GAP: f32 = 18.0;

/// The box that shows or hides one player, by whatever way its state is written.
pub fn source_check(ui: &mut Ui, rows: &mut Rows, source: &Source) {
    let p = rows.p;
    let name = format!("Show {} on Discord", source.spoken);
    let ignore = source
        .key()
        .map(|k| vec![source.section().to_string(), k.to_string(), "ignore".into()]);
    let running = rows.snapshot.is_running();
    let shown = match (&ignore, rows.snapshot.settings.as_ref()) {
        (Some(path), Some(settings)) if !running || rows.forms.is_sending(path) => {
            rows.forms.value(settings, path) != true
        }
        _ => source.shown,
    };
    let checked = shown && source.blocked.is_none();
    let busy = rows.snapshot.busy_players.contains(&source.id);
    let enabled = source.blocked.is_none() && !rows.readonly() && !busy;
    if !controls::check(ui, checked, enabled, &name, None, &p) {
        return;
    }
    if source.key().is_none() && !checked {
        PlayersPage::turn_on(rows, source);
    } else if running {
        rows.actions.push(UiAction::TogglePlayer {
            id: source.id.clone(),
            shown: !checked,
        });
    } else if let (Some(path), Some(settings)) = (ignore, rows.snapshot.settings.as_ref()) {
        let change = vec![Change::set(&path, checked)];
        let action = rows.forms.submit(settings, change, "Setting changed", true);
        rows.actions.push(action);
    }
}

fn bar(ui: &mut Ui, page: &mut PlayersPage, rows: &mut Rows) {
    let p = rows.p;
    let filters = [
        (Filter::All, ("All", "Show all players")),
        (Filter::Shown, ("Shown", "Only shown players")),
        (Filter::Hidden, ("Hidden", "Only hidden players")),
    ];
    ui.horizontal_wrapped(|ui| {
        ui.set_min_height(28.0);
        let options = filters.map(|(_, words)| words);
        let on = filters.iter().position(|(f, _)| *f == page.filter);
        if let Some(i) = controls::segments(ui, &options, on.unwrap_or(0), &p) {
            page.filter = filters[i].0;
        }
        let label = "Add a player or website";
        let text =
            ui.painter()
                .layout_no_wrap(label.to_owned(), crate::theme::font_regular(14.0), p.ink);
        let wide = text.size().x + 24.0;
        if wide > ui.available_size_before_wrap().x {
            ui.end_row();
        }
        ui.add_space((ui.available_size_before_wrap().x - wide).max(0.0));
        if controls::button(ui, label, label, !rows.readonly(), &p) {
            page.leave();
            page.sub = Sub::Add(Default::default());
        }
    });
    ui.add_space(SPACE_4);
}

fn notes(ui: &mut Ui, page: &mut PlayersPage, rows: &mut Rows, all: &[Source]) {
    let p = rows.p;
    if let Some(error) = &page.error {
        controls::error_line(ui, error, &p);
    }
    let websites = key("web_player_enabled");
    let off = rows
        .snapshot
        .settings
        .as_ref()
        .is_some_and(|s| rows.forms.value(s, &websites) == false);
    if off {
        let button = ("Turn on", "Turn website detection on", !rows.readonly());
        if widgets::note(ui, "Website detection is off.", Some(button), &p) {
            if let Some(settings) = rows.snapshot.settings.as_ref() {
                let change = vec![Change::set(&websites, true)];
                let action = rows.forms.submit(settings, change, "Setting changed", true);
                rows.actions.push(action);
            }
        }
    }
    if all.iter().any(|s| s.blocked == Some(Block::AllowedList)) {
        let button = ("Allowed players", "Allowed players", true);
        let text = "Greyed players are not on your allowed list.";
        if widgets::note(ui, text, Some(button), &p) {
            page.to_allowed = true;
        }
    }
    if all.iter().any(|s| s.blocked == Some(Block::Other)) {
        let text = "Your settings keep some greyed players off Discord.";
        widgets::note(ui, text, None, &p);
    }
}

fn cell(ui: &mut Ui, page: &mut PlayersPage, rows: &mut Rows, source: &Source) {
    let p = rows.p;
    ui.horizontal(|ui| {
        ui.set_min_height(30.0);
        ui.spacing_mut().item_spacing.x = 9.0;
        source_check(ui, rows, source);
        let (icon, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
        theme::draw_player_icon(ui, icon, &source.id, &source.label);
        let name = format!("{} settings", source.spoken);
        let dim = source.blocked.is_some();
        if widgets::name_button(ui, &source.label, &name, dim, &p) {
            page.open_settings(&source.id);
        }
    });
}

/// The short form under the player just added or turned on.
fn setup(
    ui: &mut Ui,
    page: &mut PlayersPage,
    rows: &mut Rows,
    covers: &mut CoverCache,
    s: &Source,
) {
    let p = rows.p;
    let frame = Frame::new().inner_margin(Margin {
        left: 25,
        right: 0,
        top: SPACE_4 as i8,
        bottom: SPACE_12 as i8,
    });
    let drawn = frame.show(ui, |ui| {
        ui.set_width(ui.available_width().min(620.0));
        let Some(key_name) = s.key().filter(|_| rows.snapshot.settings.is_some()) else {
            controls::hint(ui, "Loading…", &p);
            return;
        };
        let path = |field: &str| {
            vec![
                s.section().to_string(),
                key_name.to_string(),
                field.to_string(),
            ]
        };
        fields::name(ui, rows, s, &path("name"), "Name on Discord");
        fields::picture(ui, page, rows, covers, s, &path("icon"), "Icon");

        let app = path("app_id");
        let has_own = rows
            .snapshot
            .settings
            .as_ref()
            .and_then(|x| x.entry(&app))
            .is_some_and(|e| e.modified);
        let own = has_own || page.own_app.as_ref() == Some(&s.id);
        fields::labelled(ui, "Discord app", |ui| {
            let id = egui::Id::unique("own_app");
            let options = ["mprisence", "My own app, optional"];
            let enabled = !rows.readonly();
            let at = Some(usize::from(own));
            match controls::choice(ui, id, "Discord app", &options, at, enabled, &p) {
                Some(1) => page.own_app = Some(s.id.clone()),
                Some(_) => {
                    page.own_app = None;
                    if has_own {
                        rows.forms.drafts.remove(&app);
                        if let Some(settings) = rows.snapshot.settings.as_ref() {
                            let change = vec![Change::reset(&app)];
                            let action = rows.forms.submit(settings, change, "Reset", true);
                            rows.actions.push(action);
                        }
                    }
                }
                None => {}
            }
        });
        if own {
            if let Some(setting) = SETTINGS
                .iter()
                .find(|x| x.key.starts_with(s.section()) && x.key.ends_with("*.app_id"))
            {
                rows.row(ui, setting, &app, "Application ID");
            }
        }
        ui.horizontal(|ui| {
            if controls::button(ui, "Done", "Done", true, &p) {
                page.setup = None;
                page.field = None;
            }
            if controls::button(ui, "All settings", "All settings", true, &p) {
                page.open_settings(&s.id);
            }
        });
    });
    if std::mem::take(&mut page.scroll) {
        ui.scroll_to_rect(drawn.response.rect, Some(Align::BOTTOM));
    }
}

pub fn show(ui: &mut Ui, page: &mut PlayersPage, rows: &mut Rows, covers: &mut CoverCache) {
    let p = rows.p;
    bar(ui, page, rows);
    let all = sources(rows.snapshot);
    notes(ui, page, rows, &all);
    if all.is_empty() && rows.snapshot.settings.is_none() {
        controls::hint(ui, "Loading…", &p);
        return;
    }

    let fits = |s: &&Source| {
        let shown = s.shown && s.blocked.is_none();
        match page.filter {
            Filter::All => true,
            Filter::Shown => shown,
            Filter::Hidden => !shown,
        }
    };
    type Belongs = fn(&Source) -> bool;
    let groups: [(&str, Belongs); 4] = [
        ("Open now", |s| s.running),
        ("Added by you", |s| !s.running && !s.built_in),
        ("Websites", |s| !s.running && s.built_in && s.website),
        ("Players", |s| !s.running && s.built_in && !s.website),
    ];
    let listed: Vec<(&str, Vec<&Source>)> = groups
        .iter()
        .map(|(title, belongs)| {
            let found = all.iter().filter(|s| belongs(s)).filter(fits).collect();
            (*title, found)
        })
        .collect();

    let columns = (((ui.available_width() + GAP) / (CELL + GAP)) as usize).max(1);
    let width = (ui.available_width() - GAP * (columns - 1) as f32) / columns as f32;
    for (title, found) in &listed {
        if found.is_empty() {
            continue;
        }
        ui.add_space(SPACE_12);
        theme::heading(ui, title, &p);
        ui.add_space(SPACE_4);
        ui.spacing_mut().item_spacing.y = 0.0;
        for line in found.chunks(columns) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                for source in line {
                    ui.allocate_ui_with_layout(
                        Vec2::new(width, 30.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(width);
                            ui.push_id(&source.id, |ui| cell(ui, page, rows, source));
                        },
                    );
                    if !matches!(page.sub, Sub::List) {
                        break;
                    }
                }
            });
            if !matches!(page.sub, Sub::List) {
                return;
            }
            let open = line.iter().find(|s| page.setup.as_ref() == Some(&s.id));
            if let Some(source) = open {
                setup(ui, page, rows, covers, source);
                if !matches!(page.sub, Sub::List) {
                    return;
                }
            }
        }
    }
    if listed.iter().all(|(_, found)| found.is_empty()) {
        ui.add_space(SPACE_12);
        controls::hint(ui, "No players here.", &p);
    }
}
