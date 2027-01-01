use std::env;
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use dbus::arg::OwnedFd;
use dbus::blocking::Connection;
use dbus::channel::MatchingReceiver;
use dbus_crossroads::Crossroads;
use mprisence::autostart::{quote_desktop_exec, MANAGED_MARKER};
use mprisence_desktop::uninstall::{self, Outcome};

fn quote_systemd_path(path: &Path) -> String {
    let escaped = path
        .to_str()
        .unwrap()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    format!("\"{escaped}\"")
}

const PRIVATE_FLAG: &str = "MPRISENCE_UNINSTALL_TEST_PRIVATE";
const ROOT_VAR: &str = "MPRISENCE_UNINSTALL_TEST_ROOT";
const REAL_BUS_VAR: &str = "MPRISENCE_UNINSTALL_TEST_REAL_BUS";
const SCENARIO_VAR: &str = "MPRISENCE_UNINSTALL_TEST_SCENARIO";
const BUS_NAME_DAEMON: &str = "io.github.lazykern.mprisence";
const BUS_NAME_TRAY: &str = "io.github.lazykern.mprisence.Tray";
const TRAY_OBJ_PATH: &str = "/io/github/lazykern/mprisence/Tray";
const TRAY_IFACE: &str = "io.github.lazykern.mprisence.Tray1";
const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_IFACE: &str = "org.freedesktop.portal.Trash";
const HOST_MANIFEST_FILENAME: &str = "mprisence.web.bridge.json";

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "mprisence-uninstall-it-{label}-{}-{id}",
            std::process::id()
        ));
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

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    config: PathBuf,
    data: PathBuf,
    state: PathBuf,
    cache: PathBuf,
    runtime: PathBuf,
    config_dirs: PathBuf,
    bins: PathBuf,
    appimage: PathBuf,
    systemctl_log: PathBuf,
    systemctl_state: PathBuf,
    systemctl_fail_disable: PathBuf,
    gio_log: PathBuf,
    gio_fail: PathBuf,
}

impl Fixture {
    fn new(root: &Path) -> Self {
        let home = root.join("home");
        let config = root.join("config");
        let data = root.join("data");
        let state = root.join("state");
        let cache = root.join("cache");
        let runtime = root.join("runtime");
        let config_dirs = root.join("config-dirs");
        let bins = root.join("bins");
        for dir in [
            &home,
            &config,
            &data,
            &state,
            &cache,
            &runtime,
            &config_dirs,
            &bins,
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let appimage = home.join("Applications/mprisence");
        fs::create_dir_all(appimage.parent().unwrap()).unwrap();
        fs::copy("/bin/sleep", &appimage).unwrap();
        let mut perms = fs::metadata(&appimage).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&appimage, perms).unwrap();

        let systemctl_log = root.join("systemctl.log");
        let systemctl_state = root.join("systemctl-state");
        let systemctl_fail_disable = root.join("systemctl-fail-disable");
        let gio_log = root.join("gio.log");
        let gio_fail = root.join("gio-fail");

        write_exec(
            &bins.join("systemctl"),
            &format!(
                r#"#!/bin/sh
echo "$*" >> "{log}"
state_file="{state}"
fail_disable="{fail_disable}"
if [ "${{1:-}}" = "--user" ]; then
    shift
fi
cmd="${{1:-}}"
case "$cmd" in
    show-environment)
        exit 0
        ;;
    show)
        prop="${{4:-}}"
        if [ -f "$state_file" ]; then
            val=$(grep "^${{prop}}=" "$state_file" | cut -d= -f2-)
            echo "$val"
        elif [ "$prop" = "LoadState" ]; then
            echo "not-found"
        fi
        exit 0
        ;;
    is-enabled)
        if [ -f "$state_file" ]; then
            val=$(grep "^UnitFileState=" "$state_file" | cut -d= -f2-)
            echo "${{val:-disabled}}"
            [ "$val" = "enabled" ] && exit 0
        else
            echo "not-found"
        fi
        exit 1
        ;;
    is-active)
        if [ -f "$state_file" ]; then
            val=$(grep "^ActiveState=" "$state_file" | cut -d= -f2-)
            echo "${{val:-inactive}}"
            [ "$val" = "active" ] && exit 0
        else
            echo "inactive"
        fi
        exit 3
        ;;
    disable)
        if [ -f "$fail_disable" ]; then
            echo "simulated disable failure" >&2
            exit 1
        fi
        if [ -f "$state_file" ]; then
            sed -i 's/^UnitFileState=.*/UnitFileState=disabled/' "$state_file"
        fi
        exit 0
        ;;
    stop)
        if [ -f "$state_file" ]; then
            sed -i 's/^ActiveState=.*/ActiveState=inactive/' "$state_file"
        fi
        exit 0
        ;;
    daemon-reload)
        exit 0
        ;;
