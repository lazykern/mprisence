use std::{env, fmt::Write as _, fs, path::Path};

use mprisence::{
    appimage, autostart, logfile,
    web_bridge::{self, BridgeState},
};

use crate::model::{without_code, AppSnapshot, RowStatus, ServiceConnection};

pub const ISSUES_URL: &str = "https://github.com/lazykern/mprisence/issues/new";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportPlayer {
    pub name: String,
    pub status: RowStatus,
    pub shown: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportBrowser {
    pub name: String,
    pub state: BridgeState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportSnapshot {
    pub service_version: Option<String>,
    pub connection: ServiceConnection,
    pub discord_connected: bool,
    pub players: Vec<ReportPlayer>,
    pub config_error: Option<String>,
    pub sensitive_values: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportData {
    pub app_version: String,
    pub service_version: Option<String>,
    pub connection: ServiceConnection,
    pub install: String,
    pub distro: String,
    pub desktop: String,
    pub session_type: String,
    pub systemd_available: bool,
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

impl From<&AppSnapshot> for ReportSnapshot {
    fn from(snapshot: &AppSnapshot) -> Self {
        let connection = snapshot.connection;
        let service_running = matches!(
            connection,
            ServiceConnection::Running | ServiceConnection::OlderRunning
        );
        let service_version = if connection == ServiceConnection::Stopped {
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
            connection,
            discord_connected: service_running && snapshot.discord_connected(),
            players: snapshot
                .players
                .iter()
                .filter(|player| player.running)
                .map(|player| ReportPlayer {
                    name: player.name.clone(),
                    status: snapshot.row_status(player),
                    shown: player.shown,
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
        connection,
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
                .map(|path| path.display().to_string())
        })
        .unwrap_or_else(|| "unknown path".to_string());
    let distro = fs::read_to_string("/etc/os-release")
        .ok()
        .as_deref()
        .and_then(os_release_pretty_name)
        .unwrap_or_else(|| "Unknown".to_string());
    ReportData {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        service_version,
        connection,
        install,
        distro,
        desktop: env_text("XDG_CURRENT_DESKTOP"),
        session_type: env_text("XDG_SESSION_TYPE"),
        systemd_available: startup.systemd.available,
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
        service_log: read_last_lines(&logfile::state_dir().join("service.log"), 50),
        bridge_log: read_last_lines(&logfile::state_dir().join("bridge.log"), 20),
        home,
        usernames,
        secrets,
        sensitive_values,
    }
}

fn tail_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines
        .get(lines.len().saturating_sub(count)..)
        .unwrap_or_default()
        .join("\n")
        .trim_end_matches(['\r', '\n'])
        .to_string()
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

fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn format_refusal(raw: &str, data: &ReportData) -> String {
    let cleaned = without_code(raw);
    let redacted = redact_always(
        &redact_values(cleaned.to_string(), &data.sensitive_values, 4),
        data,
    );
    let oneline = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    let capped: String = oneline.chars().take(120).collect();
    if capped.is_empty() {
        "refused by Discord".to_string()
    } else {
        format!("refused by Discord: {capped}")
    }
}

fn player_status_text(player: &ReportPlayer, data: &ReportData) -> String {
    match &player.status {
        RowStatus::OnDiscord => "shown".to_string(),
        RowStatus::None => {
            if player.shown {
                "shown".to_string()
            } else {
                "hidden".to_string()
            }
        }
        RowStatus::Paused => "shown, paused".to_string(),
        RowStatus::New => "hidden: new player".to_string(),
        RowStatus::NotAllowed => "hidden: not on your allowed list".to_string(),
        RowStatus::WebDisabled => "hidden: website players are off".to_string(),
        RowStatus::StreamingOff => "not shown: online streams are off".to_string(),
        RowStatus::NotShown(short, _) => format!("not shown: {}", lowercase_first(short)),
        RowStatus::Refused(Some(raw)) => format_refusal(raw, data),
        RowStatus::Refused(None) => "refused by Discord".to_string(),
    }
}

pub fn render(data: &ReportData) -> String {
    let mut out = String::new();
    let _ = write!(out, "mprisence {}", data.app_version);
    if let Some(version) = &data.service_version {
        if version != &data.app_version {
            let _ = write!(out, ", service {version}");
        }
    }
    let _ = writeln!(out, ", {}", data.install);
    let _ = writeln!(
        out,
        "{}, {}, {}",
        data.distro, data.desktop, data.session_type
    );

    let service_state = match data.connection {
        ServiceConnection::Running => "running",
        ServiceConnection::Stopped => "off",
        ServiceConnection::OlderRunning => "older version running",
        ServiceConnection::NoAnswer => "not answering",
        ServiceConnection::Unreadable => "unreadable",
        ServiceConnection::Connecting => "connecting",
    };
    let login = if data.start_at_login {
        "starts at login"
    } else {
        "does not start at login"
    };
    let no_systemd = if data.systemd_available {
        ""
    } else {
        ", no systemd"
    };
    let _ = writeln!(out, "Service: {service_state}, {login}{no_systemd}");

    if data.connection == ServiceConnection::Running {
        let discord = if data.discord_connected {
            "connected"
        } else {
            "not connected"
        };
        let _ = writeln!(out, "Discord: {discord}");
    }

    let browser_list: Vec<String> = data
        .browsers
        .iter()
        .filter_map(|browser| match browser.state {
            BridgeState::NotSetUp => None,
            BridgeState::Ready => Some(browser.name.clone()),
            BridgeState::Stale => Some(format!("{} (stale)", browser.name)),
            BridgeState::Unreadable => Some(format!("{} (unreadable)", browser.name)),
        })
        .collect();
    if !browser_list.is_empty() {
        let _ = writeln!(out, "Browser setup: {}", browser_list.join(", "));
    } else if let Some(error) = &data.bridge_error {
        let _ = writeln!(out, "Browser setup: could not read ({error})");
    } else {
        out.push_str("Browser setup: none\n");
    }

    if data.connection == ServiceConnection::Running {
        if data.players.is_empty() {
            out.push_str("Players: none\n");
        } else {
            let players: Vec<String> = data
                .players
                .iter()
                .map(|player| format!("{} ({})", player.name, player_status_text(player, data)))
                .collect();
            let _ = writeln!(out, "Players: {}", players.join(", "));
        }
    }

    if let Some(error) = &data.config_error {
        let error = redact_values(error.clone(), &data.sensitive_values, 4);
        let _ = writeln!(out, "Config error: {error}");
    }

    let service_log = tail_lines(&redact_log_text(&data.service_log, data), 50);
    let bridge_log = tail_lines(&redact_log_text(&data.bridge_log, data), 20);
    out.push('\n');
    if service_log.trim().is_empty() && bridge_log.trim().is_empty() {
        out.push_str("No warnings or errors.\n");
    } else {
        if !service_log.trim().is_empty() {
            out.push_str(&service_log);
            out.push('\n');
        }
        if !bridge_log.trim().is_empty() {
            if !service_log.trim().is_empty() {
                out.push('\n');
            }
            out.push_str("Browser bridge:\n");
            out.push_str(&bridge_log);
            out.push('\n');
        }
    }
    let body = redact_always(&out, data).replace('`', "'");
    format!("```\n{body}```")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ActivityInfo, DiscordUser, PlayerRow, ServiceState};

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
            connection: ServiceConnection::Running,
            install: "AppImage at ~/mprisence.AppImage".into(),
            distro: "Example Linux".into(),
            desktop: "GNOME".into(),
            session_type: "wayland".into(),
            systemd_available: true,
            discord_connected: true,
            players: report_snapshot.players,
            sensitive_values: report_snapshot.sensitive_values,
            service_log: "failed for Artist Name with socket closed\n".into(),
            ..Default::default()
        });
        assert!(
            report.contains("mprisence 1.12.2, service 1.12.1, AppImage at ~/mprisence.AppImage")
        );
        assert!(report.contains("Discord: connected"));
        assert!(report.contains("Players: VLC (shown)"));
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
    fn compact_format_omits_default_and_offline_noise() {
        let report = render(&ReportData {
            app_version: "1.12.2".into(),
            service_version: Some("1.12.2".into()),
            connection: ServiceConnection::Running,
            install: "AppImage at /home/alice/Downloads/mprisence.AppImage".into(),
            distro: "Ubuntu 22.04.5 LTS".into(),
            desktop: "GNOME".into(),
            session_type: "x11".into(),
            systemd_available: true,
            start_at_login: true,
            discord_connected: true,
            browsers: vec![
                ReportBrowser {
                    name: "Firefox".into(),
                    state: BridgeState::Ready,
                },
                ReportBrowser {
                    name: "Chromium".into(),
                    state: BridgeState::NotSetUp,
                },
                ReportBrowser {
                    name: "Google Chrome".into(),
                    state: BridgeState::Stale,
                },
            ],
            players: vec![
                ReportPlayer {
                    name: "VLC Media Player".into(),
                    status: RowStatus::OnDiscord,
                    shown: true,
                },
                ReportPlayer {
                    name: "Spotify".into(),
                    status: RowStatus::None,
                    shown: false,
                },
            ],
            home: Some("/home/alice".into()),
            usernames: vec!["alice".into()],
            ..Default::default()
        });
        assert_eq!(
            report,
            concat!(
                "```\n",
                "mprisence 1.12.2, AppImage at ~/Downloads/mprisence.AppImage\n",
                "Ubuntu 22.04.5 LTS, GNOME, x11\n",
                "Service: running, starts at login\n",
                "Discord: connected\n",
                "Browser setup: Firefox, Google Chrome (stale)\n",
                "Players: VLC Media Player (shown), Spotify (hidden)\n",
                "\n",
                "No warnings or errors.\n",
                "```"
            )
        );
    }

    #[test]
    fn a_report_without_a_service_still_has_bounded_logs() {
        let service_log = (0..55)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let bridge_log = (0..25)
            .map(|line| format!("bridge {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let report = render(&ReportData {
            app_version: "1.12.2".into(),
            install: "/usr/bin/mprisence-desktop".into(),
            distro: "Arch Linux".into(),
            desktop: "KDE".into(),
            session_type: "wayland".into(),
            connection: ServiceConnection::Stopped,
            service_log,
            bridge_log,
            ..Default::default()
        });
        assert!(report.contains("Service: off, does not start at login, no systemd"));
        assert!(!report.contains("Discord:"));
        assert!(!report.contains("Players:"));
        assert!(report.contains("Browser setup: none"));
        assert!(report.contains("line 5"));
        assert!(!report.contains("line 4\n"));
        assert!(report.contains("Browser bridge:\n"));
        assert!(report.contains("bridge 5"));
        assert!(!report.contains("bridge 4\n"));
        assert!(!report.contains("Service log"));
    }

    #[test]
    fn player_status_texts_match_every_row_status() {
        for (status, shown, expected) in [
            (RowStatus::OnDiscord, true, "shown"),
            (RowStatus::None, true, "shown"),
            (RowStatus::Paused, true, "shown, paused"),
            (RowStatus::None, false, "hidden"),
            (RowStatus::New, false, "hidden: new player"),
            (
                RowStatus::NotAllowed,
                false,
                "hidden: not on your allowed list",
            ),
            (
                RowStatus::WebDisabled,
                false,
                "hidden: website players are off",
            ),
            (
                RowStatus::StreamingOff,
                false,
                "not shown: online streams are off",
            ),
            (
                RowStatus::NotShown("Cannot reach Discord", ""),
                true,
                "not shown: cannot reach Discord",
            ),
            (
                RowStatus::NotShown("Waiting for cover", ""),
                true,
                "not shown: waiting for cover",
            ),
            (RowStatus::Refused(None), true, "refused by Discord"),
            (
                RowStatus::Refused(Some("code 4000: ".into())),
                true,
                "refused by Discord",
            ),
            (
                RowStatus::Refused(Some("code 4000: Unknown Application".into())),
                true,
                "refused by Discord: Unknown Application",
            ),
        ] {
            let report = render(&ReportData {
                app_version: "1.12.2".into(),
                connection: ServiceConnection::Running,
                players: vec![ReportPlayer {
                    name: "VLC".into(),
                    status: status.clone(),
                    shown,
                }],
                ..Default::default()
            });
            assert!(
                report.contains(&format!("Players: VLC ({expected})\n")),
                "{status:?} (shown={shown}): {report}"
            );
        }
    }

    #[test]
    fn refusal_message_is_redacted_single_line_and_capped() {
        let long_tail = "é".repeat(150);
        let report = render(&ReportData {
            app_version: "1.12.2".into(),
            connection: ServiceConnection::Running,
            sensitive_values: vec!["Secret Song Title".into()],
            players: vec![ReportPlayer {
                name: "VLC".into(),
                status: RowStatus::Refused(Some(format!(
                    "code 4000: Secret Song Title https://x.test/?key=QUERY_SECRET\nsecond line {long_tail}"
                ))),
                shown: true,
            }],
            ..Default::default()
        });
        assert!(!report.contains("Secret Song Title"), "{report}");
        assert!(!report.contains("QUERY_SECRET"), "{report}");
        let players_line = report
            .lines()
            .find(|line| line.starts_with("Players: "))
            .unwrap();
        let message = players_line
            .strip_prefix("Players: VLC (refused by Discord: ")
            .unwrap()
            .strip_suffix(')')
            .unwrap();
        assert_eq!(message.chars().count(), 120);
        assert!(message.starts_with("[removed] https://x.test/?key=[removed] second line "));
    }

    #[test]
    fn each_connection_state_renders_its_own_service_line() {
        for (connection, label) in [
            (ServiceConnection::Running, "running"),
            (ServiceConnection::Stopped, "off"),
            (ServiceConnection::OlderRunning, "older version running"),
            (ServiceConnection::NoAnswer, "not answering"),
            (ServiceConnection::Unreadable, "unreadable"),
            (ServiceConnection::Connecting, "connecting"),
        ] {
            let report = render(&ReportData {
                app_version: "1.12.2".into(),
                connection,
                ..Default::default()
            });
            assert!(
                report.contains(&format!("Service: {label}, ")),
                "{connection:?}: {report}"
            );
            if connection == ServiceConnection::Running {
                assert!(report.contains("Discord: not connected"));
                assert!(report.contains("Players: none"));
            } else {
                assert!(!report.contains("Discord: not connected"), "{report}");
                assert!(!report.contains("Players: none"), "{report}");
            }
        }
    }

    #[test]
    fn empty_logs_have_the_required_sentence() {
        let report = render(&ReportData::default());
        assert_eq!(report.matches("No warnings or errors.").count(), 1);
        assert!(!report.contains("Browser bridge:"));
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
        assert!(snapshot.players[0].shown);
        assert!(snapshot.sensitive_values.contains(&"Song title".into()));
        assert!(snapshot.sensitive_values.contains(&"Discord User".into()));
        assert!(!format!("{:?}", snapshot.players).contains("Discord User"));
    }
}
