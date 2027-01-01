use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::error::Error;

const SERVICE_NAME: &str = "mprisence.service";
const DESKTOP_FILE_NAME: &str = "mprisence.desktop";
pub const MANAGED_MARKER: &str = "Managed by `mprisence autostart`";
const GRAPHICAL_SESSION_VARS: [&str; 4] = [
    "XDG_CURRENT_DESKTOP",
    "DESKTOP_SESSION",
    "WAYLAND_DISPLAY",
    "DISPLAY",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Method {
    #[default]
    Auto,
    Systemd,
    Desktop,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackendStatus {
    pub available: bool,
    pub installed: bool,
    pub enabled: bool,
    pub active: Option<bool>,
    pub path: Option<PathBuf>,
    pub managed: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub systemd: BackendStatus,
    pub desktop: BackendStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateReport {
    pub removed: bool,
    pub errors: Vec<String>,
    pub keep_unit: bool,
}

impl Status {
    pub fn enabled(&self) -> bool {
        self.systemd.enabled || self.desktop.enabled
    }

    pub fn has_conflict(&self) -> bool {
        self.systemd.enabled && self.desktop.enabled
    }
}

pub fn status() -> Status {
    Status {
        systemd: systemd_status(),
        desktop: desktop_status(),
    }
}

pub fn enable(method: Method, login_only: bool) -> Result<Status, Error> {
    let before = status();
    let selected = match method {
        Method::Auto if before.systemd.available => Method::Systemd,
        Method::Auto if before.desktop.available => Method::Desktop,
        Method::Auto => {
            return Err(autostart_error(
                "no systemd user manager or graphical desktop session was detected; use `--method desktop` to configure XDG autostart explicitly",
            ));
        }
        explicit => explicit,
    };

    match selected {
        Method::Systemd => {
            if !before.systemd.available {
                return Err(autostart_error(
                    "the systemd user manager is unavailable; use `mprisence autostart enable --method desktop` for desktop-login autostart",
                ));
            }
            prevent_conflicting_method(&before.desktop, "desktop-login")?;
            if !login_only {
                replace_old_daemon()?;
            }
            enable_systemd(login_only)?;
        }
        Method::Desktop => {
            prevent_conflicting_method(&before.systemd, "systemd")?;
            if !login_only {
                replace_old_daemon()?;
            }
            enable_desktop(login_only)?;
        }
        Method::Auto => unreachable!(),
    }

    Ok(status())
}

/// Starting now must not put a second service beside one without a bus name.
fn replace_old_daemon() -> Result<(), Error> {
    // An active unit's process is systemd's to stop, and the name's owner is not old.
    if crate::service::daemon_pid().is_none() && systemd_active() != Some(true) {
        crate::service::stop_old_daemons().map_err(autostart_error)?;
    }
    Ok(())
}

pub fn disable(login_only: bool) -> Result<Status, Error> {
    let before = status();
    let mut failures = Vec::new();

    if before.systemd.available && (before.systemd.installed || before.systemd.active == Some(true))
    {
        if let Err(err) = disable_systemd(login_only) {
            failures.push(err.to_string());
        }
    }

    if before.desktop.installed {
        if let Err(err) = disable_desktop(&before.desktop) {
            failures.push(err.to_string());
        }
    }

    if failures.is_empty() {
        Ok(status())
    } else {
        Err(autostart_error(failures.join("; ")))
    }
}

pub fn disable_managed_for_uninstall() -> UpdateReport {
    let before = status();
    let current = crate::appimage::path();
    let mut report = UpdateReport::default();

    if before.systemd.available
        && (before.systemd.installed || before.systemd.active == Some(true))
        && before.systemd.path.as_ref().is_some_and(|path| {
            fs::read_to_string(path).ok().is_some_and(|content| {
                entry_points_at_our_appimage(
                    &content,
                    "ExecStart",
                    EntryKind::Daemon,
                    current.as_deref(),
                )
            })
        })
    {
        match disable_systemd(true) {
            Ok(()) => {
                if before.systemd.enabled || before.systemd.active == Some(true) {
                    report.removed = true;
                }
            }
            Err(error) => {
                report.keep_unit = true;
                report.errors.push(error.to_string());
            }
        }
    }

    let user_path = desktop_user_path();
    if before.desktop.installed
        && before.desktop.path.as_ref() == Some(&user_path)
        && fs::read_to_string(&user_path).ok().is_some_and(|content| {
            entry_points_at_our_appimage(&content, "Exec", EntryKind::Daemon, current.as_deref())
        })
    {
        match disable_desktop_for_uninstall(&user_path) {
            Ok(()) => {
                if before.desktop.enabled {
                    report.removed = true;
                }
            }
            Err(error) => report.errors.push(error.to_string()),
        }
    }

    report
}

pub fn remove_appimage_entries_for_uninstall(keep_unit: bool) -> UpdateReport {
    let current = crate::appimage::path();
    remove_appimage_entries_at(
        &systemd_user_path(),
        &desktop_user_path(),
        current.as_deref(),
        keep_unit,
        || checked_systemctl(&["daemon-reload"]).map_err(|error| error.to_string()),
    )
}

fn remove_appimage_entries_at(
    unit_path: &Path,
    desktop_path: &Path,
    current_appimage: Option<&Path>,
    keep_unit: bool,
    mut reload: impl FnMut() -> Result<(), String>,
) -> UpdateReport {
    let mut report = UpdateReport::default();
    let unit_content = fs::read_to_string(unit_path).ok();
    let unit_removed = if keep_unit {
        false
    } else {
        match remove_managed_appimage_file(unit_path, "ExecStart", current_appimage) {
            Ok(removed) => removed,
            Err(error) => {
                report.errors.push(error);
                false
            }
        }
    };
    let desktop_removed = match remove_managed_appimage_file(desktop_path, "Exec", current_appimage)
    {
        Ok(removed) => removed,
        Err(error) => {
            report.errors.push(error);
            false
        }
    };
    let mut unit_restored = false;

    if unit_removed {
        if let Err(error) = reload() {
            report.errors.push(error);
            if let Some(content) = unit_content {
                match write_atomic(unit_path, &content) {
                    Ok(()) => unit_restored = true,
                    Err(error) => report.errors.push(format!(
                        "could not restore {}: {error}",
                        unit_path.display()
                    )),
                }
            }
        }
    }
    report.removed = (unit_removed && !unit_restored) || desktop_removed;
    report
}

fn remove_managed_appimage_file(
    path: &Path,
    exec_key: &str,
    current_appimage: Option<&Path>,
) -> Result<bool, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    if !metadata.file_type().is_file() {
        return Ok(false);
    }
    let content = fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if !entry_points_at_our_appimage(&content, exec_key, EntryKind::Daemon, current_appimage) {
        return Ok(false);
    }
    fs::remove_file(path)
        .map_err(|error| format!("could not remove {}: {error}", path.display()))?;
    Ok(true)
}

/// The entries Uninstall may touch, and the Exec shape that marks them as
/// written for an AppImage run.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A unit or autostart entry that starts `<file> mprisenced`.
    Daemon,
    /// A tray entry that starts `<file> --tray`.
    Tray,
}

/// The ownership rule Uninstall applies to every entry: AppImage form, and
/// the program it starts is this AppImage or a file that is gone.
pub fn entry_points_at_our_appimage(
    content: &str,
    exec_key: &str,
    kind: EntryKind,
    current_appimage: Option<&Path>,
) -> bool {
    let managed = match kind {
        EntryKind::Daemon => content.contains(MANAGED_MARKER),
        EntryKind::Tray => tray_entry_is_managed(content),
    };
    if !managed {
        return false;
    }
    let Some(value) = content.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == exec_key).then_some(value)
    }) else {
        return false;
    };
    let escaping = if exec_key == "ExecStart" {
        ExecEscaping::Systemd
    } else {
        ExecEscaping::Desktop
    };
    let Some((program, args)) = parse_exec(value, escaping) else {
        return false;
    };
    let form = match kind {
        EntryKind::Daemon => args == ["mprisenced"],
        EntryKind::Tray => {
            args == ["--tray"] && program.file_name() != Some(OsStr::new("mprisence-desktop"))
        }
    };
    form && entry_file_is_ours(&program, current_appimage)
}

