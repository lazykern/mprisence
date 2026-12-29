//! How a player or website is recognised, with help writing each pattern.

use std::collections::BTreeMap;

use egui::{Id, RichText, Ui, Vec2};

use super::backend::PatternTest;
use super::fields::labelled;
use super::pattern::{self, How, Parts, Target};
use super::sources::{sources, Source};
use super::{widgets, Action, PlayersPage};
use crate::app::rows::Rows;
use crate::controls::{self, Field, Mark};
use crate::store::Change;
use crate::theme::{SPACE_4, SPACE_8};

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
        }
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
            let labels = Target::ALL.map(Target::label);
            let at = Target::ALL.iter().position(|t| *t == editor.parts.target);
            let id = Id::unique("pattern_target");
            let name = "What to look at";
            if let Some(i) = controls::choice(ui, id, name, &labels, at, enabled, &p) {
                editor.parts.target = Target::ALL[i];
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
    } else if !editor.parts.text.trim().is_empty() {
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
    if !website && editor.parts.target != Target::Identity && editor.parts.how != How::Regex {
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

/// Writes the list, and drops the single pattern a bundled entry may carry.
fn save(rows: &mut Rows, path: &[String], items: Vec<String>, said: &str) {
    let Some(settings) = rows.snapshot.settings.as_ref() else {
        return;
    };
    let single = [&path[..2], &["match_pattern".to_string()]].concat();
    let mut changes = vec![Change::set(path, items)];
    if settings.entry(&single).is_some_and(|e| e.modified) {
        changes.push(Change::reset(&single));
    }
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
                open_editor(ui, page, rows, &items, website, &mut next, &mut close);
                continue;
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = SPACE_4;
                let room = ui.available_width() - 2.0 * 24.0 - 2.0 * SPACE_4;
                ui.allocate_ui_with_layout(
                    Vec2::new(room, 24.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_width(room);
                        let words = pattern::words(item, website);
                        widgets::words(ui, &words, 14.0, p.ink);
                        if pattern::is_broad(item) {
                            let kind = kind_of(website);
                            page.tests.ask(rows, kind, item);
                            if let Some(test) = page.tests.get(kind, item) {
                                matches_line(ui, rows, test, website);
                            }
                        }
                    },
                );
                if widgets::pen_button(ui, &format!("Change {thing} {item}"), can, &p) {
                    open = Some((Some(i), Some(item.clone())));
                }
                let remove = format!("Remove {thing} {item}");
                if controls::mark_button(ui, Mark::Remove, &remove, can, &p) {
                    let mut left = items.clone();
                    left.remove(i);
                    next = Some(left);
                }
            });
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
            open_editor(ui, page, rows, &items, website, &mut next, &mut close);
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

fn open_editor(
    ui: &mut Ui,
    page: &mut PlayersPage,
    rows: &mut Rows,
    items: &[String],
    website: bool,
    next: &mut Option<Vec<String>>,
    close: &mut bool,
) {
    let p = rows.p;
    let can = !rows.readonly();
    let Some(editor) = page.editor.as_mut() else {
        return;
    };
    let entered = inputs(ui, rows, &mut page.tests, editor, website, can);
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
