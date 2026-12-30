//! What the person has typed or asked for and the file does not hold yet.

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;

use serde_json::Value;

use super::players::AllowedHelp;
use crate::model::{AppSnapshot, UiAction};
use crate::store::{key, Change, Settings};

pub type Path = Vec<String>;

/// Differs once the file's content or permissions have been touched.
type Stamp = Option<(i64, i64, u64)>;

fn stamp(file: &str) -> Stamp {
    let meta = std::fs::metadata(file).ok()?;
    Some((meta.ctime(), meta.ctime_nsec(), meta.len()))
}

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
    /// The file as it was when the write was asked for.
    stamp: Stamp,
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
    /// How many writes were refused so far.
    pub failures: u64,
    /// The service keeps what it needs to undo its own restore.
    undo_needs_service: bool,
    /// `event_driven` as first seen for the running service.
    mode_at_start: Option<bool>,
    /// Drafts typed and not sent yet, with the value they were typed over. Only
    /// these may be saved by leaving a field.
    typed: BTreeMap<Path, Value>,
    /// Drafts whose write was refused, with the value and file they met.
    refused: BTreeMap<Path, (Option<Value>, Stamp)>,
    /// Drafts kept over a mended file, as they were then.
    held: BTreeMap<Path, String>,
    file: String,
    was_readonly: bool,
    was_running: Option<bool>,
}

impl Forms {
    /// The person typed a draft that leaving the field may save.
    pub fn typed(&mut self, settings: &Settings, path: &[String]) {
        let over = self.value(settings, path);
        self.typed.insert(path.to_vec(), over);
        self.held.remove(path);
    }

    /// Whether this is text that only the person can save, over a mended file.
    pub fn is_held(&self, path: &[String]) -> bool {
        self.held
            .get(path)
            .is_some_and(|text| self.drafts.get(path) == Some(text))
            && !self.errors.contains_key(path)
    }

    pub fn may_save(&self, path: &[String]) -> bool {
        self.typed.contains_key(path)
    }

    /// Forgets typed text that the file has moved on from. Returns true when the
    /// file can be written again. Typed text stays then, but only the person can
    /// save it.
    pub fn observe_file(&mut self, snapshot: &AppSnapshot) -> bool {
        self.file.clone_from(&snapshot.config.path);
        if snapshot.config.readonly() {
            self.was_readonly = true;
            return false;
        }
        let running = snapshot.is_running();
        let service_changed = self.was_running.replace(running) == Some(!running);
        if std::mem::take(&mut self.was_readonly) {
            let app = |path: &Path| path.first().is_some_and(|p| p == "app");
            self.errors.retain(|path, _| app(path));
            self.typed.clear();
            self.refused.clear();
            self.held = self.drafts.clone();
            return true;
        }
        let Some(settings) = snapshot.settings.as_ref() else {
            return false;
        };
        let mut stale = Vec::new();
        for (path, over) in &self.typed {
            if self.value(settings, path) != *over {
                stale.push(path.clone());
            }
        }
        // A file mended before it was ever read as broken only shows on disk.
        let file = (!self.refused.is_empty()).then(|| stamp(&self.file));
        let mut touched = Vec::new();
        for (path, (held, met)) in &mut self.refused {
            let now = settings.current(path);
            if service_changed || held.get_or_insert_with(|| now.clone()) != &now {
                stale.push(path.clone());
            } else if file != Some(*met) {
                touched.push(path.clone());
            }
        }
        // The value is the same, so the text stays and only the person can save it.
        for path in touched {
            self.refused.remove(&path);
            self.errors.remove(&path);
            if let Some(text) = self.drafts.get(&path) {
                self.held.insert(path, text.clone());
            }
        }
        for path in stale {
            self.typed.remove(&path);
            self.refused.remove(&path);
            self.drafts.remove(&path);
            self.errors.remove(&path);
        }
        false
    }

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
                self.typed.remove(&c.path);
                self.refused.remove(&c.path);
                self.errors.remove(&c.path);
                self.held.remove(&c.path);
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
            stamp: stamp(&self.file),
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
                // The app's own write is no sign that the file was mended.
                let own = stamp(&self.file);
                for (_, met) in self.refused.values_mut() {
                    *met = own;
                }
                for other in &mut self.pending {
                    other.stamp = own;
                }
                let pending = &self.pending[at];
                let finished = self.open_editor.as_ref().is_some_and(|open| {
                    pending.changes.iter().any(|c| c.path == *open)
                        && !self.drafts.contains_key(open)
                });
                if finished {
                    self.open_editor = None;
                }
            }
            Err(reason) => {
                self.failures += 1;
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
                    self.refused
                        .insert(change.path.clone(), (None, pending.stamp));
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

    pub fn unanswered(&self) -> Vec<u64> {
        let waiting = self.pending.iter().filter(|p| !p.done);
        waiting.map(|p| p.ticket).collect()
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
