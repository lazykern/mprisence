//! Text typed and not saved: what it was typed over, and what happens to it.

use serde_json::Value;

use egui::{Context, Id, RichText, Ui, ViewportCommand};

use super::lines::{self, Line};
use super::text::{compose, cut_off, stored};
use super::{CardEditor, Editor, Part, Target};
use crate::app::forms::Forms;
use crate::app::view::View;
use crate::controls;
use crate::model::{AppSnapshot, UiAction};
use crate::store::Change;
use crate::theme::{self, Palette, SPACE_4, SPACE_8};

#[derive(Debug, Clone)]
pub(in crate::app) struct Draft {
    pub text: String,
    /// What the file held for this target when the typing began.
    pub base: String,
    /// Typed into a piece, so leaving its field may save it.
    pub typed: bool,
}

/// A draft a write replaced, and what the write left in its place.
#[derive(Debug, Clone)]
pub(super) struct GivenUp {
    pub target: Target,
    pub draft: Draft,
    pub left: Option<String>,
}

#[derive(Debug, Default, Clone, Copy)]
pub(super) enum Closing {
    #[default]
    No,
    Asking,
    Saving(u64),
    Leaving,
}

impl CardEditor {
    /// Keeps `text` for the target, over what the file held when it began.
    pub(super) fn set_draft(&mut self, target: &Target, text: String, held: String) {
        self.drafts
            .entry(target.clone())
            .and_modify(|d| d.text.clone_from(&text))
            .or_insert(Draft {
                text,
                base: held,
                typed: false,
            });
    }

    /// The file can be written again. Drafts stay, but leaving a field no
    /// longer saves them.
    pub(in crate::app) fn mended(&mut self) {
        for draft in self.drafts.values_mut() {
            draft.typed = false;
        }
    }

    /// Whether the file changed this text since the draft began.
    pub(super) fn conflicted(&self, whole: &str, target: &Target) -> bool {
        // Until the write answers, what the file holds is this page's own doing.
        if self.sent.iter().any(|(_, t, _)| t == target) {
            return false;
        }
        let held = stored(whole, target);
        self.drafts
            .get(target)
            .is_some_and(|d| d.base != held && d.text != held)
    }

    /// Drops the drafts whose write reached the file.
    pub(in crate::app) fn settle_drafts(&mut self, forms: &Forms) {
        let drafts = &mut self.drafts;
        self.sent.retain(|(ticket, target, text)| {
            if forms.waiting(*ticket) {
                return true;
            }
            if !forms.errors.contains_key(&target.0.path()) {
                match drafts.get_mut(target) {
                    Some(d) if d.text == *text => {
                        drafts.remove(target);
                    }
                    // Typed since the write, so it now stands over what was sent.
                    Some(d) => d.base.clone_from(text),
                    None => {}
                }
            }
            false
        });
    }

    /// The write `ticket` was undone, so what it replaced comes back.
    pub(in crate::app) fn undone(&mut self, ticket: u64) {
        let Some((_, given_up)) = self.given_up.take_if(|(t, _)| *t == ticket) else {
            return;
        };
        for GivenUp {
            target,
            draft,
            left,
        } in given_up
        {
            match self.drafts.get_mut(&target) {
                // Newer typing stays, over what the Undo puts back.
                Some(now) if left.as_ref() != Some(&now.text) => now.base = draft.base,
                _ => {
                    self.drafts.insert(target, draft);
                }
            }
        }
    }
}

pub(super) fn player_name(snap: &AppSnapshot, id: &str) -> String {
    snap.players
        .iter()
        .find(|r| r.id == id)
        .map(|r| r.name.clone())
        .or_else(|| {
            let (kind, key) = id.split_once(':')?;
            let section = if kind == "web" {
                "web_player"
            } else {
                "player"
            };
            let path = [section.to_string(), key.to_string(), "name".to_string()];
            let name = snap.settings.as_ref()?.current(&path);
            name.as_str().filter(|n| !n.is_empty()).map(str::to_owned)
        })
        .unwrap_or_else(|| id.split_once(':').map_or(id, |(_, key)| key).to_string())
}

fn name_of(snap: &AppSnapshot, (line, player): &Target) -> String {
    match player {
        Some(id) => format!("{} for {}", line.label(), player_name(snap, id)),
        None => line.label().to_string(),
    }
}

impl Editor<'_> {
    /// Says which drafts of this line the file has moved under.
    pub(super) fn conflicts(&mut self, ui: &mut Ui, line: Line) {
        // An unreadable file shows the defaults, which are no one's change.
        if self.rows.snapshot.config.unreadable() {
            return;
        }
        let p = self.rows.p;
        let whole = self.whole(line);
        let moved: Vec<Target> = self
            .card
            .drafts
            .keys()
            .filter(|t| t.0 == line && self.card.conflicted(&whole, t))
            .cloned()
            .collect();
        for target in moved {
            let name = name_of(self.rows.snapshot, &target).to_lowercase();
            let said = format!("The {name} changed in config.toml.");
            ui.add(egui::Label::new(RichText::new(said).color(p.bad)).wrap());
            let writable = !self.rows.readonly();
            ui.horizontal_wrapped(|ui| {
                if controls::button(ui, "Keep mine", "Keep mine", writable, &p) {
                    let held = stored(&self.whole(line), &target);
                    if let Some(draft) = self.card.drafts.get_mut(&target) {
                        draft.base = held;
                        let text = draft.text.clone();
                        if self.card.can_save(&text) {
                            self.save(&target, &text);
                        }
                    }
                }
                let label = "Use the file's";
                if controls::button(ui, label, label, true, &p) {
                    self.card.drafts.remove(&target);
                    self.card.leave_line();
                }
            });
            ui.add_space(SPACE_4);
        }
    }
}

