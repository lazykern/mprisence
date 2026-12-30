//! The one place that reads and writes settings. It asks the service, or uses the
//! service's own library code while no service owns the name.

use std::collections::BTreeMap;
use std::path::Path;

use dbus::blocking::Connection;
use mprisence::config::backup::{self, RestoreUndo};
use mprisence::config::settings;
use mprisence::players;
use serde_json::Value;

use crate::ipc::{call_text, name_has_owner, read_reply, CallError, LIST_TIMEOUT, WRITE_TIMEOUT};
use crate::model::{SettingValue, SettingsReply};

/// The path of one field of a player or website.
pub(crate) fn field_path(section: &str, name: &str, field: &str) -> Vec<String> {
    [section, name, field].map(String::from).to_vec()
}

pub fn key(dotted: &str) -> Vec<String> {
    dotted.split('.').map(str::to_owned).collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings(BTreeMap<Vec<String>, SettingValue>);

impl From<SettingsReply> for Settings {
    fn from(reply: SettingsReply) -> Self {
        Self(
            reply
                .settings
                .into_iter()
                .map(|e| (e.path.clone(), e))
                .collect(),
        )
    }
}

impl Settings {
    pub fn entry(&self, path: &[String]) -> Option<&SettingValue> {
        self.0.get(path)
    }

    pub fn entries(&self) -> impl Iterator<Item = &SettingValue> {
        self.0.values()
    }

    /// What the service uses now, whether or not the file sets it.
    pub fn current(&self, path: &[String]) -> Value {
        self.entry(path)
            .map(|e| match &e.effective {
                Some(v) if !v.is_null() => v.clone(),
                _ => e.value.clone(),
            })
            .unwrap_or_default()
    }

    /// The write that puts `path` back as it is now. Hidden values cannot be read back.
    pub fn inverse(&self, path: &[String]) -> Option<Change> {
        let entry = self.entry(path)?;
        if entry.secret {
            return None;
        }
        Some(Change {
            path: path.to_vec(),
            value: entry.modified.then(|| entry.value.clone()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: Vec<String>,
    /// `None` removes the key from the file.
    pub value: Option<Value>,
}

impl Change {
    pub fn set(path: &[String], value: impl Into<Value>) -> Self {
        Self {
            path: path.to_vec(),
            value: Some(value.into()),
        }
    }

    pub fn reset(path: &[String]) -> Self {
        Self {
            path: path.to_vec(),
            value: None,
        }
    }
}

fn parse_reply(json: &str) -> Result<Settings, CallError> {
    serde_json::from_str::<SettingsReply>(json)
        .map(Settings::from)
        .map_err(|e| CallError::Unreadable(e.to_string()))
}

pub fn read_service(conn: &Connection) -> Result<Settings, CallError> {
    parse_reply(&call_text(conn, "GetSettings", (), LIST_TIMEOUT)?)
}

/// The file as the service would read it. A file with a mistake gives the defaults.
pub fn read_file(config: &Path) -> Result<Settings, String> {
    let output = settings::get_settings(config).or_else(|_| {
        let nothing = config.join("unreadable");
        settings::get_settings(&nothing)
    })?;
    let json = serde_json::to_string(&output).map_err(|e| e.to_string())?;
    parse_reply(&json).map_err(|e| e.message())
}

fn pairs(changes: &[Change]) -> Vec<(Vec<String>, String)> {
    let text = |value: &Option<Value>| match value {
        Some(v) => v.to_string(),
        None => "null".to_string(),
    };
    changes
        .iter()
        .map(|c| (c.path.clone(), text(&c.value)))
        .collect()
}

/// The undo token in a reply. An older service sends none.
fn token(reply: Result<String, CallError>) -> Result<Option<String>, String> {
    #[derive(serde::Deserialize)]
    struct Reply {
        undo: Option<String>,
    }
    let json = reply.map_err(|e| e.message())?;
    Ok(serde_json::from_str::<Reply>(&json)
        .ok()
        .and_then(|r| r.undo))
}

/// Changes that belong together go in one write. Returns what `undo` takes, if it can be undone.
pub fn write(
    conn: Option<&Connection>,
    config: &Path,
    changes: &[Change],
) -> Result<Option<String>, String> {
    let Some(conn) = service(conn)? else {
        return match changes {
            [Change { path, value: None }] => settings::reset_setting(config, path),
            _ => settings::set_settings(config, &pairs(changes)),
        };
    };
    token(match changes {
        [Change { path, value: None }] => {
            call_text(conn, "ResetSetting", (path.clone(),), WRITE_TIMEOUT)
        }
        [Change {
            path,
            value: Some(value),
        }] => call_text(
            conn,
            "SetSetting",
            (path.clone(), value.to_string()),
            WRITE_TIMEOUT,
        ),
        _ => call_text(conn, "SetSettings", (pairs(changes),), WRITE_TIMEOUT),
    })
}

/// Takes back the write `token` came from. `changes` set the old values if the file has moved on,
/// unless what the write touched was changed again, which is an error.
pub fn undo(
    conn: Option<&Connection>,
    config: &Path,
    token: &str,
    changes: &[Change],
) -> Result<(), String> {
    match service(conn)? {
        Some(conn) => call_text(conn, "UndoWrite", (token, pairs(changes)), WRITE_TIMEOUT)
            .map(|_| ())
            .map_err(|e| e.message()),
        None => mprisence::config::undo::undo(config, token, &pairs(changes)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Added {
    pub id: String,
    #[serde(default)]
    pub already_exists: bool,
}

/// The connection to ask, when a service owns the name.
fn service(conn: Option<&Connection>) -> Result<Option<&Connection>, String> {
    match conn {
        Some(conn) => Ok(name_has_owner(conn)
            .map_err(|e| e.message())?
            .then_some(conn)),
        None => Ok(None),
    }
}

pub fn add_source(
    conn: Option<&Connection>,
    name: &str,
    website: bool,
    target: &str,
) -> Result<Added, String> {
    if let Some(conn) = service(conn)? {
        let kind = if website { "website" } else { "player" };
        return read_reply(call_text(
            conn,
            "AddPlayer",
            (name, kind, target),
            WRITE_TIMEOUT,
        ));
    }
    let (player, site) = if website {
        (None, Some(target))
    } else {
        (Some(target), None)
    };
    players::add_source_with_details(name, player, site, None, None).map(|r| Added {
        id: r.id,
        already_exists: r.already_exists,
    })
}

pub fn remove_source(
    conn: Option<&Connection>,
    website: bool,
    name: &str,
) -> Result<Option<String>, String> {
    let kind = if website { "website" } else { "player" };
    match service(conn)? {
        Some(conn) => token(call_text(conn, "RemoveEntry", (kind, name), WRITE_TIMEOUT)),
        None => players::remove_entry(kind, name),
    }
}

/// Shows a player the settings may not name yet, and says the id it has now.
pub fn turn_on(conn: Option<&Connection>, id: &str) -> Result<String, String> {
    match service(conn)? {
        Some(conn) => {
            read_reply::<Added>(call_text(conn, "SetPlayerShown", (id, true), WRITE_TIMEOUT))
                .map(|r| r.id)
        }
        None => players::set_player_enabled_with_key(id, true).map(|r| r.id),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Allowed {
    pub id: String,
    /// What `undo` takes. An older service sends none.
    #[serde(default)]
    pub undo: Option<String>,
}

pub fn allow_and_show(conn: Option<&Connection>, id: &str) -> Result<Allowed, String> {
    match service(conn)? {
        Some(conn) => {
            let json = call_text(conn, "AllowAndShowPlayer", (id,), WRITE_TIMEOUT)
                .map_err(|e| e.message())?;
            serde_json::from_str(&json).map_err(|e| e.to_string())
        }
        None => players::allow_and_show_player(id).map(|r| Allowed {
            id: r.id,
            undo: r.undo,
        }),
    }
}

/// Whoever restored the defaults is who can undo it.
#[derive(Debug, Clone)]
pub enum UndoRestore {
    Service,
    File(RestoreUndo),
}

#[derive(Debug, Clone)]
pub struct Restored {
    pub message: String,
    pub undo: Option<UndoRestore>,
}

pub fn restore_defaults(conn: &Connection, config: &Path) -> Result<Restored, String> {
    let (backup_path, undo) = if name_has_owner(conn).map_err(|e| e.message())? {
        #[derive(serde::Deserialize)]
        struct Reply {
            backup_path: Option<String>,
            #[serde(default)]
            can_undo: bool,
        }
        let json =
            call_text(conn, "RestoreDefaults", (), WRITE_TIMEOUT).map_err(|e| e.message())?;
        let reply: Reply = serde_json::from_str(&json).map_err(|e| e.to_string())?;
        (
            reply.backup_path.map(std::path::PathBuf::from),
            reply.can_undo.then_some(UndoRestore::Service),
        )
    } else {
        let done = backup::restore_defaults(config)?;
        (done.backup_path, Some(UndoRestore::File(done.undo)))
    };
    let message = match backup_path.as_deref().and_then(|p| p.file_name()) {
        Some(name) => format!(
            "Defaults restored. The old file is saved as {}.",
            name.to_string_lossy()
        ),
        None => "Defaults restored.".to_string(),
    };
    Ok(Restored { message, undo })
}

pub fn undo_restore(conn: &Connection, config: &Path, undo: &UndoRestore) -> Result<(), String> {
    match undo {
        UndoRestore::Service => call_text(conn, "UndoRestoreDefaults", (), WRITE_TIMEOUT)
            .map(|_| ())
            .map_err(|e| e.message()),
        UndoRestore::File(undo) => backup::undo_restore_defaults(config, undo),
    }
}

pub fn format_number(value: u64, scale: u64) -> String {
    if scale == 1000 {
        let text = format!("{}.{:03}", value / 1000, value % 1000);
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        (value / scale).to_string()
    }
}

/// Reads what was typed as the whole number the file holds, without going through floats.
pub fn parse_number(text: &str, scale: u64, min: u64, max: Option<u64>) -> Result<u64, String> {
    let word = if scale == 1000 { "" } else { "whole " };
    let range = || match max {
        Some(max) => format!(
            "Use a {word}number from {} to {}.",
            format_number(min, scale),
            format_number(max, scale)
        ),
        None => format!(
            "Use a {word}number of at least {}.",
            format_number(min, scale)
        ),
    };
    let text = text.trim().replace(',', ".");
    let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() && part.is_empty() || !digits(whole) || !digits(part) {
        return Err(range());
    }
    let part = part.trim_end_matches('0');
    if !part.is_empty() && scale != 1000 {
        return Err(range());
    }
    if part.len() > 3 {
        return Err("Use at most three decimals.".to_string());
    }
    let too_large = || "This number is too large.".to_string();
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| too_large())?
    };
    let thousandths: u64 = format!("{part:0<3}").parse().unwrap_or(0);
    let value = whole
        .checked_mul(scale)
        .and_then(|v| v.checked_add(if scale == 1000 { thousandths } else { 0 }))
        .ok_or_else(too_large)?;
    if value < min || max.is_some_and(|max| value > max) {
        return Err(range());
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_seconds_become_exact_milliseconds() {
        assert_eq!(parse_number("2", 1000, 1, None), Ok(2000));
        assert_eq!(parse_number("1.001", 1000, 1, None), Ok(1001));
        assert_eq!(parse_number("0,5", 1000, 500, None), Ok(500));
        assert_eq!(format_number(1001, 1000), "1.001");
        assert_eq!(format_number(2000, 1000), "2");
        assert_eq!(
            parse_number("0.4", 1000, 500, None),
            Err("Use a number of at least 0.5.".into())
        );
        assert_eq!(
            parse_number("101", 1, 0, Some(100)),
            Err("Use a whole number from 0 to 100.".into())
        );
        assert!(parse_number("1.5", 1, 0, None).is_err());
        assert!(parse_number("-1", 1, 0, None).is_err());
        assert!(parse_number("", 1, 0, None).is_err());
        assert_eq!(
            parse_number("1.0001", 1000, 1, None),
            Err("Use at most three decimals.".into())
        );
    }
}
