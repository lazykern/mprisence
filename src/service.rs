use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    },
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
/// The service of 1.11.1 and earlier, which has no bus name.
const OLD_DAEMON_NAME: &str = "mprisence";
/// A new `mprisence` looks like the old service until it has become `mprisenced`.
const SETTLE_TIME: Duration = Duration::from_secs(2);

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

fn find_executable(name: &str) -> Result<PathBuf, String> {
    let current =
        env::current_exe().map_err(|e| format!("Could not resolve current program path: {e}"))?;
    find_executable_from(name, &current, env::var_os("PATH"))
}

fn find_executable_from(
    name: &str,
    current: &Path,
    path: Option<OsString>,
) -> Result<PathBuf, String> {
    let real_current = fs::canonicalize(current).unwrap_or_else(|_| current.to_path_buf());
    if real_current.file_name().and_then(|n| n.to_str()) == Some(name) {
        return Ok(real_current);
    }
    if let Some(dir) = real_current.parent() {
        let candidate = dir.join(name);
        if is_valid_daemon_candidate(&candidate, &real_current) {
            return Ok(candidate);
        }
    }
    if let Some(path) = path {
        for dir in env::split_paths(&path) {
            let candidate = dir.join(name);
            if is_valid_daemon_candidate(&candidate, &real_current) {
                return Ok(candidate);
            }
        }
    }
    Err(format!(
        "Could not find {name} next to the current program or in PATH."
    ))
}

pub fn find_daemon_exe() -> Result<PathBuf, String> {
    find_executable(DAEMON_NAME)
}

pub fn find_mprisence_exe() -> Result<PathBuf, String> {
    find_executable("mprisence")
}

pub(crate) fn daemon_command() -> Result<(PathBuf, &'static [&'static str]), String> {
    if let Some(appimage) = crate::appimage::path() {
        return Ok((appimage, &["mprisenced"]));
    }
    Ok((find_daemon_exe()?, &[]))
}

pub fn exec_daemon() -> Result<(), String> {
    let (daemon, args) = daemon_command()?;
    let err = Command::new(&daemon).args(args).exec();
    Err(format!("Could not start {}: {err}", daemon.display()))
}

/// Whether this process may be the service.
pub enum Claim {
    Owner(Arc<SyncConnection>),
    /// Another service has the name and is not on its way out.
    Taken,
    /// There is no bus to claim the name on.
    NoBus,
}

impl Claim {
    pub fn owner(self) -> Option<Arc<SyncConnection>> {
        match self {
            Self::Owner(conn) => Some(conn),
            Self::Taken | Self::NoBus => None,
        }
    }
}

pub async fn claim_bus_name() -> Claim {
    let mut channel = match Channel::get_private(BusType::Session) {
        Ok(ch) => ch,
        Err(err) => {
            warn!("Failed to connect to session bus to claim {BUS_NAME}: {err}");
            return Claim::NoBus;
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
    let deadline = Instant::now() + SETTLE_TIME;
    let claim = loop {
        match conn.request_name(BUS_NAME, false, false, true).await {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
                return Claim::Owner(conn)
            }
            Ok(_) if Instant::now() >= deadline => break Claim::Taken,
            Ok(_) => tokio::time::sleep(POLL_STEP).await,
            Err(err) => {
                warn!("Failed to claim D-Bus name {BUS_NAME}: {err}");
                break Claim::NoBus;
            }
        }
    };
    res_handle.abort();
    claim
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

/// What a process must share with this one to be our old service.
struct Ours {
    uid: u32,
    bus: OsString,
    pid_namespace: PathBuf,
}

impl Ours {
    fn current() -> Option<Self> {
        Some(Self {
            uid: fs::metadata("/proc/self").ok()?.uid(),
            bus: env::var_os("DBUS_SESSION_BUS_ADDRESS")?,
            pid_namespace: fs::read_link("/proc/self/ns/pid").ok()?,
        })
    }
}

fn is_appimage_exe(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 11];
    file.read_exact(&mut header).is_ok() && &header[8..11] == b"AI\x02"
}

/// `process` is a `/proc/PID` folder. Anything that cannot be read is not a match.
fn is_old_daemon(process: &Path, ours: &Ours) -> bool {
    let matches = || -> Option<bool> {
        let cmdline = fs::read(process.join("cmdline")).ok()?;
        // Only the service runs without arguments.
        let argv0 = cmdline.strip_suffix(b"\0").filter(|a| !a.contains(&0))?;
        let exe_link = process.join("exe");
        let exe = fs::read_link(&exe_link).ok()?;
        let exe = exe.as_os_str().as_bytes();
        let exe = Path::new(OsStr::from_bytes(
            exe.strip_suffix(b" (deleted)").unwrap_or(exe),
        ));
        let exe_name = exe.file_name()?;
        let named = exe_name == OLD_DAEMON_NAME
            || Path::new(OsStr::from_bytes(argv0)).file_name()? == OLD_DAEMON_NAME;
        if !named || exe_name == DAEMON_NAME || is_appimage_exe(&exe_link) {
            return Some(false);
        }
        let environ = fs::read(process.join("environ")).ok()?;
        let bus = environ
            .split(|b| *b == 0)
            .find_map(|entry| entry.strip_prefix(b"DBUS_SESSION_BUS_ADDRESS="))?;
        Some(
            bus == ours.bus.as_bytes()
                && fs::metadata(process).ok()?.uid() == ours.uid
                && fs::read_link(process.join("ns/pid")).ok()? == ours.pid_namespace,
        )
    };
    matches() == Some(true)
}

fn proc_dir(pid: u32) -> PathBuf {
    PathBuf::from(format!("/proc/{pid}"))
}

fn process_alive(pid: u32) -> bool {
    let dir = proc_dir(pid);
    if !dir.exists() {
        return false;
    }
    let Ok(stat) = fs::read_to_string(dir.join("stat")) else {
        return false;
    };
    let Some(rest) = stat.rfind(')').and_then(|end| stat.get(end + 2..)) else {
        return true;
    };
    !rest.starts_with('Z')
}

fn old_daemons() -> Vec<u32> {
    let (Some(ours), Ok(processes)) = (Ours::current(), fs::read_dir("/proc")) else {
        return Vec::new();
    };
    processes
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&pid| pid != std::process::id() && is_old_daemon(&proc_dir(pid), &ours))
        .collect()
}

