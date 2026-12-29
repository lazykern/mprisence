use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dbus::arg::{RefArg, Variant};
use dbus::blocking::stdintf::org_freedesktop_dbus::RequestNameReply;
use dbus::blocking::Connection;
use dbus::channel::{MatchingReceiver, Sender};
use dbus::message::{MatchRule, MessageType};
use dbus::strings::{Interface, Member, Path as DbusPath};
use dbus::Message;
use dbus_crossroads::Crossroads;
use mprisence::{dbus_api, service};

use crate::ipc::{self, call_set_player_shown, UnitWatch};
use crate::model::{PlayerRow, PowerTransition, ServiceConnection, ServiceState};
use crate::single_instance::{self, TRAY_BUS_NAME, TRAY_IFACE, TRAY_OBJ_PATH};

const SNW_DEST: &str = "org.kde.StatusNotifierWatcher";
const SNW_PATH: &str = "/StatusNotifierWatcher";
const SNW_IFACE: &str = "org.kde.StatusNotifierWatcher";

const SNI_PATH: &str = "/StatusNotifierItem";
const SNI_IFACE: &str = "org.kde.StatusNotifierItem";

const MENU_PATH: &str = "/MenuBar";
const MENU_IFACE: &str = "com.canonical.dbusmenu";

const ITEM_POWER: i32 = 1;
const ITEM_SEP_1: i32 = 2;
const ITEM_NO_PLAYERS: i32 = 3;
const ITEM_SEP_2: i32 = 4;
const ITEM_OPEN: i32 = 5;
const ITEM_QUIT: i32 = 6;
const ITEM_TITLE: i32 = 7;
const ITEM_PLAYER_BASE: i32 = 100;

type PropMap = HashMap<String, Variant<Box<dyn RefArg>>>;
type MenuNode = (i32, PropMap, Vec<Variant<Box<dyn RefArg>>>);
type MenuEvent = (i32, String, Variant<Box<dyn RefArg>>, u32);

#[derive(Default)]
struct TrayModel {
    connection: ServiceConnection,
    state: Option<ServiceState>,
    players: Vec<PlayerRow>,
    transition: Option<PowerTransition>,
    revision: u32,
    menu_ids: HashMap<String, i32>,
    broken: bool,
    activation_token: Option<String>,
    quit: bool,
}

impl TrayModel {
    fn open_players(&self) -> Vec<&PlayerRow> {
        self.players.iter().filter(|p| p.running).collect()
    }

