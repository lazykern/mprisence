use mprisence::appmenu::Status as AppMenuStatus;
use mprisence::config::load_config_from_file;
use mprisence::web_bridge::BridgeStatus;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::store::{Change, Settings};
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
    OlderRunning,
    NoAnswer,
    Unreadable,
}

impl ServiceConnection {
    pub fn is_on(self) -> bool {
        matches!(
            self,
            Self::Running | Self::OlderRunning | Self::NoAnswer | Self::Unreadable
        )
    }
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
pub struct DiscordUser {
    pub name: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ServiceState {
    pub format: u8,
    pub version: String,
    pub config_path: String,
    pub config_error: Option<String>,
    pub config_error_line: Option<usize>,
    pub config_writable: bool,
    pub discord_connected: bool,
    #[serde(default)]
    pub discord_user: Option<DiscordUser>,
    pub activities: Vec<ActivityInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ActivityInfo {
    pub player_id: String,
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
    pub discord_error: Option<String>,
}

pub fn power_label(transition: Option<PowerTransition>) -> &'static str {
    match transition {
        Some(PowerTransition::Starting) => "Starting…",
        Some(PowerTransition::Stopping) => "Stopping…",
        None => "Show on Discord",
    }
}

pub fn refusal_text(reason: Option<&str>) -> String {
    let message = reason.map(without_code).unwrap_or_default();
    let lower = message.to_lowercase();
    if lower.contains("client id")
        || lower.contains("unknown application")
        || lower.contains("invalid application")
    {
        "Discord refused it because it does not know this Application ID.".into()
    } else if message.is_empty() || message == "unknown error" {
        "Discord refused it.".into()
    } else {
        format!("Discord refused it: {message}")
    }
}

/// The short words for a row and the sentence behind them.
fn not_shown_words(reason: Option<&str>) -> Option<(&'static str, &'static str)> {
    Some(match reason? {
        "discord_connection" => (
            "Cannot reach Discord",
            "mprisence cannot connect to Discord. Try restarting Discord.",
        ),
        "unreadable_player" => (
            "Cannot read player",
            "mprisence cannot read this player. Try restarting the player.",
        ),
        "waiting_for_cover" => ("Waiting for cover", "It is waiting for the cover picture."),
        "stalled" => (
            "Looks stuck",
            "It looks stuck or finished. Try pausing and playing again.",
        ),
        _ => return None,
    })
}

pub fn not_shown_text(reason: Option<&str>) -> &'static str {
    not_shown_words(reason).map_or("It is not on Discord yet.", |(_, sentence)| sentence)
}

pub(crate) fn without_code(reason: &str) -> &str {
    let Some(rest) = reason.trim().strip_prefix("code ") else {
        return reason.trim();
    };
    match rest.split_once(": ") {
        Some((code, message)) if !code.contains(' ') => message.trim(),
        None if !rest.contains(' ') => "",
        _ => reason.trim(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct PlayersReply {
    pub format: u8,
    pub players: Vec<PlayerRow>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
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
    pub not_shown_reason: Option<String>,
    pub built_in: Option<bool>,
    /// Only for added entries: whether it has run since the service started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen_since_start: Option<bool>,
}

/// The one block a player can have while staying ticked.
const STREAMING_BLOCK: &str = "allow_streaming";

impl PlayerRow {
    /// Blocked in a way the checkbox cannot change.
    pub fn is_locked(&self) -> bool {
        self.blocked_option
            .as_deref()
            .is_some_and(|option| option != STREAMING_BLOCK)
    }

    /// Ticked, and its current track is kept off Discord for being online.
    pub fn is_streaming_off(&self) -> bool {
        self.running && self.shown && self.blocked_option.as_deref() == Some(STREAMING_BLOCK)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct SettingsReply {
    pub format: u8,
    pub settings: Vec<SettingValue>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct SettingValue {
    pub path: Vec<String>,
    pub value: serde_json::Value,
    pub effective: Option<serde_json::Value>,
    /// Whether config.toml sets it.
    #[serde(default)]
    pub modified: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    /// Only for secrets, whose value is never sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_set: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ImageReply {
    pub ok: bool,
    pub preview_data_url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlayerIcon {
    pub icon: String,
    pub show_icon: bool,
    /// config.toml changes the link from the bundled one.
    pub own: bool,
}

/// The icon links of the bundled players and websites.
fn bundled_icons() -> &'static std::collections::HashMap<(String, String), String> {
    static BUNDLED: std::sync::LazyLock<std::collections::HashMap<(String, String), String>> =
        std::sync::LazyLock::new(|| {
            let nothing = Path::new("/nonexistent/mprisence/config.toml");
            let Ok(settings) = crate::store::read_file(nothing) else {
                return Default::default();
            };
            settings
                .entries()
                .filter_map(|entry| match entry.path.as_slice() {
                    [section, key, field] if field == "icon" => {
                        let value = entry.effective.as_ref().unwrap_or(&entry.value);
                        Some(((section.clone(), key.clone()), value.as_str()?.to_owned()))
                    }
                    _ => None,
                })
                .collect()
        });
    &BUNDLED
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlayerIcons(pub std::collections::HashMap<(String, String), PlayerIcon>);

impl PlayerIcons {
    pub fn from_entries<'a>(entries: impl IntoIterator<Item = &'a SettingValue>) -> Self {
        let mut map = std::collections::HashMap::<(String, String), PlayerIcon>::new();
        for entry in entries {
            let [section, key, field] = entry.path.as_slice() else {
                continue;
            };
            if section != "player" && section != "web_player" {
                continue;
            }
            let value = entry.effective.as_ref().unwrap_or(&entry.value);
            let slot = map.entry((section.clone(), key.clone())).or_default();
            match field.as_str() {
                "icon" => {
                    slot.icon = value.as_str().unwrap_or_default().to_owned();
                    let changed =
                        || bundled_icons().get(&(section.clone(), key.clone())) != Some(&slot.icon);
                    slot.own = entry.modified && key != "default" && changed();
                }
                "show_icon" => slot.show_icon = value.as_bool().unwrap_or(false),
                _ => {}
            }
        }
        Self(map)
    }

    /// Whether this is a picture that players or websites without one of their own inherit.
    pub fn is_default(&self, icon: &PlayerIcon) -> bool {
        ["player", "web_player"].iter().any(|section| {
            self.0
                .get(&((*section).to_owned(), "default".to_owned()))
                .is_some_and(|default| default.icon == icon.icon)
        })
    }

    pub fn for_player(&self, player_id: &str) -> Option<&PlayerIcon> {
        let found = player_id.split_once(':').and_then(|(kind, key)| {
            let section = match kind {
                "player" => "player",
                "web" => "web_player",
                _ => return None,
            };
            self.0.get(&(section.to_owned(), key.to_owned()))
        });
        found
            .filter(|i| !i.icon.is_empty())
            .or_else(|| self.0.get(&("player".to_owned(), "default".to_owned())))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrokenConfig {
    pub message: String,
    pub line: Option<usize>,
    /// The file still reads, so the app may write the fix.
    pub editable: bool,
}

impl BrokenConfig {
    /// What is wrong, without saying again what the headline says.
    pub fn detail(&self) -> String {
        let said = self.line.and_then(|line| {
            let (_, reason) = self.message.split_once(&format!("on line {line}: "))?;
            Some(format!("Line {line}: {reason}"))
        });
        said.unwrap_or_else(|| self.message.clone())
    }

    pub fn read(message: String, line: Option<usize>, path: &Path) -> Self {
        Self {
            editable: load_config_from_file(path).is_ok(),
            message: message
                .lines()
                .next()
                .unwrap_or_default()
                .trim()
                .to_string(),
            line,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigFile {
    pub path: String,
    pub writable: bool,
    pub broken: Option<BrokenConfig>,
}

impl ConfigFile {
    pub fn readonly(&self) -> bool {
        !self.writable || self.unreadable()
    }

    /// The file cannot be read, so nothing may be written over it.
    pub fn unreadable(&self) -> bool {
        self.broken.as_ref().is_some_and(|b| !b.editable)
    }
}

#[derive(Debug, Clone)]
pub struct AppSnapshot {
    pub connection: ServiceConnection,
    pub state: Option<ServiceState>,
    pub state_fetched_at: Option<Instant>,
    pub players: Vec<PlayerRow>,
    pub icons: PlayerIcons,
    pub settings: Option<Settings>,
    /// Whether mprisence starts at login, once read.
    pub login: Option<bool>,
    pub config: ConfigFile,
    pub problem: Option<String>,
    pub status_message: Option<String>,
    pub transition: Option<PowerTransition>,
    pub tray: TrayStatus,
    pub tray_running: bool,
    pub tray_wanted: bool,
    pub tray_note_closed: bool,
    pub theme: ColorScheme,
    pub busy_players: Vec<String>,
    pub bridge: Option<BridgeStatus>,
    pub bridge_setup_error: Option<String>,
    pub app_menu: Option<AppMenuStatus>,
    pub appimage: Option<PathBuf>,
}

impl Default for AppSnapshot {
    fn default() -> Self {
        Self {
            connection: ServiceConnection::Connecting,
            state: None,
            state_fetched_at: None,
            players: Vec::new(),
            icons: PlayerIcons::default(),
            settings: None,
            login: None,
            config: ConfigFile {
                path: mprisence::config::edit::config_path().display().to_string(),
                writable: true,
                broken: None,
            },
            problem: None,
            status_message: None,
            transition: None,
            tray: TrayStatus::Available,
            tray_running: false,
            tray_wanted: false,
            tray_note_closed: false,
            theme: ColorScheme::Light,
            busy_players: Vec::new(),
            bridge: None,
            bridge_setup_error: None,
            app_menu: None,
            appimage: None,
        }
    }
}

impl AppSnapshot {
    pub fn is_running(&self) -> bool {
        self.connection == ServiceConnection::Running
    }

    /// An icon is showing now or will be at the next login.
    pub fn tray_on(&self) -> bool {
        self.tray_running || self.tray_wanted
    }

    pub fn show_tray_note(&self) -> bool {
        self.tray != TrayStatus::Available && self.tray_on() && !self.tray_note_closed
    }

    pub fn discord_connected(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.discord_connected)
    }

    pub fn discord_user(&self) -> Option<&DiscordUser> {
        self.state
            .as_ref()
            .filter(|s| s.discord_connected)
            .and_then(|s| s.discord_user.as_ref())
            .filter(|u| !u.name.trim().is_empty())
    }

    pub fn open_players(&self) -> Vec<&PlayerRow> {
        self.players.iter().filter(|p| p.running).collect()
    }

    pub fn is_broken_stopped(&self) -> bool {
        self.connection == ServiceConnection::Stopped && self.config.broken.is_some()
    }

    fn activity_for_player(&self, row: &PlayerRow) -> Option<&ActivityInfo> {
        let state = self.state.as_ref()?;
        state.activities.iter().find(|a| a.player_id == row.id)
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
        if row.is_streaming_off() {
            return RowStatus::StreamingOff;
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
                    return RowStatus::Refused(act.discord_error.clone());
                }
                Some(DiscordAnswer::Waiting) | None => return RowStatus::None,
            }
        }
        match not_shown_words(row.not_shown_reason.as_deref()) {
            Some((short, sentence)) => RowStatus::NotShown(short, sentence),
            None => RowStatus::None,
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
    StreamingOff,
    NotShown(&'static str, &'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    TogglePower(bool),
    TogglePlayer {
        id: String,
        shown: bool,
    },
    OpenConfigFile,
    RecheckConfig,
    BackupAndUseDefaults,
    OpenExtensionUrl,
    CloseTrayNote,
    RestartService,
    /// `ticket` comes back with the result.
    Write {
        ticket: u64,
        changes: Vec<Change>,
    },
    Undo {
        ticket: u64,
        token: String,
        changes: Vec<Change>,
    },
    RestoreDefaults,
    UndoRestore,
    SetLogin(bool),
    SetTray(bool),
    ReadStartup,
    OpenBrowserHelp,
    SetUpBrowser,
    SetAppMenu(bool),
    MakeProblemReport,
    OpenLogsFolder,
    OpenGitHubIssue,
    OpenUninstall,
    Uninstall,
    Players(crate::app::players::Action),
    Card(crate::app::card::Action),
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
        act.player_id = "player:vlc".into();
        act.discord_status = Some(DiscordAnswer::Waiting);
        assert_eq!(snap.row_status(&row), RowStatus::None);

        let act = &mut snap.state.as_mut().unwrap().activities[0];
        act.discord_status = Some(DiscordAnswer::Refused);
        act.discord_error = Some("it does not know this Application ID".into());
        assert_eq!(
            snap.row_status(&row),
            RowStatus::Refused(Some("it does not know this Application ID".into()))
        );

        let act = &mut snap.state.as_mut().unwrap().activities[0];
        act.discord_status = Some(DiscordAnswer::Accepted);
        assert_eq!(snap.row_status(&row), RowStatus::OnDiscord);
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::refusal_text;

    #[test]
    fn a_refusal_is_said_in_plain_words() {
        let unknown = "Discord refused it because it does not know this Application ID.";
        for reason in [
            "code 4000: Invalid Client ID",
            "code 4000: Unknown Application",
            "Unknown Application ID",
        ] {
            assert_eq!(refusal_text(Some(reason)), unknown, "{reason}");
        }
        assert_eq!(
            refusal_text(Some("code 4000: Invalid Payload")),
            "Discord refused it: Invalid Payload"
        );
        assert_eq!(refusal_text(Some("code 4000")), "Discord refused it.");
        assert_eq!(refusal_text(Some("unknown error")), "Discord refused it.");
        assert_eq!(refusal_text(None), "Discord refused it.");
    }
}
