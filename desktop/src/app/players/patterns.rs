//! How a player or website is recognised, with help writing each pattern.

use std::collections::BTreeMap;

use egui::text::{LayoutJob, TextFormat};
use egui::{Id, RichText, Ui, Vec2};

use super::backend::PatternTest;
use super::fields::labelled;
use super::pattern::{self, How, Parts, Target};
use super::sources::{sources, Source};
use super::{widgets, Action, PlayersPage};
use crate::app::forms::Ask;
use crate::app::rows::Rows;
use crate::catalog::Setting;
use crate::controls::{self, Field, Mark};
use crate::store::Change;
use crate::theme::{self, SPACE_4, SPACE_8};

/// Typing pauses this long before a pattern is tried.
const PAUSE: f64 = 0.3;
const SHOWN: usize = 4;

#[derive(Debug, Default)]
pub struct Editor {
    path: Vec<String>,
    index: Option<usize>,
    pub parts: Parts,
    /// The pattern as written, kept when nothing was changed.
    raw: Option<(String, Parts)>,
    typed_at: f64,
    focus: bool,
    /// An entry of `allowed_players`.
    allowed: bool,
}

impl Editor {
    fn new(path: &[String], index: Option<usize>, raw: Option<&str>, website: bool) -> Self {
        let parts = match raw {
            Some(raw) => pattern::parse(raw, website),
            None => Parts {
                how: if website { How::Has } else { How::Is },
                ..Default::default()
            },
        };
        Self {
            path: path.to_vec(),
            index,
            raw: raw.map(|r| (r.to_string(), parts.clone())),
            parts,
            typed_at: 0.0,
            focus: true,
            allowed: false,
        }
    }

    /// Saving replaces the item at a place in the list, which a mended file may
    /// have given to another one.
    pub(super) fn replaces_an_item(&self) -> bool {
        self.index.is_some()
    }

    /// The setting whose typed pattern closing the window would lose.
    pub(super) fn unsaved(&self) -> Option<&[String]> {
        let changed = match &self.raw {
            Some((_, was)) => *was != self.parts,
            None => !self.parts.text.trim().is_empty(),
        };
        changed.then_some(self.path.as_slice())
    }

    fn for_allowed(path: &[String], index: Option<usize>, raw: Option<&str>) -> Self {
        let mut editor = Self::new(path, index, None, false);
        if let Some(raw) = raw {
            editor.parts = pattern::parse_allowed(raw);
            editor.raw = Some((raw.to_string(), editor.parts.clone()));
        }
        editor.allowed = true;
        editor
    }

    fn pattern(&self, website: bool) -> String {
        if let Some((raw, was)) = &self.raw {
            if *was == self.parts {
                return raw.clone();
            }
        }
        let mut parts = self.parts.clone();
        if website && parts.how != How::Regex {
            parts.text = host_of(&parts.text);
        }
        parts.make(website)
    }
}