    /// What stands in the menu where the open players would be.
    fn empty_label(&self) -> &'static str {
        match self.connection {
            ServiceConnection::OlderRunning => "Older version running",
            _ => "No players open",
        }
    }

    fn discord_closed(&self) -> bool {
        self.state.as_ref().is_some_and(|s| !s.discord_connected)
    }

    fn is_on(&self) -> bool {
        self.connection.is_on()
    }

    fn is_broken_stopped(&self) -> bool {
        self.connection == ServiceConnection::Stopped && self.broken
    }

    fn power_label(&self) -> &'static str {
        match self.transition {
            Some(PowerTransition::Starting) => "Starting…",
            Some(PowerTransition::Stopping) => "Stopping…",
            None => "Show on Discord",
        }
    }

    fn tooltip_body(&self) -> String {
        match self.connection {
            ServiceConnection::Stopped => return "Off".to_string(),
            ServiceConnection::Connecting => return "Connecting".to_string(),
            ServiceConnection::OlderRunning => return "Older version running".to_string(),
            ServiceConnection::NoAnswer | ServiceConnection::Unreadable => {
                return "Not answering".to_string()
            }
            ServiceConnection::Running => {}
        }
        if let Some(act) = self.active_title() {
            return act;
        }
        if self.state.as_ref().is_some_and(|s| !s.discord_connected) {
            return "Discord closed".to_string();
        }
        "Nothing playing".to_string()
    }

    fn active_title(&self) -> Option<String> {
        let state = self.state.as_ref()?;
        let act = state
            .activities
            .iter()
            .find(|a| a.playback_state == "playing")
            .or_else(|| state.activities.first())?;
        if act.details.is_empty() {
            return None;
        }
        Some(format!("{}: {}", act.player_name, act.details))
    }

    /// A player keeps its menu id for the life of the process, so a click on an
    /// open menu reaches the player it was drawn for.
    fn assign_menu_ids(&mut self) {
        for player in &self.players {
            let next = ITEM_PLAYER_BASE + self.menu_ids.len() as i32;
            self.menu_ids.entry(player.id.clone()).or_insert(next);
        }
    }

    fn player_for_menu_id(&self, id: i32) -> Option<&PlayerRow> {
        let player_id = self
            .menu_ids
            .iter()
            .find_map(|(player, menu)| (*menu == id).then_some(player))?;
        self.players
            .iter()
            .find(|p| &p.id == player_id && p.running)
    }

    fn player_properties(&self, row: &PlayerRow) -> PropMap {
        let mut props = PropMap::new();
        let is_new = !row.shown && row.id.starts_with("new-") && !row.is_locked();
        let name = menu_text(&row.name);
        let label = if is_new { format!("{name}  new") } else { name };
        insert_str(&mut props, "label", label);
        insert_str(&mut props, "toggle-type", "checkmark");
        let blocked = row.is_locked();
        insert_i32(&mut props, "toggle-state", i32::from(row.shown && !blocked));
        let writable = self.state.as_ref().is_none_or(|s| s.config_writable);
        insert_bool(&mut props, "enabled", !blocked && writable);
        props
    }

    fn build_layout(&self, parent_id: i32) -> (u32, MenuNode) {
        if parent_id != 0 {
            return (self.revision, (parent_id, PropMap::new(), Vec::new()));
        }

        let mut root_props = PropMap::new();
        root_props.insert(
            "children-display".to_string(),
            Variant(Box::new("submenu".to_string()) as Box<dyn RefArg>),
        );

        let mut children: Vec<Variant<Box<dyn RefArg>>> = Vec::new();
        if let Some(title) = self.active_title() {
            let mut props = PropMap::new();
            insert_str(&mut props, "label", menu_text(&title));
            insert_bool(&mut props, "enabled", false);
            children.push(wrap_node(ITEM_TITLE, props));
        }

        {
            let mut props = PropMap::new();
            insert_str(&mut props, "label", self.power_label());
            insert_str(&mut props, "toggle-type", "checkmark");
            insert_i32(&mut props, "toggle-state", i32::from(self.is_on()));
            let enabled = self.transition.is_none() && !self.is_broken_stopped();
            insert_bool(&mut props, "enabled", enabled);
            children.push(wrap_node(ITEM_POWER, props));
        }

        children.push(separator_node(ITEM_SEP_1));

        let open = self.open_players();
        if open.is_empty() {
            let mut props = PropMap::new();
            insert_str(&mut props, "label", self.empty_label());
            insert_bool(&mut props, "enabled", false);
            children.push(wrap_node(ITEM_NO_PLAYERS, props));
        } else {
            for row in open {
                if let Some(&id) = self.menu_ids.get(&row.id) {
                    children.push(wrap_node(id, self.player_properties(row)));
                }
            }
        }

        children.push(separator_node(ITEM_SEP_2));

        {
            let mut props = PropMap::new();
            insert_str(&mut props, "label", "Open mprisence");
            insert_bool(&mut props, "enabled", true);
            children.push(wrap_node(ITEM_OPEN, props));
        }
        {
            let mut props = PropMap::new();
            insert_str(&mut props, "label", "Remove tray icon");
            insert_bool(&mut props, "enabled", true);
            children.push(wrap_node(ITEM_QUIT, props));
        }

        (self.revision, (0, root_props, children))
    }

    fn item_properties(&self, id: i32) -> PropMap {
        let mut out = PropMap::new();
        match id {
            0 => {
                insert_str(&mut out, "children-display", "submenu");
            }
            ITEM_TITLE => {
                if let Some(t) = self.active_title() {
                    insert_str(&mut out, "label", menu_text(&t));
                }
                insert_bool(&mut out, "enabled", false);
            }
            ITEM_POWER => {
                insert_str(&mut out, "label", self.power_label());
                insert_str(&mut out, "toggle-type", "checkmark");
                insert_i32(&mut out, "toggle-state", i32::from(self.is_on()));
                insert_bool(
                    &mut out,
                    "enabled",
                    self.transition.is_none() && !self.is_broken_stopped(),
                );
            }
            ITEM_SEP_1 | ITEM_SEP_2 => {
                insert_str(&mut out, "type", "separator");
            }
            ITEM_NO_PLAYERS => {
                insert_str(&mut out, "label", self.empty_label());
                insert_bool(&mut out, "enabled", false);
            }
            ITEM_OPEN => {
                insert_str(&mut out, "label", "Open mprisence");
                insert_bool(&mut out, "enabled", true);
            }
            ITEM_QUIT => {
                insert_str(&mut out, "label", "Remove tray icon");
                insert_bool(&mut out, "enabled", true);
            }
            other => {
                if let Some(row) = self.player_for_menu_id(other) {
                    out = self.player_properties(row);
                }
            }
        }
        out
    }
}