/// Whether a tray autostart entry was written by mprisence, including 1.12.1
/// entries that predate `MANAGED_MARKER`.
pub fn tray_entry_is_managed(content: &str) -> bool {
    content.contains(MANAGED_MARKER)
        || (content.contains("Name=mprisence tray icon") && content.contains("NoDisplay=true"))
}

/// The program an entry starts is this AppImage or a file that is gone, so
/// Uninstall may treat the entry as ours.
pub fn entry_file_is_ours(program: &Path, current_appimage: Option<&Path>) -> bool {
    match current_appimage {
        Some(current) if same_file(program, current) => true,
        _ => !program.exists(),
    }
}

/// The loaded systemd unit starts this AppImage's daemon, so Uninstall may
/// stop and disable it.
pub fn unit_points_at_our_appimage() -> bool {
    let Some(path) = systemd_status().path else {
        return false;
    };
    let Ok(content) = fs::read_to_string(path) else {
        return false;
    };
    entry_points_at_our_appimage(
        &content,
        "ExecStart",
        EntryKind::Daemon,
        crate::appimage::path().as_deref(),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExecEscaping {
    Systemd,
    Desktop,
}

/// Parses an Exec value back into the program and its arguments, reversing
/// the escaping `quote_systemd_path` and `quote_desktop_exec` apply. Plain
/// unquoted words are accepted for older entries.
fn parse_exec(value: &str, escaping: ExecEscaping) -> Option<(PathBuf, Vec<String>)> {
    let value = value.trim();
    let (program, rest) = match value.strip_prefix('"') {
        Some(quoted) => take_quoted_word(quoted, escaping)?,
        None => {
            let end = value.find(char::is_whitespace).unwrap_or(value.len());
            (value[..end].to_string(), &value[end..])
        }
    };
    let args = rest.split_whitespace().map(str::to_string).collect();
    Some((PathBuf::from(program), args))
}

/// Parses a desktop entry Exec value, reversing `quote_desktop_exec`.
pub fn parse_desktop_exec(value: &str) -> Option<(PathBuf, Vec<String>)> {
    parse_exec(value, ExecEscaping::Desktop)
}

/// Reads a double-quoted word, undoing the escapes our writers emit, and
/// returns it with the rest of the line.
fn take_quoted_word(value: &str, escaping: ExecEscaping) -> Option<(String, &str)> {
    let mut word = String::new();
    let mut rest = value;
    loop {
        let character = rest.chars().next()?;
        match character {
            '"' => return Some((word, &rest[1..])),
            '%' if rest.starts_with("%%") => {
                word.push('%');
                rest = &rest[2..];
            }
            '\\' => {
                let (escaped, len) = unescape(escaping, rest);
                word.push(escaped);
                rest = &rest[len..];
            }
            other => {
                word.push(other);
                rest = &rest[other.len_utf8()..];
            }
        }
    }
}

/// One escape sequence at the start of `value`: the character it encodes and
/// the number of bytes it occupies. Anything our writers never emit stays
/// literal.
fn unescape(escaping: ExecEscaping, value: &str) -> (char, usize) {
    let rest = &value[1..];
    match escaping {
        ExecEscaping::Systemd => match rest.chars().next() {
            Some('\\') => ('\\', 2),
            Some('"') => ('"', 2),
            _ => ('\\', 1),
        },
        ExecEscaping::Desktop => {
            for (pattern, character) in [
                ("\\\\\\\\", '\\'),
                ("\\\\\"", '"'),
                ("\\\\`", '`'),
                ("\\\\$", '$'),
            ] {
                if value.starts_with(pattern) {
                    return (character, pattern.len());
                }
            }
            ('\\', 1)
        }
    }
}

pub fn same_file(left: &Path, right: &Path) -> bool {
    left == right
        || match (fs::canonicalize(left), fs::canonicalize(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
}

pub fn restart() -> Result<Status, Error> {
    let current = status();
    if !current.systemd.available {
        return Err(autostart_error(
            "restart is available only for the systemd autostart method",
        ));
    }
    if !current.systemd.installed {
        return Err(autostart_error(
            "the mprisence systemd user service is not installed",
        ));
    }
    refresh_managed_appimage_unit(&current.systemd)?;
    replace_old_daemon()?;
    checked_systemctl(&["restart", SERVICE_NAME])?;
    Ok(status())
}

pub fn start_systemd() -> Result<(), Error> {
    if crate::appimage::path().is_some() {
        refresh_managed_appimage_unit(&systemd_status())?;
    }
    checked_systemctl(&["start", SERVICE_NAME])
}

fn refresh_managed_appimage_unit(current: &BackendStatus) -> Result<(), Error> {
    if crate::appimage::path().is_some() {
        let user_path = systemd_user_path();
        if current.path.as_ref() == Some(&user_path) && current.managed {
            write_systemd_unit(&user_path, true)?;
        }
    }
    Ok(())
}

pub fn stop_systemd() -> Result<(), Error> {
    checked_systemctl(&["stop", SERVICE_NAME])
}

pub fn systemd_active() -> Option<bool> {
    systemctl_text(&["is-active", SERVICE_NAME])
        .map(|state| matches!(state.as_str(), "active" | "reloading" | "refreshing"))
}

pub fn print_status(current: &Status) {
    println!("mprisence autostart\n");

    if current.has_conflict() {
        println!("Autostart : conflict (systemd and desktop login are both enabled)");
    } else {
        println!(
            "Autostart : {}",
            if current.enabled() {
                "enabled"
            } else {
                "disabled"
            }
        );
    }

    if current.systemd.available {
        let enabled = if current.systemd.enabled {
            "enabled"
        } else if current.systemd.installed {
            "disabled"
        } else {
            "not installed"
        };
        let runtime = match current.systemd.active {
            Some(true) => ", running",
            Some(false) => ", stopped",
            None => "",
        };
        println!("Systemd   : {enabled}{runtime}");
        if let Some(path) = &current.systemd.path {
            println!("Unit      : {}", path.display());
        }
    } else {
        println!("Systemd   : unavailable");
        if let Some(detail) = &current.systemd.detail {
            println!("             {detail}");
        }
    }

    if current.desktop.installed || current.desktop.enabled {
        println!(
            "Desktop   : {}{}",
            if current.desktop.enabled {
                "enabled at login"
            } else {
                "disabled"
            },
            if current.desktop.available {
                ""
            } else {
                " (session support not detected)"
            },
        );
        if let Some(path) = &current.desktop.path {
            println!("Entry     : {}", path.display());
        }
    } else if !current.desktop.available {
        println!("Desktop   : session support not detected");
    }

    println!();
    if current.enabled() {
        println!("Disable with: mprisence autostart disable");
    } else {
        println!("Enable with:  mprisence autostart enable");
    }
}

fn prevent_conflicting_method(other: &BackendStatus, name: &str) -> Result<(), Error> {
    if !other.enabled {
        return Ok(());
    }
    let location = other
        .path
        .as_ref()
        .map(|path| format!(" at {}", path.display()))
        .unwrap_or_default();
    Err(autostart_error(format!(
        "{name} autostart is already enabled{location}; run `mprisence autostart disable` before switching methods"
    )))
}

fn systemd_status() -> BackendStatus {
    let availability = systemctl(&["show-environment"]);
    let available = matches!(&availability, Ok(output) if output.status.success());
    if !available {
        let detail = match availability {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                "systemctl was not found".to_string()
            }
            Err(err) => err.to_string(),
            Ok(output) => command_message(&output),
        };
        return BackendStatus {
            detail: Some(detail),
            ..BackendStatus::default()
        };
    }

    let load_state = systemd_property("LoadState");
    let installed = load_state
        .as_deref()
        .is_some_and(|state| state != "not-found");
    let enabled_state = systemctl_text(&["is-enabled", SERVICE_NAME]);
    let enabled = matches!(
        enabled_state.as_deref(),
        Some("enabled" | "enabled-runtime")
    );
    let active_state = systemctl_text(&["is-active", SERVICE_NAME]);
    let active = Some(matches!(
        active_state.as_deref(),
        Some("active" | "reloading" | "refreshing")
    ));
    let path = systemd_property("FragmentPath")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let managed = path.as_ref().is_some_and(|path| file_is_managed(path));

    BackendStatus {
        available,
        installed,
        enabled,
        active,
        path,
        managed,
        detail: load_state,
    }
}

fn desktop_status() -> BackendStatus {
    let user_path = desktop_user_path();
    let system_path = desktop_system_paths()
        .into_iter()
        .find(|path| path.exists());
    let path = if user_path.exists() {
        Some(user_path)
    } else {
        system_path
    };
    let installed = path.is_some();
    let content = path.as_ref().and_then(|path| fs::read_to_string(path).ok());
    let enabled = content.as_deref().is_some_and(|text| !desktop_hidden(text));
    let managed = content
        .as_deref()
        .is_some_and(|text| text.contains(MANAGED_MARKER));

    BackendStatus {
        available: graphical_session_detected(),
        installed,
        enabled,
        active: None,
        path,
        managed,
        detail: None,
    }
}

fn enable_systemd(login_only: bool) -> Result<(), Error> {
    let user_path = systemd_user_path();
    let mut current = systemd_status();

    if !current.installed {
        checked_systemctl(&["daemon-reload"])?;
        current = systemd_status();
    }

    let refresh_user_unit = current.path.as_ref() == Some(&user_path)
        && (current.managed || file_is_legacy_unit(&user_path));
    if !current.installed || refresh_user_unit {
        write_systemd_unit(&user_path, false)?;
    }

    if login_only {
        checked_systemctl(&["enable", SERVICE_NAME])
    } else {
        checked_systemctl(&["enable", "--now", SERVICE_NAME])
    }
}

fn disable_systemd(login_only: bool) -> Result<(), Error> {
    if login_only {
        checked_systemctl(&["disable", SERVICE_NAME])
    } else {
        checked_systemctl(&["disable", "--now", SERVICE_NAME])
    }
}

fn enable_desktop(login_only: bool) -> Result<(), Error> {
    let user_path = desktop_user_path();
    let (executable, args) = daemon_launch_command()?;
    if user_path.exists() && !file_is_managed(&user_path) {
        let content = fs::read_to_string(&user_path)?;
        if desktop_hidden(&content) {
            write_atomic(&user_path, &set_desktop_hidden(&content, false))?;
        }
    } else if user_path.exists() || !desktop_system_paths().into_iter().any(|path| path.exists()) {
        let entry = render_desktop_entry_with_args(&executable, args)?;
        write_atomic(&user_path, &entry)?;
    }

    if !login_only {
        Command::new(executable)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
    }
    Ok(())
}

fn disable_desktop_for_uninstall(path: &Path) -> Result<(), Error> {
    let content = fs::read_to_string(path)?;
    write_atomic(path, &set_desktop_hidden(&content, true))
}

fn disable_desktop(current: &BackendStatus) -> Result<(), Error> {
    let user_path = desktop_user_path();
    let system_entry_exists = desktop_system_paths().into_iter().any(|path| path.exists());

    if current.path.as_ref() == Some(&user_path) && current.managed && !system_entry_exists {
        fs::remove_file(user_path)?;
        return Ok(());
    }

    let disabled = if user_path.exists() && !current.managed {
        set_desktop_hidden(&fs::read_to_string(&user_path)?, true)
    } else {
        format!(
            "# {MANAGED_MARKER}\n[Desktop Entry]\nType=Application\nName=mprisence\nHidden=true\n"
        )
    };
    write_atomic(&user_path, &disabled)
}

fn systemd_user_path() -> PathBuf {
    config_home().join("systemd/user").join(SERVICE_NAME)
}

fn desktop_user_path() -> PathBuf {
    config_home().join("autostart").join(DESKTOP_FILE_NAME)
}

fn desktop_system_paths() -> Vec<PathBuf> {
    env::var_os("XDG_CONFIG_DIRS")
        .map(|value| env::split_paths(&value).collect::<Vec<_>>())
        .filter(|paths| !paths.is_empty())
        .unwrap_or_else(|| vec![PathBuf::from("/etc/xdg")])
        .into_iter()
        .map(|base| base.join("autostart").join(DESKTOP_FILE_NAME))
        .collect()
}

fn graphical_session_detected() -> bool {
    has_nonempty_value(GRAPHICAL_SESSION_VARS.into_iter().filter_map(env::var_os))
}

fn has_nonempty_value<I, S>(values: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    values.into_iter().any(|value| !value.as_ref().is_empty())
}

fn config_home() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".config"))
}

