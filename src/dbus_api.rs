use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    path::Path,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    thread,
    time::Duration,
};

use dbus::{
    blocking::SyncConnection,
    channel::{MatchingReceiver, Sender},
    strings::{Interface, Member, Path as DbusPath},
    Message,
};
use dbus_crossroads::{Crossroads, MethodErr};
use log::warn;
use parking_lot::Mutex;
use serde::Serialize;

use crate::{
    config::{
        edit::{config_path, load_config_fresh},
        settings,
    },
    player::listing::discover_players,
    players,
    presence::PublishedActivity,
    template::{self, RenderContext},
};

pub const OBJECT_PATH: &str = "/io/github/lazykern/mprisence";
pub const INTERFACE_NAME: &str = "io.github.lazykern.mprisence1";

#[derive(Debug, Clone, Serialize)]
pub struct ActivitySnapshot {
    pub player_name: String,
    pub activity_type: String,
    pub details: String,
    pub state: String,
    pub large_text: String,
    pub small_text: String,
    pub cover_url: Option<String>,
    pub position_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    pub playback_state: String,
}

#[derive(Debug, Clone, Serialize)]
struct StateOutput {
    format: u8,
    version: &'static str,
    config_path: String,
    config_error: Option<String>,
    config_writable: bool,
    discord_connected: bool,
    activities: Vec<ActivitySnapshot>,
}

struct SharedState {
    config_path: String,
    config_error: Option<String>,
    discord_connected: bool,
    published: Vec<PublishedActivity>,
    last_state_sig: String,
    last_settings_sig: Option<String>,
    last_players_sig: Option<String>,
    preview_context: Option<RenderContext>,
}

#[derive(Clone)]
pub struct DbusHandle {
    conn: Arc<SyncConnection>,
    shared: Arc<Mutex<SharedState>>,
}

pub fn config_is_writable(path: &Path) -> bool {
    let target = if fs::symlink_metadata(path).is_ok() {
        match fs::canonicalize(path) {
            Ok(p) => p,
            Err(_) => return false,
        }
    } else {
        path.to_path_buf()
    };
    if target.exists() && !fs::metadata(&target).is_ok_and(|m| !m.permissions().readonly()) {
        return false;
    }
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    if parent.exists() {
        fs::metadata(parent).is_ok_and(|m| !m.permissions().readonly())
    } else {
        parent
            .ancestors()
            .find(|p| p.exists())
            .is_some_and(|p| fs::metadata(p).is_ok_and(|m| !m.permissions().readonly()))
    }
}

fn activity_from_published(p: &PublishedActivity, live_position: bool) -> ActivitySnapshot {
    let mut position_ms = p.position_base_ms;
    if live_position {
        if let (Some(base), Some(at)) = (p.position_base_ms, p.position_at) {
            if p.playback_state == "playing" {
                let advanced = base.saturating_add(at.elapsed().as_millis() as u64);
                position_ms = Some(p.duration_ms.map_or(advanced, |d| advanced.min(d)));
            }
        }
    }
    ActivitySnapshot {
        player_name: p.player_name.clone(),
        activity_type: p.activity_type.clone(),
        details: p.details.clone(),
        state: p.state.clone(),
        large_text: p.large_text.clone(),
        small_text: p.small_text.clone(),
        cover_url: p.cover_url.clone(),
        position_ms,
        duration_ms: p.duration_ms,
        playback_state: p.playback_state.clone(),
    }
}

fn build_state_output(shared: &SharedState, live_position: bool) -> StateOutput {
    let writable = config_is_writable(Path::new(&shared.config_path));
    StateOutput {
        format: 1,
        version: env!("CARGO_PKG_VERSION"),
        config_path: shared.config_path.clone(),
        config_error: shared.config_error.clone(),
        config_writable: writable,
        discord_connected: shared.discord_connected,
        activities: shared
            .published
            .iter()
            .map(|p| activity_from_published(p, live_position))
            .collect(),
    }
}

fn json_err(err: String) -> MethodErr {
    MethodErr::failed(&err)
}

fn ok_json() -> String {
    r#"{"format":1,"ok":true}"#.to_string()
}

fn msg_json(message: &str) -> Result<String, MethodErr> {
    #[derive(Serialize)]
    struct Reply<'a> {
        format: u8,
        message: &'a str,
    }
    serde_json::to_string(&Reply { format: 1, message }).map_err(|e| json_err(e.to_string()))
}

fn settings_signature(path: &Path) -> Option<String> {
    let out = settings::get_settings(path).ok()?;
    let json = serde_json::to_string(&out).ok()?;
    Some(blake3::hash(json.as_bytes()).to_hex().to_string())
}