enum TrayAction {
    Refresh,
    /// The host's call, answered after another look at the service.
    MenuOpening(Message),
    PowerDone,
    TogglePlayer {
        id: String,
        shown: bool,
    },
    TogglePower(bool),
    Failed(String),
    OpenWindow,
    Quit,
}

pub fn run_tray() -> Result<(), String> {
    let conn = Connection::new_session()
        .map_err(|e| format!("Could not connect to session D-Bus: {e}"))?;
    if !claim_tray_name(&conn)? {
        log::info!("The tray icon is already running.");
        return Ok(());
    }
    let bus_name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    match conn.request_name(&bus_name, false, false, true) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {}
        Ok(_) => return Err(format!("Could not claim D-Bus name {bus_name}")),
        Err(e) => return Err(format!("Failed to claim D-Bus name {bus_name}: {e}")),
    }

    let model = Arc::new(Mutex::new(TrayModel {
        revision: 1,
        ..Default::default()
    }));
    let (tx, rx) = mpsc::channel::<TrayAction>();

    let mut watch = UnitWatch::default();
    let (_, retry_in) = refresh_from_service(&conn, &model, &mut watch);
    // A deadline, because every message ends the wait below early.
    let mut retry_at = retry_in.map(|d| Instant::now() + d);

    let pixmap = vec![build_logo_argb32()];
    let mut cr = Crossroads::new();

    let model_sni = model.clone();
    let tx_sni = tx.clone();
    let sni_iface = cr.register(SNI_IFACE, |b| {
        b.property("Category")
            .get(|_, _| Ok("ApplicationStatus".to_string()));
        b.property("Id").get(|_, _| Ok("mprisence".to_string()));
        b.property("Title").get(|_, _| Ok("mprisence".to_string()));
        b.property("Status").get(|_, _| Ok("Active".to_string()));
        b.property("WindowId").get(|_, _| Ok(0i32));
        b.property("IconName").get(|_, _| Ok(String::new()));
        let px = pixmap.clone();
        b.property("IconPixmap").get(move |_, _| Ok(px.clone()));
        b.property("AttentionIconName")
            .get(|_, _| Ok(String::new()));
        b.property("AttentionIconPixmap")
            .get(|_, _| Ok(Vec::<(i32, i32, Vec<u8>)>::new()));
        b.property("OverlayIconName").get(|_, _| Ok(String::new()));
        b.property("OverlayIconPixmap")
            .get(|_, _| Ok(Vec::<(i32, i32, Vec<u8>)>::new()));
        let m_tip = model_sni.clone();
        b.property("ToolTip").get(move |_, _| {
            let body = m_tip.lock().unwrap().tooltip_body();
            Ok((
                String::new(),
                Vec::<(i32, i32, Vec<u8>)>::new(),
                "mprisence".to_string(),
                body,
            ))
        });
        b.property("Menu").get(|_, _| Ok(DbusPath::from(MENU_PATH)));
        b.property("ItemIsMenu").get(|_, _| Ok(true));
        let m_token = model_sni.clone();
        b.method(
            "ProvideXdgActivationToken",
            ("token",),
            (),
            move |_, _, (token,): (String,)| {
                m_token.lock().unwrap().activation_token = Some(token);
                Ok(())
            },
        );

        let tx_act = tx_sni.clone();
        b.method(
            "Activate",
            ("x", "y"),
            (),
            move |_, _, (_x, _y): (i32, i32)| {
                let _ = tx_act.send(TrayAction::OpenWindow);
                Ok(())
            },
        );
        b.method(
            "SecondaryActivate",
            ("x", "y"),
            (),
            |_, _, (_x, _y): (i32, i32)| Ok(()),
        );
        b.method(
            "ContextMenu",
            ("x", "y"),
            (),
            |_, _, (_x, _y): (i32, i32)| Ok(()),
        );
        b.method(
            "Scroll",
            ("delta", "orientation"),
            (),
            |_, _, (_d, _o): (i32, String)| Ok(()),
        );

        b.signal::<(), _>("NewTitle", ());
        b.signal::<(), _>("NewIcon", ());
        b.signal::<(), _>("NewToolTip", ());
        b.signal::<(String,), _>("NewStatus", ("status",));
    });
    cr.insert(SNI_PATH, &[sni_iface], ());

    let model_menu = model.clone();
    let tx_menu = tx.clone();
    let menu_iface = cr.register(MENU_IFACE, |b| {
        b.property("Version").get(|_, _| Ok(3u32));
        b.property("TextDirection")
            .get(|_, _| Ok("ltr".to_string()));
        b.property("Status").get(|_, _| Ok("normal".to_string()));
        b.property("IconThemePath")
            .get(|_, _| Ok(Vec::<String>::new()));

        let m_layout = model_menu.clone();
        b.method(
            "GetLayout",
            ("parentId", "recursionDepth", "propertyNames"),
            ("revision", "layout"),
            move |_, _, (parent_id, _depth, _props): (i32, i32, Vec<String>)| {
                let guard = m_layout.lock().unwrap();
                Ok(guard.build_layout(parent_id))
            },
        );

        let m_group = model_menu.clone();
        b.method(
            "GetGroupProperties",
            ("ids", "propertyNames"),
            ("properties",),
            move |_, _, (ids, _props): (Vec<i32>, Vec<String>)| {
                let guard = m_group.lock().unwrap();
                let out: Vec<(i32, PropMap)> = ids
                    .into_iter()
                    .map(|id| (id, guard.item_properties(id)))
                    .collect();
                Ok((out,))
            },
        );

        let m_prop = model_menu.clone();
        b.method(
            "GetProperty",
            ("id", "name"),
            ("value",),
            move |_, _, (id, name): (i32, String)| {
                let guard = m_prop.lock().unwrap();
                let props = guard.item_properties(id);
                let val = props
                    .into_iter()
                    .find(|(k, _)| k == &name)
                    .map(|(_, v)| v)
                    .unwrap_or_else(|| Variant(Box::new(String::new()) as Box<dyn RefArg>));
                Ok((val,))
            },
        );

        let m_ev = model_menu.clone();
        let tx_ev = tx_menu.clone();
        b.method(
            "Event",
            ("id", "eventId", "data", "timestamp"),
            (),
            move |_, _, (id, event_id, _data, _ts): (i32, String, Variant<Box<dyn RefArg>>, u32)| {
                if event_id == "clicked" {
                    handle_menu_click(&m_ev, &tx_ev, id);
                }
                Ok(())
            },
        );

        let m_evg = model_menu.clone();
        let tx_evg = tx_menu.clone();
        b.method(
            "EventGroup",
            ("events",),
            ("idErrors",),
            move |_, _, (events,): (Vec<MenuEvent>,)| {
                for (id, event_id, _data, _ts) in events {
                    if event_id == "clicked" {
                        handle_menu_click(&m_evg, &tx_evg, id);
                    }
                }
                Ok((Vec::<i32>::new(),))
            },
        );

        b.method(
            "AboutToShow",
            ("id",),
            ("needUpdate",),
            |_, _, (_id,): (i32,)| Ok((true,)),
        );
        b.method(
            "AboutToShowGroup",
            ("ids",),
            ("updatesNeeded", "idErrors"),
            |_, _, (_ids,): (Vec<i32>,)| Ok((Vec::<i32>::new(), Vec::<i32>::new())),
        );

        b.signal::<(u32, i32), _>("LayoutUpdated", ("revision", "parent"));
        b.signal::<(Vec<(i32, PropMap)>, Vec<(i32, Vec<String>)>), _>(
            "ItemsPropertiesUpdated",
            ("updatedProps", "removedProps"),
        );
    });
    cr.insert(MENU_PATH, &[menu_iface], ());

    let tx_quit = tx_menu.clone();
    let own_iface = cr.register(TRAY_IFACE, |b| {
        b.method("Quit", (), (), move |_, _, (): ()| {
            let _ = tx_quit.send(TrayAction::Quit);
            Ok(())
        });
    });
    cr.insert(TRAY_OBJ_PATH, &[own_iface], ());

    let cr = Arc::new(Mutex::new(cr));
    let (cr_calls, model_calls, tx_calls) = (cr.clone(), model.clone(), tx.clone());
    conn.start_receive(
        MatchRule::new_method_call(),
        Box::new(move |msg, c| {
            // An older mprisence starts without any signal, so look when the person does.
            if model_calls.lock().unwrap().connection == ServiceConnection::Stopped
                && opens_menu(&msg)
            {
                let _ = tx_calls.send(TrayAction::MenuOpening(msg));
            } else {
                let _ = cr_calls.lock().unwrap().handle_message(msg, c);
            }
            true
        }),
    );

    let changed_rule = MatchRule::new()
        .with_type(MessageType::Signal)
        .with_interface(dbus_api::INTERFACE_NAME)
        .with_member("Changed")
        .with_path(dbus_api::OBJECT_PATH);
    let tx_changed = tx.clone();
    let _ = conn.add_match(changed_rule, move |_: (), _c, _m| {
        let _ = tx_changed.send(TrayAction::Refresh);
        true
    });

    let owner_rule = MatchRule::new()
        .with_type(MessageType::Signal)
        .with_sender("org.freedesktop.DBus")
        .with_interface("org.freedesktop.DBus")
        .with_member("NameOwnerChanged")
        .with_path("/org/freedesktop/DBus");
    let tx_player = tx.clone();
    let model_player = model.clone();
    ipc::watch_player_changes(&conn, move || {
        if model_player.lock().unwrap().discord_closed() {
            let _ = tx_player.send(TrayAction::Refresh);
        }
    });

    let tx_owner = tx.clone();
    let model_owner = model.clone();
    let bus_name_owner = bus_name.clone();
    let _ = conn.add_match(owner_rule, move |_: (), c, msg| {
        let (name, _old, new_owner): (Option<&str>, Option<&str>, Option<&str>) = msg.get3();
        let player_moved =
            name.is_some_and(ipc::is_player_name) && model_owner.lock().unwrap().discord_closed();
        if name == Some(service::BUS_NAME) || player_moved {
            let _ = tx_owner.send(TrayAction::Refresh);
        } else if name == Some(SNW_DEST) && new_owner.is_some_and(|s| !s.is_empty()) {
            register_with_watcher(c, &bus_name_owner);
        }
        true
    });

    let host_reg_rule = MatchRule::new()
        .with_type(MessageType::Signal)
        .with_interface(SNW_IFACE)
        .with_member("StatusNotifierHostRegistered")
        .with_path(SNW_PATH);
    let bus_name_hr = bus_name.clone();
    let _ = conn.add_match(host_reg_rule, move |_: (), c, _m| {
        register_with_watcher(c, &bus_name_hr);
        true
    });

    register_with_watcher(&conn, &bus_name);

    loop {
        let wait = if model.lock().unwrap().transition.is_some() {
            Duration::from_millis(120)
        } else {
            retry_at.map_or(Duration::from_secs(10), |at| {
                at.saturating_duration_since(Instant::now())
            })
        };
        if conn.process(wait).is_err() {
            break;
        }
        let mut needs_refresh = retry_at.is_some_and(|at| Instant::now() >= at);
        while let Ok(action) = rx.try_recv() {
            match action {
                TrayAction::Refresh => needs_refresh = true,
                TrayAction::MenuOpening(call) => {
                    let mut was = model.lock().unwrap().connection;
                    if was == ServiceConnection::Stopped {
                        let (rev, next) = refresh_from_service(&conn, &model, &mut watch);
                        retry_at = next.map(|d| Instant::now() + d);
                        let now = model.lock().unwrap().connection;
                        if std::mem::replace(&mut was, now) != now {
                            emit_layout_updated(&conn, rev);
                            emit_tooltip_updated(&conn);
                        }
                    }
                    let _ = cr.lock().unwrap().handle_message(call, &conn);
                }
                TrayAction::PowerDone => {
                    model.lock().unwrap().transition = None;
                    needs_refresh = true;
                }
                TrayAction::TogglePower(start) => {
                    let mut guard = model.lock().unwrap();
                    if guard.transition.is_none() {
                        guard.transition = Some(if start {
                            PowerTransition::Starting
                        } else {
                            PowerTransition::Stopping
                        });
                        guard.revision = guard.revision.wrapping_add(1);
                        let rev = guard.revision;
                        drop(guard);
                        emit_layout_updated(&conn, rev);

                        let tx_done = tx.clone();
                        let _ = thread::Builder::new()
                            .name("mprisence-tray-power".to_string())
                            .spawn(move || {
                                let (verb, result) = if start {
                                    ("start", ipc::start_service())
                                } else {
                                    ("stop", service::stop())
                                };
                                if let Err(err) = result {
                                    let _ = tx_done.send(TrayAction::Failed(format!(
                                        "Could not {verb}: {err}"
                                    )));
                                }
                                let _ = tx_done.send(TrayAction::PowerDone);
                            });
                    }
                }
                TrayAction::TogglePlayer { id, shown } => {
                    if let Err(err) = call_set_player_shown(&conn, &id, shown) {
                        let _ = tx.send(TrayAction::Failed(err.message()));
                    }
                    needs_refresh = true;
                }
                TrayAction::Failed(message) => {
                    let token = model.lock().unwrap().activation_token.take();
                    single_instance::spawn_or_activate_window(token.as_deref(), Some(&message));
                }
                TrayAction::OpenWindow => {
                    let token = model.lock().unwrap().activation_token.take();
                    single_instance::spawn_or_activate_window(token.as_deref(), None);
                }
                TrayAction::Quit => {
                    if let Err(err) = crate::system::remove_tray_entry() {
                        log::warn!("{err}");
                    }
                    model.lock().unwrap().quit = true;
                }
            }
        }
        if needs_refresh {
            let (rev, next) = refresh_from_service(&conn, &model, &mut watch);
            retry_at = next.map(|d| Instant::now() + d);
            emit_layout_updated(&conn, rev);
            emit_tooltip_updated(&conn);
        }
        if model.lock().unwrap().quit {
            break;
        }
    }

    Ok(())
}

