//! The tray checkbox against a running icon and the login entry. One test,
//! because the paths come from the environment.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use common::Bus;
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::MatchRule;
use egui::accesskit::{Role, Toggled};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use mprisence_desktop::app::DesktopApp;
use mprisence_desktop::single_instance::TRAY_BUS_NAME;
use mprisence_desktop::system;

const CHECKBOX: &str = "Show a tray icon";

/// Holds the tray's bus name until it is asked to quit or dropped.
struct FakeTray {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeTray {
    fn start(bus: &Bus) -> Self {
        let conn = bus.connect();
        conn.request_name(TRAY_BUS_NAME, false, false, true)
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let asked = stop.clone();
        conn.start_receive(
            MatchRule::new_method_call(),
            Box::new(move |msg, c| {
                if msg.member().is_some_and(|m| &*m == "Quit") {
                    let _ = c.send(msg.method_return());
                    asked.store(true, Ordering::Relaxed);
                }
                true
            }),
        );
        let (stopped, done) = (stop.clone(), mpsc::channel::<()>());
        let thread = thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                conn.process(Duration::from_millis(10)).unwrap();
            }
            drop(done);
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }

    fn quit_was_asked(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

impl Drop for FakeTray {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.thread.take().unwrap().join();
    }
}

/// Counts the processes the app asks systemd to take over, and refuses them.
fn fake_systemd(bus: &Bus) -> Arc<AtomicUsize> {
    let conn = bus.connect();
    conn.request_name("org.freedesktop.systemd1", false, false, true)
        .unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    conn.start_receive(
        MatchRule::new_method_call(),
        Box::new(move |msg, c| {
            count.fetch_add(1, Ordering::Relaxed);
            let _ = c.send(msg.error(&"org.freedesktop.DBus.Error.Failed".into(), c"no"));
            true
        }),
    );
    thread::spawn(move || while conn.process(Duration::from_millis(10)).is_ok() {});
    asked
}

fn until(
    harness: &mut Harness<'static, DesktopApp>,
    what: &str,
    done: impl Fn(&Harness<'static, DesktopApp>) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        harness.step();
        if done(harness) {
            return;
        }
        assert!(Instant::now() < deadline, "{what}");
        thread::yield_now();
    }
}

fn checked(harness: &Harness<'static, DesktopApp>) -> bool {
    harness
        .get_by_role_and_label(Role::CheckBox, CHECKBOX)
        .accesskit_node()
        .toggled()
        == Some(Toggled::True)
}

fn window() -> Harness<'static, DesktopApp> {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(700.0, 2400.0))
        .build_eframe(|cc| DesktopApp::new(&cc.egui_ctx, None, None));
    harness.step();
    harness.get_by_role_and_label(Role::Tab, "Settings").click();
    until(&mut harness, "the settings page", |h| {
        h.query_by_role_and_label(Role::CheckBox, CHECKBOX)
            .is_some()
    });
    harness
}

#[test]
fn the_box_follows_the_running_icon_and_the_login_entry() {
    let bus = Bus::start();
    for name in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
    ] {
        std::env::set_var(name, &bus.dir);
    }
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &bus.address);
    let entry = bus
        .dir
        .join("autostart/io.github.lazykern.mprisence.Tray.desktop");
    let add_entry = || {
        let exe = std::env::current_exe().unwrap();
        let quoted = mprisence::autostart::quote_desktop_exec(&exe).unwrap();
        let content = format!(
            "# {}\n[Desktop Entry]\nType=Application\nName=mprisence tray icon\nExec={quoted} --tray\nTerminal=false\nNoDisplay=true\n",
            mprisence::autostart::MANAGED_MARKER
        );
        std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
        std::fs::write(&entry, content).unwrap();
    };

    let tray = FakeTray::start(&bus);
    let mut open = window();
    until(&mut open, "running before the window opened", checked);

    drop(tray);
    until(&mut open, "removed elsewhere", |h| !checked(h));

    let tray = FakeTray::start(&bus);
    until(&mut open, "started elsewhere", checked);

    add_entry();
    open.get_by_role_and_label(Role::CheckBox, CHECKBOX).click();
    until(&mut open, "unticked", |h| {
        tray.quit_was_asked() && !entry.exists() && !checked(h)
    });
    drop(tray);
    drop(open);

    add_entry();
    let mut open = window();
    until(&mut open, "login entry only", checked);
    open.get_by_role_and_label(Role::CheckBox, CHECKBOX).click();
    until(&mut open, "entry removed", |h| {
        !entry.exists() && !checked(h)
    });
    drop(open);

    let scopes = fake_systemd(&bus);
    let conn = bus.connect();
    let tray = FakeTray::start(&bus);
    system::set_tray(Some(&conn), true).unwrap();
    assert!(entry.exists());
    assert!(!tray.quit_was_asked());
    assert_eq!(
        scopes.load(Ordering::Relaxed),
        0,
        "a second icon was started"
    );

    drop(tray);
    system::set_tray(Some(&conn), true).unwrap();
    assert_eq!(scopes.load(Ordering::Relaxed), 1);
}
