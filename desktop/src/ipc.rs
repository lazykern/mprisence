use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use dbus::arg::{AppendAll, PropMap, ReadAll, RefArg, Variant};
use dbus::blocking::Connection;
use dbus::message::{MatchRule, MessageType};
use dbus::Path as DbusPath;
use mprisence::config::{config_error_with_line, edit::config_path, load_config_from_file};
use mprisence::web_bridge::{self, BridgeStatus, InstallReport};
use mprisence::{appmenu, dbus_api, service};
use serde::de::DeserializeOwned;

use crate::app::card::preview as card;
use crate::app::players::{backend, Action as PlayersRequest, Reply as PageReply};
use crate::model::{
    BrokenConfig, ConfigFile, PlayerIcons, PlayerRow, PlayersReply, ServiceConnection, ServiceState,
};
use crate::report::ReportSnapshot;
use crate::store::{self, Change, Settings, UndoRestore};
use crate::system;

const BUS_NAME: &str = service::BUS_NAME;
const STATE_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const LIST_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
pub const OLDER_GRACE: Duration = Duration::from_secs(5);
const RECHECK: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    Gone,
    NoAnswer,
    Unreadable(String),
    Failed(String),
}

impl CallError {
    fn from_dbus(err: dbus::Error) -> Self {
        match err.name() {
            Some(
                "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner",
            ) => Self::Gone,
            Some(
                "org.freedesktop.DBus.Error.NoReply"
                | "org.freedesktop.DBus.Error.Timeout"
                | "org.freedesktop.DBus.Error.TimedOut",
            ) => Self::NoAnswer,
            _ => Self::Failed(err.message().unwrap_or("D-Bus call failed").to_string()),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Gone => "mprisence is not running.".to_string(),
            Self::NoAnswer => "mprisence did not answer in time.".to_string(),
            Self::Unreadable(_) => "mprisence sent a reply this app cannot read.".to_string(),
            Self::Failed(msg) => msg.clone(),
        }
    }
}

pub(crate) fn call_text<A: AppendAll>(
    conn: &Connection,
    method: &str,
    args: A,
    timeout: Duration,
) -> Result<String, CallError>
where
    (String,): ReadAll,
{
    let proxy = conn.with_proxy(BUS_NAME, dbus_api::OBJECT_PATH, timeout);
    let (json,): (String,) = proxy
        .method_call(dbus_api::INTERFACE_NAME, method, args)
        .map_err(CallError::from_dbus)?;
    Ok(json)
}

fn parse<T: DeserializeOwned>(json: &str) -> Result<T, CallError> {
    serde_json::from_str(json).map_err(|e| CallError::Unreadable(e.to_string()))
}