/// Returns false when another tray process already has the icon.
fn claim_tray_name(conn: &Connection) -> Result<bool, String> {
    match conn.request_name(TRAY_BUS_NAME, false, false, true) {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(true),
        Ok(_) => Ok(false),
        Err(e) => Err(format!("Failed to claim D-Bus name {TRAY_BUS_NAME}: {e}")),
    }
}

/// Whether a host is telling that the menu is about to be seen.
fn opens_menu(call: &Message) -> bool {
    if call.interface().as_deref() != Some(MENU_IFACE) {
        return false;
    }
    let opened = |id: i32, event: &str| id == 0 && event == "opened";
    match call.member().as_deref() {
        Some("AboutToShow") => call.get1::<i32>() == Some(0),
        Some("AboutToShowGroup") => call.get1::<Vec<i32>>().is_some_and(|ids| ids.contains(&0)),
        Some("Event") => matches!(
            call.get2::<i32, &str>(),
            (Some(id), Some(event)) if opened(id, event)
        ),
        Some("EventGroup") => call
            .read1::<Vec<MenuEvent>>()
            .is_ok_and(|events| events.iter().any(|(id, event, ..)| opened(*id, event))),
        _ => false,
    }
}

/// dbusmenu reads a single underscore as a shortcut key.
fn menu_text(text: &str) -> String {
    text.replace('_', "__")
}