esac
exit 0
"#,
                log = systemctl_log.display(),
                state = systemctl_state.display(),
                fail_disable = systemctl_fail_disable.display(),
            ),
        );

        write_exec(
            &bins.join("gio"),
            &format!(
                r#"#!/bin/sh
echo "$*" >> "{log}"
if [ -f "{fail}" ]; then
    echo "simulated gio failure" >&2
    exit 1
fi
exit 0
"#,
                log = gio_log.display(),
                fail = gio_fail.display(),
            ),
        );

        write_exec(&bins.join("update-desktop-database"), "#!/bin/sh\nexit 0\n");

        Self {
            root: root.to_path_buf(),
            home,
            config,
            data,
            state,
            cache,
            runtime,
            config_dirs,
            bins,
            appimage,
            systemctl_log,
            systemctl_state,
            systemctl_fail_disable,
            gio_log,
            gio_fail,
        }
    }

    fn unit_path(&self) -> PathBuf {
        self.config.join("systemd/user/mprisence.service")
    }

    fn autostart_path(&self) -> PathBuf {
        self.config.join("autostart/mprisence.desktop")
    }

    fn tray_path(&self) -> PathBuf {
        self.config
            .join("autostart/io.github.lazykern.mprisence.Tray.desktop")
    }

    fn menu_desktop_path(&self) -> PathBuf {
        self.data
            .join("applications/io.github.lazykern.mprisence.desktop")
    }

    fn menu_png_path(&self) -> PathBuf {
        self.data
            .join("icons/hicolor/256x256/apps/io.github.lazykern.mprisence.png")
    }

    fn menu_svg_path(&self) -> PathBuf {
        self.data
            .join("icons/hicolor/scalable/apps/io.github.lazykern.mprisence.svg")
    }

    fn wrapper_path(&self) -> PathBuf {
        self.data.join("mprisence/mprisence-web-host")
    }

    fn firefox_manifest_path(&self) -> PathBuf {
        self.home
            .join(".mozilla/native-messaging-hosts")
            .join(HOST_MANIFEST_FILENAME)
    }

    fn write_systemd_state(&self, path: &Path, active: &str, enabled: &str) {
        fs::write(
            &self.systemctl_state,
            format!(
                "LoadState=loaded\nFragmentPath={}\nActiveState={active}\nUnitFileState={enabled}\n",
                path.display()
            ),
        )
        .unwrap();
    }

    fn write_daemon_unit(&self, target: &Path, args: &str, managed: bool) {
        let marker = if managed {
            format!("# {MANAGED_MARKER}\n")
        } else {
            String::new()
        };
        let quoted = quote_systemd_path(target);
        let exec = if args.is_empty() {
            quoted
        } else {
            format!("{quoted} {args}")
        };
        let unit = format!(
            "{marker}[Unit]\nDescription=mprisence\n[Service]\nExecStart={exec}\n[Install]\nWantedBy=default.target\n"
        );
        write_parented(&self.unit_path(), &unit);
    }

    fn write_autostart(&self, target: &Path, args: &str, managed: bool) {
        let marker = if managed {
            format!("# {MANAGED_MARKER}\n")
        } else {
            String::new()
        };
        let quoted = quote_desktop_exec(target).unwrap();
        let exec = if args.is_empty() {
            quoted
        } else {
            format!("{quoted} {args}")
        };
        let entry = format!(
            "{marker}[Desktop Entry]\nType=Application\nName=mprisence\nExec={exec}\nTerminal=false\nHidden=false\n"
        );
        write_parented(&self.autostart_path(), &entry);
    }

    fn write_tray(&self, target: &Path, managed: bool) {
        let marker = if managed {
            format!("# {MANAGED_MARKER}\n")
        } else {
            String::new()
        };
        let quoted = quote_desktop_exec(target).unwrap();
        let entry = format!(
            "{marker}[Desktop Entry]\nType=Application\nName=mprisence tray icon\nExec={quoted} --tray\nTerminal=false\nNoDisplay=true\n"
        );
        write_parented(&self.tray_path(), &entry);
    }

    fn write_menu(&self, target: &Path, managed: bool) {
        let marker = if managed {
            format!("# {MANAGED_MARKER}\n")
        } else {
            String::new()
        };
        let quoted = quote_desktop_exec(target).unwrap();
        let entry = format!(
            "{marker}[Desktop Entry]\nType=Application\nName=mprisence\nExec={quoted}\nTryExec={}\n",
            target.display()
        );
        write_parented(&self.menu_desktop_path(), &entry);
        write_parented(&self.menu_png_path(), "png");
        write_parented(&self.menu_svg_path(), "svg");
    }

    fn write_browser_bridge(&self, wrapper_target: &Path) {
        let escaped = format!(
            "'{}'",
            wrapper_target.to_string_lossy().replace('\'', "'\\''")
        );
        let wrapper = format!("#!/bin/sh\nexec {escaped} mprisence \"$@\"\n");
        write_parented(&self.wrapper_path(), &wrapper);
        let mut perms = fs::metadata(self.wrapper_path()).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(self.wrapper_path(), perms).unwrap();
        let manifest = serde_json::json!({
            "name": "mprisence.web.bridge",
            "path": self.wrapper_path().to_string_lossy(),
            "type": "stdio",
        });
        write_parented(
            &self.firefox_manifest_path(),
            &serde_json::to_string_pretty(&manifest).unwrap(),
        );
    }

    fn write_manifest_direct(&self, binary: &Path) {
        let manifest = serde_json::json!({
            "name": "mprisence.web.bridge",
            "path": binary.to_string_lossy(),
            "type": "stdio",
        });
        write_parented(
            &self.firefox_manifest_path(),
            &serde_json::to_string_pretty(&manifest).unwrap(),
        );
    }

    fn write_kept_user_files(&self) {
        write_parented(&self.config.join("mprisence/config.toml"), "kept = true\n");
        write_parented(&self.cache.join("mprisence/cover_art/keep"), "cover");
        write_parented(&self.state.join("mprisence/service.log"), "log line\n");
    }

    fn assert_kept_user_files(&self) {
        assert!(self.config.join("mprisence/config.toml").exists());
        assert!(self.cache.join("mprisence/cover_art/keep").exists());
        assert!(self.state.join("mprisence/service.log").exists());
    }

    fn systemctl_log_text(&self) -> String {
        fs::read_to_string(&self.systemctl_log).unwrap_or_default()
    }

    fn gio_log_text(&self) -> String {
        fs::read_to_string(&self.gio_log).unwrap_or_default()
    }
}

