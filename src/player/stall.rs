//! Players that stopped answering. A call that times out puts the player here,
//! where nothing but its own probe thread talks to it until it answers again,
//! so it cannot hold up the other players. Only the service turns this on.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use dbus::{ffidisp::Connection, Message};
use log::{debug, info, warn};
use parking_lot::Mutex;

/// How long the service waits for a player that has been quick so far.
const QUICK_CALL: Duration = Duration::from_millis(600);
/// How long the probe waits, and the most a slow player is given.
const SLOW_CALL: Duration = Duration::from_secs(5);
/// Kept short so a player that wakes up is back within about ten seconds.
const PROBE_PAUSES: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];

static ENABLED: AtomicBool = AtomicBool::new(false);
static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalledPlayer {
    pub bus_name: String,
    pub unique_name: String,
    /// Known only when the player answered before.
    pub identity: Option<String>,
    /// The last playback status it reported.
    pub status: Option<String>,
    /// A probe with the long timeout failed too, so it is not merely busy.
    pub confirmed: bool,
}

#[derive(Debug)]
struct Entry {
    bus_name: String,
    identity: Option<String>,
    status: Option<String>,
    stalled: bool,
    failed_probes: usize,
    timeout: Duration,
}

/// Keyed by unique name: one process can hold several bus names, and a
/// restarted one starts clean.
#[derive(Debug, Default)]
struct Registry(HashMap<String, Entry>);

impl Registry {
    fn entry(&mut self, bus_name: &str, unique_name: &str) -> &mut Entry {
        self.0
            .entry(unique_name.to_string())
            .or_insert_with(|| Entry {
                bus_name: bus_name.to_string(),
                identity: None,
                status: None,
                stalled: false,
                failed_probes: 0,
                timeout: QUICK_CALL,
            })
    }

    /// Returns whether this is news, so one probe is started per stall.
    fn timed_out(&mut self, bus_name: &str, unique_name: &str) -> bool {
        let entry = self.entry(bus_name, unique_name);
        let news = !entry.stalled;
        entry.stalled = true;
        news
    }

    fn probe_failed(&mut self, unique_name: &str) -> usize {
        self.0.get_mut(unique_name).map_or(0, |entry| {
            entry.failed_probes += 1;
            entry.failed_probes
        })
    }

    fn answered(&mut self, unique_name: &str, took: Duration) {
        if let Some(entry) = self.0.get_mut(unique_name) {
            entry.stalled = false;
            entry.failed_probes = 0;
            entry.timeout = if took < QUICK_CALL / 2 {
                QUICK_CALL
            } else {
                (took * 2).min(SLOW_CALL)
            };
        }
    }

    fn is_stalled(&self, unique_name: &str) -> bool {
        self.0.get(unique_name).is_some_and(|e| e.stalled)
    }

    fn stalled(&self) -> Vec<StalledPlayer> {
        self.0
            .iter()
            .filter(|(_, e)| e.stalled)
            .map(|(unique_name, e)| StalledPlayer {
                bus_name: e.bus_name.clone(),
                unique_name: unique_name.clone(),
                identity: e.identity.clone(),
                status: e.status.clone(),
                confirmed: e.failed_probes > 0,
            })
            .collect()
    }
}

fn with<T>(f: impl FnOnce(&mut Registry) -> T) -> T {
    f(REGISTRY.lock().get_or_insert_with(Registry::default))
}

pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// The timeout for a call to this player, or `None` when it must be left alone.
pub(super) fn allowance(bus_name: &str, unique_name: &str, default: Duration) -> Option<Duration> {
    if !enabled() {
        return Some(default);
    }
    with(|r| {
        let entry = r.entry(bus_name, unique_name);
        (!entry.stalled).then_some(entry.timeout)
    })
}

pub(super) fn remember_identity(bus_name: &str, unique_name: &str, identity: &str) {
    if enabled() {
        with(|r| r.entry(bus_name, unique_name).identity = Some(identity.to_string()));
    }
}

pub(super) fn remember_status(bus_name: &str, unique_name: &str, status: &str) {
    if enabled() {
        with(|r| r.entry(bus_name, unique_name).status = Some(status.to_string()));
    }
}

