//! Service states over a bus of its own.

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use dbus::blocking::Connection;
use dbus::channel::{Channel, MatchingReceiver, Sender};
use dbus::message::MatchRule;
use mprisence::service;
use mprisence_desktop::ipc::{self, UnitWatch, OLDER_GRACE};
use mprisence_desktop::model::ServiceConnection;
use mprisence_desktop::single_instance::{self, InstanceAcquire};

struct Bus {
    daemon: Child,
    address: String,
    dir: PathBuf,
}

impl Bus {
    fn start() -> Self {
        static BUSES: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mprisence-bus-{}-{}",
            std::process::id(),
            BUSES.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .arg(format!("--address=unix:path={}/bus", dir.display()))
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon");
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Self {
            daemon,
            address: address.trim().to_owned(),
            dir,
        }
    }

    fn connect(&self) -> Connection {
        let mut channel = Channel::open_private(&self.address).unwrap();
        channel.register().unwrap();
        channel.into()
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Stub(Arc<AtomicBool>, Option<thread::JoinHandle<()>>);

impl Stub {
    /// `reply` returns nothing for a call that is left unanswered.
    fn start(bus: &Bus, reply: fn(&str) -> Option<String>) -> Self {
        let conn = bus.connect();
        conn.request_name(service::BUS_NAME, false, false, true)
            .unwrap();
        conn.start_receive(
            MatchRule::new_method_call(),
            Box::new(move |msg, c| {
                let member = msg.member().map(|m| m.to_string()).unwrap_or_default();
                if let Some(json) = reply(&member) {
                    let _ = c.send(msg.method_return().append1(json));
                }
                true
            }),
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                let _ = conn.process(Duration::from_millis(20));
            }
        });
        Self(stop, Some(thread))
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
        let _ = self.1.take().map(|t| t.join());
    }
}

const STATE: &str = r#"{"format":1,"version":"1","config_path":"/c","config_error":null,"config_error_line":null,"config_writable":true,"discord_connected":true,"activities":[]}"#;

fn fetch(conn: &Connection, unit: bool) -> ipc::Fetched {
    ipc::fetch(conn, &|| unit, &mut UnitWatch::default(), Instant::now())
}

#[test]
fn no_owner_is_off() {
    let bus = Bus::start();
    let fetched = fetch(&bus.connect(), false);
    assert_eq!(fetched.connection, ServiceConnection::Stopped);
}

#[test]
fn an_active_unit_without_the_name_is_an_older_version_after_the_grace_time() {
    let bus = Bus::start();
    let conn = bus.connect();
    let mut watch = UnitWatch::default();
    let start = Instant::now();
    let first = ipc::fetch(&conn, &|| true, &mut watch, start);
    assert_eq!(first.connection, ServiceConnection::Connecting);
    assert_eq!(first.retry_in, Some(OLDER_GRACE));
    let later = ipc::fetch(&conn, &|| true, &mut watch, start + OLDER_GRACE);
    assert_eq!(later.connection, ServiceConnection::OlderRunning);
}

#[test]
fn a_silent_service_is_not_off() {
    let bus = Bus::start();
    let _stub = Stub::start(&bus, |_| None);
    let fetched = fetch(&bus.connect(), true);
    assert_eq!(fetched.connection, ServiceConnection::NoAnswer);
    assert!(fetched.players.is_none());
}

#[test]
fn a_reply_that_cannot_be_read_is_not_off() {
    let bus = Bus::start();
    let _stub = Stub::start(&bus, |_| Some("{\"format\":1}".into()));
    let fetched = fetch(&bus.connect(), false);
    assert_eq!(fetched.connection, ServiceConnection::Unreadable);
}

#[test]
fn a_failed_player_list_is_reported_and_not_taken_as_empty() {
    let bus = Bus::start();
    let _stub = Stub::start(&bus, |member| match member {
        "GetState" => Some(STATE.into()),
        _ => Some("not json".into()),
    });
    let fetched = fetch(&bus.connect(), false);
    assert_eq!(fetched.connection, ServiceConnection::Running);
    assert!(fetched.players.is_none());
    assert!(fetched.problem.is_some());
}

#[test]
fn a_second_start_hands_over_its_token_and_message() {
    let bus = Bus::start();
    let (tx, rx) = std::sync::mpsc::channel();
    let InstanceAcquire::Primary(guard) = single_instance::acquire_on(
        bus.connect(),
        None,
        Arc::new(move |request| {
            let _ = tx.send(request.cloned());
        }),
    ) else {
        panic!("first start");
    };

    let second = bus.connect();
    assert!(single_instance::send_to_existing(
        &second,
        "tok",
        Some("Could not start")
    ));
    let request = rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
    assert_eq!(request.activation_token.as_deref(), Some("tok"));
    assert_eq!(request.message.as_deref(), Some("Could not start"));
    drop(rx);
    thread::sleep(Duration::from_millis(50));
    assert!(guard.try_recv_activate().is_some());
}

#[test]
fn a_start_without_token_or_message_still_brings_the_window_forward() {
    let bus = Bus::start();
    let (tx, rx) = std::sync::mpsc::channel();
    let InstanceAcquire::Primary(_guard) = single_instance::acquire_on(
        bus.connect(),
        None,
        Arc::new(move |request| {
            let _ = tx.send(single_instance::restores_window(request));
        }),
    ) else {
        panic!("first start");
    };

    assert!(single_instance::send_to_existing(&bus.connect(), "", None));
    let wake = || rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(wake(), "the request itself");
    assert!(!wake(), "the wake after delivery");
}

#[test]
fn defaults_are_restored_by_the_library_only_when_no_service_owns_the_name() {
    let bus = Bus::start();
    let path = bus.dir.join("config.toml");
    std::fs::write(&path, "interval = 1234\n").unwrap();

    let stub = Stub::start(&bus, |_| Some("unreadable".into()));
    assert!(ipc::restore_defaults(&bus.connect(), &path).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "interval = 1234\n");
    drop(stub);

    let conn = bus.connect();
    while ipc::fetch(&conn, &|| false, &mut UnitWatch::default(), Instant::now()).connection
        != ServiceConnection::Stopped
    {
        thread::sleep(Duration::from_millis(20));
    }
    let message = ipc::restore_defaults(&conn, &path).unwrap();
    assert!(
        message.starts_with("Backed up to config.toml.bak-"),
        "{message}"
    );
    assert!(!std::fs::read_to_string(&path).unwrap().contains("1234"));
}
