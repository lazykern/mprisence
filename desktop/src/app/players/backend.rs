//! What the Players page asks for beyond plain settings writes.

use std::time::Duration;

use dbus::blocking::Connection;
use serde::Deserialize;

use crate::ipc::{call_text, CallError, LIST_TIMEOUT};
use crate::store::{self, Added, Change};

const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    CheckPicture {
        url: String,
    },
    /// `kind` is "player" or "website".
    TestPattern {
        kind: &'static str,
        pattern: String,
    },
    TurnOn {
        id: String,
        label: String,
        /// The ids the settings named when asked, so only a new one can be undone.
        known: Vec<String>,
    },
    Add {
        name: String,
        website: bool,
        target: String,
    },
    Remove {
        id: String,
        label: String,
        /// Whether to offer to put it back.
        undoable: bool,
    },
    AllowAndShow {
        id: String,
        label: String,
        undo: Vec<Change>,
    },
}

impl Action {
    pub fn writes(&self) -> bool {
        !matches!(self, Self::CheckPicture { .. } | Self::TestPattern { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PictureCheck {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Matched {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PatternTest {
    pub valid: bool,
    #[serde(default)]
    pub matches: Vec<Matched>,
}

#[derive(Debug, Clone)]
pub enum Reply {
    Picture {
        url: String,
        /// `Err` when the check could not be asked for.
        result: Result<PictureCheck, String>,
    },
    Pattern {
        kind: &'static str,
        pattern: String,
        result: Result<PatternTest, String>,
    },
    TurnedOn {
        asked: String,
        label: String,
        known: Vec<String>,
        result: Result<String, String>,
    },
    Added(Result<Added, String>),
    Removed {
        id: String,
        label: String,
        undoable: bool,
        result: Result<Option<String>, String>,
    },
    Allowed {
        label: String,
        undo: Vec<Change>,
        result: Result<store::Allowed, String>,
    },
}

fn read<T: for<'de> Deserialize<'de>>(json: Result<String, CallError>) -> Result<T, String> {
    let json = json.map_err(|e| e.message())?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

pub fn run(conn: Option<&Connection>, action: Action) -> Reply {
    let no_bus = || "Session D-Bus is unavailable.".to_string();
    match action {
        Action::CheckPicture { url } => {
            let result = conn.ok_or_else(no_bus).and_then(|c| {
                let args = (url.as_str(),);
                read(call_text(c, "CheckImageUrl", args, CHECK_TIMEOUT))
            });
            Reply::Picture { url, result }
        }
        Action::TestPattern { kind, pattern } => {
            let result = conn.ok_or_else(no_bus).and_then(|c| {
                let args = (kind, pattern.as_str());
                read(call_text(c, "TestPattern", args, LIST_TIMEOUT))
            });
            Reply::Pattern {
                kind,
                pattern,
                result,
            }
        }
        Action::TurnOn { id, label, known } => Reply::TurnedOn {
            result: store::turn_on(conn, &id),
            asked: id,
            label,
            known,
        },
        Action::Add {
            name,
            website,
            target,
        } => Reply::Added(store::add_source(conn, &name, website, &target)),
        Action::Remove {
            id,
            label,
            undoable,
        } => {
            let result = match id.split_once(':') {
                Some((kind, key)) => store::remove_source(conn, kind == "web", key),
                None => Err(format!("Could not find {label}.")),
            };
            Reply::Removed {
                id,
                label,
                undoable,
                result,
            }
        }
        Action::AllowAndShow { id, label, undo } => Reply::Allowed {
            result: store::allow_and_show(conn, &id),
            label,
            undo,
        },
    }
}
