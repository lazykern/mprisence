use std::{
    collections::{HashMap, HashSet},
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
        backup::{self, RestoreUndo},
        config_error_with_line,
        edit::config_path,
        load_config_from_file, settings, undo, ConfigManager,
    },
    discord::{DiscordActivityStatus, DiscordUser},
    image_check, pattern_test,
    player::listing::discover_players,
    players,
    presence::PublishedActivity,
    template::{self, RenderContext},
};

pub const OBJECT_PATH: &str = "/io/github/lazykern/mprisence";
/// Session D-Bus interface for `mprisenced`.
/// `Changed("players")` reports changes to the set of running players, their
/// playback state or their shown/hidden/blocked state. Track titles are not covered.
pub const INTERFACE_NAME: &str = "io.github.lazykern.mprisence1";

#[derive(Debug, Clone, Serialize)]
pub struct ActivitySnapshot {
    pub player_id: String,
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
    /// Discord's latest response to SET_ACTIVITY ("waiting", "accepted", or "refused").
    pub discord_status: Option<String>,
    pub discord_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StateOutput {
    pub format: u8,
    pub version: &'static str,
    pub config_path: String,
    pub config_error: Option<String>,
    pub config_error_line: Option<usize>,
    pub config_writable: bool,
    pub last_backup_path: Option<String>,
    pub restore_undo_available: bool,
    pub discord_connected: bool,
    /// Display name and optional avatar link from Discord's READY frame, when connected.
    pub discord_user: Option<DiscordUser>,
    pub activities: Vec<ActivitySnapshot>,
}

struct SharedState {
    config_path: String,
    config_error: Option<String>,
    config_error_line: Option<usize>,
    last_backup_path: Option<String>,
    restore_undo: Option<RestoreUndo>,
    discord_connected: bool,
    discord_user: Option<DiscordUser>,
    published: Vec<PublishedActivity>,
    last_state_sig: String,
    last_players_sig: Option<String>,
    preview_contexts: HashMap<String, RenderContext>,
    preview_order: Vec<String>,
    seen_players: HashSet<String>,
    /// Reasons by player bus name.
    not_shown: HashMap<String, &'static str>,
}

enum PlayerOp {
    GetPlayers,
    TestPattern(String, String),
}

enum WriteOp {
    SetSetting(Vec<String>, String),
    SetSettings(Vec<(Vec<String>, String)>),
    ResetSetting(Vec<String>),
    RemoveEntry(String, String),
    UndoWrite(String, Vec<(Vec<String>, String)>),
    BackupConfig,
    RestoreDefaults,
    UndoRestoreDefaults,
    SetPlayerShown(String, bool),
    AllowAndShowPlayer(String),
    AddPlayer(String, String, String, Option<String>, Option<String>),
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
    let (discord_status, discord_error) = match &p.discord_status {
        Some(DiscordActivityStatus::Waiting) => (Some("waiting".to_string()), None),
        Some(DiscordActivityStatus::Accepted) => (Some("accepted".to_string()), None),
        Some(DiscordActivityStatus::Refused(reason)) => {
            (Some("refused".to_string()), Some(reason.clone()))
        }
        None => (None, None),
    };
    ActivitySnapshot {
        player_id: p.player_id.clone(),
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
        discord_status,
        discord_error,
    }
}

fn build_state_output(shared: &SharedState, live_position: bool) -> StateOutput {
    let path = Path::new(&shared.config_path);
    let restore_undo_available = shared
        .restore_undo
        .as_ref()
        .is_some_and(|u| backup::can_undo_restore(path, u));
    StateOutput {
        format: 1,
        version: env!("CARGO_PKG_VERSION"),
        config_path: shared.config_path.clone(),
        config_error: shared.config_error.clone(),
        config_error_line: shared.config_error_line,
        config_writable: config_is_writable(path),
        last_backup_path: shared.last_backup_path.clone(),
        restore_undo_available,
        discord_connected: shared.discord_connected,
        discord_user: shared.discord_user.clone(),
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

#[derive(Serialize)]
struct WrittenReply {
    format: u8,
    ok: bool,
    /// What `UndoWrite` takes. The service keeps no copy.
    #[serde(skip_serializing_if = "Option::is_none")]
    undo: Option<String>,
}

fn written_json(undo: Option<String>) -> Result<String, String> {
    to_json(&WrittenReply {
        format: 1,
        ok: true,
        undo,
    })
}

fn to_json<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}

fn opt_non_empty(s: String) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

async fn wait_worker(
    rx: oneshot::Receiver<Result<String, String>>,
    stopped_msg: &'static str,
) -> Result<(String,), MethodErr> {
    rx.await
        .map_err(|_| json_err(stopped_msg.to_string()))
        .and_then(|r| r.map(|j| (j,)).map_err(json_err))
}

macro_rules! async_write_method {
    ($b:expr, $tx:expr, $name:expr, $in_args:expr, $ty:ty, |$args:pat_param| $op:expr) => {{
        let wtx = $tx.clone();
        $b.method_with_cr_async($name, $in_args, ("json",), move |mut ctx, _, $args: $ty| {
            let (tx, rx) = oneshot::channel();
            let send_res = wtx.send(($op, tx));
            async move {
                if send_res.is_err() {
                    return ctx.reply(Err(json_err("Write worker stopped.".to_string())));
                }
                ctx.reply(wait_worker(rx, "Write worker stopped.").await)
            }
        });
    }};
}

#[derive(Serialize)]
struct AddPlayerReply {
    format: u8,
    key: String,
    id: String,
    created: bool,
    already_exists: bool,
    message: String,
}

#[derive(Serialize)]
struct SetShownReply {
    format: u8,
    key: String,
    id: String,
    message: String,
}

#[derive(Serialize)]
struct AllowAndShowReply {
    format: u8,
    key: String,
    id: String,
    added_rule: Option<String>,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    undo: Option<String>,
}

#[derive(Serialize)]
struct BackupReply {
    format: u8,
    backup_path: Option<String>,
}

#[derive(Serialize)]
struct RestoreDefaultsReply {
    format: u8,
    backup_path: Option<String>,
    can_undo: bool,
}

#[derive(Serialize)]
struct UndoRestoreReply {
    format: u8,
    ok: bool,
    restored_from: Option<String>,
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

    pub fn record_seen_players(&self, ids: impl IntoIterator<Item = String>) {
        let mut st = self.shared.lock();
        st.seen_players.extend(ids);
    }

    pub fn update_state(
        &self,
        discord_connected: bool,
        discord_user: Option<DiscordUser>,
        published: Vec<PublishedActivity>,
        preview_contexts: Vec<RenderContext>,
        not_shown: HashMap<String, &'static str>,
    ) {
        let (emit, players_changed) = {
            let mut st = self.shared.lock();
            let players_changed = st.not_shown != not_shown;
            st.not_shown = not_shown;
            st.discord_connected = discord_connected;
            st.discord_user = if discord_connected {
                discord_user
            } else {
                None
            };
            st.published = published;
            st.preview_contexts.clear();
            st.preview_order.clear();
            for ctx in preview_contexts {
                let id = ctx.player_id.clone();
                st.seen_players.insert(id.clone());
                st.preview_order.push(id.clone());
                st.preview_contexts.insert(id, ctx);
            }
            let sig = serde_json::to_string(&build_state_output(&st, false)).unwrap_or_default();
            if sig != st.last_state_sig {
                st.last_state_sig = sig;
                (true, players_changed)
            } else {
                (false, players_changed)
            }
        };
        if emit {
            self.emit_changed("state");
        }
        if players_changed {
            self.emit_changed("players");
        }
    }

    pub fn update_config_error(&self, err: Option<(String, Option<usize>)>) {
        let is_clear = err.is_none();
        let emit_state = {
            let mut st = self.shared.lock();
            match err {
                Some((msg, line)) => {
                    st.config_error = Some(msg);
                    st.config_error_line = line;
                }
                None => {
                    st.config_error = None;
                    st.config_error_line = None;
                }
            }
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
        if is_clear {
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

#[derive(Serialize)]
struct PreviewOutput {
    format: u8,
    source: &'static str,
    is_live: bool,
    player_id: Option<String>,
    lines: Vec<template::PreviewLine>,
}

fn build_preview(shared: &SharedState, player_id: Option<&str>, lines: &[String]) -> PreviewOutput {
    let requested = player_id.map(str::trim).filter(|s| !s.is_empty());
    let (ctx, is_live, used_id) = match requested {
        Some(pid) => match shared.preview_contexts.get(pid) {
            Some(live) => (live.clone(), true, Some(pid.to_string())),
            None => (
                template::sample_context_for_player(Some(pid)),
                false,
                Some(pid.to_string()),
            ),
        },
        None => {
            if let Some(first_id) = shared.preview_order.first() {
                if let Some(live) = shared.preview_contexts.get(first_id) {
                    (live.clone(), true, Some(first_id.clone()))
                } else {
                    (template::sample_context(), false, None)
                }
            } else {
                (template::sample_context(), false, None)
            }
        }
    };
    PreviewOutput {
        format: 1,
        source: if is_live { "live" } else { "example" },
        is_live,
        player_id: used_id,
        lines: template::render_preview_lines(lines, &ctx),
    }
}

pub fn start_server(conn: Arc<SyncConnection>, cfg_manager: Arc<ConfigManager>) -> DbusHandle {
    let path = config_path();
    let mut initial = SharedState {
        config_path: path.display().to_string(),
        config_error: None,
        config_error_line: None,
        last_backup_path: None,
        restore_undo: None,
        discord_connected: false,
        discord_user: None,
        published: Vec::new(),
        last_state_sig: String::new(),
        last_players_sig: None,
        preview_contexts: HashMap::new(),
        preview_order: Vec::new(),
        seen_players: HashSet::new(),
        not_shown: HashMap::new(),
    };
    initial.last_state_sig =
        serde_json::to_string(&build_state_output(&initial, false)).unwrap_or_default();

    let shared = Arc::new(Mutex::new(initial));
    let handle = DbusHandle {
        conn: conn.clone(),
        shared: shared.clone(),
    };

    let (players_tx, players_rx) =
        mpsc::channel::<(PlayerOp, oneshot::Sender<Result<String, String>>)>();
    let cfg_players = cfg_manager.clone();
    let shared_players = shared.clone();
    let _ = thread::Builder::new()
        .name("mprisence-dbus-players".to_string())
        .spawn(move || {
            while let Ok((op, reply)) = players_rx.recv() {
                let res = (|| -> Result<String, String> {
                    let p = config_path();
                    let (cfg, config_error, config_error_line) = match load_config_from_file(&p) {
                        Ok(c) => (c, None, None),
                        Err(err) => {
                            let (msg, line) = config_error_with_line(&p, &err);
                            (cfg_players.snapshot(), Some(msg), line)
                        }
                    };
                    let (entries, _) = discover_players(&cfg)?;
                    let mut not_shown = HashMap::new();
                    let seen_snapshot = {
                        let mut st = shared_players.lock();
                        for entry in entries
                            .iter()
                            .filter(|e| !e.is_duplicate && !e.is_suppressed)
                        {
                            let id = players::source_id_for_listed(&cfg, &entries, entry);
                            if let Some(reason) = st.not_shown.get(&entry.player_bus_name) {
                                not_shown.insert(id.clone(), *reason);
                            }
                            st.seen_players.insert(id);
                        }
                        st.seen_players.clone()
                    };
                    match op {
                        PlayerOp::GetPlayers => {
                            let mut items = players::list_players_with_builtins_and_seen(
                                &cfg,
                                &entries,
                                Some(&seen_snapshot),
                            );
                            players::set_not_shown_reasons(&mut items, &not_shown);
                            let out = players::PlayersOutput {
                                format: 1,
                                players: items,
                                config_error,
                                config_error_line,
                            };
                            to_json(&out)
                        }
                        PlayerOp::TestPattern(kind, pattern) => {
                            let out = pattern_test::test_pattern(&cfg, &entries, &kind, &pattern)?;
                            to_json(&out)
                        }
                    }
                })();
                let _ = reply.send(res);
            }
        });

    let (writes_tx, writes_rx) =
        mpsc::channel::<(WriteOp, oneshot::Sender<Result<String, String>>)>();
    let shared_writes = shared.clone();
    let _ = thread::Builder::new()
        .name("mprisence-dbus-writes".to_string())
        .spawn(move || {
            while let Ok((op, reply)) = writes_rx.recv() {
                let res = match op {
                    WriteOp::SetSetting(path, value) => {
                        settings::set_setting(&config_path(), &path, &value).and_then(written_json)
                    }
                    WriteOp::SetSettings(changes) => {
                        settings::set_settings(&config_path(), &changes).and_then(written_json)
                    }
                    WriteOp::ResetSetting(path) => {
                        settings::reset_setting(&config_path(), &path).and_then(written_json)
                    }
                    WriteOp::RemoveEntry(kind, key) => {
                        players::remove_entry(&kind, &key).and_then(written_json)
                    }
                    WriteOp::UndoWrite(token, changes) => {
                        undo::undo(&config_path(), &token, &changes).map(|_| ok_json())
                    }
                    WriteOp::BackupConfig => backup::backup_config(&config_path()).and_then(|p| {
                        let backup_path = p.map(|x| x.display().to_string());
                        if backup_path.is_some() {
                            shared_writes.lock().last_backup_path = backup_path.clone();
                        }
                        to_json(&BackupReply {
                            format: 1,
                            backup_path,
                        })
                    }),
                    WriteOp::RestoreDefaults => {
                        backup::restore_defaults(&config_path()).and_then(|outcome| {
                            let backup_path = outcome.backup_path.map(|x| x.display().to_string());
                            {
                                let mut st = shared_writes.lock();
                                if backup_path.is_some() {
                                    st.last_backup_path = backup_path.clone();
                                }
                                st.restore_undo = Some(outcome.undo);
                            }
                            to_json(&RestoreDefaultsReply {
                                format: 1,
                                backup_path,
                                can_undo: true,
                            })
                        })
                    }
                    WriteOp::UndoRestoreDefaults => {
                        let undo = shared_writes.lock().restore_undo.clone();
                        match undo {
                            None => Err("No restore to undo.".to_string()),
                            Some(u) => {
                                backup::undo_restore_defaults(&config_path(), &u).and_then(|_| {
                                    shared_writes.lock().restore_undo = None;
                                    to_json(&UndoRestoreReply {
                                        format: 1,
                                        ok: true,
                                        restored_from: u
                                            .backup_path
                                            .map(|p| p.display().to_string()),
                                    })
                                })
                            }
                        }
                    }
                    WriteOp::SetPlayerShown(id, shown) => {
                        players::set_player_enabled_with_key(&id, shown).and_then(|r| {
                            to_json(&SetShownReply {
                                format: 1,
                                key: r.key,
                                id: r.id,
                                message: r.message,
                            })
                        })
                    }
                    WriteOp::AllowAndShowPlayer(id) => players::allow_and_show_player(&id)
                        .and_then(|r| {
                            to_json(&AllowAndShowReply {
                                format: 1,
                                key: r.key,
                                id: r.id,
                                added_rule: r.added_rule,
                                message: r.message,
                                undo: r.undo,
                            })
                        }),
                    WriteOp::AddPlayer(name, kind, target, icon, app_id) => match kind.as_str() {
                        "player" => players::add_source_with_details(
                            &name,
                            Some(&target),
                            None,
                            icon.as_deref(),
                            app_id.as_deref(),
                        ),
                        "website" => players::add_source_with_details(
                            &name,
                            None,
                            Some(&target),
                            icon.as_deref(),
                            app_id.as_deref(),
                        ),
                        _ => Err("Kind must be 'player' or 'website'.".to_string()),
                    }
                    .and_then(|r| {
                        to_json(&AddPlayerReply {
                            format: 1,
                            key: r.key,
                            id: r.id,
                            created: r.created,
                            already_exists: r.already_exists,
                            message: r.message,
                        })
                    }),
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
            let json = to_json(&build_state_output(&guard, true)).map_err(json_err)?;
            Ok((json,))
        });

        let ptx = players_tx.clone();
        b.method_with_cr_async("GetPlayers", (), ("json",), move |mut ctx, _, (): ()| {
            let (tx, rx) = oneshot::channel();
            let send_res = ptx.send((PlayerOp::GetPlayers, tx));
            async move {
                if send_res.is_err() {
                    return ctx.reply(Err(json_err("Player worker stopped.".to_string())));
                }
                ctx.reply(wait_worker(rx, "Player worker stopped.").await)
            }
        });

        let ptx_pat = players_tx;
        b.method_with_cr_async(
            "TestPattern",
            ("kind", "pattern"),
            ("json",),
            move |mut ctx, _, (kind, pattern): (String, String)| {
                let (tx, rx) = oneshot::channel();
                let send_res = ptx_pat.send((PlayerOp::TestPattern(kind, pattern), tx));
                async move {
                    if send_res.is_err() {
                        return ctx.reply(Err(json_err("Player worker stopped.".to_string())));
                    }
                    ctx.reply(wait_worker(rx, "Player worker stopped.").await)
                }
            },
        );

        b.method_with_cr_async(
            "CheckImageUrl",
            ("url",),
            ("json",),
            |mut ctx, _, (url,): (String,)| async move {
                let out = image_check::check_image_url(&url).await;
                let res = to_json(&out).map(|j| (j,)).map_err(json_err);
                ctx.reply(res)
            },
        );

        let cfg_get = cfg_manager.clone();
        b.method("GetSettings", (), ("json",), move |_, _, (): ()| {
            let fallback = cfg_get.snapshot();
            let out = settings::get_settings_with_fallback(&config_path(), &fallback)
                .map_err(json_err)?;
            let json = to_json(&out).map_err(json_err)?;
            Ok((json,))
        });

        async_write_method!(
            b,
            writes_tx,
            "SetSetting",
            ("path", "value"),
            (Vec<String>, String),
            |(path, value)| WriteOp::SetSetting(path, value)
        );
        async_write_method!(
            b,
            writes_tx,
            "SetSettings",
            ("changes",),
            (Vec<(Vec<String>, String)>,),
            |(changes,)| WriteOp::SetSettings(changes)
        );
        async_write_method!(
            b,
            writes_tx,
            "ResetSetting",
            ("path",),
            (Vec<String>,),
            |(path,)| WriteOp::ResetSetting(path)
        );
        async_write_method!(
            b,
            writes_tx,
            "UndoWrite",
            ("token", "changes"),
            (String, Vec<(Vec<String>, String)>),
            |(token, changes)| WriteOp::UndoWrite(token, changes)
        );
        async_write_method!(b, writes_tx, "BackupConfig", (), (), |()| {
            WriteOp::BackupConfig
        });
        async_write_method!(b, writes_tx, "RestoreDefaults", (), (), |()| {
            WriteOp::RestoreDefaults
        });
        async_write_method!(b, writes_tx, "UndoRestoreDefaults", (), (), |()| {
            WriteOp::UndoRestoreDefaults
        });
        async_write_method!(
            b,
            writes_tx,
            "SetPlayerShown",
            ("id", "shown"),
            (String, bool),
            |(id, shown)| WriteOp::SetPlayerShown(id, shown)
        );
        async_write_method!(
            b,
            writes_tx,
            "AllowAndShowPlayer",
            ("id",),
            (String,),
            |(id,)| WriteOp::AllowAndShowPlayer(id)
        );
        async_write_method!(
            b,
            writes_tx,
            "AddPlayer",
            ("name", "kind", "target"),
            (String, String, String),
            |(name, kind, target)| WriteOp::AddPlayer(name, kind, target, None, None)
        );
        async_write_method!(
            b,
            writes_tx,
            "AddPlayerWithDetails",
            ("name", "kind", "target", "icon", "app_id"),
            (String, String, String, String, String),
            |(name, kind, target, icon, app_id)| {
                WriteOp::AddPlayer(
                    name,
                    kind,
                    target,
                    opt_non_empty(icon),
                    opt_non_empty(app_id),
                )
            }
        );
        async_write_method!(
            b,
            writes_tx,
            "RemoveEntry",
            ("kind", "key"),
            (String, String),
            |(kind, key)| WriteOp::RemoveEntry(kind, key)
        );

        let st_prev = shared.clone();
        b.method(
            "PreviewText",
            ("lines",),
            ("json",),
            move |_, _, (lines,): (Vec<String>,)| {
                let out = build_preview(&st_prev.lock(), None, &lines);
                let json = to_json(&out).map_err(json_err)?;
                Ok((json,))
            },
        );

        let st_prev_p = shared.clone();
        b.method(
            "PreviewTextForPlayer",
            ("player_id", "lines"),
            ("json",),
            move |_, _, (player_id, lines): (String, Vec<String>)| {
                let out = build_preview(&st_prev_p.lock(), Some(&player_id), &lines);
                let json = to_json(&out).map_err(json_err)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_discord_activity_status_to_state_fields() {
        let base = PublishedActivity {
            player_id: "player:vlc".into(),
            player_name: "VLC".into(),
            activity_type: "listening".into(),
            details: "Song".into(),
            state: "Artist".into(),
            large_text: String::new(),
            small_text: String::new(),
            cover_url: None,
            position_base_ms: None,
            position_at: None,
            duration_ms: None,
            playback_state: "playing".into(),
            discord_status: Some(DiscordActivityStatus::Waiting),
        };
        let waiting = activity_from_published(&base, false);
        assert_eq!(waiting.discord_status.as_deref(), Some("waiting"));
        assert_eq!(waiting.discord_error, None);

        let mut acc = base.clone();
        acc.discord_status = Some(DiscordActivityStatus::Accepted);
        let accepted = activity_from_published(&acc, false);
        assert_eq!(accepted.discord_status.as_deref(), Some("accepted"));
        assert_eq!(accepted.discord_error, None);

        let mut refu = base;
        refu.discord_status = Some(DiscordActivityStatus::Refused("Unknown app".into()));
        let refused = activity_from_published(&refu, false);
        assert_eq!(refused.discord_status.as_deref(), Some("refused"));
        assert_eq!(refused.discord_error.as_deref(), Some("Unknown app"));
    }
}
