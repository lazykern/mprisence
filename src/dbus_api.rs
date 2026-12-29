use std::{
    fs,
    path::Path,
    sync::{mpsc, Arc},
    thread,
};

use dbus::{
    channel::{MatchingReceiver, Sender},
    nonblock::SyncConnection,
    strings::{Interface, Member, Path as DbusPath},
    Message,
};
use dbus_crossroads::{Crossroads, MethodErr};
use parking_lot::Mutex;
use serde::Serialize;
use tokio::sync::oneshot;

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
/// Session D-Bus interface for `mprisenced`.
/// `Changed("players")` reports changes to the set of running players or their
/// shown/hidden/blocked state; track titles are not covered by it.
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
    last_players_sig: Option<String>,
    preview_context: Option<RenderContext>,
}

enum WriteOp {
    SetPlayerShown(String, bool),
    AddPlayer(String, String, String),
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
    StateOutput {
        format: 1,
        version: env!("CARGO_PKG_VERSION"),
        config_path: shared.config_path.clone(),
        config_error: shared.config_error.clone(),
        config_writable: config_is_writable(Path::new(&shared.config_path)),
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

fn msg_json(message: &str) -> Result<String, String> {
    #[derive(Serialize)]
    struct Reply<'a> {
        format: u8,
        message: &'a str,
    }
    serde_json::to_string(&Reply { format: 1, message }).map_err(|e| e.to_string())
}

impl DbusHandle {
    pub fn emit_changed(&self, what: &'static str) {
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
        let emit_state = {
            let mut st = self.shared.lock();
            st.config_error = err.clone();
            let sig = serde_json::to_string(&build_state_output(&st, false)).unwrap_or_default();
            if sig != st.last_state_sig {
                st.last_state_sig = sig;
                true
            } else {
                false
            }
        };
        if emit_state {
            self.emit_changed("state");
        }
        if err.is_none() {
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
    let mut initial = SharedState {
        config_path: path.display().to_string(),
        config_error: None,
        discord_connected: false,
        published: Vec::new(),
        last_state_sig: String::new(),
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

    let (players_tx, players_rx) = mpsc::channel::<oneshot::Sender<Result<String, String>>>();
    let _ = thread::Builder::new()
        .name("mprisence-dbus-players".to_string())
        .spawn(move || {
            while let Ok(reply) = players_rx.recv() {
                let res = (|| -> Result<String, String> {
                    let p = config_path();
                    let cfg = load_config_fresh(&p)?;
                    let (entries, _) = discover_players(&cfg)?;
                    let out = players::PlayersOutput {
                        format: 1,
                        players: players::list_players_with_builtins(&cfg, &entries),
                    };
                    serde_json::to_string(&out).map_err(|e| e.to_string())
                })();
                let _ = reply.send(res);
            }
        });

    let (writes_tx, writes_rx) =
        mpsc::channel::<(WriteOp, oneshot::Sender<Result<String, String>>)>();
    let _ = thread::Builder::new()
        .name("mprisence-dbus-writes".to_string())
        .spawn(move || {
            while let Ok((op, reply)) = writes_rx.recv() {
                let res = match op {
                    WriteOp::SetPlayerShown(id, shown) => {
                        players::set_player_enabled(&id, shown).and_then(|m| msg_json(&m))
                    }
                    WriteOp::AddPlayer(name, kind, target) => match kind.as_str() {
                        "player" => players::add_source(&name, Some(&target), None),
                        "website" => players::add_source(&name, None, Some(&target)),
                        _ => Err("Kind must be 'player' or 'website'.".to_string()),
                    }
                    .and_then(|m| msg_json(&m)),
                };
                let _ = reply.send(res);
            }
        });

    let mut cr = Crossroads::new();
    cr.set_async_support(Some((
        conn.clone(),
        Box::new(|x| {
            tokio::spawn(x);
        }),
    )));

    let iface = cr.register(INTERFACE_NAME, |b| {
        b.signal::<(String,), _>("Changed", ("what",));

        let st = shared.clone();
        b.method("GetState", (), ("json",), move |_, _, (): ()| {
            let guard = st.lock();
            let json = serde_json::to_string(&build_state_output(&guard, true))
                .map_err(|e| json_err(e.to_string()))?;
            Ok((json,))
        });

        let ptx = players_tx;
        b.method_with_cr_async("GetPlayers", (), ("json",), move |mut ctx, _, (): ()| {
            let (tx, rx) = oneshot::channel();
            let send_res = ptx.send(tx);
            async move {
                if send_res.is_err() {
                    return ctx.reply(Err(json_err("Player worker stopped.".to_string())));
                }
                let res = rx
                    .await
                    .map_err(|_| json_err("Player worker stopped.".to_string()))
                    .and_then(|r| r.map(|j| (j,)).map_err(json_err));
                ctx.reply(res)
            }
        });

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

        let wtx_s = writes_tx.clone();
        b.method_with_cr_async(
            "SetPlayerShown",
            ("id", "shown"),
            ("json",),
            move |mut ctx, _, (id, shown): (String, bool)| {
                let (tx, rx) = oneshot::channel();
                let send_res = wtx_s.send((WriteOp::SetPlayerShown(id, shown), tx));
                async move {
                    if send_res.is_err() {
                        return ctx.reply(Err(json_err("Write worker stopped.".to_string())));
                    }
                    let res = rx
                        .await
                        .map_err(|_| json_err("Write worker stopped.".to_string()))
                        .and_then(|r| r.map(|j| (j,)).map_err(json_err));
                    ctx.reply(res)
                }
            },
        );

        let wtx_a = writes_tx;
        b.method_with_cr_async(
            "AddPlayer",
            ("name", "kind", "target"),
            ("json",),
            move |mut ctx, _, (name, kind, target): (String, String, String)| {
                let (tx, rx) = oneshot::channel();
                let send_res = wtx_a.send((WriteOp::AddPlayer(name, kind, target), tx));
                async move {
                    if send_res.is_err() {
                        return ctx.reply(Err(json_err("Write worker stopped.".to_string())));
                    }
                    let res = rx
                        .await
                        .map_err(|_| json_err("Write worker stopped.".to_string()))
                        .and_then(|r| r.map(|j| (j,)).map_err(json_err));
                    ctx.reply(res)
                }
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

        let st_prev = shared.clone();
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
                let json = serde_json::to_string(&out).map_err(|e| json_err(e.to_string()))?;
                Ok((json,))
            },
        );
    });

    cr.insert(OBJECT_PATH, &[iface], ());
    let cr = Mutex::new(cr);
    conn.start_receive(
        dbus::message::MatchRule::new_method_call(),
        Box::new(move |msg, conn| {
            let _ = cr.lock().handle_message(msg, conn);
            true
        }),
    );

    handle
}
