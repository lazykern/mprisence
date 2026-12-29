use std::{
    env, fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use dbus::{
    blocking::Connection,
    channel::{BusType, Channel},
    nonblock::{stdintf::org_freedesktop_dbus::RequestNameReply, NonblockReply, SyncConnection},
};
use log::warn;
use tokio::sync::Notify;

use crate::autostart;

pub const BUS_NAME: &str = "io.github.lazykern.mprisence";
const DAEMON_NAME: &str = "mprisenced";
const START_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_STEP: Duration = Duration::from_millis(50);

fn is_valid_daemon_candidate(candidate: &Path, real_current: &Path) -> bool {
    if !candidate.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let is_exec = fs::metadata(candidate)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
        if !is_exec {
            return false;
        }
    }
    fs::canonicalize(candidate).ok().as_deref() != Some(real_current)
}

pub fn find_daemon_exe() -> Result<PathBuf, String> {
    let current =
        env::current_exe().map_err(|e| format!("Could not resolve current program path: {e}"))?;
    let real_current = fs::canonicalize(&current).unwrap_or_else(|_| current.clone());
    if real_current.file_name().and_then(|n| n.to_str()) == Some(DAEMON_NAME) {
        return Ok(real_current);
    }
    if let Some(dir) = real_current.parent() {
        let candidate = dir.join(DAEMON_NAME);
        if is_valid_daemon_candidate(&candidate, &real_current) {
            return Ok(candidate);
        }
    }
    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path) {
            let candidate = dir.join(DAEMON_NAME);
            if is_valid_daemon_candidate(&candidate, &real_current) {
                return Ok(candidate);
            }
        }
    }
    Err("Could not find mprisenced next to mprisence or in PATH.".to_string())
}

pub fn exec_daemon() -> Result<(), String> {
    let daemon = find_daemon_exe()?;
    let err = Command::new(&daemon).exec();
    Err(format!("Could not start {}: {err}", daemon.display()))
}

pub async fn claim_bus_name() -> Option<Arc<SyncConnection>> {
    let mut channel = match Channel::get_private(BusType::Session) {
        Ok(ch) => ch,
        Err(err) => {
            warn!("Failed to connect to session bus to claim {BUS_NAME}: {err}");
            return None;
        }
    };
    channel.set_watch_enabled(true);
    let mut raw_conn = SyncConnection::from(channel);
    raw_conn.set_timeout_maker(Some(|timeout| {
        Box::pin(tokio::time::sleep_until(timeout.into()))
    }));
    let notify = Arc::new(Notify::new());
    let waker_notify = notify.clone();
    raw_conn.set_waker(Some(Box::new(move || {
        waker_notify.notify_one();
        Ok(())
    })));
    let conn = Arc::new(raw_conn);
    let drive_conn = conn.clone();
    let res_handle = tokio::spawn(async move {
        if let Err(err) = crate::dbus_io::drive_dbus(drive_conn, notify).await {
            warn!("Lost session bus connection: {err}");
        }
    });
    match conn.request_name(BUS_NAME, false, false, true).await {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Some(conn),
        Ok(_) => {
            warn!("D-Bus name {BUS_NAME} is already taken by another instance");
            res_handle.abort();
            None
        }
        Err(err) => {
            warn!("Failed to claim D-Bus name {BUS_NAME}: {err}");
            res_handle.abort();
            None
        }
    }
}

pub fn daemon_pid() -> Option<u32> {
    let conn = Connection::new_session().ok()?;
    let proxy = conn.with_proxy(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        Duration::from_secs(2),
    );
    let (pid,): (u32,) = proxy
        .method_call(
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            (BUS_NAME,),
        )
        .ok()?;
    Some(pid)
}

pub fn is_running() -> bool {
    daemon_pid().is_some() || autostart::status().systemd.active == Some(true)
}

pub fn start() -> Result<String, String> {
    let st = autostart::status();
    if st.systemd.active == Some(true) || daemon_pid().is_some() {
        return Ok("mprisence is already running".to_string());
    }

    let mut child = if st.systemd.available && st.systemd.installed {
        autostart::start_systemd().map_err(|e| e.to_string())?;
        None
    } else {
        let exe = find_daemon_exe()?;
        let child = Command::new(exe)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("Could not start mprisence: {e}"))?;
        Some(child)
    };

    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(ref mut proc) = child {
            if let Ok(Some(exit)) = proc.try_wait() {
                return Err(format!("mprisence exited immediately ({exit})"));
            }
        }
        if daemon_pid().is_some() {
            return Ok("mprisence is running".to_string());
        }
        thread::sleep(POLL_STEP);
    }

    Err("mprisence did not start in time".to_string())
}

pub fn stop() -> Result<String, String> {
    let st = autostart::status();
    let use_systemd = st.systemd.available && st.systemd.active == Some(true);
    let mut stopped_any = false;

    if use_systemd {
        autostart::stop_systemd().map_err(|e| e.to_string())?;
        stopped_any = true;
        // Wait briefly for systemd-managed daemon to drop the bus name before
        // checking for any separate hand-started instance.
        let grace = Instant::now() + Duration::from_millis(500);
        while Instant::now() < grace && autostart::systemd_active() == Some(true) {
            thread::sleep(POLL_STEP);
        }
    }

    if let Some(pid) = daemon_pid() {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        stopped_any = true;
    }

    if !stopped_any {
        return Ok("mprisence is not running".to_string());
    }

    let deadline = Instant::now() + STOP_TIMEOUT;
    while Instant::now() < deadline {
        let bus_gone = daemon_pid().is_none();
        let unit_gone = !use_systemd || autostart::systemd_active() != Some(true);
        if bus_gone && unit_gone {
            return Ok(if st.enabled() {
                "mprisence stopped (autostart is on, so it will start again at your next login; use `mprisence autostart disable` to turn it off)".to_string()
            } else {
                "mprisence stopped".to_string()
            });
        }
        thread::sleep(POLL_STEP);
    }

    Err("mprisence did not stop in time".to_string())
}