/// The reply to a call, or why there is none in words for the screen.
pub(crate) fn read_reply<T: DeserializeOwned>(
    json: Result<String, CallError>,
) -> Result<T, String> {
    let json = json.map_err(|e| e.message())?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

fn call_get_state(conn: &Connection) -> Result<ServiceState, CallError> {
    let state: ServiceState = parse(&call_text(conn, "GetState", (), STATE_TIMEOUT)?)?;
    if state.format != 1 {
        return Err(CallError::Unreadable(format!("format {}", state.format)));
    }
    Ok(state)
}

fn call_get_players(conn: &Connection) -> Result<Vec<PlayerRow>, CallError> {
    let reply: PlayersReply = parse(&call_text(conn, "GetPlayers", (), LIST_TIMEOUT)?)?;
    Ok(reply.players)
}

/// Returns the id the player goes by now, which its new section may have changed.
pub fn call_set_player_shown(
    conn: &Connection,
    id: &str,
    shown: bool,
) -> Result<String, CallError> {
    #[derive(serde::Deserialize)]
    struct Reply {
        id: String,
    }
    let json = call_text(conn, "SetPlayerShown", (id, shown), WRITE_TIMEOUT)?;
    parse::<Reply>(&json).map(|reply| reply.id)
}

pub(crate) fn name_has_owner(conn: &Connection) -> Result<bool, CallError> {
    let proxy = conn.with_proxy(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        STATE_TIMEOUT,
    );
    let (owned,): (bool,) = proxy
        .method_call("org.freedesktop.DBus", "NameHasOwner", (BUS_NAME,))
        .map_err(CallError::from_dbus)?;
    Ok(owned)
}

#[derive(Debug, Default)]
pub struct UnitWatch {
    unowned_since: Option<Instant>,
    /// Settings only move with the config file, and reading them costs the
    /// service far more than the rest of a refresh.
    settings: Option<(SettingsKey, Settings)>,
}

#[derive(Debug, PartialEq)]
struct SettingsKey {
    path: String,
    stamp: Option<(SystemTime, u64)>,
    error: Option<String>,
    writable: bool,
    version: String,
}

impl SettingsKey {
    fn of(state: &ServiceState) -> Self {
        Self {
            path: state.config_path.clone(),
            stamp: file_stamp(std::path::Path::new(&state.config_path)),
            error: state.config_error.clone(),
            writable: state.config_writable,
            version: state.version.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Fetched {
    pub connection: ServiceConnection,
    pub state: Option<ServiceState>,
    pub players: Option<Vec<PlayerRow>>,
    pub icons: Option<PlayerIcons>,
    pub settings: Option<Settings>,
    pub problem: Option<String>,
    pub retry_in: Option<Duration>,
}

pub fn fetch(
    conn: &Connection,
    unit_active: &dyn Fn() -> bool,
    watch: &mut UnitWatch,
    now: Instant,
) -> Fetched {
    let error = match name_has_owner(conn) {
        Ok(false) => CallError::Gone,
        Ok(true) => match call_get_state(conn) {
            Ok(state) => {
                watch.unowned_since = None;
                return fetch_running(conn, state, watch);
            }
            Err(CallError::Gone) => CallError::Gone,
            Err(_) if name_has_owner(conn) == Ok(false) => CallError::Gone,
            Err(err) => err,
        },
        Err(err) => err,
    };

    let mut out = Fetched::default();
    if error != CallError::Gone {
        watch.unowned_since = None;
        out.connection = match error {
            CallError::NoAnswer => ServiceConnection::NoAnswer,
            _ => ServiceConnection::Unreadable,
        };
        out.retry_in = Some(RECHECK);
        return out;
    }

    watch.settings = None;
    out.players = Some(Vec::new());
    if !unit_active() {
        watch.unowned_since = None;
        out.connection = ServiceConnection::Stopped;
        return out;
    }
    let waited = now.saturating_duration_since(*watch.unowned_since.get_or_insert(now));
    if waited >= OLDER_GRACE {
        out.connection = ServiceConnection::OlderRunning;
        out.retry_in = Some(RECHECK);
    } else {
        out.connection = ServiceConnection::Connecting;
        out.retry_in = Some(OLDER_GRACE - waited);
    }
    out
}

fn fetch_running(conn: &Connection, state: ServiceState, watch: &mut UnitWatch) -> Fetched {
    let (players, problem) = match call_get_players(conn) {
        Ok(list) => (Some(list), None),
        Err(err) => (
            None,
            Some(format!(
                "Could not list the open players. {}",
                err.message()
            )),
        ),
    };
    let key = SettingsKey::of(&state);
    let settings = match &watch.settings {
        Some((read, settings)) if *read == key => Some(settings.clone()),
        _ => {
            let settings = store::read_service(conn).ok();
            watch.settings = settings.clone().map(|s| (key, s));
            settings
        }
    };
    Fetched {
        retry_in: problem.is_some().then_some(RECHECK),
        connection: ServiceConnection::Running,
        state: Some(state),
        players,
        icons: settings
            .as_ref()
            .map(|s| PlayerIcons::from_entries(s.entries())),
        settings,
        problem,
    }
}

pub fn read_config_file(state: Option<&ServiceState>) -> ConfigFile {
    let path = state
        .map(|s| std::path::PathBuf::from(&s.config_path))
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(config_path);
    // An older service may still quote the file, so this process reads it itself.
    let local = || {
        let err = path
            .exists()
            .then(|| load_config_from_file(&path).err())
            .flatten()?;
        Some(config_error_with_line(&path, &err))
    };
    let broken = match state {
        Some(s) => s
            .config_error
            .clone()
            .map(|msg| local().unwrap_or((msg, s.config_error_line))),
        None => local(),
    }
    .map(|(msg, line)| BrokenConfig::read(msg, line, &path));
    ConfigFile {
        writable: state
            .map(|s| s.config_writable)
            .unwrap_or_else(|| dbus_api::config_is_writable(&path)),
        path: path.display().to_string(),
        broken,
    }
}

const FILE_CHECK: Duration = Duration::from_secs(2);

fn file_stamp(path: &std::path::Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

const SYSTEMD: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";
const SCOPE_TIMEOUT: Duration = Duration::from_secs(2);
const APP_ID: &str = "io.github.lazykern.mprisence";
type UnitProperty = (&'static str, Variant<Box<dyn RefArg>>);

static SPAWNING: RwLock<()> = RwLock::new(());

/// Blocks until every process being started has its own scope.
pub fn finish_spawns() {
    drop(SPAWNING.write());
}

/// Starts a process that outlives this one, even when this one runs as a systemd service.
pub fn spawn_reaped(mut command: Command) -> std::io::Result<()> {
    let _spawning = SPAWNING.read();
    let app_id = if command.get_program() == "xdg-open" {
        "mprisence_open"
    } else {
        APP_ID
    };
    // The child waits at the gate, so whatever it forks starts inside the scope.
    let (mut gate, mut child_gate) = UnixStream::pair()?;
    gate.set_read_timeout(Some(SCOPE_TIMEOUT))?;
    child_gate.set_read_timeout(Some(SCOPE_TIMEOUT * 3))?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: only getpid, send and recv run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            let _ = child_gate.write_all(&std::process::id().to_ne_bytes());
            let _ = child_gate.read(&mut [0]);
            Ok(())
        });
    }
    let (started, start) = mpsc::channel();
    // `spawn` returns only after exec, so it cannot run on the thread that opens the gate.
    thread::Builder::new()
        .name("mprisence-reap".to_string())
        .spawn(move || match command.spawn() {
            Ok(mut child) => {
                let _ = started.send(Ok(()));
                let _ = child.wait();
            }
            Err(err) => {
                let _ = started.send(Err(err));
            }
        })?;
    let mut pid = [0; 4];
    if gate.read_exact(&mut pid).is_ok() {
        move_to_own_scope(u32::from_ne_bytes(pid), app_id);
        let _ = gate.write_all(&[1]);
    }
    start.recv().map_err(std::io::Error::other)?
}

fn move_to_own_scope(pid: u32, app_id: &str) {
    if let Err(err) = start_scope(pid, app_id) {
        log::warn!("Process {pid} stays in this process's cgroup: {err}");
    }
}

fn start_scope(pid: u32, app_id: &str) -> Result<(), String> {
    let fail = |err: dbus::Error| err.to_string();
    let conn = Connection::new_session().map_err(fail)?;
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let scope = format!("app-{app_id}-{pid}{nanos}.scope");

    let (finished, job) = mpsc::channel();
    let unit = scope.clone();
    let removed = MatchRule::new()
        .with_type(MessageType::Signal)
        .with_interface(SYSTEMD_MANAGER)
        .with_member("JobRemoved")
        .with_path(SYSTEMD_PATH);
    conn.add_match(removed, move |_: (), _c, msg| {
        let (_, _, name, result) = msg.get4::<u32, DbusPath, &str, &str>();
        if name == Some(unit.as_str()) {
            let _ = finished.send(result.map(str::to_owned));
        }
        true
    })
    .map_err(fail)?;

    let property = |name, value: Box<dyn RefArg>| -> UnitProperty { (name, Variant(value)) };
    let properties = vec![
        property("PIDs", Box::new(vec![pid])),
        property("Slice", Box::new("app.slice".to_string())),
        property("CollectMode", Box::new("inactive-or-failed".to_string())),
    ];
    let aux: Vec<(&str, Vec<UnitProperty>)> = Vec::new();
    let _: (DbusPath,) = conn
        .with_proxy(SYSTEMD, SYSTEMD_PATH, SCOPE_TIMEOUT)
        .method_call(
            SYSTEMD_MANAGER,
            "StartTransientUnit",
            (&scope, "fail", properties, aux),
        )
        .map_err(fail)?;

    // The reply only says the job is queued.
    let deadline = Instant::now() + SCOPE_TIMEOUT;
    loop {
        if let Ok(result) = job.try_recv() {
            return match result.as_deref() {
                Some("done") => Ok(()),
                other => Err(format!("systemd answered {other:?} for {scope}")),
            };
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("systemd did not start {scope} in time"));
        }
        conn.process(left).map_err(fail)?;
    }
}

/// Without a unit, the service is a child of this process and needs its own scope.
pub fn start_service() -> Result<String, String> {
    let _spawning = SPAWNING.read();
    let result = service::start();
    if let Some(pid) =
        service::daemon_pid().filter(|pid| parent_of(*pid) == Some(std::process::id()))
    {
        move_to_own_scope(pid, APP_ID);
    }
    result
}

fn parent_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn restart_service() -> Result<String, String> {
    service::stop()?;
    start_service()
}

#[derive(Debug, Clone)]
pub enum BackendEvent {
    Snapshot {
        fetched: Box<Fetched>,
        config: ConfigFile,
        fetched_at: Instant,
    },
    PlayerUpdated {
        id: String,
        now: Option<String>,
        error: Option<String>,
    },
    PowerDone {
        starting: bool,
        result: Result<String, String>,
    },
    /// `ticket` is the one sent with the write.
    Written {
        ticket: u64,
        result: Result<Option<String>, String>,
    },
    Restored {
        result: Result<String, String>,
        can_undo: bool,
    },
    RestoreUndone(Result<(), String>),
    Startup {
        login: bool,
        tray: bool,
        error: Option<(&'static str, String)>,
    },
    BridgeStatus(BridgeStatus),
    BridgeInstalled {
        report: InstallReport,
        status: BridgeStatus,
    },
    AppMenuStatus(Option<appmenu::Status>),
    AppMenuChanged {
        result: Result<(), String>,
        status: Option<appmenu::Status>,
    },
    UninstallFinished(crate::uninstall::Outcome),
    ProblemReport(String),
    Card(card::Reply),
    Error(String),
    Players(PageReply),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendCommand {
    Refresh,
    SetPlayerShown {
        id: String,
        shown: bool,
    },
    StartService,
    StopService,
    RestartService,
    OpenPath(String),
    OpenLogsFolder,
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
    ReadStartup,
    ReadBrowserStatus,
    SetUpBrowser,
    RepairBrowserBridge,
    RepairAppMenu,
    SetAppMenu(bool),
    MakeProblemReport(ReportSnapshot),
    Uninstall,
    SetLogin(bool),
    SetTray(bool),
    Card(card::Action),
    Players(PlayersRequest),
}

fn merge_refreshes(queued: Vec<BackendCommand>) -> (Vec<BackendCommand>, bool) {
    let total = queued.len();
    let rest: Vec<_> = queued
        .into_iter()
        .filter(|c| *c != BackendCommand::Refresh)
        .collect();
    let refresh = rest.len() < total
        || rest.iter().any(|c| match c {
            BackendCommand::OpenPath(_)
            | BackendCommand::OpenLogsFolder
            | BackendCommand::ReadStartup
            | BackendCommand::ReadBrowserStatus
            | BackendCommand::SetUpBrowser
            | BackendCommand::RepairBrowserBridge
            | BackendCommand::RepairAppMenu
            | BackendCommand::SetAppMenu(_)
            | BackendCommand::MakeProblemReport(_)
            | BackendCommand::Uninstall
            | BackendCommand::Card(_) => false,
            BackendCommand::Players(request) => request.writes(),
            _ => true,
        });
    (rest, refresh)
}

const PLAYER_PREFIX: &str = "org.mpris.MediaPlayer2.";

/// While Discord is closed the service does not scan for players, so it sends
/// no `Changed("players")` and the app watches the bus for them itself.
pub fn is_player_name(name: &str) -> bool {
    name.starts_with(PLAYER_PREFIX)
}

pub(crate) fn name_owner_changed() -> MatchRule<'static> {
    MatchRule::new()
        .with_type(MessageType::Signal)
        .with_sender("org.freedesktop.DBus")
        .with_interface("org.freedesktop.DBus")
        .with_member("NameOwnerChanged")
        .with_path("/org/freedesktop/DBus")
}

/// The other half of that watch: a player changing what a list row shows.
pub fn watch_player_changes(conn: &Connection, changed: impl Fn() + Send + 'static) {
    let rule = MatchRule::new()
        .with_type(MessageType::Signal)
        .with_interface("org.freedesktop.DBus.Properties")
        .with_member("PropertiesChanged")
        .with_path("/org/mpris/MediaPlayer2");
    let _ = conn.add_match(rule, move |_: (), _c, msg| {
        let (_interface, properties): (Option<&str>, Option<PropMap>) = msg.get2();
        if properties
            .is_some_and(|p| p.contains_key("PlaybackStatus") || p.contains_key("Metadata"))
        {
            changed();
        }
        true
    });
}

pub struct BackendClient {
    cmd_tx: mpsc::Sender<BackendCommand>,
    stop: Arc<AtomicBool>,
}

struct Worker {
    conn: Option<Connection>,
    events: mpsc::Sender<BackendEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
    watch: UnitWatch,
    /// Follows the service's own path, which may differ from this process's.
    config_path: PathBuf,
    undo: Option<UndoRestore>,
    /// What the file looked like at the last read without a service.
    stamp: Option<(SystemTime, u64)>,
    discord_closed: Arc<AtomicBool>,
    uninstalling: bool,
}

impl Worker {
    fn send(&self, event: BackendEvent) {
        let _ = self.events.send(event);
        (self.wake)();
    }

    fn refresh(&mut self) -> Option<Duration> {
        let mut fetched = match &self.conn {
            Some(c) => fetch(
                c,
                &service::runs_without_a_name,
                &mut self.watch,
                Instant::now(),
            ),
            None => Fetched {
                connection: ServiceConnection::NoAnswer,
                problem: Some("Session D-Bus is unavailable.".to_string()),
                ..Default::default()
            },
        };
        let retry_in = fetched.retry_in;
        self.discord_closed.store(
            fetched.state.as_ref().is_some_and(|s| !s.discord_connected),
            Ordering::Relaxed,
        );
        let config = read_config_file(fetched.state.as_ref());
        self.config_path = PathBuf::from(&config.path);
        self.stamp = file_stamp(&self.config_path);
        let unowned = matches!(
            fetched.connection,
            ServiceConnection::Stopped
                | ServiceConnection::Connecting
                | ServiceConnection::OlderRunning
        );
        if unowned {
            if let Ok(settings) = store::read_file(&self.config_path) {
                fetched.icons = Some(PlayerIcons::from_entries(settings.entries()));
                fetched.settings = Some(settings);
            }
        }
        self.send(BackendEvent::Snapshot {
            fetched: Box::new(fetched),
            config,
            fetched_at: Instant::now(),
        });
        retry_in
    }

    fn run(&mut self, command: BackendCommand) {
        if self.uninstalling && !matches!(&command, BackendCommand::Uninstall) {
            return;
        }
        let no_bus = || "Session D-Bus is unavailable.".to_string();
        match command {
            BackendCommand::Refresh => {}
            BackendCommand::Players(request) if request.writes() => {
                let reply = backend::run(self.conn.as_ref(), request);
                self.send(BackendEvent::Players(reply));
            }
            // A picture check can take seconds and nothing waits behind it.
            BackendCommand::Players(request) => {
                let (events, wake) = (self.events.clone(), self.wake.clone());
                let _ = thread::Builder::new()
                    .name("mprisence-players".to_string())
                    .spawn(move || {
                        let conn = Connection::new_session().ok();
                        let reply = backend::run(conn.as_ref(), request);
                        let _ = events.send(BackendEvent::Players(reply));
                        wake();
                    });
            }
            BackendCommand::SetPlayerShown { id, shown } => {
                let done = match &self.conn {
                    Some(c) => call_set_player_shown(c, &id, shown).map_err(|e| e.message()),
                    None => Err(no_bus()),
                };
                let (now, error) = match done {
                    Ok(now) => (Some(now), None),
                    Err(error) => (None, Some(error)),
                };
                self.send(BackendEvent::PlayerUpdated { id, now, error });
            }
            BackendCommand::StartService => self.send(BackendEvent::PowerDone {
                starting: true,
                result: start_service(),
            }),
            BackendCommand::StopService => self.send(BackendEvent::PowerDone {
                starting: false,
                result: service::stop(),
            }),
            BackendCommand::RestartService => self.send(BackendEvent::PowerDone {
                starting: true,
                result: restart_service(),
            }),
            BackendCommand::OpenPath(target) => {
                if let Err(err) = open_path(Path::new(&target)) {
                    self.send(BackendEvent::Error(err));
                }
            }
            BackendCommand::OpenLogsFolder => {
                if let Err(err) = open_logs_folder() {
                    self.send(BackendEvent::Error(err));
                }
            }
            BackendCommand::Write { ticket, changes } => {
                let result = store::write(self.conn.as_ref(), &self.config_path, &changes);
                self.send(BackendEvent::Written { ticket, result });
            }
            BackendCommand::Undo {
                ticket,
                token,
                changes,
            } => {
                let done = store::undo(self.conn.as_ref(), &self.config_path, &token, &changes);
                let result = done.map(|()| None);
                self.send(BackendEvent::Written { ticket, result });
            }
            BackendCommand::RestoreDefaults => {
                let done = match &self.conn {
                    Some(c) => store::restore_defaults(c, &self.config_path),
                    None => Err(no_bus()),
                };
                let (result, undo) = match done {
                    Ok(done) => (Ok(done.message), done.undo),
                    Err(err) => (Err(err), None),
                };
                let can_undo = undo.is_some();
                self.undo = undo;
                self.send(BackendEvent::Restored { result, can_undo });
            }
            BackendCommand::UndoRestore => {
                let result = match (&self.conn, self.undo.take()) {
                    (Some(c), Some(undo)) => store::undo_restore(c, &self.config_path, &undo),
                    (None, _) => Err(no_bus()),
                    (_, None) => Err("There is nothing to undo.".to_string()),
                };
                self.send(BackendEvent::RestoreUndone(result));
            }
            BackendCommand::ReadStartup => {
                self.send_startup(None);
                self.send(BackendEvent::AppMenuStatus(appmenu::status()));
            }
            BackendCommand::ReadBrowserStatus => {
                self.send(BackendEvent::BridgeStatus(web_bridge::status()));
            }
            BackendCommand::SetUpBrowser => {
                let report = web_bridge::install_blocking(&[]);
                let status = web_bridge::status();
                self.send(BackendEvent::BridgeInstalled { report, status });
            }
            BackendCommand::RepairBrowserBridge => {
                let _ = web_bridge::repair_appimage_wrapper();
            }
            BackendCommand::RepairAppMenu => {
                if let Err(error) = appmenu::repair() {
                    log::warn!("Could not repair the app menu entry: {error}");
                }
            }
            BackendCommand::SetAppMenu(on) => {
                let result = if on {
                    appmenu::add()
                } else {
                    appmenu::remove()
                };
                let status = appmenu::status();
                self.send(BackendEvent::AppMenuChanged { result, status });
            }
            BackendCommand::MakeProblemReport(snapshot) => {
                let data = crate::report::collect(snapshot);
                self.send(BackendEvent::ProblemReport(crate::report::render(&data)));
            }
            BackendCommand::Uninstall => {
                self.uninstalling = true;
                let outcome = crate::uninstall::run(self.conn.as_ref());
                let closed = outcome.closes_app();
                self.send(BackendEvent::UninstallFinished(outcome));
                if !closed {
                    self.uninstalling = false;
                    self.send_startup(None);
                    self.send(BackendEvent::BridgeStatus(web_bridge::status()));
                    self.send(BackendEvent::AppMenuStatus(appmenu::status()));
                }
            }
            BackendCommand::Card(action) => {
                self.send(BackendEvent::Card(card::run(self.conn.as_ref(), action)));
            }
            BackendCommand::SetLogin(on) => {
                let error = system::set_login(on).err().map(|e| ("app.login", e));
                self.send_startup(error);
            }
            BackendCommand::SetTray(on) => {
                let error = system::set_tray(self.conn.as_ref(), on)
                    .err()
                    .map(|e| ("app.tray", e));
                self.send_startup(error);
            }
        }
    }

    fn send_startup(&self, error: Option<(&'static str, String)>) {
        self.send(BackendEvent::Startup {
            login: system::login_enabled(),
            tray: system::tray_at_login(),
            error,
        });
    }
}

fn open_path(target: &Path) -> Result<(), String> {
    let mut open = Command::new("xdg-open");
    open.arg(target);
    mprisence::appimage::strip_env(&mut open);
    spawn_reaped(open).map_err(|err| format!("Could not open {}: {err}", target.display()))
}

fn open_logs_folder() -> Result<(), String> {
    let dir = mprisence::logfile::state_dir();
    mprisence::logfile::ensure_dir(&dir)
        .map_err(|err| format!("Could not create {}: {err}", dir.display()))?;
    open_path(&dir)
}

impl BackendClient {
    pub fn spawn(events: mpsc::Sender<BackendEvent>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<BackendCommand>();
        let stop = Arc::new(AtomicBool::new(false));
        let discord_closed = Arc::new(AtomicBool::new(false));
        let closed_seen = discord_closed.clone();

        let cmd_tx_sig = cmd_tx.clone();
        let _ = thread::Builder::new()
            .name("mprisence-ipc-worker".to_string())
            .spawn(move || {
                let mut worker = Worker {
                    conn: Connection::new_session().ok(),
                    events,
                    wake,
                    watch: UnitWatch::default(),
                    config_path: config_path(),
                    undo: None,
                    stamp: None,
                    discord_closed,
                    uninstalling: false,
                };
                let mut retry_in = worker.refresh();
                loop {
                    let wait = retry_in.unwrap_or(FILE_CHECK);
                    let first = match cmd_rx.recv_timeout(wait) {
                        Ok(cmd) => cmd,
                        // A hand edit sends no signal while the service is off.
                        Err(mpsc::RecvTimeoutError::Timeout)
                            if retry_in.is_none()
                                && file_stamp(&worker.config_path) == worker.stamp =>
                        {
                            continue
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => BackendCommand::Refresh,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let queued = std::iter::once(first).chain(cmd_rx.try_iter()).collect();
                    let (commands, refresh) = merge_refreshes(queued);
                    for command in commands {
                        worker.run(command);
                    }
                    if refresh && !worker.uninstalling {
                        retry_in = worker.refresh();
                    }
                }
            });

        let stop_sig = stop.clone();
        let _ = thread::Builder::new()
            .name("mprisence-ipc-signals".to_string())
            .spawn(move || {
                let Ok(conn) = Connection::new_session() else {
                    return;
                };
                let changed_rule = MatchRule::new()
                    .with_type(MessageType::Signal)
                    .with_interface(dbus_api::INTERFACE_NAME)
                    .with_member("Changed")
                    .with_path(dbus_api::OBJECT_PATH);
                let tx_changed = cmd_tx_sig.clone();
                let _ = conn.add_match(changed_rule, move |_: (), _c, _m| {
                    let _ = tx_changed.send(BackendCommand::Refresh);
                    true
                });

                let owner_rule = name_owner_changed();
                let tx_player = cmd_tx_sig.clone();
                let closed = closed_seen.clone();
                watch_player_changes(&conn, move || {
                    if closed.load(Ordering::Relaxed) {
                        let _ = tx_player.send(BackendCommand::Refresh);
                    }
                });
                let tx_owner = cmd_tx_sig;
                let _ = conn.add_match(owner_rule, move |_: (), _c, msg| {
                    let (name, _old, _new): (Option<&str>, Option<&str>, Option<&str>) = msg.get3();
                    let player_moved =
                        name.is_some_and(is_player_name) && closed_seen.load(Ordering::Relaxed);
                    if name == Some(BUS_NAME) || player_moved {
                        let _ = tx_owner.send(BackendCommand::Refresh);
                    }
                    true
                });

                while !stop_sig.load(Ordering::Relaxed) {
                    if conn.process(Duration::from_secs(30)).is_err() {
                        break;
                    }
                }
            });

        Self { cmd_tx, stop }
    }

    pub fn send(&self, cmd: BackendCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
}

impl Drop for BackendClient {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_refreshes_become_one_and_commands_keep_their_order() {
        use BackendCommand::{OpenLogsFolder, OpenPath, Refresh, StartService, StopService};
        let (commands, refresh) = merge_refreshes(vec![
            Refresh,
            StopService,
            Refresh,
            Refresh,
            StartService,
            Refresh,
        ]);
        assert_eq!(commands, [StopService, StartService]);
        assert!(refresh);
        let (commands, refresh) = merge_refreshes(vec![OpenPath("a".into())]);
        assert_eq!(commands.len(), 1);
        assert!(!refresh);
        let (commands, refresh) = merge_refreshes(vec![OpenLogsFolder]);
        assert_eq!(commands, [OpenLogsFolder]);
        assert!(!refresh);
    }

    #[test]
    fn a_finished_child_is_waited_for() {
        spawn_reaped(Command::new("true")).unwrap();
        thread::sleep(Duration::from_millis(500));
        let me = std::process::id();
        let zombies = std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(|e| std::fs::read_to_string(e.ok()?.path().join("stat")).ok())
            .filter(|stat| {
                let mut rest = stat.rsplit(") ").next().unwrap().split(' ');
                rest.next() == Some("Z") && rest.next() == Some(me.to_string().as_str())
            })
            .count();
        assert_eq!(zombies, 0);
    }

    #[test]
    fn a_missing_program_is_still_reported() {
        let err = spawn_reaped(Command::new("/nonexistent/program")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }
}