/// A pasted link names its site.
pub fn host_of(text: &str) -> String {
    let text = text.trim();
    let rest = text.split_once("://").map_or(text, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    host.to_ascii_lowercase()
}

#[derive(Debug, Default)]
pub struct Tests {
    results: BTreeMap<(&'static str, String), Option<Result<PatternTest, String>>>,
    open: Vec<(String, bool)>,
}

impl Tests {
    /// What matched is only true of what was open then.
    pub fn watch(&mut self, rows: &Rows) {
        let open: Vec<(String, bool)> = rows
            .snapshot
            .players
            .iter()
            .filter(|p| p.running)
            .map(|p| (p.id.clone(), p.running))
            .collect();
        if open != self.open {
            self.open = open;
            self.results.clear();
        }
    }

    pub fn answered(
        &mut self,
        kind: &'static str,
        pattern: String,
        result: Result<PatternTest, String>,
    ) {
        self.results.insert((kind, pattern), Some(result));
    }

    pub fn get(&self, kind: &'static str, pattern: &str) -> Option<&PatternTest> {
        let found = self.results.get(&(kind, pattern.to_string()))?;
        found.as_ref()?.as_ref().ok()
    }

    fn ask(&mut self, rows: &mut Rows, kind: &'static str, pattern: &str) {
        if !rows.snapshot.is_running() {
            return;
        }
        let key = (kind, pattern.to_string());
        if self.results.contains_key(&key) {
            return;
        }
        self.results.insert(key, None);
        let pattern = pattern.to_string();
        PlayersPage::ask(rows, Action::TestPattern { kind, pattern });
    }
}

fn saved_entry(target: Target) -> bool {
    matches!(target, Target::Player | Target::Website)
}

fn kind_of(website: bool) -> &'static str {
    if website {
        "website"
    } else {
        "player"
    }
}

fn matches_line(ui: &mut Ui, rows: &Rows, test: &PatternTest, website: bool) {
    let p = rows.p;
    if test.matches.is_empty() {
        let word = if website { "website" } else { "player" };
        controls::hint(ui, &format!("No open {word} matches."), &p);
        return;
    }
    let names: Vec<&str> = test
        .matches
        .iter()
        .take(4)
        .map(|m| m.name.as_str())
        .collect();
    let more = test.matches.len().saturating_sub(4);
    let tail = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    controls::hint(ui, &format!("Matches {}{tail}", names.join(", ")), &p);
}

/// Names that are open now and can be taken as they are.
fn ready(rows: &Rows, website: bool, target: Target) -> Vec<String> {
    let mut out = Vec::new();
    if matches!(target, Target::Player | Target::Website) {
        return out;
    }
    for source in sources(rows.snapshot).iter().filter(|s| s.running) {
        if source.website != website {
            continue;
        }
        let text = if website {
            match source.id.strip_prefix("new-web:") {
                Some(host) => Some(host.to_string()),
                None => first_address(rows, source),
            }
        } else if let Some(bus) = source.id.strip_prefix("new-player:bus:") {
            (target != Target::Identity).then(|| bus.to_string())
        } else {
            (target != Target::Bus).then(|| source.label.clone())
        };
        out.extend(text.filter(|t| !out.contains(t)));
    }
    out
}

fn first_address(rows: &Rows, source: &Source) -> Option<String> {
    let settings = rows.snapshot.settings.as_ref()?;
    let path = vec![
        "web_player".to_string(),
        source.key()?.to_string(),
        "match_patterns".to_string(),
    ];
    let value = settings.current(&path);
    let first = value.as_array()?.first()?.as_str()?;
    (!first.contains(['*', '?', ':'])).then(|| first.to_string())
}

/// The selects, the text and everything said about it.
pub fn inputs(
    ui: &mut Ui,
    rows: &mut Rows,
    tests: &mut Tests,
    editor: &mut Editor,
    website: bool,
    enabled: bool,
) -> bool {
    let p = rows.p;
    let now = ui.input(|i| i.time);
    let mut entered = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(7.0);
        if !website {
            let mut targets = Target::ALL.to_vec();
            if !targets.contains(&editor.parts.target) {
                targets.push(editor.parts.target);
            }
            let labels: Vec<&str> = targets.iter().map(|t| t.label()).collect();
            let at = targets.iter().position(|t| *t == editor.parts.target);
            let id = Id::unique("pattern_target");
            let name = "What to look at";
            if let Some(i) = controls::choice(ui, id, name, &labels, at, enabled, &p) {
                editor.parts.target = targets[i];
                editor.typed_at = now;
            }
        }
        let mut hows = vec![How::Is, How::Has, How::Starts];
        if editor.parts.how == How::Wild {
            hows.push(How::Wild);
        }
        hows.push(How::Regex);
        let labels: Vec<&str> = hows.iter().map(|h| h.label()).collect();
        let at = hows.iter().position(|h| *h == editor.parts.how);
        let id = Id::unique("pattern_how");
        if let Some(i) = controls::choice(ui, id, "How to compare", &labels, at, enabled, &p) {
            editor.parts.how = hows[i];
            editor.typed_at = now;
        }
        let hint = match editor.parts.how {
            _ if website => "Such as nts.live",
            How::Regex => "Such as ^vlc.*",
            _ => "Such as vlc",
        };
        let edited = Field {
            id: Id::unique("pattern_text"),
            name: "Text to compare",
            hint,
            width: ui.available_width().clamp(170.0, 300.0),
            enabled,
            password: false,
            lines: 1,
        }
        .show(ui, &mut editor.parts.text);
        if std::mem::take(&mut editor.focus) {
            edited.response.request_focus();
        }
        if edited.changed {
            editor.typed_at = now;
        }
        entered = edited.entered;
    });

    if editor.parts.how != How::Regex && editor.parts.text.is_empty() {
        let found = ready(rows, website, editor.parts.target);
        if !found.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(6.0);
                ui.label(RichText::new("Open now").color(p.dim));
                for text in found {
                    let name = format!("Use {text}");
                    if controls::button(ui, &text, &name, enabled, &p) {
                        editor.parts.text = text.clone();
                        editor.typed_at = now - PAUSE;
                    }
                }
            });
        }
    }

    if let Some((message, fix)) = editor.parts.error() {
        widgets::warning(ui, &message, &p);
        if let Some((label, text)) = fix {
            if controls::button(ui, label, label, enabled, &p) {
                editor.parts.text = text;
                editor.typed_at = now;
            }
        }
    } else if !editor.parts.text.trim().is_empty() && !saved_entry(editor.parts.target) {
        let pattern = editor.pattern(website);
        let kind = kind_of(website);
        if now - editor.typed_at >= PAUSE {
            tests.ask(rows, kind, &pattern);
        } else {
            let wait = std::time::Duration::from_secs_f64(PAUSE);
            ui.ctx().request_repaint_after(wait);
        }
        if let Some(test) = tests.get(kind, &pattern) {
            matches_line(ui, rows, test, website);
        }
    }
    let by_bus = matches!(editor.parts.target, Target::Any | Target::Bus);
    if !website && by_bus && editor.parts.how != How::Regex {
        controls::hint(
            ui,
            "The D-Bus name is the short name a player gives the desktop, such as vlc.",
            &p,
        );
    }
    if let Some((message, fix)) = editor.parts.warning(website) {
        widgets::warning(ui, message, &p);
        if let Some((label, text)) = fix {
            if controls::button(ui, label, label, enabled, &p) {
                editor.parts.text = text;
                editor.typed_at = now;
            }
        }
    }
    entered
}

