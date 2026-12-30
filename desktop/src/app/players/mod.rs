//! The Players page: the list, one player's settings and adding one.

mod add;
pub mod backend;
mod detail;
pub(crate) mod fields;
mod list;
pub mod pattern;
pub(crate) mod patterns;
pub mod sources;
mod widgets;

use egui::Ui;

use crate::app::forms::{Forms, Saved, Undo};
use crate::app::rows::Rows;
use crate::cover::CoverCache;
use crate::model::AppSnapshot;
use crate::model::UiAction;
use crate::store::{key, Change};

pub use backend::{Action, Reply};
pub use patterns::AllowedHelp;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Shown,
    Hidden,
}

#[derive(Debug, Default)]
enum Sub {
    #[default]
    List,
    Source {
        /// Missing when the page was asked for every player or website.
        id: Option<String>,
        website: bool,
        every: bool,
    },
    Add(Box<add::AddForm>),
}

#[derive(Debug, Default)]
pub struct PlayersPage {
    filter: Filter,
    sub: Sub,
    /// The player with the short setup form open under it.
    setup: Option<String>,
    /// The setup form that shows the field for an own Discord app.
    own_app: Option<String>,
    editor: Option<patterns::Editor>,
    field: Option<fields::Editor>,
    tests: patterns::Tests,
    ask_remove: bool,
    error: Option<String>,
    /// The list of patterns shown in full.
    show_all: Option<Vec<String>>,
    /// Bring the setup form into view once.
    scroll: bool,
    /// The player just opened here, for the preview to turn to once.
    preview: Option<String>,
    to_allowed: bool,
}

impl PlayersPage {
    /// Back to the plain list, as the tab is opened.
    pub fn leave(&mut self) {
        let filter = self.filter;
        *self = Self {
            filter,
            ..Default::default()
        };
    }

    /// The settings with typed text in an open editor.
    pub(in crate::app) fn unsaved(&self) -> impl Iterator<Item = &[String]> {
        let field = self.field.as_ref().and_then(fields::Editor::unsaved);
        let pattern = self.editor.as_ref().and_then(patterns::Editor::unsaved);
        field.into_iter().chain(pattern)
    }

    /// A link check asked for before the file was mended must not save by itself.
    pub fn mended(&mut self) {
        self.editor.take_if(|e| e.replaces_an_item());
        if let Some(field) = self.field.as_mut() {
            field.mended();
        }
    }

    pub fn close_editors(&mut self) {
        self.field = None;
        self.editor = None;
    }

    pub fn open_every(&mut self, website: bool) {
        self.leave();
        self.sub = Sub::Source {
            id: None,
            website,
            every: true,
        };
    }

    /// Opens the settings of one player or website, named as the service names it.
    /// The caller switches to the Players tab first.
    pub fn open_settings(&mut self, id: &str) {
        self.leave();
        self.preview = Some(id.to_string());
        self.sub = Sub::Source {
            id: Some(id.to_string()),
            website: id.starts_with("web:") || id.starts_with("new-web:"),
            every: false,
        };
    }

    /// The player the preview beside the page should show.
    pub fn previewed(&self) -> Option<&str> {
        match &self.sub {
            Sub::Source { id, .. } => id.as_deref(),
            _ => None,
        }
    }

    /// Waits until the player has something to preview.
    pub fn take_preview(&mut self, has: impl Fn(&str) -> bool) -> Option<String> {
        self.preview.take_if(|id| has(id))
    }

    /// Whether a title and a way back stay above the page.
    pub fn has_head(&self) -> bool {
        !matches!(self.sub, Sub::List)
    }

    /// The part of an inner page that stays in place while the rest scrolls.
    pub fn head(&mut self, ui: &mut Ui, rows: &mut Rows) {
        ui.spacing_mut().item_spacing = egui::Vec2::new(8.0, 4.0);
        let title = match &self.sub {
            Sub::List => return,
            Sub::Add(_) => "Add a player or website".to_string(),
            Sub::Source {
                id: None,
                website,
                every: true,
            } => format!("Every {}", if *website { "website" } else { "player" }),
            Sub::Source { website, .. } => {
                format!("{} settings", if *website { "Website" } else { "Player" })
            }
        };
        if widgets::page_head(ui, &title, &rows.p) {
            rows.commit_numbers();
            self.leave();
        }
    }

    /// Tells one inner page from another, so each starts at its top.
    pub fn page_id(&self) -> egui::Id {
        match &self.sub {
            Sub::Source { id, every, .. } => egui::Id::unique(("source", id, every)),
            Sub::Add(_) => egui::Id::unique("add"),
            Sub::List => egui::Id::unique("list"),
        }
    }

    /// Returns true when the person asked for the allowed players.
    pub fn show(&mut self, ui: &mut Ui, rows: &mut Rows, covers: &mut CoverCache) -> bool {
        ui.spacing_mut().item_spacing = egui::Vec2::new(8.0, 4.0);
        self.tests.watch(rows);
        match &self.sub {
            Sub::List => list::show(ui, self, rows, covers),
            Sub::Source { .. } => detail::show(ui, self, rows, covers),
            Sub::Add(_) => add::show(ui, self, rows),
        }
        std::mem::take(&mut self.to_allowed)
    }

