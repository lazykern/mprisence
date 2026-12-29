//! What the person has typed or asked for and the file does not hold yet.

use std::collections::BTreeMap;

use serde_json::Value;

use super::players::AllowedHelp;
use crate::model::{AppSnapshot, UiAction};
use crate::store::{key, Change, Settings};

pub type Path = Vec<String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undo {
    None,
    Changes(Vec<Change>),
    /// Takes back one write with the token it answered with. `changes` are the old values.
    Write {
        token: String,
        changes: Vec<Change>,
    },
    /// Takes out what was just added.
    Remove {
        id: String,
        label: String,
    },
    Restore,
}

#[derive(Debug, Clone)]
pub struct Saved {
    /// The write this announces.
    pub ticket: u64,
    pub text: String,
    pub undo: Undo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    RemoveSecret(Path),
    RestoreDefaults,
    AllowAll,
}

#[derive(Debug)]
struct Pending {
    ticket: u64,
    changes: Vec<Change>,
    /// Drafts as they were when the write was sent.
    drafts: Vec<(Path, String)>,
    saved: Saved,
    undoing: bool,
    done: bool,
}

#[derive(Debug, Default)]
pub struct Forms {
    pub drafts: BTreeMap<Path, String>,
    pub errors: BTreeMap<Path, String>,
    pending: Vec<Pending>,
    pub saved: Option<Saved>,
    pub ask: Option<Ask>,
    /// The hidden value or empty list whose input is showing.
    pub open_editor: Option<Path>,
    /// The input that takes the keyboard when it first shows.
    pub focus: Option<Path>,
    /// The row a search result leads to, scrolled into view once.
    pub reveal: Option<Path>,
    /// The row painted as that result.
    pub hit: Option<Path>,
    pub provider_order: Vec<String>,
    /// The pattern help of the allowed players row.
    pub allowed: AllowedHelp,
    next_ticket: u64,
    /// The service keeps what it needs to undo its own restore.
    undo_needs_service: bool,
    /// `event_driven` as first seen for the running service.
    mode_at_start: Option<bool>,
}

impl Forms {
    pub fn open(&mut self, path: &[String]) {
        self.open_editor = Some(path.to_vec());
        self.focus = Some(path.to_vec());
    }

    pub fn take_focus(&mut self, path: &[String]) -> bool {
        self.focus.take_if(|p| p == path).is_some()
    }

    pub fn submit(
        &mut self,
        settings: &Settings,
        changes: Vec<Change>,
        text: impl Into<String>,
        undoable: bool,
    ) -> UiAction {
        let undo = changes
            .iter()
            .map(|c| settings.inverse(&c.path))
            .collect::<Option<Vec<_>>>()
            .filter(|_| undoable)
            .map_or(Undo::None, Undo::Changes);
        let saved = Saved {
            ticket: 0,
            text: text.into(),
            undo,
        };
        let ticket = self.pend(changes.clone(), saved, false);
        UiAction::Write { ticket, changes }
    }

    pub fn submit_undo(&mut self, token: String, changes: Vec<Change>) -> UiAction {
        let saved = Saved {
            ticket: 0,
            text: "Undone".into(),
            undo: Undo::None,
        };
        let ticket = self.pend(changes.clone(), saved, true);
        UiAction::Undo {
            ticket,
            token,
            changes,
        }
    }

    fn pend(&mut self, changes: Vec<Change>, saved: Saved, undoing: bool) -> u64 {
        self.next_ticket += 1;
        let drafts = changes
            .iter()
            .filter_map(|c| {
                self.errors.remove(&c.path);
                Some((c.path.clone(), self.drafts.get(&c.path)?.clone()))
            })
            .collect();
        self.pending.push(Pending {
            ticket: self.next_ticket,
            changes,
            drafts,
            saved,
            undoing,
            done: false,
        });
        self.next_ticket
    }

    /// `result` holds the token that undoes the write.
    pub fn written(&mut self, ticket: u64, result: Result<Option<String>, String>) {
        let Some(at) = self.pending.iter().position(|p| p.ticket == ticket) else {
            return;
        };
        match result {
            Ok(token) => {
                let pending = &mut self.pending[at];
                pending.done = true;
                // Text typed since the write stays unsaved.
                for (path, sent) in &pending.drafts {
                    if self.drafts.get(path) == Some(sent) {
                        self.drafts.remove(path);
                    }
                }
                let mut saved = pending.saved.clone();
                saved.ticket = ticket;
                if let (Undo::Changes(changes), Some(token)) = (&saved.undo, token) {
                    saved.undo = Undo::Write {
                        token,
                        changes: changes.clone(),
                    };
                }
                self.saved = Some(saved);
                let finished = self.open_editor.as_ref().is_some_and(|open| {
                    pending.changes.iter().any(|c| c.path == *open)
                        && !self.drafts.contains_key(open)
                });
                if finished {
                    self.open_editor = None;
                }
            }
            Err(reason) => {
                let pending = self.pending.remove(at);
                if pending.undoing {
                    self.saved = Some(Saved {
                        ticket,
                        text: reason,
                        undo: Undo::None,
                    });
                    return;
                }
                for change in pending.changes {
                    self.errors.insert(change.path, reason.clone());
                }
            }
        }
    }

    /// The settings were read again, so finished writes show in them.
    pub fn refreshed(&mut self) {
        self.pending.retain(|p| !p.done);
    }

    pub fn restored(&mut self, result: Result<String, String>, can_undo: bool, by_service: bool) {
        self.undo_needs_service = by_service;
        match result {
            Ok(text) => {
                self.drafts.clear();
                self.errors.clear();
                let undo = if can_undo { Undo::Restore } else { Undo::None };
                self.saved = Some(Saved {
                    ticket: 0,
                    text,
                    undo,
                });
            }
            Err(reason) => {
                self.errors.insert(key("app.restore"), reason);
            }
        }
    }

    pub fn waiting(&self, ticket: u64) -> bool {
        self.pending.iter().any(|p| p.ticket == ticket && !p.done)
    }

    /// Whether a write of `path` is still unanswered.
    pub fn is_sending(&self, path: &[String]) -> bool {
        self.pending
            .iter()
            .filter(|p| !p.done)
            .any(|p| p.changes.iter().any(|c| c.path == path))
    }

    /// What a control shows: the value on its way to the file, or the one read.
    pub fn value(&self, settings: &Settings, path: &[String]) -> Value {
        self.pending
            .iter()
            .rev()
            .flat_map(|p| p.changes.iter())
            .find(|c| c.path == path)
            .and_then(|c| c.value.clone())
            .unwrap_or_else(|| settings.current(path))
    }

    pub fn observe_mode(&mut self, snapshot: &AppSnapshot) {
        let current = snapshot
            .settings
            .as_ref()
            .and_then(|s| s.current(&key("event_driven")).as_bool());
        if !snapshot.is_running() {
            self.mode_at_start = None;
            let held = self.undo_needs_service;
            if held && self.saved.as_ref().is_some_and(|s| s.undo == Undo::Restore) {
                self.saved = None;
            }
        } else if self.mode_at_start.is_none() {
            self.mode_at_start = current;
        }
    }

    pub fn service_restarted(&mut self) {
        self.mode_at_start = None;
    }

    pub fn restart_needed(&self, snapshot: &AppSnapshot) -> bool {
        let current = snapshot
            .settings
            .as_ref()
            .and_then(|s| s.current(&key("event_driven")).as_bool());
        snapshot.is_running() && self.mode_at_start.is_some() && self.mode_at_start != current
    }
}