/// What the add form starts with.
pub fn blank() -> Editor {
    let mut editor = Editor::new(&[], None, None, false);
    editor.focus = false;
    editor
}

/// The pattern the add form will write, once nothing is wrong with it.
pub fn written(editor: &Editor) -> Option<String> {
    let typed = !editor.parts.text.trim().is_empty();
    (typed && editor.parts.error().is_none()).then(|| editor.pattern(false))
}

fn save(rows: &mut Rows, path: &[String], items: Vec<String>, said: &str) {
    let Some(settings) = rows.snapshot.settings.as_ref() else {
        return;
    };
    let changes = vec![Change::set(path, items)];
    let action = rows.forms.submit(settings, changes, said, true);
    rows.actions.push(action);
}

pub fn row(ui: &mut Ui, page: &mut PlayersPage, rows: &mut Rows, source: &Source, path: &[String]) {
    let Some(settings) = rows.snapshot.settings.as_ref() else {
        return;
    };
    let p = rows.p;
    let website = source.website;
    let items: Vec<String> =
        serde_json::from_value::<Vec<String>>(rows.forms.value(settings, path)).unwrap_or_default();
    let modified = settings.entry(path).is_some_and(|e| e.modified);
    let empty_is_key = items.is_empty() && !website;
    let can = !rows.readonly();
    let label = if website {
        "Web addresses"
    } else {
        "Recognise it by"
    };
    let thing = if website { "the address" } else { "the name" };
    let full = page.show_all.as_deref() == Some(path);
    let mut next = None;
    let mut open = None;
    let mut close = false;
    labelled(ui, label, |ui| {
        let editing = page
            .editor
            .as_ref()
            .filter(|e| e.path == path)
            .map(|e| e.index);
        for (i, item) in items.iter().enumerate() {
            if !full && i >= SHOWN && editing != Some(Some(i)) {
                break;
            }
            if editing == Some(Some(i)) {
                open_editor(
                    ui,
                    &mut page.editor,
                    &mut page.tests,
                    rows,
                    &items,
                    website,
                    &mut next,
                    &mut close,
                );
                continue;
            }
            let words = pattern::words(&pattern::parse(item, website), website);
            let tried = pattern::is_broad(item).then(|| (kind_of(website), item.as_str()));
            let pen = format!("Change {thing} {item}");
            let remove = format!("Remove {thing} {item}");
            let names = (pen.as_str(), remove.as_str());
            match item_row(ui, rows, &mut page.tests, words, tried, names, can) {
                Some(Clicked::Change) => open = Some((Some(i), Some(item.clone()))),
                Some(Clicked::Remove) => {
                    let mut left = items.clone();
                    left.remove(i);
                    next = Some(left);
                }
                None => {}
            }
        }
        if empty_is_key {
            let name = source.key().unwrap_or_default();
            let text = format!("While this is empty, mprisence looks for “{name}”.");
            controls::hint(ui, &text, &p);
        }
        if items.len() > SHOWN && !full {
            let all = format!("Show all {}", items.len());
            if controls::button(ui, &all, &all, true, &p) {
                page.show_all = Some(path.to_vec());
            }
        }
        if editing == Some(None) {
            open_editor(
                ui,
                &mut page.editor,
                &mut page.tests,
                rows,
                &items,
                website,
                &mut next,
                &mut close,
            );
        } else {
            ui.horizontal_wrapped(|ui| {
                let add = if website {
                    "Add an address"
                } else {
                    "Add a name"
                };
                if controls::button(ui, &format!("+ {add}"), add, can, &p) {
                    open = Some((None, None));
                }
                if modified && !source.is_added() && can {
                    let spoken = format!("Reset {label}");
                    if controls::button(ui, "Reset", &spoken, true, &p) {
                        if let Some(settings) = rows.snapshot.settings.as_ref() {
                            let change = vec![Change::reset(path)];
                            let action = rows.forms.submit(settings, change, "Reset", true);
                            rows.actions.push(action);
                        }
                    }
                }
            });
        }
        if let Some(error) = rows.forms.errors.get(path) {
            controls::error_line(ui, error, &p);
        }
        ui.add_space(SPACE_8 - SPACE_4);
    });
    if close {
        page.editor = None;
    }
    if let Some((index, raw)) = open {
        page.editor = Some(Editor::new(path, index, raw.as_deref(), website));
        page.field = None;
    }
    if let Some(items) = next {
        page.editor = None;
        save(rows, path, items, &format!("{label} changed"));
    }
}