    fn ask(rows: &mut Rows, action: Action) {
        rows.actions.push(UiAction::Players(action));
    }

    fn turn_on(rows: &mut Rows, source: &sources::Source) {
        let known = rows
            .snapshot
            .settings
            .as_ref()
            .map(sources::known)
            .unwrap_or_default();
        Self::ask(
            rows,
            Action::TurnOn {
                id: source.id.clone(),
                label: source.label.clone(),
                known,
            },
        );
    }

    pub fn answered(&mut self, reply: Reply, forms: &mut Forms, snapshot: &AppSnapshot) {
        match reply {
            Reply::Picture { url, result } => {
                if let Some(field) = self.field.as_mut() {
                    field.checked(&url, result);
                }
            }
            Reply::Pattern {
                kind,
                pattern,
                result,
            } => {
                forms
                    .allowed
                    .tests
                    .answered(kind, pattern.clone(), result.clone());
                self.tests.answered(kind, pattern, result);
            }
            Reply::TurnedOn {
                asked,
                label,
                known,
                result,
            } => match result {
                Ok(id) => {
                    let new =
                        asked.starts_with("new-") && !known.is_empty() && !known.contains(&id);
                    self.added(&asked, id, new.then_some(label), forms);
                }
                Err(err) => self.error = Some(err),
            },
            Reply::Added(result) => match result {
                Ok(_) if !matches!(self.sub, Sub::Add(_)) => {}
                Ok(added) if added.already_exists => {
                    let label = sources::find(snapshot, &added.id)
                        .map_or_else(|| added.id.clone(), |s| s.label);
                    self.already(&added.id, &label, forms);
                }
                Ok(added) => {
                    let label = match &self.sub {
                        Sub::Add(form) => Some(form.sent.clone()),
                        _ => None,
                    };
                    self.added("", added.id, label, forms);
                }
                Err(err) => match &mut self.sub {
                    Sub::Add(form) => form.refused(err),
                    _ => self.error = Some(err),
                },
            },
            Reply::Removed {
                id,
                label,
                undoable,
                result,
            } => match result {
                Ok(token) => {
                    if self.setup.as_deref() == Some(&id) {
                        self.setup = None;
                    }
                    if matches!(&self.sub, Sub::Source { id: Some(open), .. } if *open == id) {
                        self.leave();
                    }
                    let undo = token
                        .filter(|_| undoable)
                        .map_or(Undo::None, |token| Undo::Write {
                            token,
                            changes: Vec::new(),
                        });
                    forms.saved = Some(Saved {
                        ticket: 0,
                        text: format!("{label} removed"),
                        undo,
                    });
                }
                Err(err) => self.error = Some(err),
            },
            Reply::Allowed {
                label,
                undo,
                result,
            } => match result {
                Ok(allowed) => {
                    if let Sub::Source { id: Some(open), .. } = &mut self.sub {
                        if open.starts_with("new-") {
                            *open = allowed.id;
                        }
                    }
                    forms.saved = Some(Saved {
                        ticket: 0,
                        text: format!("{label} added to allowed players"),
                        undo: match allowed.undo {
                            Some(token) => Undo::Write {
                                token,
                                changes: undo,
                            },
                            None => Undo::Changes(undo),
                        },
                    });
                }
                Err(err) => self.error = Some(err),
            },
        }
    }

    /// Opens what was asked to be added and says it is there.
    fn already(&mut self, id: &str, label: &str, forms: &mut Forms) {
        self.open_settings(id);
        forms.saved = Some(Saved {
            ticket: 0,
            text: format!("{label} is already added"),
            undo: Undo::None,
        });
    }

    /// Something was just added or turned on, so its short setup form opens.
    fn added(&mut self, asked: &str, id: String, new: Option<String>, forms: &mut Forms) {
        forms.saved = new.map(|label| Saved {
            ticket: 0,
            text: format!("{label} added"),
            undo: Undo::Remove {
                id: id.clone(),
                label,
            },
        });
        match &mut self.sub {
            Sub::Source { id: Some(open), .. } if open == asked => *open = id,
            Sub::Source { .. } => {}
            _ => {
                self.leave();
                self.filter = Filter::All;
                self.preview = Some(id.clone());
                self.setup = Some(id);
                self.scroll = true;
            }
        }
    }
}

/// What the remove and allow buttons put back when undone.
fn before(rows: &Rows, paths: &[Vec<String>]) -> Vec<Change> {
    let Some(settings) = rows.snapshot.settings.as_ref() else {
        return Vec::new();
    };
    paths.iter().filter_map(|p| settings.inverse(p)).collect()
}

fn allow(rows: &mut Rows, source: &sources::Source) {
    let mut paths = vec![key("allowed_players")];
    if let Some(name) = source.key() {
        paths.push(vec![
            source.section().to_string(),
            name.to_string(),
            "ignore".to_string(),
        ]);
    }
    let undo = before(rows, &paths);
    PlayersPage::ask(
        rows,
        Action::AllowAndShow {
            id: source.id.clone(),
            label: source.label.clone(),
            undo,
        },
    );
}