fn stable_executable() -> Result<PathBuf, Error> {
    if let Some(appimage) = crate::appimage::path() {
        return Ok(appimage);
    }

    let daemon = crate::service::find_daemon_exe().map_err(autostart_error)?;
    let canonical_daemon = fs::canonicalize(&daemon).unwrap_or_else(|_| daemon.clone());

    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            let candidate = directory.join("mprisenced");
            if !candidate.is_file() {
                continue;
            }
            if fs::canonicalize(&candidate).ok().as_ref() == Some(&canonical_daemon) {
                return Ok(candidate);
            }
        }
    }

    Ok(daemon)
}

fn daemon_launch_command() -> Result<(PathBuf, &'static [&'static str]), Error> {
    if let Some(appimage) = crate::appimage::path() {
        return Ok((appimage, &["mprisenced"]));
    }
    Ok((stable_executable()?, &[]))
}

fn format_exec_line(quoted_executable: String, args: &[&str]) -> String {
    if args.is_empty() {
        quoted_executable
    } else {
        format!("{quoted_executable} {}", args.join(" "))
    }
}

fn write_systemd_unit(user_path: &Path, only_if_changed: bool) -> Result<(), Error> {
    let (executable, args) = daemon_launch_command()?;
    let unit = render_systemd_unit_with_args(&executable, args, crate::appimage::path().is_some())?;
    if only_if_changed && fs::read_to_string(user_path).ok().as_deref() == Some(unit.as_str()) {
        return Ok(());
    }
    write_atomic(user_path, &unit)?;
    checked_systemctl(&["daemon-reload"])
}