enum Clicked {
    Change,
    Remove,
}

/// One saved pattern in words, with what it matches when that is worth saying.
fn item_row(
    ui: &mut Ui,
    rows: &mut Rows,
    tests: &mut Tests,
    (lead, value): (String, String),
    tried: Option<(&'static str, &str)>,
    (pen, remove): (&str, &str),
    can: bool,
) -> Option<Clicked> {
    let p = rows.p;
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = SPACE_4;
        let room = ui.available_width() - 2.0 * 24.0 - 2.0 * SPACE_4;
        ui.allocate_ui_with_layout(
            Vec2::new(room, 24.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(room);
                let mut job = LayoutJob::default();
                let font = theme::font_regular(14.0);
                job.append(&lead, 0.0, TextFormat::simple(font, p.ink));
                let font = theme::font_semibold(ui.ctx(), 14.0);
                job.append(&value, 0.0, TextFormat::simple(font, p.ink));
                ui.add(egui::Label::new(job).wrap());
                if let Some((kind, pattern)) = tried {
                    tests.ask(rows, kind, pattern);
                    if let Some(test) = tests.get(kind, pattern) {
                        matches_line(ui, rows, test, kind == "website");
                    }
                }
            },
        );
        if widgets::pen_button(ui, pen, can, &p) {
            clicked = Some(Clicked::Change);
        }
        if controls::mark_button(ui, Mark::Remove, remove, can, &p) {
            clicked = Some(Clicked::Remove);
        }
    });
    clicked
}

#[derive(Debug, Default)]
pub struct AllowedHelp {
    editor: Option<Editor>,
    pub(super) tests: Tests,
}

impl AllowedHelp {
    pub(in crate::app) fn unsaved(&self) -> Option<&[String]> {
        self.editor.as_ref()?.unsaved()
    }

    pub fn close(&mut self) {
        self.editor = None;
    }
}

/// The allowed players of the Settings page, written with the same help.
pub(crate) fn allowed(
    ui: &mut Ui,
    rows: &mut Rows,
    setting: &Setting,
    path: &[String],
    name: &str,
    items: Vec<String>,
) {
    let mut help = std::mem::take(&mut rows.forms.allowed);
    help.tests.watch(rows);
    allowed_list(ui, rows, &mut help, setting, path, name, items);
    rows.forms.allowed = help;
}

