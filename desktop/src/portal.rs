use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

use dbus::arg::{RefArg, Variant};
use dbus::blocking::Connection;
use dbus::message::{MatchRule, MessageType};

use crate::model::{ColorScheme, TrayStatus};
use crate::single_instance::TRAY_BUS_NAME;

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_IFACE: &str = "org.freedesktop.portal.Settings";
const APPEARANCE_NS: &str = "org.freedesktop.appearance";
const COLOR_SCHEME_KEY: &str = "color-scheme";

const SNW_DEST: &str = "org.kde.StatusNotifierWatcher";
const SNW_PATH: &str = "/StatusNotifierWatcher";
const SNW_IFACE: &str = "org.kde.StatusNotifierWatcher";

#[derive(Debug, Clone)]
pub enum PortalEvent {
    Theme(ColorScheme),
    Tray(TrayStatus),
    TrayRunning(bool),
}

pub fn is_gnome_desktop() -> bool {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let session = std::env::var("DESKTOP_SESSION").unwrap_or_default();
    desktop.to_ascii_lowercase().contains("gnome") || session.to_ascii_lowercase().contains("gnome")
}

type NestedVariant = Variant<Variant<Box<dyn RefArg>>>;

pub fn read_initial_theme(conn: &Connection, timeout: Duration) -> Option<ColorScheme> {
    let proxy = conn.with_proxy(PORTAL_DEST, PORTAL_PATH, timeout);
    let res: Result<(Variant<Box<dyn RefArg>>,), _> =
        proxy.method_call(PORTAL_IFACE, "ReadOne", (APPEARANCE_NS, COLOR_SCHEME_KEY));
    if let Ok((val,)) = res {
        return parse_color_scheme(val.0.as_ref());
    }
    let res2: Result<(NestedVariant,), _> =
        proxy.method_call(PORTAL_IFACE, "Read", (APPEARANCE_NS, COLOR_SCHEME_KEY));
    if let Ok((outer,)) = res2 {
        return parse_color_scheme(outer.0 .0.as_ref());
    }
    None
}

