//! Asking the service what a line shows, or its library while it is stopped.

use std::collections::HashMap;

use dbus::blocking::Connection;
use mprisence::template::{render_preview_lines, sample_context_for_player};
use serde::Deserialize;

use crate::ipc::{call_text, name_has_owner, LIST_TIMEOUT};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Preview {
        ticket: u64,
        player_id: String,
        lines: Vec<String>,
    },
    CheckPicture {
        url: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Rendered {
    pub text: Option<String>,
    pub error: Option<String>,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Previewed {
    /// Rendered with what is playing, not with example values.
    pub is_live: bool,
    pub lines: Vec<Rendered>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Picture {
    pub ok: bool,
    #[serde(default)]
    pub preview_data_url: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Reply {
    Preview {
        ticket: u64,
        result: Result<Previewed, String>,
    },
    Picture {
        url: String,
        result: Result<Picture, String>,
    },
}

fn owner(conn: Option<&Connection>) -> Option<&Connection> {
    conn.filter(|c| name_has_owner(c).unwrap_or(false))
}

fn read<T: serde::de::DeserializeOwned>(json: &str) -> Result<T, String> {
    serde_json::from_str(json).map_err(|e| e.to_string())
}

fn preview(
    conn: Option<&Connection>,
    player_id: &str,
    lines: Vec<String>,
) -> Result<Previewed, String> {
    let Some(conn) = owner(conn) else {
        let player = Some(player_id).filter(|p| !p.is_empty());
        let lines = render_preview_lines(&lines, &sample_context_for_player(player))
            .into_iter()
            .map(|l| Rendered {
                text: l.text,
                error: l.error,
                line: l.line,
                column: l.column,
            })
            .collect();
        return Ok(Previewed {
            is_live: false,
            lines,
        });
    };
    let json = if player_id.is_empty() {
        call_text(conn, "PreviewText", (lines,), LIST_TIMEOUT)
    } else {
        let args = (player_id.to_string(), lines);
        call_text(conn, "PreviewTextForPlayer", args, LIST_TIMEOUT)
    };
    read(&json.map_err(|e| e.message())?)
}

pub fn run(conn: Option<&Connection>, action: Action) -> Reply {
    match action {
        Action::Preview {
            ticket,
            player_id,
            lines,
        } => Reply::Preview {
            ticket,
            result: preview(conn, &player_id, lines),
        },
        Action::CheckPicture { url } => {
            let result = match owner(conn) {
                Some(conn) => call_text(conn, "CheckImageUrl", (url.clone(),), LIST_TIMEOUT * 2)
                    .map_err(|e| e.message())
                    .and_then(|json| read(&json)),
                None => Err("The link cannot be checked while mprisence is off.".to_string()),
            };
            Reply::Picture { url, result }
        }
    }
}

/// What each source text shows for one player and track.
#[derive(Debug, Default)]
pub struct Cache {
    player: String,
    /// What the last request was sent for.
    asked: Vec<String>,
    track: String,
    ticket: u64,
    pending: bool,
    pub lines: HashMap<String, Rendered>,
    pub live: bool,
    pub failed: Option<String>,
}

impl Cache {
    /// The request to send, when what is wanted or the track has changed.
    pub fn want(
        &mut self,
        player: &str,
        track: String,
        mut sources: Vec<String>,
    ) -> Option<Action> {
        sources.sort();
        sources.dedup();
        if self.player != player {
            self.lines.clear();
            self.asked.clear();
            self.player = player.to_string();
            self.pending = false;
        }
        if self.pending || (sources == self.asked && track == self.track) {
            return None;
        }
        self.ticket += 1;
        self.pending = true;
        self.asked = sources.clone();
        self.track = track;
        Some(Action::Preview {
            ticket: self.ticket,
            player_id: player.to_string(),
            lines: sources,
        })
    }

    pub fn answer(&mut self, ticket: u64, result: Result<Previewed, String>) {
        if ticket != self.ticket || !self.pending {
            return;
        }
        self.pending = false;
        match result {
            Ok(reply) => {
                self.failed = None;
                self.live = reply.is_live;
                self.lines = self.asked.iter().cloned().zip(reply.lines).collect();
            }
            Err(reason) => self.failed = Some(reason),
        }
    }

    pub fn get(&self, source: &str) -> Option<&Rendered> {
        self.lines.get(source)
    }

    /// The text, when the source renders.
    pub fn text(&self, source: &str) -> Option<&str> {
        self.get(source)?.text.as_deref()
    }
}