fn allowed_list(
    ui: &mut Ui,
    rows: &mut Rows,
    help: &mut AllowedHelp,
    setting: &Setting,
    path: &[String],
    name: &str,
    items: Vec<String>,
) {
    let p = rows.p;
    let can = rows.enabled(setting, path);
    let mut open = None;
    let mut next = None;
    let mut close = false;
    if items.is_empty() && help.editor.is_none() {
        ui.horizontal_wrapped(|ui| {
            ui.label("All players and websites");
            let label = "Allow only some";
            if controls::button(ui, label, label, can, &p) {
                open = Some((None, None));
            }
            rows.reset_button(ui, setting, path, name);
        });
    } else {
        let known = sources(rows.snapshot);
        let editing = help.editor.as_ref().map(|e| e.index);
        for (i, item) in items.iter().enumerate() {
            if editing == Some(Some(i)) {
                open_editor(
                    ui,
                    &mut help.editor,
                    &mut help.tests,
                    rows,
                    &items,
                    false,
                    &mut next,
                    &mut close,
                );
                continue;
            }
            let parts = pattern::parse_allowed(item);
            let (lead, mut value) = pattern::words(&parts, false);
            if saved_entry(parts.target) {
                let kind = match parts.target {
                    Target::Website => "web",
                    _ => "player",
                };
                let id = format!("{kind}:{value}");
                if let Some(source) = known.iter().find(|s| s.id == id) {
                    value = source.label.clone();
                }
            }
            let broad = pattern::is_broad(item) && !saved_entry(parts.target);
            let tried = broad.then_some(("player", item.as_str()));
            let pen = format!("Change {item} in {name}");
            let remove = format!("Remove {item} from {name}");
            let names = (pen.as_str(), remove.as_str());
            match item_row(ui, rows, &mut help.tests, (lead, value), tried, names, can) {
                Some(Clicked::Change) => open = Some((Some(i), Some(item.clone()))),
                Some(Clicked::Remove) => {
                    let mut left = items.clone();
                    left.remove(i);
                    next = Some(left);
                }
                None => {}
            }
        }
        if editing == Some(None) {
            open_editor(
                ui,
                &mut help.editor,
                &mut help.tests,
                rows,
                &items,
                false,
                &mut next,
                &mut close,
            );
        } else {
            ui.horizontal_wrapped(|ui| {
                let spoken = format!("Add to {name}");
                if controls::button(ui, "+ Add a name", &spoken, can, &p) {
                    open = Some((None, None));
                }
                rows.reset_button(ui, setting, path, name);
            });
        }
    }
    if rows.forms.ask == Some(Ask::AllowAll) {
        controls::hint(ui, "With no names left, every player is allowed.", &p);
        ui.horizontal_wrapped(|ui| {
            if controls::primary(ui, "Allow all", "Allow all players", can, &p) {
                rows.forms.ask = None;
                rows.submit(vec![Change::reset(path)], "Allowed players changed", true);
            }
            if controls::button(ui, "Keep", "Keep the allowed players", true, &p) {
                rows.forms.ask = None;
            }
        });
    }
    if close {
        help.editor = None;
    }
    if let Some((index, raw)) = open {
        help.editor = Some(Editor::for_allowed(path, index, raw.as_deref()));
    }
    let Some(next) = next else {
        return;
    };
    help.editor = None;
    if next.is_empty() {
        rows.forms.ask = Some(Ask::AllowAll);
        return;
    }
    let said = format!("{} changed", setting.label);
    rows.submit(vec![Change::set(path, next)], &said, true);
}

#[allow(clippy::too_many_arguments)]
fn open_editor(
    ui: &mut Ui,
    open: &mut Option<Editor>,
    tests: &mut Tests,
    rows: &mut Rows,
    items: &[String],
    website: bool,
    next: &mut Option<Vec<String>>,
    close: &mut bool,
) {
    let p = rows.p;
    let can = !rows.readonly();
    let Some(editor) = open.as_mut() else {
        return;
    };
    let entered = inputs(ui, rows, tests, editor, website, can);
    let made = editor.pattern(website);
    let typed = !editor.parts.text.trim().is_empty();
    let ready = can && typed && editor.parts.error().is_none();
    ui.horizontal_wrapped(|ui| {
        let word = if editor.index.is_some() {
            "Save"
        } else {
            "Add"
        };
        let spoken = format!("{word} the pattern");
        if (controls::primary(ui, word, &spoken, ready, &p) || entered) && ready {
            let mut list = items.to_vec();
            match editor.index {
                Some(i) if i < list.len() => list[i] = made.clone(),
                _ => list.push(made.clone()),
            }
            *next = Some(list);
        }
        let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
        if controls::button(ui, "Cancel", "Cancel the pattern", true, &p) || escaped {
            *close = true;
        }
        if typed && ready {
            let font = egui::FontId::new(13.0, egui::FontFamily::Monospace);
            ui.add(egui::Label::new(RichText::new(&made).font(font).color(p.dim)).wrap());
        }
    });
}
