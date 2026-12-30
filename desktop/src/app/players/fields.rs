//! The name, the picture link and the page title, which each need their own rules.

use egui::{Align, CornerRadius, Id, Layout, Sense, Ui, Vec2};

use super::backend::PictureCheck;
use super::sources::Source;
use super::{widgets, Action, PlayersPage};
use crate::app::rows::{label_width, Rows, NOT_SAVED};
use crate::controls::{self, Field, Mark};
use crate::cover::{is_web_url, CoverCache};
use crate::store::Change;
use crate::theme::{self, SPACE_4, SPACE_8};

const LINK_MAX: usize = 300;

/// A label beside whatever `add` draws.
pub fn labelled(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    labelled_at(ui, label, 5.0, add);
}

/// `top` lines the label up with what is beside it.
fn labelled_at(ui: &mut Ui, label: &str, top: f32, add: impl FnOnce(&mut Ui)) {
    ui.horizontal_top(|ui| {
        ui.set_min_height(32.0);
        let width = label_width(ui);
        ui.allocate_ui_with_layout(Vec2::new(width, 28.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(width);
            ui.add_space(top);
            ui.add(egui::Label::new(label).wrap());
        });
        ui.vertical(add);
    });
    ui.add_space(SPACE_4);
}

fn is_set(rows: &Rows, path: &[String]) -> bool {
    let settings = rows.snapshot.settings.as_ref();
    settings
        .and_then(|s| s.entry(path))
        .is_some_and(|e| e.modified)
}

fn text_of(rows: &Rows, path: &[String]) -> Option<String> {
    let settings = rows.snapshot.settings.as_ref()?;
    let value = rows.forms.value(settings, path);
    value.as_str().map(str::to_string)
}

fn enabled(rows: &Rows, path: &[String]) -> bool {
    crate::catalog::lookup(path).is_some_and(|s| rows.enabled(s, path))
}

fn name_problem(name: &str) -> Option<&'static str> {
    let length = name.chars().count();
    (!(2..=128).contains(&length)).then_some("A name has 2 to 128 characters.")
}

/// Saved with a button. An emptied name removes the key, except where the
/// entry was added by the person and needs one.
pub fn name(ui: &mut Ui, rows: &mut Rows, source: &Source, path: &[String], label: &str) {
    let p = rows.p;
    let added = source.is_added();
    let current = text_of(rows, path).unwrap_or_default();
    let modified = is_set(rows, path);
    let stored = if modified {
        current.clone()
    } else {
        String::new()
    };
    let fallback = match path.get(1).map(String::as_str) {
        Some("default") => format!("Each {}’s own name", source.word()),
        _ => current,
    };
    let mut text = rows
        .forms
        .drafts
        .get(path)
        .cloned()
        .unwrap_or(stored.clone());
    let can = enabled(rows, path);
    let accessible = "Name";
    labelled(ui, label, |ui| {
        let edited = Field {
            id: Id::unique(("name", path)),
            name: accessible,
            hint: &fallback,
            width: ui.available_width().min(380.0),
            enabled: can,
            password: false,
            lines: 1,
        }
        .show(ui, &mut text);
        if edited.changed {
            rows.forms.drafts.insert(path.to_vec(), text.clone());
            rows.forms.errors.remove(path);
        }
        let unsaved = rows.forms.drafts.get(path).is_some_and(|d| *d != stored);
        let mut save = edited.entered;
        let mut cancel = edited.escaped;
        let resettable = modified && !added && !rows.readonly();
        if unsaved || resettable {
            ui.horizontal_wrapped(|ui| {
                if unsaved {
                    save |= controls::primary(ui, "Save", "Save Name", can, &p);
                    cancel |= controls::button(ui, "Cancel", "Cancel Name", true, &p);
                }
                if resettable && controls::button(ui, "Reset", "Reset Name", true, &p) {
                    rows.forms.drafts.remove(path);
                    rows.submit(vec![Change::reset(path)], "Reset", true);
                }
            });
        }
        let typed = text.trim();
        if cancel {
            rows.forms.drafts.remove(path);
            rows.forms.errors.remove(path);
        } else if save && unsaved && can && !rows.forms.is_sending(path) {
            if typed.is_empty() && !added {
                rows.submit(vec![Change::reset(path)], "Name saved", true);
            } else if typed.is_empty() {
                let reason = format!("An added {} needs a name.", source.word());
                rows.forms.errors.insert(path.to_vec(), reason);
            } else if let Some(reason) = name_problem(typed) {
                rows.forms.errors.insert(path.to_vec(), reason.into());
            } else {
                rows.submit(vec![Change::set(path, typed)], "Name saved", true);
            }
        }
        if unsaved && !rows.readonly() && rows.forms.is_held(path) {
            controls::hint(ui, NOT_SAVED, &p);
        }
        if let Some(error) = rows.forms.errors.get(path) {
            controls::error_line(ui, error, &p);
        }
    });
}

