use std::env;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const OLDER_ERROR: &str =
    "An older mprisence is installed. Update it to 1.12.0 or newer, then start it again.";
const TIMEOUT_ERROR: &str = "mprisence did not start in time";

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvDir {
    dir: PathBuf,
    pid_file: PathBuf,
    _fifo_guard: fs::File,
    old_path: Option<std::ffi::OsString>,
    old_bus: Option<std::ffi::OsString>,
}

impl EnvDir {
    fn new(name: &str, spawn_old: bool) -> Self {
        let dir = env::temp_dir().join(format!("mprisence-start-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let fifo = dir.join("stdin.fifo");
        assert!(Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success());
        let fifo_guard = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap();

        let old_exe = dir.join("mprisence");
        fs::copy("/usr/bin/cat", &old_exe).unwrap();
        let pid_file = dir.join("old.pid");

        let start_action = if spawn_old {
            format!(
                "\"{}\" < \"{}\" >/dev/null 2>&1 &\n    echo $! > \"{}\"",
                old_exe.display(),
                fifo.display(),
                pid_file.display()
            )
        } else {
            ":".to_string()
        };

        let systemctl = dir.join("systemctl");
        fs::write(
            &systemctl,
            format!(
                "#!/bin/sh
case \"$2\" in
  show-environment) exit 0 ;;
  show)
    case \"$5\" in
      LoadState) echo loaded ;;
      FragmentPath) echo /usr/lib/systemd/user/mprisence.service ;;
    esac
    exit 0 ;;
  is-enabled) echo enabled; exit 0 ;;
  is-active) echo inactive; exit 0 ;;
  start)
    {start_action}
    exit 0 ;;
  *) exit 1 ;;
esac
"
            ),
        )
        .unwrap();
        fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755)).unwrap();

        let old_path = env::var_os("PATH");
        let old_bus = env::var_os("DBUS_SESSION_BUS_ADDRESS");
        let new_path = match &old_path {
            Some(p) => format!("{}:{}", dir.display(), p.to_string_lossy()),
            None => dir.display().to_string(),
        };
        env::set_var("PATH", new_path);
        env::set_var(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/no-bus", dir.display()),
        );

        Self {
            dir,
            pid_file,
            _fifo_guard: fifo_guard,
            old_path,
            old_bus,
        }
    }

    fn old_pid(&self) -> Option<i32> {
        fs::read_to_string(&self.pid_file).ok()?.trim().parse().ok()
    }
}

impl Drop for EnvDir {
    fn drop(&mut self) {
        if let Some(pid) = self.old_pid() {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && is_alive(pid) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        match &self.old_path {
            Some(p) => env::set_var("PATH", p),
            None => env::remove_var("PATH"),
        }
        match &self.old_bus {
            Some(b) => env::set_var("DBUS_SESSION_BUS_ADDRESS", b),
            None => env::remove_var("DBUS_SESSION_BUS_ADDRESS"),
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn is_alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn start_reports_older_service_and_leaves_it_running() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let env_dir = EnvDir::new("older", true);

    let err = mprisence::service::start().unwrap_err();
    assert_eq!(err, OLDER_ERROR);

    let pid = env_dir.old_pid().expect("fake older service pid recorded");
    assert!(is_alive(pid), "older service should stay running");
}

#[test]
fn start_keeps_timeout_message_when_no_older_service_runs() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _env_dir = EnvDir::new("timeout", false);

    let err = mprisence::service::start().unwrap_err();
    assert_eq!(err, TIMEOUT_ERROR);
}
