use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use dbus::blocking::Connection;
use dbus::message::{MatchRule, MessageType};
use mprisence::{config::edit::config_path, dbus_api, service};

use crate::model::{PlayersReply, ServiceConnection, ServiceState};

const BUS_NAME: &str = service::BUS_NAME;

#[derive(Debug, Clone)]
pub enum BackendEvent {
    Snapshot {
        connection: ServiceConnection,
        state: Option<ServiceState>,
        fetched_at: Instant,
        players: Vec<crate::model::PlayerRow>,
        local_config_path: String,
        local_config_error: Option<String>,
        local_config_writable: bool,
    },
    PlayerUpdated {
        id: String,
        ok: bool,
        message: Option<String>,
    },
    PowerDone {
        starting: bool,
        result: Result<String, String>,
    },
    BackupDone(Result<String, String>),
    Error(String),
}

#[derive(Debug, Clone)]
pub enum BackendCommand {
    Refresh,
    SetPlayerShown { id: String, shown: bool },
    StartService,
    StopService,
    OpenPath(String),
    BackupAndReset,
}

pub struct BackendClient {
    cmd_tx: mpsc::Sender<BackendCommand>,
    stop: Arc<AtomicBool>,
}

impl BackendClient {
    pub fn spawn(ev_tx: mpsc::Sender<BackendEvent>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<BackendCommand>();
        let stop = Arc::new(AtomicBool::new(false));

        let ev_worker = ev_tx.clone();
        let wake_worker = wake.clone();
        let cmd_tx_sig = cmd_tx.clone();
        let _ = thread::Builder::new()
            .name("mprisence-ipc-worker".to_string())
            .spawn(move || {
                let conn = Connection::new_session().ok();
                emit_refresh(conn.as_ref(), &ev_worker, &wake_worker);
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        BackendCommand::Refresh => {
                            emit_refresh(conn.as_ref(), &ev_worker, &wake_worker);
                        }
                        BackendCommand::SetPlayerShown { id, shown } => {
                            let res = match conn.as_ref() {
                                Some(c) => call_set_player_shown(c, &id, shown),
                                None => Err("Session D-Bus is unavailable.".to_string()),
                            };
                            match res {
                                Ok(msg) => {
                                    let _ = ev_worker.send(BackendEvent::PlayerUpdated {
                                        id,
                                        ok: true,
                                        message: Some(msg),
                                    });
                                }
                                Err(err) => {
                                    let _ = ev_worker.send(BackendEvent::PlayerUpdated {
                                        id,
                                        ok: false,
                                        message: Some(err),
                                    });
                                }
                            }
                            emit_refresh(conn.as_ref(), &ev_worker, &wake_worker);
                        }
                        BackendCommand::StartService => {
                            let res = service::start();
                            let _ = ev_worker.send(BackendEvent::PowerDone {
                                starting: true,
                                result: res,
                            });
                            emit_refresh(conn.as_ref(), &ev_worker, &wake_worker);
                        }
                        BackendCommand::StopService => {
                            let res = service::stop();
                            let _ = ev_worker.send(BackendEvent::PowerDone {
                                starting: false,
                                result: res,
                            });
                            emit_refresh(conn.as_ref(), &ev_worker, &wake_worker);
                        }
                        BackendCommand::OpenPath(target) => {
                            if let Err(err) = open_with_system(&target) {
                                let _ = ev_worker.send(BackendEvent::Error(err));
                                wake_worker();
                            }
                        }
                        BackendCommand::BackupAndReset => {
                            let res = backup_and_reset_config(&config_path());
                            let _ = ev_worker.send(BackendEvent::BackupDone(res));
                            emit_refresh(conn.as_ref(), &ev_worker, &wake_worker);
                        }
                    }
                }
            });

        let stop_sig = stop.clone();
        let _ = thread::Builder::new()
            .name("mprisence-ipc-signals".to_string())
            .spawn(move || {
                let Ok(conn) = Connection::new_session() else {
                    return;
                };
                let changed_rule = MatchRule::new()
                    .with_type(MessageType::Signal)
                    .with_interface(dbus_api::INTERFACE_NAME)
                    .with_member("Changed")
                    .with_path(dbus_api::OBJECT_PATH);
                let tx_changed = cmd_tx_sig.clone();
                let _ = conn.add_match(changed_rule, move |_: (), _c, _m| {
                    let _ = tx_changed.send(BackendCommand::Refresh);
                    true
                });

                let owner_rule = MatchRule::new()
                    .with_type(MessageType::Signal)
                    .with_sender("org.freedesktop.DBus")
                    .with_interface("org.freedesktop.DBus")
                    .with_member("NameOwnerChanged")
                    .with_path("/org/freedesktop/DBus");
                let tx_owner = cmd_tx_sig;
                let _ = conn.add_match(owner_rule, move |_: (), _c, msg| {
                    let (name, _old, _new): (Option<&str>, Option<&str>, Option<&str>) = msg.get3();
                    if name == Some(BUS_NAME) {
                        let _ = tx_owner.send(BackendCommand::Refresh);
                    }
                    true
                });

                while !stop_sig.load(Ordering::Relaxed) {
                    if conn.process(Duration::from_secs(30)).is_err() {
                        break;
                    }
                }
            });

        Self { cmd_tx, stop }
    }

    pub fn send(&self, cmd: BackendCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
}

