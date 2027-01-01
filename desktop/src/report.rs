use std::{env, fmt::Write as _, fs, path::Path};

use mprisence::{
    appimage, autostart, logfile,
    web_bridge::{self, BridgeState},
};

use crate::model::{AppSnapshot, PlayerRow, ServiceConnection};

pub const ISSUES_URL: &str = "https://github.com/lazykern/mprisence/issues/new";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportPlayer {
    pub name: String,
    pub id: String,
    pub visibility: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportBrowser {
    pub name: String,
    pub state: BridgeState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportSnapshot {
    pub service_version: Option<String>,
    pub service_running: bool,
    pub service_off: bool,
    pub discord_connected: bool,
    pub players: Vec<ReportPlayer>,
    pub config_error: Option<String>,
    pub sensitive_values: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportData {
    pub app_version: String,
    pub service_version: Option<String>,
    pub service_off: bool,
    pub install: String,
    pub distro: String,
    pub desktop: String,
    pub session_type: String,
    pub systemd_available: bool,
    pub systemd_installed: bool,
    pub service_active: Option<bool>,
    pub start_at_login: bool,
    pub discord_connected: bool,
    pub browsers: Vec<ReportBrowser>,
    pub bridge_error: Option<String>,
    pub players: Vec<ReportPlayer>,
    pub config_error: Option<String>,
    pub service_log: String,
    pub bridge_log: String,
    pub home: Option<String>,
    pub usernames: Vec<String>,
    pub secrets: Vec<String>,
    pub sensitive_values: Vec<String>,
}

fn push_sensitive(values: &mut Vec<String>, value: Option<&str>) {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        values.push(value.to_string());
    }
}

fn safe_reason(reason: &str) -> &str {
    match reason {
        "discord_connection" | "unreadable_player" | "waiting_for_cover" | "stalled"
        | "allow_streaming" | "allowed_players" | "web_player_enabled" => reason,
        "Blocked by allowed_players in config.toml." => "allowed_players",
        "Turned off by web_player_enabled = false in config.toml." => "web_player_enabled",
        _ => "unknown",
    }
}

fn visibility(player: &PlayerRow) -> String {
    let reason = player
        .not_shown_reason
        .as_deref()
        .or(player.blocked_option.as_deref())
        .or(player.blocked_reason.as_deref())
        .map(safe_reason);
    match (player.shown, reason) {
        (true, None) => "shown".to_string(),
        (true, Some(reason)) => format!("shown, not on Discord: {reason}"),
        (false, Some(reason)) => format!("hidden: {reason}"),
        (false, None) => "hidden".to_string(),
    }
}

impl From<&AppSnapshot> for ReportSnapshot {
    fn from(snapshot: &AppSnapshot) -> Self {
        let service_off = snapshot.connection == ServiceConnection::Stopped;
        let service_running = matches!(
            snapshot.connection,
            ServiceConnection::Running | ServiceConnection::OlderRunning
        );
        let service_version = if service_off {
            None
        } else {
            snapshot
                .state
                .as_ref()
                .map(|state| state.version.clone())
                .filter(|version| !version.is_empty())
        };
        let mut sensitive_values = Vec::new();
        for player in &snapshot.players {
            push_sensitive(&mut sensitive_values, player.title.as_deref());
        }
        if let Some(state) = &snapshot.state {
            for activity in &state.activities {
                push_sensitive(&mut sensitive_values, Some(&activity.details));
                push_sensitive(&mut sensitive_values, Some(&activity.state));
                push_sensitive(&mut sensitive_values, Some(&activity.large_text));
                push_sensitive(&mut sensitive_values, activity.cover_url.as_deref());
            }
            if let Some(user) = &state.discord_user {
                push_sensitive(&mut sensitive_values, Some(&user.name));
                push_sensitive(&mut sensitive_values, user.avatar_url.as_deref());
            }
        }
        sensitive_values.sort();
        sensitive_values.dedup();
        let config_error = snapshot
            .config
            .broken
            .as_ref()
            .map(|broken| broken.message.clone())
            .or_else(|| {
                snapshot
                    .state
                    .as_ref()
                    .and_then(|state| state.config_error.clone())
            });
        Self {
            service_version,
            service_running,
            service_off,
            discord_connected: service_running && snapshot.discord_connected(),
            players: snapshot
                .players
                .iter()
                .filter(|player| player.running)
                .map(|player| ReportPlayer {
                    name: player.name.clone(),
                    id: player.id.clone(),
                    visibility: visibility(player),
                })
                .collect(),
            config_error,
            sensitive_values,
        }
    }
}

fn env_text(name: &str) -> String {
    env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "Unknown".to_string())
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

fn os_release_pretty_name(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key == "PRETTY_NAME").then(|| unquote(value))
    })
}