fn age(pid: u32) -> Option<Duration> {
    let stat = fs::read_to_string(proc_dir(pid).join("stat")).ok()?;
    let started: f64 = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    let uptime = fs::read_to_string("/proc/uptime").ok()?;
    let uptime: f64 = uptime.split_whitespace().next()?.parse().ok()?;
    // SAFETY: sysconf reads a constant of the system.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
    Duration::try_from_secs_f64((uptime - started / ticks).max(0.0)).ok()
}

/// The old services that are still one after `SETTLE_TIME`.
fn settled_old_daemons() -> Vec<u32> {
    let found = old_daemons();
    let young = found
        .iter()
        .filter_map(|&pid| SETTLE_TIME.checked_sub(age(pid)?))
        .max();
    match young {
        Some(wait) => {
            thread::sleep(wait);
            old_daemons()
        }
        None => found,
    }
}

/// A handle that still means the same process after its number is reused.
fn pidfd_open(pid: u32) -> Option<OwnedFd> {
    // SAFETY: the call takes a number and flags and returns a new descriptor.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    // SAFETY: a descriptor that is not negative is open and owned by nobody else.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

fn has_exited(process: &OwnedFd) -> bool {
    let mut poll = libc::pollfd {
        fd: process.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid entry, and no waiting.
    unsafe { libc::poll(&mut poll, 1, 0) > 0 }
}

/// Returns whether there was an old service to stop.
pub(crate) fn stop_old_daemons() -> Result<bool, String> {
    let found = settled_old_daemons();
    let Some(ours) = Ours::current() else {
        return Ok(false);
    };
    let mut signalled = Vec::new();
    for pid in found {
        let cannot = || format!("Could not stop the older mprisence (process {pid}).");
        let Some(process) = pidfd_open(pid) else {
            if is_old_daemon(&proc_dir(pid), &ours) {
                return Err(cannot());
            }
            continue;
        };
        // Asked again with the handle held, so the signal reaches what was checked.
        if !is_old_daemon(&proc_dir(pid), &ours) {
            continue;
        }
        // SAFETY: an open pidfd, a signal number and no extra data.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                process.as_raw_fd(),
                libc::SIGTERM,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if sent != 0 && !has_exited(&process) {
            return Err(cannot());
        }
        signalled.push((pid, process));
    }
    let deadline = Instant::now() + STOP_TIMEOUT;
    while let Some((pid, _)) = signalled.iter().find(|(_, p)| !has_exited(p)) {
        if Instant::now() >= deadline {
            return Err(format!("The older mprisence (process {pid}) did not stop."));
        }
        thread::sleep(POLL_STEP);
    }
    Ok(!signalled.is_empty())
}

/// Two services would show two cards. A 1.11.1 does not know about the bus name, so it is
/// the new one that has to act.
pub(crate) async fn replace_old_daemons() {
    match tokio::task::spawn_blocking(stop_old_daemons).await {
        Ok(Ok(true)) => log::info!("Stopped an older mprisence that was still running"),
        Ok(Ok(false)) => {}
        Ok(Err(err)) => warn!("{err}"),
        Err(err) => warn!("Could not look for an older mprisence: {err}"),
    }
}

pub fn is_running() -> bool {
    daemon_pid().is_some() || runs_without_a_name()
}

/// For a caller that found no owner of the bus name.
pub fn runs_without_a_name() -> bool {
    autostart::systemd_active() == Some(true) || !old_daemons().is_empty()
}

fn start_timeout_error(older_running: bool) -> String {
    if older_running {
        "An older mprisence is installed. Update it to 1.12.0 or newer, then start it again."
            .to_string()
    } else {
        "mprisence did not start in time".to_string()
    }
}

pub fn start() -> Result<String, String> {
    let mut st = autostart::status();
    if daemon_pid().is_none() && !settled_old_daemons().is_empty() {
        stop()?;
        st = autostart::status();
    }
    if st.systemd.active == Some(true) || daemon_pid().is_some() {
        return Ok("mprisence is already running".to_string());
    }

    let mut child = if st.systemd.available && st.systemd.installed {
        autostart::start_systemd().map_err(|e| e.to_string())?;
        None
    } else {
        let (exe, args) = daemon_command()?;
        let child = Command::new(exe)
            .args(args)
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

    Err(start_timeout_error(!old_daemons().is_empty()))
}

pub fn stop() -> Result<String, String> {
    stop_inner(false)
}

pub fn stop_for_uninstall() -> Result<String, String> {
    stop_inner(true)
}

fn stop_inner(protect_foreign_unit: bool) -> Result<String, String> {
    let st = autostart::status();
    // Uninstall only stops what this AppImage runs: its own unit, or a
    // process whose runtime set APPIMAGE to this file. Anything unreadable
    // stays alone and is not an error.
    let unit_ours = !protect_foreign_unit || autostart::unit_points_at_our_appimage();
    let use_systemd = st.systemd.available && st.systemd.active == Some(true) && unit_ours;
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

    let mut killed = None;
    if let Some(pid) = daemon_pid() {
        let ours = !protect_foreign_unit
            || crate::appimage::path()
                .is_some_and(|appimage| crate::appimage::process_runs_from(pid, &appimage));
        if ours {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            killed = Some(pid);
            stopped_any = true;
        }
    }

    if stopped_any {
        let deadline = Instant::now() + STOP_TIMEOUT;
        while killed.is_some_and(|pid| process_alive(pid) || daemon_pid() == Some(pid))
            || (use_systemd && autostart::systemd_active() == Some(true))
        {
            if Instant::now() >= deadline {
                return Err("mprisence did not stop in time".to_string());
            }
            thread::sleep(POLL_STEP);
        }
    }

    // Old daemons are packaged installs, never this AppImage, so Uninstall
    // leaves them alone.
    if !protect_foreign_unit {
        // Last, so that a process of the unit is stopped by systemd and not restarted.
        stopped_any |= stop_old_daemons()?;
    }

    if !stopped_any {
        return Ok("mprisence is not running".to_string());
    }

    Ok(if st.enabled() {
        "mprisence stopped (autostart is on, so it will start again at your next login; use `mprisence autostart disable` to turn it off)".to_string()
    } else {
        "mprisence stopped".to_string()
    })
}

#[cfg(test)]
mod executable_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "mprisence-executable-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn executable(path: &Path) {
        fs::write(path, b"binary").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn mprisence_is_resolved_beside_the_desktop_program() {
        let dir = temp_dir();
        let current = dir.join("mprisence-desktop");
        let expected = dir.join("mprisence");
        executable(&current);
        executable(&expected);
        assert_eq!(
            find_executable_from("mprisence", &current, None).unwrap(),
            expected
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mprisence_can_be_the_current_program_or_come_from_path() {
        let dir = temp_dir();
        let current = dir.join("mprisence");
        executable(&current);
        assert_eq!(
            find_executable_from("mprisence", &current, None).unwrap(),
            current
        );

        let other = temp_dir();
        let desktop = other.join("mprisence-desktop");
        let on_path = dir.join("mprisence");
        executable(&desktop);
        assert_eq!(
            find_executable_from("mprisence", &desktop, Some(dir.as_os_str().to_os_string()))
                .unwrap(),
            on_path
        );
        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn a_missing_mprisence_is_an_error() {
        let dir = temp_dir();
        let current = dir.join("mprisence-desktop");
        executable(&current);
        assert!(find_executable_from("mprisence", &current, None).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod old_daemon_tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const BUS: &str = "unix:path=/run/user/1000/bus";

    struct Process(PathBuf);

    impl Drop for Process {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Process {
        fn new(exe: &str, cmdline: &str, bus: &str) -> Self {
            static MADE: AtomicUsize = AtomicUsize::new(0);
            let n = MADE.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!("mprisence-proc-{}-{n}", std::process::id()));
            fs::create_dir_all(dir.join("ns")).unwrap();
            symlink(exe, dir.join("exe")).unwrap();
            symlink("pid:[1]", dir.join("ns/pid")).unwrap();
            fs::write(dir.join("cmdline"), cmdline).unwrap();
            fs::write(
                dir.join("environ"),
                format!("HOME=/h\0DBUS_SESSION_BUS_ADDRESS={bus}\0"),
            )
            .unwrap();
            Self(dir)
        }

        fn matches(&self) -> bool {
            is_old_daemon(&self.0, &ours())
        }
    }

    fn ours() -> Ours {
        Ours {
            uid: fs::metadata("/proc/self").unwrap().uid(),
            bus: BUS.into(),
            pid_namespace: "pid:[1]".into(),
        }
    }

    fn old() -> Process {
        Process::new("/usr/bin/mprisence", "/usr/bin/mprisence\0", BUS)
    }

    #[test]
    fn the_old_service_is_known_by_its_file_or_its_first_argument() {
        for (exe, cmdline) in [
            ("/usr/bin/mprisence", "mprisence\0"),
            ("/usr/bin/mprisence (deleted)", "/usr/bin/mprisence\0"),
            ("/store/.mprisence-wrapped", "/usr/bin/mprisence\0"),
            ("/usr/bin/mprisence", "presence\0"),
        ] {
            assert!(
                Process::new(exe, cmdline, BUS).matches(),
                "{exe} {cmdline:?}"
            );
        }
    }

    #[test]
    fn other_programs_are_left_alone() {
        for (exe, cmdline) in [
            ("/usr/bin/mprisenced", "/usr/bin/mprisence\0"),
            ("/usr/bin/mprisenced", "/usr/bin/mprisenced\0"),
            ("/usr/bin/mprisence-desktop", "mprisence-desktop\0"),
            ("/usr/bin/bash", "bash\0"),
        ] {
            assert!(
                !Process::new(exe, cmdline, BUS).matches(),
                "{exe} {cmdline:?}"
            );
        }
    }

    #[test]
    fn a_command_or_the_browser_host_is_not_the_service() {
        for args in [
            "players\0list\0",
            "status\0",
            "web\0host\0",
            "chrome-extension://abc/\0",
            "/h/io.github.lazykern.mprisence.web.json\0mprisence@lazykern.github.io\0",
            "\0",
        ] {
            let cmdline = format!("/usr/bin/mprisence\0{args}");
            assert!(
                !Process::new("/usr/bin/mprisence", &cmdline, BUS).matches(),
                "{args:?}"
            );
        }
    }

    #[test]
    fn a_service_on_another_bus_is_not_ours() {
        for bus in [
            "unix:path=/tmp/other",
            "unix:path=/run/user/1000/bus,guid=1",
        ] {
            assert!(!Process::new("/usr/bin/mprisence", "mprisence\0", bus).matches());
        }
        let unset = old();
        fs::write(unset.0.join("environ"), "HOME=/h\0").unwrap();
        assert!(!unset.matches());
    }

    #[test]
    fn another_user_or_container_is_not_ours() {
        let process = old();
        let mut other = ours();
        other.uid += 1;
        assert!(!is_old_daemon(&process.0, &other));
        let mut other = ours();
        other.pid_namespace = "pid:[2]".into();
        assert!(!is_old_daemon(&process.0, &other));
    }

    #[test]
    fn an_appimage_named_mprisence_is_not_the_old_service() {
        let dir = env::temp_dir().join(format!("mprisence-appimage-old-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let appimage = dir.join("mprisence");
        fs::write(&appimage, b"\x7fELF\x02\x01\x01\x00AI\x02\x00\x00").unwrap();
        assert!(!Process::new(appimage.to_str().unwrap(), "mprisence\0", BUS).matches());

        let plain = dir.join("plain/mprisence");
        fs::create_dir_all(plain.parent().unwrap()).unwrap();
        fs::write(&plain, b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00").unwrap();
        assert!(Process::new(plain.to_str().unwrap(), "mprisence\0", BUS).matches());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn what_cannot_be_read_is_not_a_match() {
        assert!(old().matches());
        for part in ["cmdline", "exe", "environ", "ns/pid"] {
            let process = old();
            fs::remove_file(process.0.join(part)).unwrap();
            assert!(!process.matches(), "{part}");
        }
    }
}