#[cfg(test)]
fn render_systemd_unit(executable: &Path) -> Result<String, Error> {
    render_systemd_unit_with_args(executable, &[], false)
}

fn render_systemd_unit_with_args(
    executable: &Path,
    args: &[&str],
    is_appimage: bool,
) -> Result<String, Error> {
    let exec = format_exec_line(quote_systemd_path(executable)?, args);
    let kill_mode = if is_appimage {
        "KillMode=process\n"
    } else {
        ""
    };
    Ok(format!(
        "# {MANAGED_MARKER}\n[Unit]\nDescription=Discord Rich Presence for MPRIS media players\n\n[Service]\nType=simple\nExecStart={exec}\n{kill_mode}Restart=on-failure\nRestartSec=10\nEnvironment=RUST_LOG=info\nEnvironment=RUST_BACKTRACE=1\n\n[Install]\nWantedBy=default.target\n"
    ))
}

#[cfg(test)]
fn render_desktop_entry(executable: &Path) -> Result<String, Error> {
    render_desktop_entry_with_args(executable, &[])
}

fn render_desktop_entry_with_args(executable: &Path, args: &[&str]) -> Result<String, Error> {
    let exec = format_exec_line(quote_desktop_exec(executable)?, args);
    Ok(format!(
        "# {MANAGED_MARKER}\n[Desktop Entry]\nType=Application\nName=mprisence\nComment=Discord Rich Presence for media players\nExec={exec}\nTerminal=false\nHidden=false\n"
    ))
}