fn handle_menu_click(model: &Arc<Mutex<TrayModel>>, tx: &mpsc::Sender<TrayAction>, id: i32) {
    match id {
        ITEM_POWER => {
            let start = !model.lock().unwrap().is_on();
            let _ = tx.send(TrayAction::TogglePower(start));
        }
        ITEM_OPEN => {
            let _ = tx.send(TrayAction::OpenWindow);
        }
        ITEM_QUIT => {
            let _ = tx.send(TrayAction::Quit);
        }
        other => {
            let guard = model.lock().unwrap();
            if let Some(row) = guard.player_for_menu_id(other) {
                if !row.is_locked() {
                    let _ = tx.send(TrayAction::TogglePlayer {
                        id: row.id.clone(),
                        shown: !row.shown,
                    });
                }
            }
        }
    }
}

fn refresh_from_service(
    conn: &Connection,
    model: &Arc<Mutex<TrayModel>>,
    watch: &mut UnitWatch,
) -> (u32, Option<Duration>) {
    let fetched = ipc::fetch(conn, &service::runs_without_a_name, watch, Instant::now());
    let broken = ipc::read_config_file(fetched.state.as_ref())
        .broken
        .is_some();
    let mut guard = model.lock().unwrap();
    guard.connection = fetched.connection;
    guard.state = fetched.state;
    if let Some(players) = fetched.players {
        guard.players = players;
    }
    guard.broken = broken;
    guard.assign_menu_ids();
    guard.revision = guard.revision.wrapping_add(1);
    (guard.revision, fetched.retry_in)
}

