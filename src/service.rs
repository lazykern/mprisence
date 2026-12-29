use std::{
    env,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use dbus::blocking::{stdintf::org_freedesktop_dbus::RequestNameReply, Connection};
use log::warn;

use crate::autostart;

pub const BUS_NAME: &str = "io.github.lazykern.mprisence";
const START_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_STEP: Duration = Duration::from_millis(50);

pub fn claim_bus_name() -> Option<Connection> {
    let conn = match Connection::new_session() {
        Ok(conn) => conn,
        Err(err) => {
            warn!("Failed to connect to session bus to claim {BUS_NAME}: {err}");
            return None;
        }
    };
    match conn.request_name(BUS_NAME, false, false, true) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Some(conn),
        Ok(_) => {
            warn!("D-Bus name {BUS_NAME} is already taken by another instance");
            None
        }
        Err(err) => {
            warn!("Failed to claim D-Bus name {BUS_NAME}: {err}");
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
        let exe =
            env::current_exe().map_err(|e| format!("Could not find mprisence binary: {e}"))?;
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
        if is_running_after_start(st.systemd.available && st.systemd.installed) {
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

fn is_running_after_start(systemd_managed: bool) -> bool {
    if systemd_managed {
        autostart::systemd_active() == Some(true) || daemon_pid().is_some()
    } else {
        daemon_pid().is_some()
    }
}
