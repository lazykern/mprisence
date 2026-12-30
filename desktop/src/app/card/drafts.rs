//! Text typed and not saved: what it was typed over, and what happens to it.

use std::time::Duration;

use serde_json::Value;

use egui::{Context, Id, RichText, Ui, ViewportCommand};

use super::lines::{self, Line};
use super::text::{compose, cut_off, stored};
use super::{CardEditor, Editor, Part, Target};
use crate::app::forms::Forms;
use crate::app::rows::Rows;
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

#[derive(Debug, Default, Clone)]
pub(super) enum Closing {
    #[default]
    No,
    /// Saving what leaving a field saves, since closing leaves it.
    Flushing {
        failures: u64,
    },
    Saving {
        tickets: Vec<u64>,
        failures: u64,
        asked: bool,
    },
    Asking,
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
        if let Some(picture) = self.picture.as_mut() {
            picture.checking = false;
            picture.accepted = false;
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
        // Text typed over what that write left now stands over what comes back.
        if let Some((_, lines)) = self.wrote.take_if(|(t, _)| *t == ticket) {
            for (line, before, after) in lines {
                for (target, draft) in &mut self.drafts {
                    if target.0 == line && draft.base == stored(&after, target) {
                        draft.base = stored(&before, target);
                    }
                }
            }
        }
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
            let mut name = name_of(self.rows.snapshot, &target);
            // The line's label starts the name, and a player's name keeps its letters.
            if let Some(first) = name.get_mut(..1) {
                first.make_ascii_lowercase();
            }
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

const CUT_OFF: &str = "This text cannot end with a backslash or {";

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
        let open = self.players.unsaved().chain(self.forms.allowed.unsaved());
        names.extend(open.filter_map(|path| Some(crate::catalog::lookup(path)?.label)));
        names
    }

    /// Why the question cannot save this draft, when that is the draft's doing.
    fn refusal(&self, item: &Unsaved) -> Option<String> {
        let whole = self.configured(item.target.0)?;
        if self.card.conflicted(&whole, &item.target) {
            Some("Changed in config.toml".to_string())
        } else if cut_off(&whole, &item.target, &item.text) {
            Some(CUT_OFF.to_string())
        } else {
            self.card.problem(&item.text).map(|p| p.message)
        }
    }