fn read_last_lines(path: &Path, count: usize) -> String {
    let mut old = path.as_os_str().to_os_string();
    old.push(".old");
    let mut lines = Vec::new();
    for file in [std::path::PathBuf::from(old), path.to_path_buf()] {
        if let Ok(bytes) = fs::read(file) {
            let text = String::from_utf8_lossy(&bytes);
            lines.extend(text.lines().map(str::to_string));
        }
    }
    lines
        .get(lines.len().saturating_sub(count)..)
        .unwrap_or_default()
        .join("\n")
}

fn home_and_usernames() -> (Option<String>, Vec<String>) {
    let home = env::var("HOME").ok().filter(|home| !home.is_empty());
    let mut usernames = Vec::new();
    if let Some(home) = &home {
        if let Some(name) = Path::new(home).file_name() {
            push_sensitive(&mut usernames, Some(name.to_string_lossy().as_ref()));
        }
    }
    if let Ok(user) = env::var("USER") {
        push_sensitive(&mut usernames, Some(&user));
    }
    usernames.sort();
    usernames.dedup();
    (home, usernames)
}

pub fn collect(snapshot: ReportSnapshot) -> ReportData {
    let ReportSnapshot {
        service_version,
        service_running,
        service_off,
        discord_connected,
        players,
        config_error,
        sensitive_values,
    } = snapshot;
    let startup = autostart::status();
    let bridge = web_bridge::status();
    let (home, usernames) = home_and_usernames();
    let secrets =
        mprisence::config::settings::read_secret_values(&mprisence::config::edit::config_path());
    let install = appimage::path()
        .map(|path| format!("AppImage at {}", path.display()))
        .or_else(|| {
            env::current_exe()
                .ok()
                .map(|path| format!("Program at {}", path.display()))
        })
        .unwrap_or_else(|| "Program path unavailable".to_string());
    let distro = fs::read_to_string("/etc/os-release")
        .ok()
        .as_deref()
        .and_then(os_release_pretty_name)
        .unwrap_or_else(|| "Unknown".to_string());
    let service_active = if service_running {
        Some(true)
    } else {
        startup.systemd.active
    };
    ReportData {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        service_version,
        service_off,
        install,
        distro,
        desktop: env_text("XDG_CURRENT_DESKTOP"),
        session_type: env_text("XDG_SESSION_TYPE"),
        systemd_available: startup.systemd.available,
        systemd_installed: startup.systemd.installed,
        service_active,
        start_at_login: startup.enabled(),
        discord_connected,
        browsers: bridge
            .browsers
            .into_iter()
            .map(|browser| ReportBrowser {
                name: browser.browser,
                state: browser.state,
            })
            .collect(),
        bridge_error: bridge.error,
        players,
        config_error,
        service_log: read_last_lines(&logfile::state_dir().join("service.log"), 100),
        bridge_log: read_last_lines(&logfile::state_dir().join("bridge.log"), 50),
        home,
        usernames,
        secrets,
        sensitive_values,
    }
}