fn quote_systemd_path(path: &Path) -> Result<String, Error> {
    let value = path_to_str(path)?;
    if value.contains(['\n', '\r']) {
        return Err(autostart_error(
            "the mprisence executable path contains a newline",
        ));
    }
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    Ok(format!("\"{escaped}\""))
}

pub fn quote_desktop_exec(path: &Path) -> Result<String, Error> {
    let value = path_to_str(path)?;
    if value.contains(['\n', '\r']) {
        return Err(autostart_error(
            "the mprisence executable path contains a newline",
        ));
    }
    let escaped = value
        .replace('\\', "\\\\\\\\")
        .replace('"', "\\\\\"")
        .replace('`', "\\\\`")
        .replace('$', "\\\\$")
        .replace('%', "%%");
    Ok(format!("\"{escaped}\""))
}

fn path_to_str(path: &Path) -> Result<&str, Error> {
    path.to_str()
        .ok_or_else(|| autostart_error("the mprisence executable path is not valid UTF-8"))
}

fn write_atomic(path: &Path, content: &str) -> Result<(), Error> {
    let parent = path
        .parent()
        .ok_or_else(|| autostart_error("autostart path has no parent directory"))?;
    fs::create_dir_all(parent)?;
    let temp_path = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temp_path, content)?;
    if let Err(err) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(err.into());
    }
    Ok(())
}

