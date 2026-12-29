use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};

pub const EXTENSION_URL: &str = "https://extensions.gnome.org/extension/615/appindicator-support/";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorScheme {
    #[default]
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrayStatus {
    #[default]
    Available,
    UnavailableGnome,
    UnavailableOther,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ServiceConnection {
    #[default]
    Connecting,
    Running,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerTransition {
    Starting,
    Stopping,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscordAnswer {
    Waiting,
    Accepted,
    Refused,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ServiceState {
    pub format: u8,
    pub version: String,
    pub config_path: String,
    pub config_error: Option<String>,
    pub config_writable: bool,
    pub discord_connected: bool,
    pub activities: Vec<ActivityInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct ActivityInfo {
    pub player_id: Option<String>,
    pub player_name: String,
    pub activity_type: String,
    pub details: String,
    pub state: String,
    pub large_text: String,
    pub small_text: String,
    pub cover_url: Option<String>,
    pub position_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    pub playback_state: String,
    pub discord_status: Option<DiscordAnswer>,
    pub discord_reason: Option<String>,
    pub is_example: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct PlayersReply {
    pub format: u8,
    pub players: Vec<PlayerRow>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct PlayerRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub title: Option<String>,
    pub state: Option<String>,
    pub shown: bool,
    pub running: bool,
    pub blocked_reason: Option<String>,
    pub blocked_option: Option<String>,
    pub built_in: Option<bool>,
    pub discord_status: Option<DiscordAnswer>,
    pub discord_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenConfigDetail {
    pub line: Option<usize>,
    pub snippet: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct AppSnapshot {
    pub connection: ServiceConnection,
    pub state: Option<ServiceState>,
    pub state_fetched_at: Option<Instant>,
    pub players: Vec<PlayerRow>,
    pub local_config_path: String,
    pub local_config_error: Option<String>,
    pub local_config_writable: bool,
    pub last_error: Option<String>,
    pub status_message: Option<String>,
    pub transition: Option<PowerTransition>,
    pub tray: TrayStatus,
    pub theme: ColorScheme,
    pub show_tray_icon: bool,
    pub busy_players: Vec<String>,
}

impl Default for AppSnapshot {
    fn default() -> Self {
        let cfg_path = mprisence::config::edit::config_path();
        Self {
            connection: ServiceConnection::Connecting,
            state: None,
            state_fetched_at: None,
            players: Vec::new(),
            local_config_path: cfg_path.display().to_string(),
            local_config_error: None,
            local_config_writable: true,
            last_error: None,
            status_message: None,
            transition: None,
            tray: TrayStatus::Available,
            theme: ColorScheme::Light,
            show_tray_icon: true,
            busy_players: Vec::new(),
        }
    }
}

impl AppSnapshot {
    pub fn is_running(&self) -> bool {
        self.connection == ServiceConnection::Running
    }

    pub fn config_path(&self) -> &str {
        self.state
            .as_ref()
            .map(|s| s.config_path.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.local_config_path)
    }

    pub fn config_error(&self) -> Option<&str> {
        self.state
            .as_ref()
            .and_then(|s| s.config_error.as_deref())
            .or(self.local_config_error.as_deref())
    }

    pub fn config_writable(&self) -> bool {
        self.state
            .as_ref()
            .map(|s| s.config_writable)
            .unwrap_or(self.local_config_writable)
    }

    pub fn discord_connected(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.discord_connected)
    }

    pub fn open_players(&self) -> Vec<&PlayerRow> {
        self.players.iter().filter(|p| p.running).collect()
    }

    pub fn power_label(&self) -> &'static str {
        match self.transition {
            Some(PowerTransition::Starting) => "Starting…",
            Some(PowerTransition::Stopping) => "Stopping…",
            None => "Show on Discord",
        }
    }

    pub fn is_broken_stopped(&self) -> bool {
        !self.is_running() && self.config_error().is_some()
    }

    pub fn activity_for_player(&self, row: &PlayerRow) -> Option<&ActivityInfo> {
        let state = self.state.as_ref()?;
        state
            .activities
            .iter()
            .find(|a| a.player_id.as_deref() == Some(row.id.as_str()))
    }

    pub fn row_status(&self, row: &PlayerRow) -> RowStatus {
        if let Some(reason) = row.blocked_option.as_deref() {
            if reason == "web_player_enabled" {
                return RowStatus::WebDisabled;
            }
            if reason == "allowed_players" {
                return RowStatus::NotAllowed;
            }
        }
        if !row.running {
            return RowStatus::None;
        }
        if !row.shown && row.built_in == Some(false) && row.id.starts_with("new-") {
            return RowStatus::New;
        }
        if !row.shown && row.id.starts_with("new-") {
            return RowStatus::New;
        }
        if !row.shown {
            return RowStatus::None;
        }
        if row.state.as_deref() == Some("paused") {
            return RowStatus::Paused;
        }
        if !self.is_running() || !self.discord_connected() {
            return RowStatus::None;
        }
        if let Some(act) = self.activity_for_player(row) {
            match act.discord_status {
                Some(DiscordAnswer::Accepted) => return RowStatus::OnDiscord,
                Some(DiscordAnswer::Refused) => {
                    return RowStatus::Refused(act.discord_reason.clone());
                }
                Some(DiscordAnswer::Waiting) | None => return RowStatus::None,
            }
        }
        match row.discord_status {
            Some(DiscordAnswer::Accepted) => RowStatus::OnDiscord,
            Some(DiscordAnswer::Refused) => RowStatus::Refused(row.discord_reason.clone()),
            Some(DiscordAnswer::Waiting) | None => RowStatus::None,
        }
    }

    pub fn live_position_ms(&self, act: &ActivityInfo, now: Instant) -> Option<u64> {
        let base = act.position_ms?;
        if act.playback_state != "playing" {
            return Some(base);
        }
        let elapsed = self
            .state_fetched_at
            .map(|t| now.saturating_duration_since(t).as_millis() as u64)
            .unwrap_or(0);
        let pos = base.saturating_add(elapsed);
        Some(act.duration_ms.map_or(pos, |d| pos.min(d)))
    }

    pub fn has_ticking_progress(&self) -> bool {
        self.is_running()
            && self.state.as_ref().is_some_and(|s| {
                s.activities
                    .iter()
                    .any(|a| a.playback_state == "playing" && a.position_ms.is_some())
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowStatus {
    None,
    New,
    Paused,
    OnDiscord,
    Refused(Option<String>),
    NotAllowed,
    WebDisabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    TogglePower(bool),
    TogglePlayer { id: String, shown: bool },
    OpenConfigFile,
    RecheckConfig,
    BackupAndUseDefaults,
    OpenExtensionUrl,
}

pub fn activity_verb(activity_type: &str) -> &'static str {
    match activity_type.to_ascii_lowercase().as_str() {
        "watching" => "Watching",
        "playing" => "Playing",
        "competing" => "Competing in",
        _ => "Listening to",
    }
}

pub fn format_duration(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

pub fn shorten_home(path: &str) -> String {
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() && path.starts_with(&home) {
            return format!("~{}", &path[home.len()..]);
        }
    }
    path.to_string()
}

pub fn parse_broken_config(error: &str, path: &Path) -> BrokenConfigDetail {
    let line = extract_line_number(error);
    let snippet = line.and_then(|n| {
        let content = std::fs::read_to_string(path).ok()?;
        let text = content.lines().nth(n.checked_sub(1)?)?;
        Some(format!("{n}   {text}"))
    });
    BrokenConfigDetail {
        line,
        snippet,
        summary: error.lines().next().unwrap_or(error).trim().to_string(),
    }
}

fn extract_line_number(error: &str) -> Option<usize> {
    let lower = error.to_ascii_lowercase();
    for needle in ["line ", "line:"] {
        if let Some(idx) = lower.find(needle) {
            let rest = &lower[idx + needle.len()..];
            let digits: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(n) = digits.parse::<usize>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(98_000), "1:38");
        assert_eq!(format_duration(261_000), "4:21");
        assert_eq!(format_duration(3_661_000), "1:01:01");
    }

    #[test]
    fn never_guesses_on_discord_without_player_id_and_accepted() {
        let mut snap = AppSnapshot {
            connection: ServiceConnection::Running,
            state: Some(ServiceState {
                discord_connected: true,
                activities: vec![ActivityInfo {
                    player_id: None,
                    player_name: "VLC Media Player".into(),
                    playback_state: "playing".into(),
                    discord_status: None,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let row = PlayerRow {
            id: "player:vlc".into(),
            name: "VLC Media Player".into(),
            running: true,
            shown: true,
            state: Some("playing".into()),
            ..Default::default()
        };
        assert_eq!(snap.row_status(&row), RowStatus::None);

        let act = &mut snap.state.as_mut().unwrap().activities[0];
        act.player_id = Some("player:vlc".into());
        act.discord_status = Some(DiscordAnswer::Waiting);
        assert_eq!(snap.row_status(&row), RowStatus::None);

        let act = &mut snap.state.as_mut().unwrap().activities[0];
        act.discord_status = Some(DiscordAnswer::Refused);
        act.discord_reason = Some("it does not know this Application ID".into());
        assert_eq!(
            snap.row_status(&row),
            RowStatus::Refused(Some("it does not know this Application ID".into()))
        );

        let act = &mut snap.state.as_mut().unwrap().activities[0];
        act.discord_status = Some(DiscordAnswer::Accepted);
        assert_eq!(snap.row_status(&row), RowStatus::OnDiscord);
    }
}