impl DbusHandle {
    fn emit_changed(&self, what: &str) {
        let sig = Message::signal(
            &DbusPath::from(OBJECT_PATH),
            &Interface::from(INTERFACE_NAME),
            &Member::from("Changed"),
        )
        .append1(what);
        let _ = self.conn.send(sig);
    }

    pub fn update_state(
        &self,
        discord_connected: bool,
        published: Vec<PublishedActivity>,
        preview_context: Option<RenderContext>,
    ) {
        let emit = {
            let mut st = self.shared.lock();
            st.discord_connected = discord_connected;
            st.published = published;
            st.preview_context = preview_context;
            let sig = serde_json::to_string(&build_state_output(&st, false)).unwrap_or_default();
            if sig != st.last_state_sig {
                st.last_state_sig = sig;
                true
            } else {
                false
            }
        };
        if emit {
            self.emit_changed("state");
        }
    }

    pub fn update_config_error(&self, err: Option<String>) {
        let (emit_state, emit_settings) = {
            let mut st = self.shared.lock();
            st.config_error = err.clone();
            let sig = serde_json::to_string(&build_state_output(&st, false)).unwrap_or_default();
            let state_changed = sig != st.last_state_sig;
            if state_changed {
                st.last_state_sig = sig;
            }
            let settings_changed = if err.is_none() {
                let next = settings_signature(Path::new(&st.config_path));
                if next != st.last_settings_sig {
                    st.last_settings_sig = next;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            (state_changed, settings_changed)
        };
        if emit_state {
            self.emit_changed("state");
        }
        if emit_settings {
            self.emit_changed("settings");
        }
    }

    pub fn update_players_signature(&self, sig: String) {
        let emit = {
            let mut st = self.shared.lock();
            if st.last_players_sig.as_deref() != Some(sig.as_str()) {
                st.last_players_sig = Some(sig);
                true
            } else {
                false
            }
        };
        if emit {
            self.emit_changed("players");
        }
    }
}

pub fn start_server(conn: Arc<SyncConnection>) -> DbusHandle {
    let path = config_path();
    let initial_sig = settings_signature(&path);
    let mut initial = SharedState {
        config_path: path.display().to_string(),
        config_error: None,
        discord_connected: false,
        published: Vec::new(),
        last_state_sig: String::new(),
        last_settings_sig: initial_sig,
        last_players_sig: None,
        preview_context: None,
    };
    initial.last_state_sig =
        serde_json::to_string(&build_state_output(&initial, false)).unwrap_or_default();

    let shared = Arc::new(Mutex::new(initial));
    let handle = DbusHandle {
        conn: conn.clone(),
        shared: shared.clone(),
    };

    let server_conn = conn;
    let server_shared = shared;
    let _ = thread::Builder::new()
        .name("mprisence-dbus".to_string())
        .spawn(move || {
            thread_local! {
                static PENDING: RefCell<HashMap<u64, Message>> = RefCell::new(HashMap::new());
            }
            let (reply_tx, reply_rx) = mpsc::channel::<(u64, Result<String, String>)>();
            let next_id = Arc::new(AtomicU64::new(1));
            let in_flight = Arc::new(AtomicUsize::new(0));

            let mut cr = Crossroads::new();
            let iface = cr.register(INTERFACE_NAME, |b| {
                b.signal::<(String,), _>("Changed", ("what",));

                let st = server_shared.clone();
                b.method("GetState", (), ("json",), move |_, _, (): ()| {
                    let guard = st.lock();
                    let json = serde_json::to_string(&build_state_output(&guard, true))
                        .map_err(|e| json_err(e.to_string()))?;
                    Ok((json,))
                });

                let st_p = server_shared.clone();
                let reply_tx_p = reply_tx.clone();
                let next_id_p = next_id.clone();
                let in_flight_p = in_flight.clone();
                b.method_with_cr_custom::<(), (String,), _, _>(
                    "GetPlayers",
                    (),
                    ("json",),
                    move |ctx, _, (): ()| {
                        let req_id = next_id_p.fetch_add(1, Ordering::Relaxed);
                        let Ok(mut msg) = ctx.message().duplicate() else {
                            return None;
                        };
                        if let Some(serial) = ctx.message().get_serial() {
                            msg.set_serial(serial);
                        }
                        PENDING.with(|map| map.borrow_mut().insert(req_id, msg));
                        in_flight_p.fetch_add(1, Ordering::Relaxed);
                        let tx = reply_tx_p.clone();
                        let st_reply = st_p.clone();
                        let _ = thread::Builder::new()
                            .name("mprisence-players".to_string())
                            .spawn(move || {
                                let res = (|| -> Result<String, String> {
                                    let p = config_path();
                                    let cfg = load_config_fresh(&p)?;
                                    let (entries, _) = discover_players(&cfg)?;
                                    let out = players::PlayersOutput {
                                        format: 1,
                                        players: players::list_players_with_builtins(
                                            &cfg, &entries,
                                        ),
                                    };
                                    serde_json::to_string(&out).map_err(|e| e.to_string())
                                })();
                                if let Ok(ref json) = res {
                                    st_reply.lock().last_players_sig =
                                        Some(blake3::hash(json.as_bytes()).to_hex().to_string());
                                }
                                let _ = tx.send((req_id, res));
                            });
                        None
                    },
                );

                b.method("GetSettings", (), ("json",), |_, _, (): ()| {
                    let out = settings::get_settings(&config_path()).map_err(json_err)?;
                    let json = serde_json::to_string(&out).map_err(|e| json_err(e.to_string()))?;
                    Ok((json,))
                });

                b.method(
                    "SetSetting",
                    ("path", "value"),
                    ("json",),
                    |_, _, (path, value): (Vec<String>, String)| {
                        settings::set_setting(&config_path(), &path, &value).map_err(json_err)?;
                        Ok((ok_json(),))
                    },
                );

                b.method(
                    "ResetSetting",
                    ("path",),
                    ("json",),
                    |_, _, (path,): (Vec<String>,)| {
                        settings::reset_setting(&config_path(), &path).map_err(json_err)?;
                        Ok((ok_json(),))
                    },
                );

                b.method(
                    "SetPlayerShown",
                    ("id", "shown"),
                    ("json",),
                    |_, _, (id, shown): (String, bool)| {
                        let msg = players::set_player_enabled(&id, shown).map_err(json_err)?;
                        Ok((msg_json(&msg)?,))
                    },
                );

                b.method(
                    "AddPlayer",
                    ("name", "kind", "target"),
                    ("json",),
                    |_, _, (name, kind, target): (String, String, String)| {
                        let msg = match kind.as_str() {
                            "player" => players::add_source(&name, Some(&target), None),
                            "website" => players::add_source(&name, None, Some(&target)),
                            _ => Err("Kind must be 'player' or 'website'.".to_string()),
                        }
                        .map_err(json_err)?;
                        Ok((msg_json(&msg)?,))
                    },
                );

                b.method(
                    "RemoveEntry",
                    ("kind", "key"),
                    ("json",),
                    |_, _, (kind, key): (String, String)| {
                        players::remove_entry(&kind, &key).map_err(json_err)?;
                        Ok((ok_json(),))
                    },
                );

                let st_prev = server_shared.clone();
                b.method(
                    "PreviewText",
                    ("lines",),
                    ("json",),
                    move |_, _, (lines,): (Vec<String>,)| {
                        let ctx = st_prev
                            .lock()
                            .preview_context
                            .clone()
                            .unwrap_or_else(template::sample_context);
                        #[derive(Serialize)]
                        struct Out {
                            format: u8,
                            lines: Vec<template::PreviewLine>,
                        }
                        let out = Out {
                            format: 1,
                            lines: template::render_preview_lines(&lines, &ctx),
                        };
                        let json =
                            serde_json::to_string(&out).map_err(|e| json_err(e.to_string()))?;
                        Ok((json,))
                    },
                );
            });

            cr.insert(OBJECT_PATH, &[iface], ());
            let cr_cell = Mutex::new(cr);
            server_conn.start_receive(
                dbus::message::MatchRule::new_method_call(),
                Box::new(move |msg, conn| {
                    let _ = cr_cell.lock().handle_message(msg, conn);
                    true
                }),
            );
            loop {
                while let Ok((req_id, res)) = reply_rx.try_recv() {
                    in_flight.fetch_sub(1, Ordering::Relaxed);
                    if let Some(reply_to) = PENDING.with(|map| map.borrow_mut().remove(&req_id)) {
                        let msg = match res {
                            Ok(json) => reply_to.method_return().append1(json),
                            Err(err) => {
                                let cmsg = std::ffi::CString::new(err.replace('\0', ""))
                                    .unwrap_or_default();
                                reply_to.error(&"org.freedesktop.DBus.Error.Failed".into(), &cmsg)
                            }
                        };
                        let _ = server_conn.send(msg);
                    }
                }
                let timeout = if in_flight.load(Ordering::Relaxed) > 0 {
                    Duration::from_millis(20)
                } else {
                    Duration::from_secs(60)
                };
                if let Err(err) = server_conn.process(timeout) {
                    warn!("D-Bus interface loop stopped: {err}");
                    break;
                }
            }
        });

    handle
}