fn systemctl(args: &[&str]) -> io::Result<Output> {
    Command::new("systemctl").arg("--user").args(args).output()
}

fn checked_systemctl(args: &[&str]) -> Result<(), Error> {
    let output = systemctl(args)?;
    if output.status.success() {
        return Ok(());
    }
    Err(autostart_error(format!(
        "`systemctl --user {}` failed: {}",
        args.join(" "),
        command_message(&output)
    )))
}

fn systemctl_text(args: &[&str]) -> Option<String> {
    let output = systemctl(args).ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!stdout.is_empty()).then_some(stdout)
}

fn systemd_property(name: &str) -> Option<String> {
    systemctl_text(&["show", SERVICE_NAME, "--property", name, "--value"])
}

fn command_message(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.is_empty() {
        return stdout;
    }
    format!("exited with {}", output.status)
}

fn file_is_managed(path: &Path) -> bool {
    fs::read_to_string(path)
        .map(|text| text.contains(MANAGED_MARKER))
        .unwrap_or(false)
}

fn file_is_legacy_unit(path: &Path) -> bool {
    fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .any(|line| line.trim() == "ExecStart=%h/.cargo/bin/mprisence")
        })
        .unwrap_or(false)
}

fn desktop_hidden(content: &str) -> bool {
    content.lines().any(|line| {
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        key.trim().eq_ignore_ascii_case("Hidden") && value.trim().eq_ignore_ascii_case("true")
    })
}

fn set_desktop_hidden(content: &str, hidden: bool) -> String {
    let value = if hidden { "true" } else { "false" };
    let mut found = false;
    let mut lines = Vec::new();

    for line in content.lines() {
        let is_hidden = line
            .split_once('=')
            .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("Hidden"));
        if is_hidden {
            if !found {
                lines.push(format!("Hidden={value}"));
                found = true;
            }
        } else {
            lines.push(line.to_string());
        }
    }

    if !found {
        lines.push(format!("Hidden={value}"));
    }
    let mut result = lines.join("\n");
    result.push('\n');
    result
}