fn write_parented(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn write_exec(path: &Path, content: &str) {
    write_parented(path, content);
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

fn spawn_mock_portal(
    reply: u32,
) -> (
    Arc<Mutex<Vec<PathBuf>>>,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let seen_bg = Arc::clone(&seen);
    let stop_bg = Arc::clone(&stop);
    let addr = env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
    let handle = thread::spawn(move || {
        let mut channel = dbus::channel::Channel::open_private(&addr).unwrap();
        channel.register().unwrap();
        let conn: Connection = channel.into();
        conn.request_name(PORTAL_DEST, false, true, false).unwrap();
        let mut cr = Crossroads::new();
        let iface = cr.register(PORTAL_IFACE, move |builder| {
            let seen_cb = Arc::clone(&seen_bg);
            builder.method(
                "TrashFile",
                ("fd",),
                ("result",),
                move |_, _, (fd,): (OwnedFd,)| {
                    let link = PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()));
                    if let Ok(target) = fs::read_link(&link) {
                        seen_cb.lock().unwrap().push(target);
                    }
                    Ok((reply,))
                },
            );
        });
        cr.insert(PORTAL_PATH, &[iface], ());
        conn.start_receive(
            dbus::message::MatchRule::new_method_call(),
            Box::new(move |msg, conn| {
                let _ = cr.handle_message(msg, conn);
                true
            }),
        );
        ready_tx.send(()).unwrap();
        while !stop_bg.load(Ordering::Relaxed) {
            let _ = conn.process(Duration::from_millis(50));
        }
    });
    ready_rx.recv().unwrap();
    (seen, stop, handle)
}