#[derive(Debug)]
pub struct Editor {
    path: Vec<String>,
    text: String,
    /// The text the field opened with.
    start: String,
    error: Option<String>,
    /// The link could not be opened, which does not make it wrong.
    anyway: bool,
    checking: Option<String>,
    accepted: bool,
    focus: bool,
}

fn unreachable_link(reason: &str) -> bool {
    [
        "Could not resolve",
        "Could not download",
        "Could not finish",
        "timed out",
    ]
    .iter()
    .any(|part| reason.contains(part))
}

/// Why a checked link is not taken, and whether it may be saved all the same.
pub(crate) fn refusal(result: Result<PictureCheck, String>) -> Option<(String, bool)> {
    match result {
        Ok(check) if check.ok => None,
        Ok(check) => {
            let reason = check
                .error
                .unwrap_or_else(|| "There is no picture at this link.".into());
            let anyway = unreachable_link(&reason);
            Some((reason, anyway))
        }
        Err(reason) => Some((format!("Could not check the picture. {reason}"), true)),
    }
}

impl Editor {
    fn new(path: &[String], text: String) -> Self {
        Self {
            path: path.to_vec(),
            start: text.clone(),
            text,
            error: None,
            anyway: false,
            checking: None,
            accepted: false,
            focus: true,
        }
    }

    /// The setting whose typed text closing the window would lose.
    pub(super) fn unsaved(&self) -> Option<&[String]> {
        (self.text.trim() != self.start.trim()).then_some(self.path.as_slice())
    }

    pub(super) fn mended(&mut self) {
        self.checking = None;
        self.accepted = false;
    }

    pub fn checked(&mut self, url: &str, result: Result<PictureCheck, String>) {
        if self.checking.as_deref() != Some(url) {
            return;
        }
        self.checking = None;
        match refusal(result) {
            None => self.accepted = true,
            Some((reason, anyway)) => {
                self.error = Some(reason);
                self.anyway = anyway;
            }
        }
    }
}

/// What is wrong with a link before anything is asked over the network.
pub(crate) fn link_problem(link: &str, own_app: bool) -> Option<String> {
    let lower = link.to_ascii_lowercase();
    let drive = lower.as_bytes().get(1) == Some(&b':')
        && matches!(lower.as_bytes().get(2), Some(b'/' | b'\\'));
    if lower.starts_with("file:")
        || lower.starts_with(['~', '/', '\\'])
        || lower.starts_with("./")
        || lower.starts_with("../")
        || drive
    {
        return Some("This is a file on this computer, and Discord cannot use it.".into());
    }
    let length = link.encode_utf16().count();
    if length > LINK_MAX {
        return Some(format!(
            "This link has {length} characters. Discord takes up to {LINK_MAX}."
        ));
    }
    let asset = link
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if asset {
        return (!own_app).then(|| {
            "This is not a web address. The name of a picture works only with your own Discord app."
                .into()
        });
    }
    if !is_web_url(link) || link.chars().any(char::is_whitespace) {
        return Some("This is not a web address. It starts with https://.".into());
    }
    let page = link.split(['?', '#']).next().unwrap_or_default();
    let page = page.to_ascii_lowercase();
    (page.ends_with(".svg") || page.ends_with(".svgz"))
        .then(|| "This is an SVG picture. Discord takes PNG, JPEG, WebP, GIF and AVIF.".into())
}

pub(crate) fn has_own_app(rows: &Rows, path: &[String]) -> bool {
    let mut app = path.to_vec();
    app[2] = "app_id".into();
    let shared = text_of(rows, &["player".into(), "default".into(), "app_id".into()]);
    is_set(rows, &app) && text_of(rows, &app) != shared
}