impl Drop for BackendClient {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn emit_refresh(
    conn: Option<&Connection>,
    ev_tx: &mpsc::Sender<BackendEvent>,
    wake: &Arc<dyn Fn() + Send + Sync>,
) {
    let path = config_path();
    let local_config_path = path.display().to_string();
    let local_config_writable = dbus_api::config_is_writable(&path);
    let local_config_error = if path.exists() {
        mprisence::config::edit::load_config_fresh(&path).err()
    } else {
        None
    };

    let (connection, state, players) = match conn {
        Some(c) => match call_get_state(c) {
            Ok(st) => {
                let list = call_get_players(c).unwrap_or_default();
                (ServiceConnection::Running, Some(st), list)
            }
            Err(_) => (ServiceConnection::Stopped, None, Vec::new()),
        },
        None => (ServiceConnection::Stopped, None, Vec::new()),
    };

    let _ = ev_tx.send(BackendEvent::Snapshot {
        connection,
        state,
        fetched_at: Instant::now(),
        players,
        local_config_path,
        local_config_error,
        local_config_writable,
    });
    wake();
}

pub fn call_get_state(conn: &Connection) -> Result<ServiceState, String> {
    let proxy = conn.with_proxy(BUS_NAME, dbus_api::OBJECT_PATH, Duration::from_secs(2));
    let (json,): (String,) = proxy
        .method_call(dbus_api::INTERFACE_NAME, "GetState", ())
        .map_err(|e| e.to_string())?;
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

pub fn call_get_players(conn: &Connection) -> Result<Vec<crate::model::PlayerRow>, String> {
    let proxy = conn.with_proxy(BUS_NAME, dbus_api::OBJECT_PATH, Duration::from_secs(3));
    let (json,): (String,) = proxy
        .method_call(dbus_api::INTERFACE_NAME, "GetPlayers", ())
        .map_err(|e| e.to_string())?;
    let reply: PlayersReply = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    Ok(reply.players)
}

pub fn call_set_player_shown(conn: &Connection, id: &str, shown: bool) -> Result<String, String> {
    let proxy = conn.with_proxy(BUS_NAME, dbus_api::OBJECT_PATH, Duration::from_secs(3));
    let (json,): (String,) = proxy
        .method_call(dbus_api::INTERFACE_NAME, "SetPlayerShown", (id, shown))
        .map_err(|e| e.to_string())?;
    #[derive(serde::Deserialize)]
    struct MsgReply {
        message: Option<String>,
    }
    let parsed: MsgReply = serde_json::from_str(&json).unwrap_or(MsgReply { message: None });
    Ok(parsed.message.unwrap_or_default())
}

fn open_with_system(target: &str) -> Result<(), String> {
    Command::new("xdg-open")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not open {target}: {e}"))
}

pub fn backup_and_reset_config(path: &Path) -> Result<String, String> {
    let target = if fs::symlink_metadata(path).is_ok() {
        fs::canonicalize(path).map_err(|e| format!("Could not resolve config.toml link: {e}"))?
    } else {
        path.to_path_buf()
    };
    if !target.exists() {
        return Err("config.toml does not exist.".to_string());
    }
    let original = fs::read(&target).map_err(|e| format!("Could not read config.toml: {e}"))?;
    let perms = fs::metadata(&target)
        .map_err(|e| format!("Could not read config.toml permissions: {e}"))?
        .permissions();
    if perms.readonly() {
        return Err("config.toml is read-only and cannot be replaced.".to_string());
    }

    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let date = today_stamp();
    let backup_path = next_backup_path(parent, &target, &date);
    {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&backup_path)
            .map_err(|e| format!("Could not create backup file: {e}"))?;
        file.write_all(&original)
            .map_err(|e| format!("Could not write backup file: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Could not flush backup file: {e}"))?;
    }

    let tmp_path = parent.join(format!(".config.toml.reset.{}.tmp", std::process::id()));
    let default_text = b"# Default settings restored after backing up config.toml\n";
    let write_res = (|| {
        #[cfg(unix)]
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            opts.mode(perms.mode() & 0o777);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| format!("Could not write default config.toml: {e}"))?;
        file.write_all(default_text)
            .map_err(|e| format!("Could not write default config.toml: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Could not flush default config.toml: {e}"))?;
        drop(file);
        mprisence::config::edit::load_config_fresh(&tmp_path)
            .map_err(|e| format!("Default config validation failed: {e}"))?;
        fs::set_permissions(&tmp_path, perms)
            .map_err(|e| format!("Could not keep config.toml permissions: {e}"))?;
        fs::rename(&tmp_path, &target).map_err(|e| format!("Could not replace config.toml: {e}"))
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let backup_name = backup_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("backup");
    Ok(format!("Backed up to {backup_name} and using defaults."))
}

fn next_backup_path(parent: &Path, target: &Path, date: &str) -> std::path::PathBuf {
    let base = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let first = parent.join(format!("{base}.bak-{date}"));
    if !first.exists() {
        return first;
    }
    let mut n = 2usize;
    loop {
        let candidate = parent.join(format!("{base}.bak-{date}-{n}"));
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
    }
}

fn today_stamp() -> String {
    let output = Command::new("date").arg("+%Y-%m-%d").output();
    if let Ok(out) = output {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    "backup".to_string()
}