fn register_with_watcher(conn: &Connection, bus_name: &str) {
    let proxy = conn.with_proxy(SNW_DEST, SNW_PATH, Duration::from_secs(2));
    let _ = proxy.method_call::<(), _, _, _>(SNW_IFACE, "RegisterStatusNotifierItem", (bus_name,));
}

fn emit_layout_updated(conn: &Connection, revision: u32) {
    let sig = Message::signal(
        &DbusPath::from(MENU_PATH),
        &Interface::from(MENU_IFACE),
        &Member::from("LayoutUpdated"),
    )
    .append2(revision, 0i32);
    let _ = conn.send(sig);
}

fn emit_tooltip_updated(conn: &Connection) {
    let sig = Message::signal(
        &DbusPath::from(SNI_PATH),
        &Interface::from(SNI_IFACE),
        &Member::from("NewToolTip"),
    );
    let _ = conn.send(sig);
}

fn insert_str(map: &mut PropMap, key: &str, value: impl Into<String>) {
    map.insert(
        key.to_string(),
        Variant(Box::new(value.into()) as Box<dyn RefArg>),
    );
}

fn insert_bool(map: &mut PropMap, key: &str, value: bool) {
    map.insert(key.to_string(), Variant(Box::new(value) as Box<dyn RefArg>));
}