fn state_name(state: BridgeState) -> &'static str {
    match state {
        BridgeState::NotSetUp => "not set up",
        BridgeState::Ready => "set up",
        BridgeState::Stale => "stale",
        BridgeState::Unreadable => "unreadable",
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn push_log(out: &mut String, text: &str, count: usize) {
    let lines: Vec<&str> = text.lines().collect();
    let text = lines
        .get(lines.len().saturating_sub(count)..)
        .unwrap_or_default()
        .join("\n");
    if text.trim().is_empty() {
        out.push_str("No warnings or errors were saved.\n");
    } else {
        out.push_str(text.trim_end_matches(['\r', '\n']));
        out.push('\n');
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' && at + 2 < bytes.len() {
            let high = (bytes[at + 1] as char).to_digit(16);
            let low = (bytes[at + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                decoded.push((high * 16 + low) as u8);
                at += 3;
                continue;
            }
        }
        decoded.push(bytes[at]);
        at += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn path_continues(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn replace_home(text: &str, home: &str) -> String {
    let home = percent_decode(home);
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(home) {
        let end = at + home.len();
        let boundary = rest[end..]
            .chars()
            .next()
            .is_none_or(|c| !path_continues(c));
        out.push_str(&rest[..at]);
        if boundary {
            out.push('~');
        } else {
            out.push_str(home);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn replace_username(text: &str, username: &str) -> String {
    if username.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].find(username) {
        let at = cursor + offset;
        let end = at + username.len();
        let before = text[..at].chars().next_back();
        let after = text[end..].chars().next();
        let after_slash = before == Some('/')
            && after.is_none_or(|c| !path_continues(c))
            && !text[..at].ends_with("://");
        let start_of_path = matches!(before, None | Some('\n')) && after == Some('/');
        out.push_str(&text[cursor..at]);
        if after_slash || start_of_path {
            out.push_str("[removed]");
        } else {
            out.push_str(username);
        }
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn query_key_at(text: &str) -> Option<usize> {
    text.char_indices().find_map(|(at, c)| {
        if c != 'k' && c != 'K' {
            return None;
        }
        let before = text[..at].chars().next_back();
        (matches!(before, Some('?' | '&'))
            && text[at..]
                .get(..4)
                .is_some_and(|part| part.eq_ignore_ascii_case("key=")))
        .then_some(at)
    })
}

fn redact_query_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = query_key_at(rest) {
        let value = at + 4;
        let is_delim = |c: char| {
            matches!(
                c,
                '&' | '#' | '\'' | '"' | '<' | '>' | ' ' | '\n' | '\r' | ')' | ']' | '}'
            )
        };
        let end = if let Some(tail) = rest[value..].strip_prefix("[removed]") {
            if tail.chars().next().is_none_or(is_delim) {
                value + "[removed]".len()
            } else {
                tail.find(is_delim)
                    .map(|offset| value + "[removed]".len() + offset)
                    .unwrap_or(rest.len())
            }
        } else {
            rest[value..]
                .find(is_delim)
                .map(|offset| value + offset)
                .unwrap_or(rest.len())
        };
        out.push_str(&rest[..value]);
        out.push_str("[removed]");
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn redact_values(mut text: String, values: &[String], min_chars: usize) -> String {
    let mut values: Vec<&str> = values
        .iter()
        .map(String::as_str)
        .filter(|value| value.chars().count() >= min_chars)
        .collect();
    values.sort();
    values.dedup();
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    for value in values {
        text = text.replace(value, "[removed]");
    }
    text
}

fn redact_log_text(text: &str, data: &ReportData) -> String {
    let text = redact_query_keys(text);
    let text = redact_values(text, &data.sensitive_values, 4);
    let text = percent_decode(&text);
    let text = redact_query_keys(&text);
    redact_values(text, &data.sensitive_values, 4)
}

fn redact_always(text: &str, data: &ReportData) -> String {
    let mut text = redact_values(text.to_string(), &data.secrets, 1);
    if let Some(home) = &data.home {
        text = replace_home(&text, home);
    }
    for username in &data.usernames {
        text = replace_username(&text, username);
    }
    redact_query_keys(&text)
}

pub fn render(data: &ReportData) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "App version: {}", data.app_version);
    if let Some(version) = &data.service_version {
        let _ = writeln!(out, "Service version: {version}");
    } else if data.service_off {
        out.push_str("mprisence is off, so some details are missing.\n");
    } else {
        out.push_str("Service version: unavailable\n");
    }
    let _ = writeln!(out, "Install: {}", data.install);
    let _ = writeln!(out, "Distro: {}", data.distro);
    let _ = writeln!(out, "Desktop: {}", data.desktop);
    let _ = writeln!(out, "Session type: {}", data.session_type);
    let _ = writeln!(
        out,
        "Systemd user unit available: {}",
        yes_no(data.systemd_available)
    );
    let _ = writeln!(
        out,
        "Systemd user unit installed: {}",
        yes_no(data.systemd_installed)
    );
    let _ = writeln!(
        out,
        "Service active: {}",
        data.service_active.map_or("unknown", yes_no)
    );
    let _ = writeln!(out, "Start at login: {}", yes_no(data.start_at_login));
    let _ = writeln!(out, "Discord connected: {}", yes_no(data.discord_connected));
    out.push_str("\nBrowser connections:\n");
    if data.browsers.is_empty() {
        if let Some(error) = &data.bridge_error {
            let _ = writeln!(out, "Could not read browser connections: {error}");
        } else {
            out.push_str("No browser connections were found.\n");
        }
    } else {
        for browser in &data.browsers {
            let _ = writeln!(out, "{}: {}", browser.name, state_name(browser.state));
        }
    }
    out.push_str("\nOpen players:\n");
    if data.players.is_empty() {
        out.push_str("No open players.\n");
    } else {
        for player in &data.players {
            let _ = writeln!(out, "Player: {}", player.name);
            let _ = writeln!(out, "ID: {}", player.id);
            let _ = writeln!(out, "Status: {}", player.visibility);
        }
    }
    if let Some(error) = &data.config_error {
        let error = redact_values(error.clone(), &data.sensitive_values, 4);
        let _ = writeln!(out, "\nConfig error: {error}");
    }
    let service_log = redact_log_text(&data.service_log, data);
    let bridge_log = redact_log_text(&data.bridge_log, data);
    out.push_str("\nService log (last 100 lines):\n");
    push_log(&mut out, &service_log, 100);
    out.push_str("\nBridge log (last 50 lines):\n");
    push_log(&mut out, &bridge_log, 50);
    let body = redact_always(&out, data).replace('`', "'");
    format!("```\n{body}```")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ActivityInfo, DiscordUser, ServiceState};

    #[test]
    fn redaction_covers_paths_identities_keys_and_fences() {
        let data = ReportData {
            app_version: "1.12.2".into(),
            home: Some("/home/alice/".into()),
            usernames: vec!["alice".into()],
            secrets: vec!["imgbb-secret".into(), "catbox-hash".into()],
            sensitive_values: vec!["Song title".into(), "Discord User".into()],
            service_log: concat!(
                "Song title /home/alice/Music/song.ogg ",
                "\"/var/tmp/alice\": denied ",
                "\"/home/alice\" ",
                "file:///home/alice/Music/song.ogg ",
                "%2Fhome%2Falice%2FMusic%2Fsong.ogg ",
                "https://imgbb.test/upload?key=imgbb-secret ",
                "catbox-hash Discord User ```"
            )
            .into(),
            bridge_log: "https://example.test/?a=1&key=another%26SECRET_TAIL".into(),
            ..Default::default()
        };
        let report = render(&data);
        for private in [
            "Song title",
            "Discord User",
            "/home/alice",
            "/var/tmp/alice",
            "%2Fhome%2Falice",
            "imgbb-secret",
            "catbox-hash",
            "another",
            "SECRET_TAIL",
        ] {
            assert!(!report.contains(private), "{private} remained in {report}");
        }
        assert!(report.contains('~'));
        assert!(report.contains("[removed]"));
        assert!(
            report.contains("https://example.test/?a=1&key=[removed]\n"),
            "query key redaction must not stack brackets: {report}"
        );
        assert_eq!(report.matches("```").count(), 2);
    }

    #[test]
    fn short_titles_and_player_names_do_not_corrupt_fixed_fields() {
        let mut snapshot = AppSnapshot {
            connection: ServiceConnection::Running,
            state: Some(ServiceState {
                version: "1.12.1".into(),
                discord_connected: true,
                activities: vec![ActivityInfo {
                    details: "1".into(),
                    state: "Artist Name".into(),
                    small_text: "VLC".into(),
                    discord_error: Some("socket closed".into()),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        snapshot.players.push(PlayerRow {
            name: "VLC".into(),
            id: "player:vlc".into(),
            title: Some("yes".into()),
            running: true,
            shown: true,
            ..Default::default()
        });
        let report_snapshot = ReportSnapshot::from(&snapshot);
        assert!(report_snapshot
            .sensitive_values
            .contains(&"Artist Name".into()));
        assert!(!report_snapshot.sensitive_values.contains(&"VLC".into()));
        assert!(!report_snapshot
            .sensitive_values
            .contains(&"socket closed".into()));

        let report = render(&ReportData {
            app_version: "1.12.2".into(),
            service_version: Some("1.12.1".into()),
            discord_connected: true,
            players: report_snapshot.players,
            sensitive_values: report_snapshot.sensitive_values,
            service_log: "failed for Artist Name with socket closed\n".into(),
            ..Default::default()
        });
        assert!(report.contains("App version: 1.12.2"));
        assert!(report.contains("Service version: 1.12.1"));
        assert!(report.contains("Discord connected: yes"));
        assert!(report.contains("Player: VLC"));
        assert!(!report.contains("Artist Name"));
        assert!(report.contains("socket closed"));
    }

    #[test]
    fn username_redaction_keeps_normal_words_intact() {
        assert_eq!(
            replace_username("App version: 1.12.2", "App"),
            "App version: 1.12.2"
        );
        assert_eq!(replace_username("banana", "an"), "banana");
        assert_eq!(
            replace_username("an/Music/song.flac", "an"),
            "[removed]/Music/song.flac"
        );
        assert_eq!(
            replace_username("/var/tmp/an\": denied", "an"),
            "/var/tmp/[removed]\": denied"
        );
        assert_eq!(
            replace_username("/var/tmp/App/x", "App"),
            "/var/tmp/[removed]/x"
        );
    }

    #[test]
    fn read_last_lines_includes_the_rotated_old_file() {
        let root =
            std::env::temp_dir().join(format!("mprisence-report-old-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("service.log");
        fs::write(root.join("service.log.old"), "old-1\nold-2\n").unwrap();
        fs::write(&path, "new-1\n").unwrap();
        assert_eq!(read_last_lines(&path, 2), "old-2\nnew-1");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_report_without_a_service_still_has_bounded_logs() {
        let service_log = (0..105)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let bridge_log = (0..55)
            .map(|line| format!("bridge {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let report = render(&ReportData {
            service_off: true,
            service_log,
            bridge_log,
            ..Default::default()
        });
        assert!(report.contains("mprisence is off, so some details are missing."));
        assert!(report.contains("line 5"));
        assert!(!report.contains("line 4\n"));
        assert!(report.contains("bridge 5"));
        assert!(!report.contains("bridge 4\n"));
        assert!(report.contains("Service log (last 100 lines):"));
        assert!(report.contains("Bridge log (last 50 lines):"));
    }

    #[test]
    fn empty_logs_have_the_required_sentence() {
        let report = render(&ReportData::default());
        assert_eq!(
            report.matches("No warnings or errors were saved.").count(),
            2
        );
    }

    #[test]
    fn os_release_names_are_unquoted() {
        assert_eq!(
            os_release_pretty_name("ID=example\nPRETTY_NAME=\"Example Linux 1\"\n"),
            Some("Example Linux 1".into())
        );
    }

    #[test]
    fn snapshot_keeps_titles_and_discord_identity_out_of_report_fields() {
        let mut snapshot = AppSnapshot {
            connection: ServiceConnection::Running,
            state: Some(ServiceState {
                version: "1.12.1".into(),
                discord_connected: true,
                discord_user: Some(DiscordUser {
                    name: "Discord User".into(),
                    avatar_url: Some("https://imgbb.test/avatar?key=avatar-secret".into()),
                }),
                activities: vec![ActivityInfo {
                    details: "Song title".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        snapshot.players.push(PlayerRow {
            name: "VLC".into(),
            id: "player:vlc".into(),
            title: Some("Song title".into()),
            running: true,
            shown: true,
            ..Default::default()
        });
        let snapshot = ReportSnapshot::from(&snapshot);
        assert_eq!(snapshot.players[0].name, "VLC");
        assert!(!snapshot.players[0].visibility.contains("Song title"));
        assert!(snapshot.sensitive_values.contains(&"Song title".into()));
        assert!(snapshot.sensitive_values.contains(&"Discord User".into()));
        assert!(!format!("{:?}", snapshot.players).contains("Discord User"));
    }
}