    /// Why no draft can be saved at all.
    pub(super) fn blocked(&self) -> Option<&'static str> {
        let config = &self.snapshot.config;
        if config.unreadable() {
            Some("config.toml has a mistake, so nothing can be saved.")
        } else if !config.writable {
            Some("config.toml cannot be written.")
        } else {
            None
        }
    }

    /// Every line as it would be written, unless one of the drafts cannot be.
    fn all_drafts(&self, unsaved: &[Unsaved]) -> Option<Vec<(Line, String)>> {
        if self.snapshot.config.readonly() {
            return None;
        }
        let mut lines = Vec::new();
        for item in unsaved {
            if !self.card.can_save(&item.text) {
                return None;
            }
            self.put_draft(&mut lines, item)?;
        }
        Some(lines)
    }

    /// Puts one draft into the line it is for, if it can be written.
    fn put_draft(&self, lines: &mut Vec<(Line, String)>, item: &Unsaved) -> Option<()> {
        let Unsaved { target, text, .. } = item;
        let configured = self.configured(target.0)?;
        let whole = lines
            .iter()
            .find(|(l, _)| *l == target.0)
            .map_or_else(|| configured.clone(), |(_, w)| w.clone());
        if self.card.conflicted(&configured, target)
            || cut_off(&whole, target, text)
            || (target.1.is_some() && lines::unjoin(&whole).by_hand)
        {
            return None;
        }
        let next = compose(&whole, target, text);
        lines.retain(|(l, _)| *l != target.0);
        lines.push((target.0, next));
        Some(())
    }

    /// Drafts that leaving their field would have saved.
    fn left_by_closing(&self) -> Vec<Unsaved> {
        if self.snapshot.config.readonly() {
            return Vec::new();
        }
        let mut unsaved = self.unsaved();
        unsaved.retain(|item| self.card.drafts.get(&item.target).is_some_and(|d| d.typed));
        unsaved
    }

    fn leave_fields(&mut self, typed: Vec<Unsaved>, p: &Palette, actions: &mut Vec<UiAction>) {
        let mut lines = Vec::new();
        let mut sent = Vec::new();
        for item in typed {
            // What does not go now waits for the question, not for the next blur.
            if let Some(draft) = self.card.drafts.get_mut(&item.target) {
                draft.typed = false;
            }
            // The same check as leaving the field.
            if self.card.problem(&item.text).is_none()
                && self.put_draft(&mut lines, &item).is_some()
            {
                sent.push(item);
            }
        }
        if !sent.is_empty() {
            let held: Vec<_> = sent
                .iter()
                .map(|item| {
                    let whole = self.configured(item.target.0).unwrap_or_default();
                    stored(&whole, &item.target)
                })
                .collect();
            let said = match lines.as_slice() {
                [(line, _)] => format!("{} changed", line.label()),
                _ => "Card text changed".to_string(),
            };
            if let Some(ticket) = self.write_lines(lines, said, true, actions) {
                for (Unsaved { target, text, .. }, base) in sent.into_iter().zip(held) {
                    let draft = Draft {
                        text: text.clone(),
                        base,
                        typed: false,
                    };
                    self.card.drafts.insert(target.clone(), draft);
                    self.card.sent.push((ticket, target, text));
                }
            }
        }
        Rows {
            forms: &mut self.forms,
            snapshot: &self.snapshot,
            p: *p,
            actions,
        }
        .commit_numbers();
    }

    fn write_lines(
        &mut self,
        lines: Vec<(Line, String)>,
        said: String,
        undoable: bool,
        actions: &mut Vec<UiAction>,
    ) -> Option<u64> {
        let wrote: Vec<_> = lines
            .iter()
            .map(|(line, text)| {
                let before = self.configured(*line).unwrap_or_default();
                (*line, before, text.clone())
            })
            .collect();
        let settings = self.snapshot.settings.as_ref()?;
        let changes = lines
            .into_iter()
            .map(|(line, text)| Change::set(&line.path(), text))
            .collect();
        let action = self.forms.submit(settings, changes, said, undoable);
        let ticket = match action {
            UiAction::Write { ticket, .. } => Some(ticket),
            _ => None,
        };
        actions.push(action);
        self.card.wrote = ticket.map(|t| (t, wrote));
        ticket
    }

    /// Closing leaves the field being typed in, so what that saves is written
    /// first, and the question covers the rest. A killed process is not asked.
    pub(in crate::app) fn guard_close(
        &mut self,
        ctx: &Context,
        p: &Palette,
        actions: &mut Vec<UiAction>,
    ) {
        let asked = ctx.input(|i| i.viewport().close_requested());
        if asked {
            match self.card.closing {
                Closing::No => {
                    self.card.closing = Closing::Flushing {
                        failures: self.forms.failures,
                    };
                }
                // A second close goes through, so a write that hangs cannot hold the window.
                Closing::Flushing { .. } | Closing::Saving { .. } => {
                    self.card.closing = Closing::Leaving;
                }
                Closing::Asking | Closing::Leaving => {}
            }
        }
        if let Closing::Saving {
            ref tickets,
            failures,
            asked: by_question,
        } = self.card.closing
        {
            if !tickets.iter().any(|t| self.forms.waiting(*t)) {
                // The question's own Save failing leaves its error in view.
                self.card.closing = if by_question && failures != self.forms.failures {
                    Closing::No
                } else {
                    Closing::Flushing { failures }
                };
            }
        }
        if let Closing::Flushing { failures } = self.card.closing {
            let typed = self.left_by_closing();
            // The engine has to have read a text before it counts as valid.
            let read = |item: &Unsaved| self.card.preview.get(&item.text).is_some();
            if self.card.preview.gave_up() || typed.iter().all(read) {
                self.leave_fields(typed, p, actions);
                let tickets = self.forms.unanswered();
                let left = !self.unsaved().is_empty() || !self.unsaved_fields().is_empty();
                self.card.closing = if !tickets.is_empty() {
                    Closing::Saving {
                        tickets,
                        failures,
                        asked: false,
                    }
                } else if left {
                    Closing::Asking
                } else if asked || failures != self.forms.failures {
                    // A close with nothing to wait for goes through.
                    Closing::No
                } else {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    Closing::Leaving
                };
                if asked && matches!(self.card.closing, Closing::No) {
                    return;
                }
            }
        }
        match self.card.closing {
            Closing::No | Closing::Leaving => {}
            Closing::Flushing { .. } | Closing::Saving { .. } => {
                if asked {
                    ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                }
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Closing::Asking => {
                let unsaved = self.unsaved();
                let fields = self.unsaved_fields();
                if unsaved.is_empty() && fields.is_empty() {
                    self.card.closing = Closing::No;
                    return;
                }
                if asked || !self.card.shown_question {
                    if asked {
                        ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                    }
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                self.ask_to_close(ctx, p, &unsaved, &fields, actions);
            }
        }
        self.card.shown_question = matches!(self.card.closing, Closing::Asking);
    }

    fn ask_to_close(
        &mut self,
        ctx: &Context,
        p: &Palette,
        unsaved: &[Unsaved],
        fields: &[&str],
        actions: &mut Vec<UiAction>,
    ) {
        let blocked = self.blocked();
        let refused: Vec<_> = unsaved
            .iter()
            .map(|item| self.refusal(item).filter(|_| blocked.is_none()))
            .collect();
        // Each field checks what it takes with its own Save button.
        let changes = self.all_drafts(unsaved).filter(|_| fields.is_empty());
        let (mut save, mut discard, mut cancel) = (false, false, false);
        let modal = egui::Modal::new(Id::unique("unsaved_text")).show(ctx, |ui| {
            ui.set_max_width(320.0);
            ui.spacing_mut().item_spacing = egui::Vec2::new(SPACE_8, SPACE_4);
            theme::heading(ui, "Not saved", p);
            for (item, why) in unsaved.iter().zip(&refused) {
                ui.add(egui::Label::new(&item.name).wrap());
                if let Some(why) = why {
                    ui.add(egui::Label::new(RichText::new(why).color(p.bad)).wrap());
                }
            }
            for name in fields {
                ui.add(egui::Label::new(*name).wrap());
            }
            if let Some(why) = blocked {
                ui.add(egui::Label::new(RichText::new(why).color(p.bad)).wrap());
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
        if let (true, Some(lines)) = (save, changes) {
            let failures = self.forms.failures;
            if let Some(ticket) = self.write_lines(lines, "Saved".into(), false, actions) {
                self.card.closing = Closing::Saving {
                    tickets: vec![ticket],
                    failures,
                    asked: true,
                };
            }
        } else if discard {
            self.card.closing = Closing::Leaving;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else if cancel || modal.should_close() {
            self.card.closing = Closing::No;
        }
    }
}