fn insert_i32(map: &mut PropMap, key: &str, value: i32) {
    map.insert(key.to_string(), Variant(Box::new(value) as Box<dyn RefArg>));
}

fn separator_node(id: i32) -> Variant<Box<dyn RefArg>> {
    let mut props = PropMap::new();
    insert_str(&mut props, "type", "separator");
    wrap_node(id, props)
}

fn wrap_node(id: i32, props: PropMap) -> Variant<Box<dyn RefArg>> {
    let node: MenuNode = (id, props, Vec::new());
    Variant(Box::new(node) as Box<dyn RefArg>)
}

/// Rasterize the 27x27 pixel-art mprisence logo from mockup A8 into ARGB32 bytes.
pub fn build_logo_argb32() -> (i32, i32, Vec<u8>) {
    const SIZE: usize = 27;
    let mut buf = vec![0u8; SIZE * SIZE * 4];
    let mut fill = |x0: usize, y0: usize, w: usize, h: usize, r: u8, g: u8, b: u8| {
        for y in y0..(y0 + h).min(SIZE) {
            for x in x0..(x0 + w).min(SIZE) {
                let i = (y * SIZE + x) * 4;
                buf[i] = 255;
                buf[i + 1] = r;
                buf[i + 2] = g;
                buf[i + 3] = b;
            }
        }
    };

    // White border shape
    fill(0, 1, 1, 23, 255, 255, 255);
    fill(1, 0, 24, 24, 255, 255, 255);
    fill(25, 1, 1, 23, 255, 255, 255);

    // Black titlebar and body
    fill(1, 1, 24, 3, 0, 0, 0);
    fill(1, 6, 24, 18, 0, 0, 0);

    // Window dots in titlebar
    fill(3, 2, 2, 1, 255, 255, 255);
    fill(6, 2, 2, 1, 255, 255, 255);
    fill(9, 2, 2, 1, 255, 255, 255);

    // Green music note (#47a665)
    let (nr, ng, nb) = (0x47, 0xa6, 0x65);
    fill(15, 9, 4, 7, nr, ng, nb);
    fill(14, 16, 4, 3, nr, ng, nb);
    fill(11, 12, 6, 1, nr, ng, nb);
    fill(10, 12, 3, 8, nr, ng, nb);
    fill(8, 17, 4, 3, nr, ng, nb);
    fill(7, 18, 1, 1, nr, ng, nb);

    // Green status dot bottom-right
    fill(23, 21, 2, 1, nr, ng, nb);
    fill(22, 22, 4, 1, nr, ng, nb);
    fill(21, 23, 6, 2, nr, ng, nb);
    fill(22, 25, 4, 1, nr, ng, nb);
    fill(23, 26, 2, 1, nr, ng, nb);

    (SIZE as i32, SIZE as i32, buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(id: &str, name: &str) -> PlayerRow {
        PlayerRow {
            id: id.into(),
            name: name.into(),
            running: true,
            shown: true,
            ..Default::default()
        }
    }

    fn model(players: Vec<PlayerRow>) -> TrayModel {
        let mut model = TrayModel {
            connection: ServiceConnection::Running,
            players,
            ..Default::default()
        };
        model.assign_menu_ids();
        model
    }

    fn label(model: &TrayModel, id: i32) -> Option<String> {
        model
            .item_properties(id)
            .get("label")
            .and_then(|v| v.0.as_str().map(str::to_owned))
    }

    #[test]
    fn a_menu_id_stays_with_its_player_when_the_list_changes() {
        let mut model = model(vec![player("player:a", "A"), player("player:b", "B")]);
        let b = model.menu_ids["player:b"];

        model.players = vec![player("player:c", "C"), player("player:b", "B")];
        model.assign_menu_ids();
        assert_eq!(label(&model, b).as_deref(), Some("B"));

        model.players = vec![player("player:a", "A")];
        model.assign_menu_ids();
        assert_eq!(model.player_for_menu_id(b), None);
        assert_eq!(model.menu_ids["player:b"], b);
    }

    #[test]
    fn a_player_with_online_music_off_can_still_be_unticked() {
        let mut row = player("player:spotify", "Spotify");
        row.blocked_option = Some("allow_streaming".into());
        let model = model(vec![row]);
        let id = model.menu_ids["player:spotify"];
        let props = model.item_properties(id);
        assert_eq!(props["enabled"].0.as_i64(), Some(1));
        assert_eq!(props["toggle-state"].0.as_i64(), Some(1));
    }

    #[test]
    fn a_website_with_detection_off_is_not_marked_new() {
        let mut row = player("new-web:radio.test", "radio.test");
        row.shown = false;
        row.blocked_option = Some("web_player_enabled".into());
        let model = model(vec![row]);
        let id = model.menu_ids["new-web:radio.test"];
        assert_eq!(label(&model, id).as_deref(), Some("radio.test"));
        let props = model.item_properties(id);
        assert_eq!(props["enabled"].0.as_i64(), Some(0));
    }

    #[test]
    fn underscores_are_doubled_in_menu_labels_only() {
        let mut model = model(vec![player("player:a", "my_player")]);
        model.state = Some(ServiceState {
            discord_connected: true,
            activities: vec![crate::model::ActivityInfo {
                player_name: "my_player".into(),
                details: "a_b".into(),
                ..Default::default()
            }],
            ..Default::default()
        });
        let id = model.menu_ids["player:a"];
        assert_eq!(label(&model, id).as_deref(), Some("my__player"));
        assert_eq!(
            label(&model, ITEM_TITLE).as_deref(),
            Some("my__player: a__b")
        );
        assert_eq!(model.tooltip_body(), "my_player: a_b");
    }

    #[test]
    fn the_switch_is_disabled_when_a_broken_config_keeps_mprisence_off() {
        let mut model = TrayModel {
            connection: ServiceConnection::Stopped,
            broken: true,
            ..Default::default()
        };
        assert!(model.is_broken_stopped());
        let enabled = |m: &TrayModel| m.item_properties(ITEM_POWER)["enabled"].0.as_u64();
        assert_eq!(enabled(&model), Some(0));
        model.broken = false;
        assert_eq!(enabled(&model), Some(1));
    }
}
