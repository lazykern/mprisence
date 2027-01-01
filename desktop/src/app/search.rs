//! One search over every setting, shown in place of the page.

use std::ops::Range;

use egui::accesskit::Role;
use egui::text::{LayoutJob, TextFormat};
use egui::{Align, Id, Layout, RichText, Sense, Shape, Ui, Vec2, WidgetInfo};

use super::rows::Rows;
use crate::bidi::reorder_for_display;
use crate::catalog::{Home, Kind, Setting, SETTINGS};
use crate::controls;
use crate::model::{PlayerRow, UiAction};
use crate::store::{key, Change, Settings};
use crate::theme::{self, SPACE_12, SPACE_4, SPACE_8};

const WIDTH: f32 = 640.0;
const SHOWN: usize = 8;
const OFTEN: [&str; 6] = [
    "player.default.status_display_type",
    "template.details",
    "player.default.show_icon",
    "cover.provider.provider",
    "player.default.ignore_unmatched",
    "app.login",
];

#[derive(Debug, Default)]
pub struct Search {
    pub open: bool,
    pub text: String,
    /// The player or website whose settings were asked for.
    pub leads: Option<String>,
    all: bool,
    /// Down was pressed in the box.
    pub enter_results: bool,
}

impl Search {
    pub fn close(&mut self) {
        *self = Self::default();
    }

    pub fn start(&mut self, words: &str) {
        self.close();
        self.open = true;
        self.text = words.to_string();
    }
}

/// A player or website the search can name.
#[derive(Debug, Clone)]
pub struct Source {
    pub id: String,
    pub label: String,
    section: &'static str,
    key: String,
    row: Option<PlayerRow>,
}

impl Source {
    fn path(&self, field: &str) -> Vec<String> {
        vec![
            self.section.to_string(),
            self.key.clone(),
            field.to_string(),
        ]
    }

    fn word(&self) -> &'static str {
        if self.section == "web_player" {
            "Website"
        } else {
            "Player"
        }
    }
}

