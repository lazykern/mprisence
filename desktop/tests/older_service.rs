//! An older mprisence started while the window and the tray say Off. It takes no
//! bus name, so nothing tells them. One test, because the paths come from the
//! environment.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use common::Bus;
use dbus::arg::Variant;
use dbus::blocking::Connection;
use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use mprisence_desktop::app::DesktopApp;
use mprisence_desktop::single_instance::{TRAY_BUS_NAME, TRAY_IFACE, TRAY_OBJ_PATH};
use mprisence_desktop::tray;

const OFF: &str = "Off. Nothing shows on Discord.";

/// A copy of `cat` that looks like the old service to the app.
struct OldService(Child);

impl OldService {
    fn start(dir: &Path) -> Self {
        let exe = dir.join("mprisence");
        std::fs::copy("/usr/bin/cat", &exe).unwrap();
        Self(Command::new(exe).stdin(Stdio::piped()).spawn().unwrap())
    }
}

impl Drop for OldService {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn frames(harness: &mut Harness<'static, DesktopApp>, time: Duration) {
    let end = Instant::now() + time;
    while Instant::now() < end {
        harness.step();
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_until(
    harness: &mut Harness<'static, DesktopApp>,
    done: impl Fn(&Harness<'static, DesktopApp>) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done(harness) {
        assert!(Instant::now() < end, "the app did not get there");
        frames(harness, Duration::from_millis(20));
    }
}

fn says_off(harness: &Harness<'static, DesktopApp>) -> bool {
    harness.query_by_label(OFF).is_some()
}

fn window(change: fn(&mut Harness<'static, DesktopApp>), dir: &Path) {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(700.0, 640.0))
        .build_eframe(|cc| DesktopApp::new(&cc.egui_ctx, None, None));
    wait_until(&mut harness, says_off);
    let _old = OldService::start(dir);
    frames(&mut harness, Duration::from_millis(500));
    assert!(says_off(&harness), "it looked without being looked at");
    change(&mut harness);
    wait_until(&mut harness, |h| !says_off(h));
}

fn menu<'a>(conn: &'a Connection) -> dbus::blocking::Proxy<'a, &'a Connection> {
    conn.with_proxy(TRAY_BUS_NAME, "/MenuBar", Duration::from_secs(5))
}

type Tooltip = (String, Vec<(i32, i32, Vec<u8>)>, String, String);

/// The second line of the icon's tooltip.
fn tooltip(conn: &Connection) -> String {
    let proxy = conn.with_proxy(TRAY_BUS_NAME, "/StatusNotifierItem", Duration::from_secs(5));
    let (value,): (Variant<Tooltip>,) = proxy
        .method_call(
            "org.freedesktop.DBus.Properties",
            "Get",
            ("org.kde.StatusNotifierItem", "ToolTip"),
        )
        .unwrap();
    value.0 .3
}

fn about_to_show(conn: &Connection, id: i32) {
    let (_,): (bool,) = menu(conn)
        .method_call("com.canonical.dbusmenu", "AboutToShow", (id,))
        .unwrap();
}

fn tray_looks_when_the_menu_opens(bus: &Bus, dir: &Path) {
    let conn = bus.connect();
    let running = thread::spawn(tray::run_tray);
    let end = Instant::now() + Duration::from_secs(5);
    while menu(&conn)
        .method_call::<(u32,), _, _, _>(
            "org.freedesktop.DBus.Properties",
            "Get",
            ("com.canonical.dbusmenu", "Version"),
        )
        .is_err()
        && Instant::now() < end
    {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(tooltip(&conn), "Off");
    let _old = OldService::start(dir);
    thread::sleep(Duration::from_millis(500));
    about_to_show(&conn, 1);
    assert_eq!(tooltip(&conn), "Off", "only the whole menu counts");
    about_to_show(&conn, 0);
    assert_eq!(tooltip(&conn), "Connecting");
    let _: () = conn
        .with_proxy(TRAY_BUS_NAME, TRAY_OBJ_PATH, Duration::from_secs(5))
        .method_call(TRAY_IFACE, "Quit", ())
        .unwrap();
    running.join().unwrap().unwrap();
}

#[test]
fn an_older_mprisence_is_noticed_when_the_person_looks() {
    let bus = Bus::start();
    let dir = bus.dir.clone();
    let systemctl = dir.join("systemctl");
    std::fs::write(&systemctl, "#!/bin/sh\necho inactive\n").unwrap();
    std::fs::set_permissions(&systemctl, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(
        "PATH",
        format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()),
    );
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &bus.address);
    for name in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_STATE_HOME",
    ] {
        std::env::set_var(name, &dir);
    }
    window(focus_returns, &dir);
    window(another_page, &dir);
    tray_looks_when_the_menu_opens(&bus, &dir);
}

fn focus_returns(harness: &mut Harness<'static, DesktopApp>) {
    harness.input_mut().focused = false;
    frames(harness, Duration::from_millis(500));
    assert!(says_off(harness), "losing focus is no reason to look");
    harness.input_mut().focused = true;
}

fn another_page(harness: &mut Harness<'static, DesktopApp>) {
    harness.get_by_role_and_label(Role::Tab, "Players").click();
    frames(harness, Duration::from_millis(500));
    harness.get_by_role_and_label(Role::Tab, "Status").click();
}