/// One value kept as text, shown with Change and Remove, or an Add button.
#[allow(clippy::too_many_arguments)]
fn value_line(
    ui: &mut Ui,
    rows: &mut Rows,
    path: &[String],
    what: &str,
    shown: impl FnOnce(&mut Ui),
    edit: &mut bool,
    remove: &mut bool,
) {
    let p = rows.p;
    let can = enabled(rows, path);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = SPACE_4;
        let room = ui.available_width() - 2.0 * 24.0 - 2.0 * SPACE_4;
        ui.allocate_ui_with_layout(
            Vec2::new(room, 24.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(room);
                shown(ui);
            },
        );
        *edit |= widgets::pen_button(ui, &format!("Change {what}"), can, &p);
        *remove |= controls::mark_button(ui, Mark::Remove, &format!("Remove {what}"), can, &p);
    });
}

/// The open editor of one value. Returns what Save should write.
fn edit_line(
    ui: &mut Ui,
    page: &mut PlayersPage,
    rows: &mut Rows,
    path: &[String],
    (accessible, hint, prefix): (&str, &str, &str),
    checked: bool,
    was_set: bool,
) -> Option<String> {
    let p = rows.p;
    let can = enabled(rows, path);
    let own_app = checked && has_own_app(rows, path);
    let editor = page.field.as_mut()?;
    let mut save = None;
    let mut cancel = false;
    let edited = ui
        .horizontal(|ui| {
            if !prefix.is_empty() {
                ui.label(prefix);
            }
            Field {
                id: Id::unique(("field", path)),
                name: accessible,
                hint,
                width: ui.available_width().min(380.0),
                enabled: can,
                password: false,
                lines: 1,
            }
            .show(ui, &mut editor.text)
        })
        .inner;
    if std::mem::take(&mut editor.focus) {
        edited.response.request_focus();
    }
    if edited.changed {
        editor.error = None;
        editor.anyway = false;
        editor.checking = None;
    }
    cancel |= edited.escaped;
    if checked {
        match &editor.error {
            Some(error) => controls::error_line(ui, error, &p),
            None => controls::hint(
                ui,
                "A public link. Discord cannot use a file on this computer.",
                &p,
            ),
        }
    }
    ui.horizontal_wrapped(|ui| {
        let typed = !editor.text.trim().is_empty();
        let ready = can && typed && editor.checking.is_none();
        let word = if was_set { "Save" } else { "Add" };
        let spoken = format!("{word} {accessible}");
        let pressed = controls::primary(ui, word, &spoken, ready, &p);
        if (pressed || edited.entered) && ready {
            if !checked {
                save = Some(editor.text.clone());
            } else {
                let link = editor.text.trim().to_string();
                editor.anyway = false;
                editor.error = link_problem(&link, own_app);
                if editor.error.is_none() {
                    if is_web_url(&link) {
                        editor.checking = Some(link.clone());
                        PlayersPage::ask(rows, Action::CheckPicture { url: link });
                    } else {
                        save = Some(link);
                    }
                }
            }
        }
        if editor.anyway && controls::button(ui, "Use anyway", "Use anyway", can, &p) {
            save = Some(editor.text.trim().to_string());
        }
        cancel |= controls::button(ui, "Cancel", &format!("Cancel {accessible}"), true, &p);
        if editor.checking.is_some() {
            controls::hint(ui, "Checking…", &p);
        }
    });
    if std::mem::take(&mut editor.accepted) && can {
        save = Some(editor.text.trim().to_string());
    }
    if cancel || save.is_some() {
        page.field = None;
    }
    save
}

const PICTURE: f32 = 40.0;

fn preview(ui: &mut Ui, covers: &mut CoverCache, source: &Source, link: &str) {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(PICTURE), Sense::hover());
    let texture = is_web_url(link)
        .then(|| covers.get_or_load(ui.ctx(), link))
        .flatten();
    match &texture {
        Some(texture) => {
            let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0));
            ui.painter().add(
                egui::epaint::RectShape::filled(rect, CornerRadius::same(4), egui::Color32::WHITE)
                    .with_texture(texture.id(), uv),
            );
        }
        None => theme::draw_player_icon(ui, rect, &source.id, &source.label),
    }
    let name = format!("Picture of {}", source.label);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &name));
}