/// Open ones first, then every other one the settings name.
pub fn sources(settings: Option<&Settings>, players: &[PlayerRow]) -> Vec<Source> {
    let mut out: Vec<Source> = Vec::new();
    let mut listed: Vec<&PlayerRow> = players.iter().collect();
    listed.sort_by_key(|p| !p.running);
    for row in listed {
        let Some((kind, name)) = row.id.split_once(':') else {
            continue;
        };
        let section = match kind {
            "player" => "player",
            "web" => "web_player",
            _ => continue,
        };
        out.push(Source {
            id: row.id.clone(),
            label: row.name.clone(),
            section,
            key: name.to_string(),
            row: Some(row.clone()),
        });
    }
    let Some(settings) = settings else {
        return out;
    };
    for entry in settings.entries() {
        let [section, name, field] = entry.path.as_slice() else {
            continue;
        };
        let (section, kind) = match section.as_str() {
            "player" => ("player", "player"),
            "web_player" => ("web_player", "web"),
            _ => continue,
        };
        if field != "name" || name == "default" {
            continue;
        }
        let id = format!("{kind}:{name}");
        if out.iter().any(|s| s.id == id) {
            continue;
        }
        let label = settings.current(&entry.path);
        out.push(Source {
            id,
            label: label.as_str().unwrap_or(name).to_string(),
            section,
            key: name.clone(),
            row: None,
        });
    }
    out
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

fn starts(text: &str, token: &str) -> bool {
    words(text).iter().any(|w| w.starts_with(token))
}

pub fn place(setting: &Setting, path: &[String]) -> String {
    match setting.home {
        Home::General => "Settings, General".into(),
        Home::PlayersAndWebsites => "Settings, Players and websites".into(),
        Home::CoverFiles => "Settings, Cover files".into(),
        Home::Updates => "Settings, Updates".into(),
        Home::Card(part) => format!(
            "Card, {}",
            match part {
                "first" | "second" | "third" => "Text",
                "icon" => "Player icon",
                "name" => "Name and activity",
                "time" => "Time",
                _ => "Cover",
            }
        ),
        Home::Source if path.first().is_some_and(|s| s == "web_player") => "Every website".into(),
        Home::Source => "Every player".into(),
    }
}

/// Lower is a better match. `None` when the word is nowhere.
fn rank(token: &str, setting: &Setting, place: &str) -> Option<u32> {
    if starts(setting.label, token) {
        return Some(0);
    }
    if starts(setting.alias, token) {
        return Some(1);
    }
    if starts(place, token) {
        return Some(2);
    }
    let long = token.chars().count() > 3;
    if long && setting.key.contains(token) {
        return Some(3);
    }
    let options = match setting.kind {
        Kind::Choice(options) => options
            .iter()
            .map(|(_, l)| *l)
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    };
    (long && (starts(setting.help, token) || starts(&options, token))).then_some(4)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpAction {
    MakeProblemReport,
}

#[derive(Debug, Default)]
pub struct Found {
    pub sources: Vec<Source>,
    /// Settings of one player, as in "vlc icon".
    pub of_one: Vec<(Source, &'static Setting)>,
    pub settings: Vec<(&'static Setting, Vec<String>)>,
    pub help: Vec<HelpAction>,
}

/// Every setting that is not one player's own.
fn general() -> impl Iterator<Item = (&'static Setting, Vec<String>)> {
    SETTINGS.iter().flat_map(|setting| {
        if setting.home != Home::Source {
            return vec![(setting, key(setting.key))];
        }
        let path = key(&setting.key.replace('*', "default"));
        if crate::catalog::has_no_control(&path) {
            Vec::new()
        } else {
            vec![(setting, path)]
        }
    })
}

fn of_source(source: &Source) -> impl Iterator<Item = &'static Setting> + '_ {
    let prefix = format!("{}.*.", source.section);
    SETTINGS.iter().filter(move |s| s.key.starts_with(&prefix))
}

pub fn find(text: &str, all: &[Source]) -> Found {
    let tokens = tokens(text);
    let mut found = Found::default();
    if tokens.is_empty() {
        return found;
    }
    let names = |s: &Source, t: &str| {
        starts(&format!("{} {}", s.label, s.key), t)
            || (!t.is_ascii() && s.label.to_lowercase().contains(t))
    };
    found.sources = all
        .iter()
        .filter(|s| {
            tokens.iter().all(|t| {
                names(s, t)
                    || s.row
                        .as_ref()
                        .and_then(|r| r.title.as_ref())
                        .is_some_and(|title| title.to_lowercase().contains(t))
            })
        })
        .cloned()
        .collect();

    if tokens
        .iter()
        .all(|token| starts("report a problem make a report help", token))
    {
        found.help.push(HelpAction::MakeProblemReport);
    }

    let mut ranked: Vec<(u32, &'static Setting, Vec<String>)> = general()
        .filter_map(|(setting, path)| {
            let place = place(setting, &path);
            let total = tokens
                .iter()
                .map(|t| rank(t, setting, &place))
                .sum::<Option<u32>>()?;
            // One player's defaults come after a setting matching as well.
            let weight = total * 2 + u32::from(setting.home == Home::Source);
            Some((weight, setting, path))
        })
        .collect();
    ranked.sort_by_key(|(weight, ..)| *weight);
    found.settings = ranked.into_iter().map(|(_, s, p)| (s, p)).collect();

    if tokens.len() > 1 && found.sources.is_empty() {
        for source in all {
            let rest: Vec<&String> = tokens.iter().filter(|t| !names(source, t)).collect();
            if rest.is_empty() || rest.len() == tokens.len() {
                continue;
            }
            for setting in of_source(source) {
                let fits = rest
                    .iter()
                    .all(|t| rank(t, setting, "").is_some_and(|r| r < 3));
                if fits {
                    found.of_one.push((source.clone(), setting));
                }
            }
        }
    }
    found
}

fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Where a lowercase word sits in the text. Latin words only match at a word start.
fn matched(text: &str, token: &str) -> Option<Range<usize>> {
    if token.len() < 2 && token.is_ascii() {
        return None;
    }
    let mut before = ' ';
    text.char_indices().find_map(|(start, first)| {
        let inside = token.is_ascii() && before.is_ascii_alphanumeric();
        before = first;
        if inside {
            return None;
        }
        let mut rest = text[start..].chars();
        let mut end = start;
        for wanted in token.chars() {
            let found = rest.next()?;
            if !found.to_lowercase().eq([wanted]) {
                return None;
            }
            end += found.len_utf8();
        }
        Some(start..end)
    })
}

/// The text with the first searched word found in it set in bold.
fn marked(ui: &Ui, text: &str, tokens: &[String], p: &theme::Palette) -> LayoutJob {
    let plain = TextFormat::simple(theme::font_regular(14.0), p.ink);
    let bold = TextFormat::simple(theme::font_semibold(ui.ctx(), 14.0), p.ink);
    let mut job = LayoutJob::default();
    match tokens.iter().find_map(|t| matched(text, t)) {
        Some(at) => {
            job.append(&text[..at.start], 0.0, plain.clone());
            job.append(&text[at.clone()], 0.0, bold);
            job.append(&text[at.end..], 0.0, plain);
        }
        None => job.append(text, 0.0, plain),
    }
    job
}

/// A title over a dim line. With a name the pair is one button.
fn entry(
    ui: &mut Ui,
    title: LayoutJob,
    caption: &str,
    name: Option<&str>,
    p: &theme::Palette,
) -> bool {
    let backdrop = ui.painter().add(Shape::Noop);
    let words = ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add(egui::Label::new(title).wrap().selectable(false));
        let small = RichText::new(caption)
            .font(theme::font_regular(13.0))
            .color(p.dim);
        ui.add(egui::Label::new(small).wrap().selectable(false));
    });
    let Some(name) = name else {
        return false;
    };
    let rect = words.response.rect;
    let button = ui.interact(rect, Id::unique(("result", name)), Sense::click());
    button.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    controls::named(ui, &button, name);
    if button.hovered() {
        ui.painter()
            .set(backdrop, Shape::rect_filled(rect.expand(3.0), 4, p.hov));
    }
    if button.has_focus() {
        theme::draw_focus_ring(ui, rect, 4.0, p);
    }
    button.clicked()
}

/// One setting among the results. Whatever has no page yet is changed right here.
fn result(
    ui: &mut Ui,
    rows: &mut Rows,
    setting: &'static Setting,
    path: &[String],
    name: &str,
    place: &str,
    tokens: &[String],
) -> bool {
    let p = rows.p;
    let mut open_page = false;
    let checkable = matches!(
        setting.kind,
        Kind::Bool | Kind::Shown | Kind::Login | Kind::Tray
    );
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = SPACE_8;
        ui.allocate_ui_with_layout(
            Vec2::new(16.0, 20.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(16.0);
                if checkable {
                    rows.check(ui, setting, path, name, None);
                }
            },
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let title = marked(ui, setting.label, tokens, &p);
            let link = setting
                .has_page()
                .then(|| format!("Show {name} in Settings"));
            open_page = entry(ui, title, place, link.as_deref(), &p);
            ui.spacing_mut().item_spacing.y = SPACE_4;
            if !checkable {
                ui.add_space(SPACE_4);
                rows.control(ui, setting, path, name);
            }
            rows.under(ui, setting, path, 0.0);
        });
    });
    ui.add_space(SPACE_8);
    open_page
}