pub(super) fn timed_out(bus_name: &str, unique_name: &str) {
    if !enabled() || !with(|r| r.timed_out(bus_name, unique_name)) {
        return;
    }
    debug!("No answer from {bus_name}, leaving it to a probe");
    let (bus, unique) = (bus_name.to_string(), unique_name.to_string());
    if let Err(err) = thread::Builder::new()
        .name("mpris-probe".to_string())
        .spawn(move || probe(&bus, &unique))
    {
        warn!("Could not probe {bus_name}: {err}");
        with(|r| r.answered(unique_name, Duration::ZERO));
    }
}

fn probe(bus_name: &str, unique_name: &str) {
    let Ok(connection) = Connection::new_session() else {
        with(|r| r.answered(unique_name, Duration::ZERO));
        return;
    };
    while with(|r| r.is_stalled(unique_name)) {
        let Ok(request) = Message::new_method_call(
            unique_name,
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
            "GetAll",
        ) else {
            return;
        };
        let request = request.append1("org.mpris.MediaPlayer2.Player");
        let asked = Instant::now();
        match connection.send_with_reply_and_block(request, SLOW_CALL.as_millis() as i32) {
            Err(err) if is_timeout(&err) => {
                let failed = with(|r| r.probe_failed(unique_name));
                if failed == 1 {
                    warn!("{bus_name} is not answering, carrying on without it");
                }
                thread::sleep(PROBE_PAUSES[(failed - 1).min(PROBE_PAUSES.len() - 1)]);
            }
            // Any reply, an error included, means it is no longer blocking.
            _ => {
                info!("{bus_name} is answering again");
                with(|r| r.answered(unique_name, asked.elapsed()));
            }
        }
    }
}

pub(super) fn is_timeout(err: &dbus::Error) -> bool {
    matches!(
        err.name(),
        Some("org.freedesktop.DBus.Error.NoReply" | "org.freedesktop.DBus.Error.Timeout")
    )
}

/// Forgets connections that left the bus, which also ends their probes.
pub(super) fn forget_missing(names: &[String]) {
    if enabled() {
        with(|r| r.0.retain(|unique_name, _| names.contains(unique_name)));
    }
}

pub fn is_stalled(unique_name: &str) -> bool {
    enabled() && with(|r| r.is_stalled(unique_name))
}

pub fn stalled_players() -> Vec<StalledPlayer> {
    if !enabled() {
        return Vec::new();
    }
    with(|r| r.stalled())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUS: &str = "org.mpris.MediaPlayer2.test";

    #[test]
    fn a_timeout_is_confirmed_only_by_a_failed_probe() {
        let mut r = Registry::default();
        assert!(r.timed_out(BUS, ":1.2"));
        assert!(!r.timed_out(BUS, ":1.2"), "one probe per stall");
        assert!(!r.stalled()[0].confirmed);
        r.probe_failed(":1.2");
        assert!(r.stalled()[0].confirmed);
        r.answered(":1.2", Duration::from_millis(5));
        assert!(r.stalled().is_empty());
        assert_eq!(r.entry(BUS, ":1.2").timeout, QUICK_CALL);
    }

    #[test]
    fn a_slow_player_is_given_longer_up_to_the_probe_limit() {
        let mut r = Registry::default();
        r.timed_out(BUS, ":1.2");
        r.answered(":1.2", Duration::from_secs(2));
        assert_eq!(r.entry(BUS, ":1.2").timeout, Duration::from_secs(4));
        r.answered(":1.2", Duration::from_secs(4));
        assert_eq!(r.entry(BUS, ":1.2").timeout, SLOW_CALL);
    }

    #[test]
    fn a_second_bus_name_of_a_stalled_process_is_left_alone_too() {
        let mut r = Registry::default();
        r.timed_out(BUS, ":1.2");
        r.entry("org.mpris.MediaPlayer2.test.instance7", ":1.2");
        assert_eq!(r.stalled().len(), 1);
        assert_eq!(r.stalled()[0].bus_name, BUS);
        assert!(!r.is_stalled(":1.9"), "a restarted player starts clean");
    }
}
