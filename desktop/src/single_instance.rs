use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use dbus::blocking::stdintf::org_freedesktop_dbus::RequestNameReply;
use dbus::blocking::Connection;
use dbus::channel::MatchingReceiver;
use dbus::message::MatchRule;
use dbus_crossroads::Crossroads;

pub const APP_BUS_NAME: &str = "io.github.lazykern.mprisence.Desktop";
pub const APP_OBJ_PATH: &str = "/io/github/lazykern/mprisence/Desktop";
pub const APP_IFACE: &str = "io.github.lazykern.mprisence.Desktop1";

#[derive(Debug, Clone)]
pub struct ActivateRequest {
    pub activation_token: Option<String>,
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
        let mut latest = None;
        while let Ok(req) = self.rx.try_recv() {
            latest = Some(req);
        }
        latest
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub fn acquire_or_activate(on_activate: impl Fn() + Send + Sync + 'static) -> InstanceAcquire {
    let Ok(conn) = Connection::new_session() else {
        return InstanceAcquire::Unavailable;
    };

    match conn.request_name(APP_BUS_NAME, false, false, true) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            let (tx, rx) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            let wake = Arc::new(on_activate);

            let mut cr = Crossroads::new();
            let iface = cr.register(APP_IFACE, |b| {
                let tx_act = tx.clone();
                let wake_act = wake.clone();
                b.method(
                    "Activate",
                    ("token",),
                    (),
                    move |_, _, (token,): (String,)| {
                        let activation_token = (!token.is_empty()).then_some(token);
                        let _ = tx_act.send(ActivateRequest { activation_token });
                        wake_act();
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
            let _ = send_activate(&conn, &token);
            InstanceAcquire::ForwardedToExisting
        }
        Err(_) => InstanceAcquire::Unavailable,
    }
}

pub fn try_activate_existing(token: &str) -> bool {
    let Ok(conn) = Connection::new_session() else {
        return false;
    };
    send_activate(&conn, token)
}

fn send_activate(conn: &Connection, token: &str) -> bool {
    let proxy = conn.with_proxy(APP_BUS_NAME, APP_OBJ_PATH, Duration::from_secs(2));
    proxy
        .method_call::<(), _, _, _>(APP_IFACE, "Activate", (token,))
        .is_ok()
}

pub fn spawn_or_activate_window() {
    let token = std::env::var("XDG_ACTIVATION_TOKEN").unwrap_or_default();
    if try_activate_existing(&token) {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}