fn source_row(
    ui: &mut Ui,
    rows: &mut Rows,
    search: &mut Search,
    source: &Source,
    tokens: &[String],
) {
    let p = rows.p;
    ui.horizontal(|ui| {
        ui.set_min_height(32.0);
        let ignore = source.path("ignore");
        let settings = rows.snapshot.settings.as_ref();
        let shown = match &source.row {
            Some(row) => row.shown,
            None => settings.is_some_and(|s| rows.forms.value(s, &ignore) != true),
        };
        let blocked = source.row.as_ref().is_some_and(PlayerRow::is_locked);
        let enabled = !rows.readonly() && !blocked;
        let name = format!("Show {} on Discord", source.label);
        if controls::check(ui, shown, enabled, &name, None, &p) {
            match (&source.row, rows.snapshot.is_running()) {
                (Some(row), true) => rows.actions.push(UiAction::TogglePlayer {
                    id: row.id.clone(),
                    shown: !shown,
                }),
                _ => {
                    if let Some(settings) = settings {
                        let change = vec![Change::set(&ignore, shown)];
                        let action = rows.forms.submit(settings, change, "Setting changed", true);
                        rows.actions.push(action);
                    }
                }
            }
        }
        let (icon, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
        theme::draw_player_icon(ui, icon, &source.id, &source.label);
        let label = reorder_for_display(&source.label).into_owned();
        let title = marked(ui, &label, tokens, &p);
        let name = format!("{} settings", source.label);
        if entry(ui, title, source.word(), Some(&name), &p) {
            search.leads = Some(source.id.clone());
        }
    });
}

fn subheading(ui: &mut Ui, rows: &Rows, title: &str) {
    ui.add_space(SPACE_8);
    theme::heading(ui, title, &rows.p);
    ui.add_space(SPACE_4);
}

/// Returns the setting a result asks to see on the Settings page.
pub fn show(ui: &mut Ui, rows: &mut Rows, search: &mut Search) -> Option<Vec<String>> {
    let mut open_page = None;
    ui.set_max_width(ui.available_width().min(WIDTH));
    ui.spacing_mut().item_spacing = Vec2::new(SPACE_8, SPACE_4);
    let all = sources(rows.snapshot.settings.as_ref(), &rows.snapshot.players);
    if search.text.trim().is_empty() {
        subheading(ui, rows, "Often changed");
        for dotted in OFTEN {
            let path = key(dotted);
            let Some(setting) = crate::catalog::lookup(&path) else {
                continue;
            };
            let place = place(setting, &path);
            if result(ui, rows, setting, &path, setting.label, &place, &[]) {
                open_page = Some(path);
            }
        }
        ui.add_space(SPACE_12);
        controls::hint(ui, "“vlc icon” finds the icon setting of VLC.", &rows.p);
        return open_page;
    }

    let found = find(&search.text, &all);
    let tokens = tokens(&search.text);
    let (max_sources, max) = if search.all {
        (usize::MAX, usize::MAX)
    } else {
        (6, SHOWN)
    };
    if !found.sources.is_empty() {
        subheading(ui, rows, "Players and websites");
        for source in found.sources.iter().take(max_sources) {
            source_row(ui, rows, search, source, &tokens);
        }
    }
    if !found.of_one.is_empty() {
        subheading(ui, rows, "Settings for one player");
        for (source, setting) in found.of_one.iter().take(max) {
            let field = setting.key.rsplit('.').next().unwrap_or_default();
            let path = source.path(field);
            let name = format!("{}: {}", source.label, setting.label);
            result(ui, rows, setting, &path, &name, &source.label, &tokens);
        }
    }
    if !found.settings.is_empty() {
        subheading(ui, rows, "Settings");
        for (setting, path) in found.settings.iter().take(max) {
            let place = place(setting, path);
            // Several labels repeat between every player and every website.
            let name = if setting.home == Home::Source {
                format!("{place}: {}", setting.label)
            } else {
                setting.label.to_string()
            };
            if result(ui, rows, setting, path, &name, &place, &tokens) {
                open_page = Some(path.clone());
            }
        }
    }
    if !found.help.is_empty() {
        subheading(ui, rows, "Help");
        for action in &found.help {
            match action {
                HelpAction::MakeProblemReport => {
                    if controls::button(ui, "Make a report", "Make a report", true, &rows.p) {
                        rows.actions.push(UiAction::MakeProblemReport);
                    }
                }
            }
        }
    }
    let total = found.sources.len() + found.of_one.len() + found.settings.len() + found.help.len();
    let cut =
        found.settings.len() > max || found.of_one.len() > max || found.sources.len() > max_sources;
    if cut {
        let label = format!("Show all {total}");
        if controls::button(ui, &label, &label, true, &rows.p) {
            search.all = true;
        }
    }
    if total == 0 {
        ui.label(format!("Nothing matches “{}”.", search.text.trim()));
    }
    open_page
}

#[cfg(test)]
mod tests {
    use super::matched;

    #[test]
    fn the_match_to_embolden_starts_a_word() {
        assert_eq!(matched("VLC Media Player", "med"), Some(4..7));
        assert_eq!(matched("Show the player icon", "how"), None);
        assert_eq!(matched("Show the player icon", "i"), None);
        assert_eq!(matched("Música", "mús"), Some(0..4));
    }
}