pub fn picture(
    ui: &mut Ui,
    page: &mut PlayersPage,
    rows: &mut Rows,
    covers: &mut CoverCache,
    source: &Source,
    path: &[String],
    label: &str,
) {
    let p = rows.p;
    let current = text_of(rows, path).unwrap_or_default();
    let set = is_set(rows, path);
    let editing = page.field.as_ref().is_some_and(|f| f.path == path);
    let (mut edit, mut remove) = (false, false);
    let mut save = None;
    let top = if editing { 5.0 } else { (PICTURE - 20.0) / 2.0 };
    labelled_at(ui, label, top, |ui| {
        if editing {
            let words = ("Picture link", "https://", "");
            save = edit_line(ui, page, rows, path, words, true, set);
        } else if set {
            let link = current.clone();
            value_line(
                ui,
                rows,
                path,
                "the player icon",
                |ui| {
                    preview(ui, covers, source, &link);
                    ui.add_space(SPACE_4);
                    ui.add(egui::Label::new(&link).truncate())
                        .on_hover_text(&link);
                },
                &mut edit,
                &mut remove,
            );
        } else {
            ui.horizontal_wrapped(|ui| {
                preview(ui, covers, source, &current);
                let can = enabled(rows, path);
                let label = "Add a picture link";
                edit |= controls::button(ui, "+ Add a picture link", label, can, &p);
            });
        }
        if let Some(error) = rows.forms.errors.get(path) {
            controls::error_line(ui, error, &p);
        }
    });
    if edit {
        let text = if set { current } else { String::new() };
        page.field = Some(Editor::new(path, text));
    }
    if remove {
        rows.submit(vec![Change::reset(path)], "Player icon removed", true);
    }
    if let Some(link) = save {
        rows.submit(vec![Change::set(path, link)], "Player icon saved", true);
    }
}

/// The ending that applies: the one in the settings, else " | <name>".
fn ending(rows: &Rows, source: &Source, path: &[String]) -> String {
    let settings = rows.snapshot.settings.as_ref();
    let value = settings.map(|s| rows.forms.value(s, path));
    match value.as_ref().and_then(|v| v.as_str()) {
        Some(text) => text.to_string(),
        None => format!(" | {}", source.label),
    }
}

pub fn title(
    ui: &mut Ui,
    page: &mut PlayersPage,
    rows: &mut Rows,
    source: &Source,
    path: &[String],
    label: &str,
) {
    let p = rows.p;
    let current = ending(rows, source, path);
    let set = is_set(rows, path);
    let on = !current.trim().is_empty();
    let editing = page.field.as_ref().is_some_and(|f| f.path == path);
    let (mut edit, mut remove) = (false, false);
    let mut save = None;
    labelled(ui, label, |ui| {
        if editing {
            let words = ("End of the page title", "", "Ends in");
            save = edit_line(ui, page, rows, path, words, false, on);
        } else if on {
            let text = format!("Ends in \"{current}\"");
            value_line(
                ui,
                rows,
                path,
                "the page title",
                |ui| {
                    ui.add(egui::Label::new(&text).wrap());
                },
                &mut edit,
                &mut remove,
            );
        } else {
            let can = enabled(rows, path);
            let label = "Add a page title";
            edit |= controls::button(ui, "+ Add a page title", label, can, &p);
        }
        let resettable = set && !editing && !rows.readonly();
        if resettable && controls::button(ui, "Reset", "Reset Page title", true, &p) {
            rows.submit(vec![Change::reset(path)], "Reset", true);
        }
        controls::hint(ui, "Used when the browser hides the address.", &p);
        if let Some(error) = rows.forms.errors.get(path) {
            controls::error_line(ui, error, &p);
        }
    });
    if edit {
        let text = if on { current } else { String::new() };
        page.field = Some(Editor::new(path, text));
    }
    // An empty ending turns title matching off, which no other write does.
    if remove {
        rows.submit(vec![Change::set(path, "")], "Page title removed", true);
    }
    if let Some(text) = save {
        rows.submit(vec![Change::set(path, text)], "Page title saved", true);
    }
}

/// Said when nothing is left to find the website by.
pub fn lost(ui: &mut Ui, page: &PlayersPage, rows: &Rows, patterns: &[String], suffix: &[String]) {
    let Some(settings) = rows.snapshot.settings.as_ref() else {
        return;
    };
    let addresses = rows.forms.value(settings, patterns);
    let no_address = addresses.as_array().is_none_or(Vec::is_empty);
    let value = rows.forms.value(settings, suffix);
    let no_title = value.as_str().is_some_and(|s| s.trim().is_empty());
    if no_address && no_title && page.editor.is_none() && page.field.is_none() {
        ui.add_space(SPACE_8);
        widgets::warning(
            ui,
            "Without an address or a page title, mprisence cannot find this website.",
            &rows.p,
        );
    }
}