fn run_in_private_bus(scenario: &str) {
    if Command::new("dbus-run-session")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        panic!("dbus-run-session is required for isolated uninstall integration tests");
    }
    let root = TempRoot::new(scenario);
    let fixture = Fixture::new(root.path());
    let exe = env::current_exe().unwrap();
    let appdir = exe.parent().unwrap();
    let real_bus = env::var_os("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();

    let bus_conf = fixture.root.join("bus.conf");
    fs::write(
        &bus_conf,
        format!(
            "<busconfig><type>session</type><listen>unix:path={}/bus</listen>\
             <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
             <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
            fixture.runtime.display()
        ),
    )
    .unwrap();

    let mut command = Command::new("dbus-run-session");
    command
        .arg(format!("--config-file={}", bus_conf.display()))
        .arg("--")
        .arg(&exe)
        .args(["--exact", "private_bus_runner", "--ignored", "--nocapture"])
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env(PRIVATE_FLAG, "1")
        .env(ROOT_VAR, &fixture.root)
        .env(REAL_BUS_VAR, real_bus)
        .env(SCENARIO_VAR, scenario)
        .env("HOME", &fixture.home)
        .env("XDG_CONFIG_HOME", &fixture.config)
        .env("XDG_DATA_HOME", &fixture.data)
        .env("XDG_STATE_HOME", &fixture.state)
        .env("XDG_CACHE_HOME", &fixture.cache)
        .env("XDG_RUNTIME_DIR", &fixture.runtime)
        .env("XDG_CONFIG_DIRS", &fixture.config_dirs)
        .env("USER", "tester")
        .env("PATH", format!("{}:/usr/bin:/bin", fixture.bins.display()))
        .env("APPIMAGE", &fixture.appimage)
        .env("APPDIR", appdir);

    let output = command.output().unwrap();
    if !output.status.success() {
        panic!(
            "scenario {scenario} failed ({}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

fn assert_private_env(root: &Path) {
    assert_eq!(env::var(PRIVATE_FLAG).ok().as_deref(), Some("1"));
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    assert!(home.starts_with(root), "HOME must be inside temp root");
    let bus = env::var("DBUS_SESSION_BUS_ADDRESS").expect("private bus must be set");
    let real_bus = env::var(REAL_BUS_VAR).unwrap_or_default();
    if !real_bus.is_empty() {
        assert_ne!(bus, real_bus, "must never use the real session bus");
    }
}

fn spawn_helper_child(
    exe: &Path,
    root: &Path,
    test_name: &str,
    ready_marker: &str,
    appimage: Option<&Path>,
) -> ChildGuard {
    let mut command = Command::new(exe);
    command
        .args(["--exact", test_name, "--ignored", "--nocapture"])
        .env(PRIVATE_FLAG, "1")
        .env(ROOT_VAR, root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    match appimage {
        Some(path) => command.env("APPIMAGE", path),
        None => command.env_remove("APPIMAGE"),
    };
    let mut child = command.spawn().unwrap();
    use std::io::BufRead;
    let stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let ready = stdout
        .lines()
        .map_while(Result::ok)
        .any(|line| line.trim() == ready_marker);
    assert!(ready, "{test_name} exited before becoming ready");
    ChildGuard(child)
}

fn spawn_fake_daemon_child(exe: &Path, root: &Path, appimage: Option<&Path>) -> ChildGuard {
    spawn_helper_child(
        exe,
        root,
        "fake_daemon_helper",
        "MPRISENCE_DAEMON_READY",
        appimage,
    )
}

fn spawn_fake_tray_child(exe: &Path, root: &Path, appimage: Option<&Path>) -> ChildGuard {
    spawn_helper_child(
        exe,
        root,
        "fake_tray_helper",
        "MPRISENCE_TRAY_READY",
        appimage,
    )
}

#[test]
#[ignore]
fn fake_daemon_helper() {
    let root = PathBuf::from(env::var_os(ROOT_VAR).unwrap());
    assert_private_env(&root);
    let conn = Connection::new_session().unwrap();
    conn.request_name(BUS_NAME_DAEMON, false, true, false)
        .unwrap();
    println!("MPRISENCE_DAEMON_READY");
    use std::io::Write;
    let _ = std::io::stdout().flush();
    loop {
        let _ = conn.process(Duration::from_secs(1));
    }
}

#[test]
#[ignore]
fn fake_tray_helper() {
    let root = PathBuf::from(env::var_os(ROOT_VAR).unwrap());
    assert_private_env(&root);
    let conn = Connection::new_session().unwrap();
    conn.request_name(BUS_NAME_TRAY, false, true, false)
        .unwrap();
    let quit = Arc::new(AtomicBool::new(false));
    let mut cr = Crossroads::new();
    let iface = cr.register(TRAY_IFACE, {
        let quit = Arc::clone(&quit);
        move |builder| {
            let quit = Arc::clone(&quit);
            builder.method("Quit", (), (), move |_, _, ()| {
                quit.store(true, Ordering::Relaxed);
                Ok(())
            });
        }
    });
    cr.insert(TRAY_OBJ_PATH, &[iface], ());
    conn.start_receive(
        dbus::message::MatchRule::new_method_call(),
        Box::new(move |msg, conn| {
            let _ = cr.handle_message(msg, conn);
            true
        }),
    );
    println!("MPRISENCE_TRAY_READY");
    use std::io::Write;
    let _ = std::io::stdout().flush();
    while !quit.load(Ordering::Relaxed) {
        let _ = conn.process(Duration::from_millis(50));
    }
}

#[test]
#[ignore]
fn private_bus_runner() {
    let root = PathBuf::from(env::var_os(ROOT_VAR).unwrap());
    assert_private_env(&root);
    let scenario = env::var(SCENARIO_VAR).unwrap();
    let fixture = Fixture::new(&root);
    let conn = Connection::new_session().unwrap();
    let exe = env::current_exe().unwrap();

    match scenario.as_str() {
        "everything_ours_running" => {
            fixture.write_daemon_unit(&fixture.appimage, "mprisenced", true);
            fixture.write_systemd_state(&fixture.unit_path(), "active", "enabled");
            fixture.write_autostart(&fixture.appimage, "mprisenced", true);
            fixture.write_tray(&fixture.appimage, true);
            fixture.write_menu(&fixture.appimage, true);
            fixture.write_browser_bridge(&fixture.appimage);
            fixture.write_kept_user_files();
            let mut ours_daemon = spawn_fake_daemon_child(&exe, &root, Some(&fixture.appimage));
            let mut ours_tray = spawn_fake_tray_child(&exe, &root, Some(&fixture.appimage));

            // Run the AppImage binary itself so O_RDWR hits ETXTBSY.
            let _running = ChildGuard(
                Command::new(&fixture.appimage)
                    .arg("30")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            let direct = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&fixture.appimage)
                .unwrap_err();
            assert_eq!(direct.raw_os_error(), Some(libc::ETXTBSY));

            let (seen, stop, handle) = spawn_mock_portal(1);
            let outcome = uninstall::run(Some(&conn));
            stop.store(true, Ordering::Relaxed);
            handle.join().unwrap();

            assert_eq!(outcome, Outcome::Closed);
            assert!(!fixture.unit_path().exists());
            assert!(!fixture.autostart_path().exists());
            assert!(!fixture.tray_path().exists());
            assert!(!fixture.menu_desktop_path().exists());
            assert!(!fixture.menu_png_path().exists());
            assert!(!fixture.menu_svg_path().exists());
            assert!(!fixture.wrapper_path().exists());
            assert!(!fixture.firefox_manifest_path().exists());
            fixture.assert_kept_user_files();
            assert_eq!(
                seen.lock().unwrap().as_slice(),
                std::slice::from_ref(&fixture.appimage)
            );
            assert!(fixture.gio_log_text().is_empty());
            let sc = fixture.systemctl_log_text();
            assert!(sc.contains("disable mprisence.service"), "{sc}");
            assert!(sc.contains("stop mprisence.service"), "{sc}");
            assert!(sc.contains("daemon-reload"), "{sc}");
            assert!(
                ours_daemon.0.try_wait().unwrap().is_some(),
                "daemon running from this AppImage must be stopped"
            );
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while ours_tray.0.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(20));
            }
            assert!(
                ours_tray.0.try_wait().unwrap().is_some(),
                "tray running from this AppImage must be told to quit"
            );
        }
        "deb_beside_appimage" => {
            let deb_daemon = Path::new("/usr/bin/mprisenced");
            let deb_desktop = Path::new("/usr/bin/mprisence-desktop");
            let deb_cli = Path::new("/usr/bin/mprisence");
            fixture.write_daemon_unit(deb_daemon, "", false);
            fixture.write_systemd_state(&fixture.unit_path(), "active", "enabled");
            fixture.write_autostart(deb_daemon, "", false);
            fixture.write_tray(deb_desktop, true);
            fixture.write_menu(deb_desktop, false);
            fixture.write_manifest_direct(deb_cli);
            let mut foreign_daemon = spawn_fake_daemon_child(&exe, &root, None);
            let mut foreign_tray = spawn_fake_tray_child(&exe, &root, None);

            let (seen, stop, handle) = spawn_mock_portal(1);
            let outcome = uninstall::run(Some(&conn));
            stop.store(true, Ordering::Relaxed);
            handle.join().unwrap();

            assert_eq!(outcome, Outcome::Closed);
            assert!(fixture.unit_path().exists());
            assert!(fixture.autostart_path().exists());
            assert!(fixture.tray_path().exists());
            assert!(fixture.menu_desktop_path().exists());
            assert!(fixture.firefox_manifest_path().exists());
            let sc = fixture.systemctl_log_text();
            assert!(!sc.contains("disable "), "{sc}");
            assert!(!sc.contains("stop "), "{sc}");
            assert!(foreign_daemon.0.try_wait().unwrap().is_none());
            assert!(
                foreign_tray.0.try_wait().unwrap().is_none(),
                "foreign tray must keep running"
            );
            assert_eq!(
                seen.lock().unwrap().as_slice(),
                std::slice::from_ref(&fixture.appimage)
            );
        }
        "cargo_beside_appimage" => {
            let cargo_bin = fixture.home.join(".cargo/bin");
            fs::create_dir_all(&cargo_bin).unwrap();
            let cargo_daemon = cargo_bin.join("mprisenced");
            let cargo_desktop = cargo_bin.join("mprisence-desktop");
            let cargo_cli = cargo_bin.join("mprisence");
            for bin in [&cargo_daemon, &cargo_desktop, &cargo_cli] {
                fs::write(bin, b"bin").unwrap();
            }
            fixture.write_daemon_unit(&cargo_daemon, "", true);
            fixture.write_systemd_state(&fixture.unit_path(), "active", "enabled");
            fixture.write_autostart(&cargo_daemon, "", true);
            fixture.write_tray(&cargo_desktop, true);
            fixture.write_manifest_direct(&cargo_cli);

            let (seen, stop, handle) = spawn_mock_portal(1);
            let outcome = uninstall::run(Some(&conn));
            stop.store(true, Ordering::Relaxed);
            handle.join().unwrap();

            assert_eq!(outcome, Outcome::Closed);
            assert!(fixture.unit_path().exists());
            assert!(fixture.autostart_path().exists());
            assert!(fixture.tray_path().exists());
            assert!(fixture.firefox_manifest_path().exists());
            let sc = fixture.systemctl_log_text();
            assert!(!sc.contains("disable "), "{sc}");
            assert!(!sc.contains("stop "), "{sc}");
            assert_eq!(
                seen.lock().unwrap().as_slice(),
                std::slice::from_ref(&fixture.appimage)
            );
        }
        "second_appimage_beside_current" => {
            let other = fixture.home.join("Applications/other.AppImage");
            fs::write(&other, b"other").unwrap();
            fixture.write_daemon_unit(&other, "mprisenced", true);
            fixture.write_systemd_state(&fixture.unit_path(), "active", "enabled");
            fixture.write_autostart(&other, "mprisenced", true);
            fixture.write_tray(&other, true);
            fixture.write_menu(&other, true);
            fixture.write_browser_bridge(&other);

            let (seen, stop, handle) = spawn_mock_portal(1);
            let outcome = uninstall::run(Some(&conn));
            stop.store(true, Ordering::Relaxed);
            handle.join().unwrap();

            assert_eq!(outcome, Outcome::Closed);
            assert!(fixture.unit_path().exists());
            assert!(fixture.autostart_path().exists());
            assert!(fixture.tray_path().exists());
            assert!(fixture.menu_desktop_path().exists());
            assert!(fixture.wrapper_path().exists());
            assert!(fixture.firefox_manifest_path().exists());
            let sc = fixture.systemctl_log_text();
            assert!(!sc.contains("disable "), "{sc}");
            assert!(!sc.contains("stop "), "{sc}");
            assert_eq!(
                seen.lock().unwrap().as_slice(),
                std::slice::from_ref(&fixture.appimage)
            );
        }
        "portal_refuses_gio_works" => {
            let (seen, stop, handle) = spawn_mock_portal(0);
            let outcome = uninstall::run(Some(&conn));
            stop.store(true, Ordering::Relaxed);
            handle.join().unwrap();

            assert_eq!(outcome, Outcome::Closed);
            assert_eq!(
                seen.lock().unwrap().as_slice(),
                std::slice::from_ref(&fixture.appimage)
            );
            let gio = fixture.gio_log_text();
            assert!(
                gio.contains(&format!("trash {}", fixture.appimage.display())),
                "{gio}"
            );
        }
        "both_fail" => {
            fs::write(&fixture.gio_fail, b"1").unwrap();
            let (_seen, stop, handle) = spawn_mock_portal(0);
            let outcome = uninstall::run(Some(&conn));
            stop.store(true, Ordering::Relaxed);
            handle.join().unwrap();

            match outcome {
                Outcome::TrashFailed { reason, path } => {
                    assert_eq!(path, fixture.appimage);
                    assert!(reason.contains("returned 0"), "{reason}");
                    assert!(reason.contains("simulated gio failure"), "{reason}");
                }
                other => panic!("expected TrashFailed, got {other:?}"),
            }
            assert!(fixture.appimage.exists());

            let missing_outcome = uninstall::run(Some(&conn));
            match missing_outcome {
                Outcome::TrashFailed { reason, path } => {
                    assert_eq!(path, fixture.appimage);
                    assert!(reason.contains("trash portal failed"), "{reason}");
                    assert!(reason.contains("simulated gio failure"), "{reason}");
                }
                other => panic!("expected TrashFailed without portal, got {other:?}"),
            }
            assert!(fixture.appimage.exists());
        }
        "second_try_after_failure" => {
            fixture.write_daemon_unit(&fixture.appimage, "mprisenced", true);
            fixture.write_systemd_state(&fixture.unit_path(), "active", "enabled");
            fixture.write_autostart(&fixture.appimage, "mprisenced", true);
            fixture.write_menu(&fixture.appimage, true);
            fixture.write_browser_bridge(&fixture.appimage);
            fs::write(&fixture.systemctl_fail_disable, b"1").unwrap();

            let (seen, stop, handle) = spawn_mock_portal(1);
            let first = uninstall::run(Some(&conn));
            match first {
                Outcome::Failed { reasons, .. } => {
                    assert!(
                        reasons
                            .iter()
                            .any(|r| r.contains("simulated disable failure")),
                        "{reasons:?}"
                    );
                }
                other => panic!("expected Failed on first try, got {other:?}"),
            }
            assert!(fixture.appimage.exists());
            assert!(
                fixture.unit_path().exists(),
                "unit file must stay when disable fails so retry can disable it"
            );
            assert!(!fixture.menu_desktop_path().exists());
            assert!(!fixture.firefox_manifest_path().exists());
            assert!(seen.lock().unwrap().is_empty());

            fs::remove_file(&fixture.systemctl_fail_disable).unwrap();
            let second = uninstall::run(Some(&conn));
            stop.store(true, Ordering::Relaxed);
            handle.join().unwrap();

            assert_eq!(second, Outcome::Closed);
            assert!(!fixture.unit_path().exists());
            assert!(!fixture.autostart_path().exists());
            assert_eq!(
                seen.lock().unwrap().as_slice(),
                std::slice::from_ref(&fixture.appimage)
            );
        }
        other => panic!("unknown scenario {other}"),
    }
}

#[test]
fn everything_ours_with_running_appimage_uses_portal() {
    run_in_private_bus("everything_ours_running");
}

#[test]
fn deb_install_beside_appimage_is_untouched() {
    run_in_private_bus("deb_beside_appimage");
}

#[test]
fn cargo_install_beside_appimage_is_untouched() {
    run_in_private_bus("cargo_beside_appimage");
}

#[test]
fn second_appimage_beside_current_is_untouched() {
    run_in_private_bus("second_appimage_beside_current");
}

#[test]
fn portal_refuses_and_gio_works() {
    run_in_private_bus("portal_refuses_gio_works");
}

#[test]
fn portal_and_gio_both_fail() {
    run_in_private_bus("both_fail");
}

#[test]
fn second_try_after_failure_succeeds() {
    run_in_private_bus("second_try_after_failure");
}