/// One text setting from the portal.
pub fn read_string(conn: &Connection, ns: &str, key: &str, timeout: Duration) -> Option<String> {
    let proxy = conn.with_proxy(PORTAL_DEST, PORTAL_PATH, timeout);
    let (value,): (Variant<Box<dyn RefArg>>,) =
        proxy.method_call(PORTAL_IFACE, "ReadOne", (ns, key)).ok()?;
    value
        .0
        .as_str()
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

fn parse_color_scheme(arg: &dyn RefArg) -> Option<ColorScheme> {
    let raw = arg.as_u64()?;
    match raw {
        1 => Some(ColorScheme::Dark),
        0 | 2 => Some(ColorScheme::Light),
        _ => None,
    }
}

pub fn read_tray_status(conn: &Connection, is_gnome: bool) -> TrayStatus {
    let proxy = conn.with_proxy(SNW_DEST, SNW_PATH, Duration::from_secs(2));
    let res: Result<(Variant<Box<dyn RefArg>>,), _> = proxy.method_call(
        "org.freedesktop.DBus.Properties",
        "Get",
        (SNW_IFACE, "IsStatusNotifierHostRegistered"),
    );
    let registered = match res {
        Ok((val,)) => val.0.as_u64().is_some_and(|v| v != 0),
        Err(_) => false,
    };
    if registered {
        TrayStatus::Available
    } else if is_gnome {
        TrayStatus::UnavailableGnome
    } else {
        TrayStatus::UnavailableOther
    }
}

pub(crate) fn tray_is_running(conn: &Connection) -> bool {
    let proxy = conn.with_proxy(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        Duration::from_secs(2),
    );
    let owned: Result<(bool,), _> =
        proxy.method_call("org.freedesktop.DBus", "NameHasOwner", (TRAY_BUS_NAME,));
    owned.is_ok_and(|(o,)| o)
}

pub struct PortalWatcher {
    stop: Arc<AtomicBool>,
}

impl PortalWatcher {
    pub fn spawn(tx: mpsc::Sender<PortalEvent>, on_event: Arc<dyn Fn() + Send + Sync>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let is_gnome = is_gnome_desktop();

        let _ = thread::Builder::new()
            .name("mprisence-portal".to_string())
            .spawn(move || {
                let Ok(conn) = Connection::new_session() else {
                    return;
                };

                if let Some(theme) = read_initial_theme(&conn, Duration::from_secs(2)) {
                    let _ = tx.send(PortalEvent::Theme(theme));
                    on_event();
                }
                let tray = read_tray_status(&conn, is_gnome);
                let _ = tx.send(PortalEvent::Tray(tray));
                on_event();

                let theme_rule = MatchRule::new()
                    .with_type(MessageType::Signal)
                    .with_interface(PORTAL_IFACE)
                    .with_member("SettingChanged")
                    .with_path(PORTAL_PATH);
                let tx_theme = tx.clone();
                let wake_theme = on_event.clone();
                let _ = conn.add_match(theme_rule, move |_: (), _conn, msg| {
                    let mut iter = msg.iter_init();
                    let ns: Option<&str> = iter.get();
                    if ns != Some(APPEARANCE_NS) {
                        return true;
                    }
                    let _ = iter.next();
                    let key: Option<&str> = iter.get();
                    if key != Some(COLOR_SCHEME_KEY) {
                        return true;
                    }
                    let _ = iter.next();
                    let val: Option<Variant<Box<dyn RefArg>>> = iter.get();
                    if let Some(v) = val {
                        if let Some(scheme) = parse_color_scheme(v.0.as_ref()) {
                            let _ = tx_theme.send(PortalEvent::Theme(scheme));
                            wake_theme();
                        }
                    }
                    true
                });

                let host_reg_rule = MatchRule::new()
                    .with_type(MessageType::Signal)
                    .with_interface(SNW_IFACE)
                    .with_member("StatusNotifierHostRegistered")
                    .with_path(SNW_PATH);
                let tx_reg = tx.clone();
                let wake_reg = on_event.clone();
                let _ = conn.add_match(host_reg_rule, move |_: (), _conn, _msg| {
                    let _ = tx_reg.send(PortalEvent::Tray(TrayStatus::Available));
                    wake_reg();
                    true
                });

                let host_unreg_rule = MatchRule::new()
                    .with_type(MessageType::Signal)
                    .with_interface(SNW_IFACE)
                    .with_member("StatusNotifierHostUnregistered")
                    .with_path(SNW_PATH);
                let tx_unreg = tx.clone();
                let wake_unreg = on_event.clone();
                let _ = conn.add_match(host_unreg_rule, move |_: (), _conn, _msg| {
                    let status = if is_gnome {
                        TrayStatus::UnavailableGnome
                    } else {
                        TrayStatus::UnavailableOther
                    };
                    let _ = tx_unreg.send(PortalEvent::Tray(status));
                    wake_unreg();
                    true
                });

                let owner_rule = MatchRule::new()
                    .with_type(MessageType::Signal)
                    .with_sender("org.freedesktop.DBus")
                    .with_interface("org.freedesktop.DBus")
                    .with_member("NameOwnerChanged")
                    .with_path("/org/freedesktop/DBus");
                let tx_owner = tx.clone();
                let wake_owner = on_event.clone();
                let _ = conn.add_match(owner_rule, move |_: (), c, msg| {
                    let (name, _old, new_owner): (Option<&str>, Option<&str>, Option<&str>) =
                        msg.get3();
                    if name == Some(TRAY_BUS_NAME) {
                        let running = new_owner.is_some_and(|s| !s.is_empty());
                        let _ = tx_owner.send(PortalEvent::TrayRunning(running));
                        wake_owner();
                    } else if name == Some(SNW_DEST) {
                        let status = if new_owner.is_some_and(|s| !s.is_empty()) {
                            read_tray_status(c, is_gnome)
                        } else if is_gnome {
                            TrayStatus::UnavailableGnome
                        } else {
                            TrayStatus::UnavailableOther
                        };
                        let _ = tx_owner.send(PortalEvent::Tray(status));
                        wake_owner();
                    }
                    true
                });

                // Asked after the match, so no change falls between the two.
                let _ = tx.send(PortalEvent::TrayRunning(tray_is_running(&conn)));
                on_event();

                while !stop_bg.load(Ordering::Relaxed) {
                    if conn.process(Duration::from_secs(30)).is_err() {
                        break;
                    }
                }
            });

        Self { stop }
    }
}

impl Drop for PortalWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
