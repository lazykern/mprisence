use std::ffi::OsString;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use mprisence_desktop::ipc::{finish_spawns, BackendClient, BackendCommand, BackendEvent};

struct Environment(Vec<(&'static str, Option<OsString>)>);

impl Environment {
    fn set(&mut self, name: &'static str, value: &Path) {
        self.0.push((name, std::env::var_os(name)));
        std::env::set_var(name, value);
    }

    fn remove(&mut self, name: &'static str) {
        self.0.push((name, std::env::var_os(name)));
        std::env::remove_var(name);
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        for (name, value) in self.0.drain(..).rev() {
            if let Some(value) = value {
                std::env::set_var(name, value);
            } else {
                std::env::remove_var(name);
            }
        }
    }
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("mprisence-open-logs-folder-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wait_for_opened(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(content) = fs::read_to_string(path) {
            return content.trim_end_matches('\n').to_string();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for fake xdg-open output at {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_snapshot(rx: &mpsc::Receiver<BackendEvent>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(BackendEvent::Snapshot { .. }) => return,
            Ok(_) => continue,
            Err(err) => panic!("timed out waiting for initial snapshot: {err}"),
        }
    }
}

fn wait_for_error(rx: &mpsc::Receiver<BackendEvent>) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(BackendEvent::Error(message)) => return message,
            Ok(_) => continue,
            Err(err) => panic!("timed out waiting for backend error: {err}"),
        }
    }
}

#[cfg(unix)]
fn assert_mode_0700(path: &Path) {
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o700,
        "{} should have mode 0700",
        path.display()
    );
}

#[cfg(not(unix))]
fn assert_mode_0700(_path: &Path) {}

#[test]
fn open_logs_folder_creates_opens_and_reports_errors() {
    let root = TempRoot::new();
    let home = root.path().join("home");
    let config = root.path().join("config");
    let custom_state = root.path().join("custom-state");
    let bad_state = root.path().join("bad-state");
    let missing_opener_state = root.path().join("missing-opener-state");
    let bin = root.path().join("bin");
    let empty_bin = root.path().join("empty-bin");
    let open_log = root.path().join("opened.txt");

    for dir in [&home, &config, &bad_state, &bin, &empty_bin] {
        fs::create_dir_all(dir).unwrap();
    }
    let opener = bin.join("xdg-open");
    fs::write(
        &opener,
        "#!/bin/sh\nPATH=/usr/bin:/bin\nprintf '%s\\n' \"$1\" > \"$MPRISENCE_TEST_OPEN_LOG.tmp\"\nmv \"$MPRISENCE_TEST_OPEN_LOG.tmp\" \"$MPRISENCE_TEST_OPEN_LOG\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    fs::set_permissions(&opener, fs::Permissions::from_mode(0o755)).unwrap();

    let mut env = Environment(Vec::new());
    env.set("HOME", &home);
    env.set("XDG_CONFIG_HOME", &config);
    env.set("XDG_STATE_HOME", &custom_state);
    env.set("PATH", &bin);
    env.set("MPRISENCE_TEST_OPEN_LOG", &open_log);
    env.remove("DBUS_SESSION_BUS_ADDRESS");

    let (tx, rx) = mpsc::channel();
    let backend = BackendClient::spawn(tx, Arc::new(|| {}));
    wait_for_snapshot(&rx);

    // XDG_STATE_HOME set, folder missing.
    let expected_custom = custom_state.join("mprisence");
    assert!(!expected_custom.exists());
    backend.send(BackendCommand::OpenLogsFolder);
    assert_eq!(
        wait_for_opened(&open_log),
        expected_custom.to_string_lossy()
    );
    finish_spawns();
    assert!(expected_custom.is_dir());
    assert_mode_0700(&expected_custom);

    // XDG_STATE_HOME unset, falls back to HOME/.local/state/mprisence.
    fs::remove_file(&open_log).unwrap();
    std::env::remove_var("XDG_STATE_HOME");
    let expected_home = home.join(".local/state/mprisence");
    assert!(!expected_home.exists());
    backend.send(BackendCommand::OpenLogsFolder);
    assert_eq!(wait_for_opened(&open_log), expected_home.to_string_lossy());
    finish_spawns();
    assert!(expected_home.is_dir());
    assert_mode_0700(&expected_home);

    // Target path is a file, so creating the folder fails and xdg-open is not called.
    fs::remove_file(&open_log).unwrap();
    let blocked = bad_state.join("mprisence");
    fs::write(&blocked, b"file").unwrap();
    std::env::set_var("XDG_STATE_HOME", &bad_state);
    backend.send(BackendCommand::OpenLogsFolder);
    let create_error = wait_for_error(&rx);
    finish_spawns();
    assert!(
        create_error.contains("Could not create")
            && create_error.contains(&blocked.display().to_string()),
        "unexpected create error: {create_error}"
    );
    assert!(!open_log.exists());

    // Missing xdg-open creates the folder with 0700 and reports an open error.
    std::env::set_var("XDG_STATE_HOME", &missing_opener_state);
    std::env::set_var("PATH", &empty_bin);
    let expected_missing = missing_opener_state.join("mprisence");
    assert!(!expected_missing.exists());
    backend.send(BackendCommand::OpenLogsFolder);
    let open_error = wait_for_error(&rx);
    finish_spawns();
    assert!(expected_missing.is_dir());
    assert_mode_0700(&expected_missing);
    assert!(
        open_error.contains("Could not open")
            && open_error.contains(&expected_missing.display().to_string()),
        "unexpected open error: {open_error}"
    );

    drop(backend);
    finish_spawns();
}