struct Unsaved {
    target: Target,
    name: String,
    text: String,
}

impl View {
    fn unsaved(&self) -> Vec<Unsaved> {
        self.card
            .drafts
            .iter()
            .filter(|(target, draft)| {
                if self.snapshot.config.unreadable() {
                    return draft.text != draft.base;
                }
                self.configured(target.0)
                    .is_some_and(|whole| self.card.dirty(&whole, target))
            })
            .map(|(target, draft)| Unsaved {
                target: target.clone(),
                name: name_of(&self.snapshot, target),
                text: draft.text.clone(),
            })
            .collect()
    }

    /// The names of the other fields that hold typed text. Never their text,
    /// which may be a key.
    fn unsaved_fields(&self) -> Vec<&'static str> {
        let Some(settings) = self.snapshot.settings.as_ref() else {
            return Vec::new();
        };
        let mut names: Vec<_> = self
            .forms
            .drafts
            .iter()
            .filter(|(path, text)| match self.forms.value(settings, path) {
                Value::String(held) => held != **text,
                Value::Number(held) => held.to_string() != **text,
                _ => !text.is_empty(),
            })
            .filter_map(|(path, _)| crate::catalog::lookup(path).map(|s| s.label))
            .collect();
        let link = self.card.picture.as_ref().is_some_and(|picture| {
            let typed = picture.text.trim();
            !typed.is_empty() && self.forms.value(settings, &picture.path) != typed
        });
        if link {
            names.push(Part::Icon.title());
        }
        names
    }

    /// Every line as it would be written, unless one of the drafts cannot be.
    fn all_drafts(&self, unsaved: &[Unsaved]) -> Option<Vec<(Line, String)>> {
        if !self.snapshot.config.writable || self.snapshot.config.unreadable() {
            return None;
        }
        let mut lines: Vec<(Line, String)> = Vec::new();
        for Unsaved { target, text, .. } in unsaved {
            let configured = self.configured(target.0)?;
            let whole = lines
                .iter()
                .find(|(l, _)| *l == target.0)
                .map_or_else(|| configured.clone(), |(_, w)| w.clone());
            if !self.card.can_save(text)
                || self.card.conflicted(&configured, target)
                || cut_off(&whole, target, text)
                || (target.1.is_some() && lines::unjoin(&whole).by_hand)
            {
                return None;
            }
            let next = compose(&whole, target, text);
            lines.retain(|(l, _)| *l != target.0);
            lines.push((target.0, next));
        }
        Some(lines)
    }

    /// Asks before the window takes unsaved text with it. A killed process is
    /// not asked.
    pub(in crate::app) fn guard_close(
        &mut self,
        ctx: &Context,
        p: &Palette,
        actions: &mut Vec<UiAction>,
    ) {
        let asked = ctx.input(|i| i.viewport().close_requested());
        match self.card.closing {
            Closing::Leaving => {}
            // A second close goes through, so a write that hangs cannot hold the window.
            Closing::Saving(_) if asked => self.card.closing = Closing::Leaving,
            Closing::Saving(ticket) => {
                if !self.forms.waiting(ticket) {
                    let failed = Line::ALL
                        .iter()
                        .any(|l| self.forms.errors.contains_key(&l.path()));
                    if failed {
                        self.card.closing = Closing::No;
                    } else {
                        self.card.closing = Closing::Leaving;
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                }
            }
            Closing::No | Closing::Asking => {
                let unsaved = self.unsaved();
                let fields = self.unsaved_fields();
                if unsaved.is_empty() && fields.is_empty() {
                    self.card.closing = Closing::No;
                    return;
                }
                if asked {
                    ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                    self.card.closing = Closing::Asking;
                }
                if matches!(self.card.closing, Closing::Asking) {
                    self.ask_to_close(ctx, p, &unsaved, &fields, actions);
                }
            }
        }
    }

    fn ask_to_close(
        &mut self,
        ctx: &Context,
        p: &Palette,
        unsaved: &[Unsaved],
        fields: &[&str],
        actions: &mut Vec<UiAction>,
    ) {
        // Each field checks what it takes with its own Save button.
        let changes = self.all_drafts(unsaved).filter(|_| fields.is_empty());
        let (mut save, mut discard, mut cancel) = (false, false, false);
        let modal = egui::Modal::new(Id::unique("unsaved_text")).show(ctx, |ui| {
            ui.set_max_width(320.0);
            ui.spacing_mut().item_spacing = egui::Vec2::new(SPACE_8, SPACE_4);
            theme::heading(ui, "Not saved", p);
            let lines = unsaved.iter().map(|item| item.name.as_str());
            for name in lines.chain(fields.iter().copied()) {
                ui.add(egui::Label::new(name).wrap());
            }
            ui.add_space(SPACE_8);
            ui.horizontal_wrapped(|ui| {
                if changes.is_some() {
                    save = controls::primary(ui, "Save", "Save and close", true, p);
                }
                discard = controls::button(ui, "Discard", "Discard and close", true, p);
                cancel = controls::button(ui, "Cancel", "Keep the window open", true, p);
            });
        });
        if let (true, Some(lines), Some(settings)) =
            (save, changes, self.snapshot.settings.as_ref())
        {
            let changes = lines
                .into_iter()
                .map(|(line, text)| Change::set(&line.path(), text))
                .collect();
            let action = self.forms.submit(settings, changes, "Saved", false);
            if let UiAction::Write { ticket, .. } = action {
                self.card.closing = Closing::Saving(ticket);
            }
            actions.push(action);
        } else if discard {
            self.card.closing = Closing::Leaving;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else if cancel || modal.should_close() {
            self.card.closing = Closing::No;
        }
    }
}