fn autostart_error(message: impl Into<String>) -> Error {
    Error::Autostart(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_quoting_round_trips_special_paths() {
        for path in [
            "/home/Test User/bin/mprisence",
            "/home/me/My \"App\" $HOME `tick` \\slash %dev.AppImage",
            "/home/me/100% `quoted` \"double\" \\ back.AppImage",
            "/plain",
        ] {
            let path = Path::new(path);
            let systemd = quote_systemd_path(path).unwrap();
            let (program, args) =
                parse_exec(&format!("{systemd} mprisenced"), ExecEscaping::Systemd)
                    .expect("systemd Exec parses");
            assert_eq!(program, path, "systemd round trip for {path:?}");
            assert_eq!(args, ["mprisenced"]);

            let desktop = quote_desktop_exec(path).unwrap();
            let (program, args) =
                parse_desktop_exec(&format!("{desktop} --tray")).expect("desktop Exec parses");
            assert_eq!(program, path, "desktop round trip for {path:?}");
            assert_eq!(args, ["--tray"]);
        }
    }

    #[test]
    fn uninstall_ownership_follows_the_appimage_form_and_file() {
        let root = scratch_dir("ownership");
        let current = root.join("mprisence");
        fs::write(&current, b"appimage").unwrap();
        let other = root.join("other.AppImage");
        fs::write(&other, b"other").unwrap();
        let gone = root.join("gone.AppImage");

        let ours = |program: &Path, args: &[&str]| {
            let unit = render_systemd_unit_with_args(program, args, true).unwrap();
            entry_points_at_our_appimage(&unit, "ExecStart", EntryKind::Daemon, Some(&current))
        };
        assert!(ours(&current, &["mprisenced"]), "this AppImage");
        assert!(ours(&gone, &["mprisenced"]), "a file that is gone");
        assert!(!ours(&other, &["mprisenced"]), "a second AppImage");
        assert!(
            !ours(Path::new("/home/me/.cargo/bin/mprisenced"), &[]),
            "a cargo install"
        );
        assert!(
            !ours(&current, &[]),
            "an AppImage entry without the daemon argument"
        );
        let unmanaged_unit = format!(
            "[Unit]\nDescription=Custom\n[Service]\nExecStart={} mprisenced\n",
            quote_systemd_path(&current).unwrap()
        );
        assert!(
            !entry_points_at_our_appimage(
                &unmanaged_unit,
                "ExecStart",
                EntryKind::Daemon,
                Some(&current)
            ),
            "an unmanaged unit is not ours"
        );

        let tray = |program: &Path| {
            let entry = render_desktop_entry_with_args(program, &["--tray"]).unwrap();
            entry_points_at_our_appimage(&entry, "Exec", EntryKind::Tray, Some(&current))
        };
        assert!(tray(&current), "our tray entry");
        assert!(
            !tray(Path::new("/usr/bin/mprisence-desktop")),
            "a packaged tray entry"
        );
        let legacy_tray = format!(
            "[Desktop Entry]\nName=mprisence tray icon\nExec={} --tray\nNoDisplay=true\n",
            quote_desktop_exec(&current).unwrap()
        );
        assert!(
            entry_points_at_our_appimage(&legacy_tray, "Exec", EntryKind::Tray, Some(&current)),
            "a 1.12.1 AppImage tray entry is ours"
        );
        let custom_tray = format!(
            "[Desktop Entry]\nName=Custom\nExec={} --tray\n",
            quote_desktop_exec(&current).unwrap()
        );
        assert!(
            !entry_points_at_our_appimage(&custom_tray, "Exec", EntryKind::Tray, Some(&current)),
            "a custom tray entry is not ours"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn uninstall_removes_entries_for_paths_with_quotes_and_dollars() {
        let root = scratch_dir("special");
        let current = root.join("My \"App\" $HOME `tick` \\slash.AppImage");
        fs::write(&current, b"appimage").unwrap();
        let unit = root.join("mprisence.service");
        let desktop = root.join("mprisence.desktop");
        fs::write(
            &unit,
            render_systemd_unit_with_args(&current, &["mprisenced"], true).unwrap(),
        )
        .unwrap();
        fs::write(
            &desktop,
            render_desktop_entry_with_args(&current, &["mprisenced"]).unwrap(),
        )
        .unwrap();
        let report = remove_appimage_entries_at(&unit, &desktop, Some(&current), false, || Ok(()));
        assert!(report.removed, "{:?}", report.errors);
        assert!(!unit.exists());
        assert!(!desktop.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn generated_systemd_unit_quotes_paths_and_specifiers() {
        let unit = render_systemd_unit(Path::new("/home/Test User/bin/mprisence%dev")).unwrap();
        assert!(unit.contains("ExecStart=\"/home/Test User/bin/mprisence%%dev\""));
        assert!(unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn generated_desktop_entry_quotes_paths() {
        let entry = render_desktop_entry(Path::new("/home/Test User/bin/mprisence")).unwrap();
        assert!(entry.contains("Exec=\"/home/Test User/bin/mprisence\""));
        assert!(entry.contains("Terminal=false"));
    }

    #[test]
    fn desktop_hidden_is_case_insensitive() {
        assert!(desktop_hidden("[Desktop Entry]\nhidden = TRUE\n"));
        assert!(!desktop_hidden("[Desktop Entry]\nHidden=false\n"));
    }

    #[test]
    fn desktop_toggle_preserves_custom_entry() {
        let original = "[Desktop Entry]\nName=Custom\nExec=/custom/mprisence\nHidden=true\n";
        let enabled = set_desktop_hidden(original, false);
        assert!(enabled.contains("Name=Custom"));
        assert!(enabled.contains("Exec=/custom/mprisence"));
        assert!(enabled.contains("Hidden=false"));
    }

    #[test]
    fn legacy_unit_detection_is_specific_to_the_shipped_cargo_path() {
        let path =
            env::temp_dir().join(format!("mprisence-legacy-unit-test-{}", std::process::id()));
        fs::write(&path, "[Service]\nExecStart=%h/.cargo/bin/mprisence\n").unwrap();
        assert!(file_is_legacy_unit(&path));
        fs::write(&path, "[Service]\nExecStart=/custom/mprisence\n").unwrap();
        assert!(!file_is_legacy_unit(&path));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn graphical_session_detection_requires_a_nonempty_value() {
        assert!(!has_nonempty_value(["", ""]));
        assert!(has_nonempty_value(["", "KDE"]));
    }

    #[test]
    fn appimage_unit_and_desktop_entry_quote_special_paths() {
        let appimage = Path::new("/home/My Apps/mprisence %1 $HOME \"q\".AppImage");
        let unit = render_systemd_unit_with_args(appimage, &["mprisenced"], true).unwrap();
        assert!(unit.contains(
            "ExecStart=\"/home/My Apps/mprisence %%1 $HOME \\\"q\\\".AppImage\" mprisenced"
        ));
        assert!(unit.contains("\nKillMode=process\n"));
        assert!(!unit.contains("/tmp/.mount_"));

        let normal_unit = render_systemd_unit(Path::new("/usr/bin/mprisenced")).unwrap();
        assert!(!normal_unit.contains("KillMode="));

        let entry = render_desktop_entry_with_args(appimage, &["mprisenced"]).unwrap();
        assert!(entry.contains(
            "Exec=\"/home/My Apps/mprisence %%1 \\\\$HOME \\\\\"q\\\\\".AppImage\" mprisenced"
        ));
        assert!(!entry.contains("/tmp/.mount_"));
    }

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "mprisence-autostart-uninstall-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn uninstall_removes_only_managed_appimage_entries() {
        let root = scratch_dir("owned");
        let current = root.join("mprisence");
        fs::write(&current, b"appimage").unwrap();
        let unit = root.join("mprisence.service");
        let desktop = root.join("mprisence.desktop");
        fs::write(
            &unit,
            render_systemd_unit_with_args(&current, &["mprisenced"], true).unwrap(),
        )
        .unwrap();
        fs::write(
            &desktop,
            render_desktop_entry_with_args(&current, &["mprisenced"]).unwrap(),
        )
        .unwrap();
        let mut reloads = 0;
        let report = remove_appimage_entries_at(&unit, &desktop, Some(&current), false, || {
            reloads += 1;
            Ok(())
        });
        assert!(report.removed);
        assert!(report.errors.is_empty());
        assert_eq!(reloads, 1);
        assert!(!unit.exists());
        assert!(!desktop.exists());

        let foreign_unit = root.join("foreign.service");
        let foreign_desktop = root.join("foreign.desktop");
        let normal_unit = root.join("normal.service");
        fs::write(&foreign_unit, "[Service]\nExecStart=/usr/bin/mprisenced\n").unwrap();
        fs::write(
            &foreign_desktop,
            "[Desktop Entry]\nExec=/usr/bin/mprisenced\n",
        )
        .unwrap();
        fs::write(
            &normal_unit,
            render_systemd_unit(Path::new("/usr/bin/mprisenced")).unwrap(),
        )
        .unwrap();
        let report = remove_appimage_entries_at(
            &foreign_unit,
            &foreign_desktop,
            Some(&current),
            false,
            || panic!("a foreign unit must not reload systemd"),
        );
        assert!(!report.removed);
        assert!(foreign_unit.exists());
        assert!(foreign_desktop.exists());
        let report = remove_appimage_entries_at(
            &normal_unit,
            &root.join("missing.desktop"),
            Some(&current),
            false,
            || panic!("a non-AppImage unit must not reload systemd"),
        );
        assert!(!report.removed);
        assert!(normal_unit.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn uninstall_restores_the_unit_after_a_reload_failure_and_retries() {
        let root = scratch_dir("reload");
        let current = root.join("current.AppImage");
        fs::write(&current, b"appimage").unwrap();
        let unit = root.join("mprisence.service");
        let desktop = root.join("mprisence.desktop");
        let entry = render_desktop_entry_with_args(&current, &["mprisenced"]).unwrap();
        fs::write(&desktop, &entry).unwrap();
        disable_desktop_for_uninstall(&desktop).unwrap();
        let disabled = fs::read_to_string(&desktop).unwrap();
        assert!(disabled.contains("Hidden=true"));
        assert!(disabled.contains("Exec="));
        let unit_content = render_systemd_unit_with_args(&current, &["mprisenced"], true).unwrap();
        fs::write(&unit, &unit_content).unwrap();
        let report = remove_appimage_entries_at(&unit, &desktop, Some(&current), false, || {
            Err("reload failed".to_string())
        });
        assert!(report.removed);
        assert_eq!(report.errors, vec!["reload failed"]);
        assert_eq!(fs::read_to_string(&unit).unwrap(), unit_content);
        assert!(!desktop.exists());

        let report = remove_appimage_entries_at(&unit, &desktop, Some(&current), false, || Ok(()));
        assert!(report.removed);
        assert!(report.errors.is_empty());
        assert!(!unit.exists());
        assert!(!desktop.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
