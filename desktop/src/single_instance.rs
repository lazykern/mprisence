use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use dbus::blocking::stdintf::org_freedesktop_dbus::RequestNameReply;
use dbus::blocking::Connection;
use dbus::channel::MatchingReceiver;
use dbus::message::MatchRule;
use dbus_crossroads::Crossroads;

use crate::ipc::spawn_reaped;

const APP_BUS_NAME: &str = "io.github.lazykern.mprisence.Desktop";
const APP_OBJ_PATH: &str = "/io/github/lazykern/mprisence/Desktop";
const APP_IFACE: &str = "io.github.lazykern.mprisence.Desktop1";
pub const TRAY_BUS_NAME: &str = "io.github.lazykern.mprisence.Tray";
pub const TRAY_OBJ_PATH: &str = "/io/github/lazykern/mprisence/Tray";
pub const TRAY_IFACE: &str = "io.github.lazykern.mprisence.Tray1";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivateRequest {
    pub activation_token: Option<String>,
    pub message: Option<String>,
}

pub enum InstanceAcquire {
    Primary(InstanceGuard),
    ForwardedToExisting,
    Unavailable,
}

pub struct InstanceGuard {
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<ActivateRequest>,
}

impl InstanceGuard {
    pub fn try_recv_activate(&self) -> Option<ActivateRequest> {
        self.rx.try_recv().ok()
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// `None` is the second wake after a request has been queued.
type OnActivate = Arc<dyn Fn(Option<&ActivateRequest>) + Send + Sync>;

pub fn restores_window(wake: Option<&ActivateRequest>) -> bool {
    wake.is_some()
}

pub fn acquire_or_activate(
    message: Option<&str>,
    on_activate: impl Fn(Option<&ActivateRequest>) + Send + Sync + 'static,
) -> InstanceAcquire {
    let Ok(conn) = Connection::new_session() else {
        return InstanceAcquire::Unavailable;
    };
    acquire_on(conn, message, Arc::new(on_activate))
}

pub fn acquire_on(conn: Connection, message: Option<&str>, wake: OnActivate) -> InstanceAcquire {
    match conn.request_name(APP_BUS_NAME, false, false, true) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            let (tx, rx) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();

            let deliver = Arc::new(move |token: String, message: String| {
                let request = ActivateRequest {
                    activation_token: (!token.is_empty()).then_some(token),
                    message: (!message.is_empty()).then_some(message),
                };
                wake(Some(&request));
                let _ = tx.send(request);
                wake(None);
            });

            let mut cr = Crossroads::new();
            let iface = cr.register(APP_IFACE, |b| {
                let activate = deliver.clone();
                b.method(
                    "Activate",
                    ("token",),
                    (),
                    move |_, _, (token,): (String,)| {
                        activate(token, String::new());
                        Ok(())
                    },
                );
                let report = deliver.clone();
                b.method(
                    "Report",
                    ("token", "message"),
                    (),
                    move |_, _, (token, message): (String, String)| {
                        report(token, message);
                        Ok(())
                    },
                );
            });
            cr.insert(APP_OBJ_PATH, &[iface], ());
            conn.start_receive(
                MatchRule::new_method_call(),
                Box::new(move |msg, c| {
                    let _ = cr.handle_message(msg, c);
                    true
                }),
            );

            let _ = thread::Builder::new()
                .name("mprisence-single-instance".to_string())
                .spawn(move || {
                    while !stop_bg.load(Ordering::Relaxed) {
                        if conn.process(Duration::from_secs(30)).is_err() {
                            break;
                        }
                    }
                });

            InstanceAcquire::Primary(InstanceGuard { stop, rx })
        }
        Ok(_) => {
            let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
            send_to_existing(&conn, &token, message);
            InstanceAcquire::ForwardedToExisting
        }
        Err(_) => InstanceAcquire::Unavailable,
    }
}

pub fn send_to_existing(conn: &Connection, token: &str, message: Option<&str>) -> bool {
    let proxy = conn.with_proxy(APP_BUS_NAME, APP_OBJ_PATH, Duration::from_secs(2));
    let sent: Result<(), dbus::Error> = match message {
        Some(message) => proxy.method_call(APP_IFACE, "Report", (token, message)),
        None => proxy.method_call(APP_IFACE, "Activate", (token,)),
    };
    sent.is_ok()
}

pub fn spawn_or_activate_window(token: Option<&str>, message: Option<&str>) {
    let token = token.unwrap_or_default();
    if Connection::new_session().is_ok_and(|c| send_to_existing(&c, token, message)) {
        return;
    }
    let Some(exe) = mprisence::appimage::path().or_else(|| std::env::current_exe().ok()) else {
        return;
    };
    let mut command = Command::new(exe);
    if token.is_empty() {
        command.env_remove("XDG_ACTIVATION_TOKEN");
    } else {
        command.env("XDG_ACTIVATION_TOKEN", token);
    }
    if let Some(message) = message {
        command.args(["--message", message]);
    }
    if let Err(err) = spawn_reaped(command) {
        log::error!("Could not open the window: {err}");
    }
}
