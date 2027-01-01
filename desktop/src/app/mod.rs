pub mod card;
pub mod forms;
pub mod players;
mod rows;
pub mod search;
mod settings;
mod status;
mod view;

pub use view::{Tab, View};

use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use self::forms::{Saved, Undo};
use dbus::blocking::Connection;
use egui::{Context, Ui};

use crate::cover::CoverCache;
use crate::icons::Icons;
use crate::ipc::{BackendClient, BackendCommand, BackendEvent};
use crate::model::{
    AppSnapshot, ColorScheme, PowerTransition, ServiceConnection, UiAction, EXTENSION_URL,
};
use crate::portal::{read_initial_theme, PortalEvent, PortalWatcher};
use crate::single_instance::InstanceGuard;
use crate::store;

const BROWSER_HELP_URL: &str = "https://github.com/lazykern/mprisence#bridge--extension";

fn tray_note_marker() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join("mprisence-desktop").join("tray-note-closed"))
}

/// Nothing announces an older mprisence that starts while this says Off, so the
/// app asks again when the person looks.
fn look_again(view: &View, backend: &BackendClient) {
    if view.skip_close_guard {
        return;
    }
    if view.snapshot.connection == ServiceConnection::Stopped {
        backend.send(BackendCommand::Refresh);
    }
}

pub struct DesktopApp {
    view: View,
    backend: BackendClient,
    backend_rx: mpsc::Receiver<BackendEvent>,
    _portal: PortalWatcher,
    portal_rx: mpsc::Receiver<PortalEvent>,
    instance: Option<InstanceGuard>,
    last_tick: Instant,
    /// Whether the window had focus and which page it showed, one frame ago.
    seen: Option<(bool, (Tab, egui::Id, bool))>,
    close: Option<Box<dyn FnMut()>>,
}

impl DesktopApp {
    pub fn new(ctx: &Context, instance: Option<InstanceGuard>, message: Option<String>) -> Self {
        crate::fonts::install_fonts(ctx);

        let (backend_tx, backend_rx) = mpsc::channel();
        let wake_b = {
            let c = ctx.clone();
            Arc::new(move || c.request_repaint())
        };
        let backend = BackendClient::spawn(backend_tx, wake_b);
        backend.send(BackendCommand::RepairBrowserBridge);
        backend.send(BackendCommand::RepairAppMenu);
        backend.send(BackendCommand::ReadStartup);

        let (portal_tx, portal_rx) = mpsc::channel();
        let wake_p = {
            let c = ctx.clone();
            Arc::new(move || c.request_repaint())
        };
        let portal = PortalWatcher::spawn(portal_tx, wake_p);

        let mut snapshot = AppSnapshot {
            status_message: message,
            tray_note_closed: tray_note_marker().is_some_and(|p| p.exists()),
            appimage: mprisence::appimage::path(),
            ..Default::default()
        };
        snapshot.theme = Connection::new_session()
            .ok()
            .and_then(|c| read_initial_theme(&c, Duration::from_millis(300)))
            .unwrap_or(ColorScheme::Light);

        Self {
            close: None,
            view: View::new(snapshot),
            backend,
            backend_rx,
            _portal: portal,
            portal_rx,
            instance,
            last_tick: Instant::now(),
            seen: None,
        }
    }

    /// Reads this computer's icon theme and asks the service for web pictures.
    /// Without it only the built-in icons show, which is what UI tests want.
    pub fn use_desktop_pictures(&mut self, ctx: &Context) {
        Icons::desktop().install(ctx);
        self.view.cover_cache = CoverCache::default();
    }

    pub fn on_close(&mut self, close: impl FnMut() + 'static) {
        self.close = Some(Box::new(close));
    }

    fn drain_events(&mut self) {
        if let Some(guard) = self.instance.as_ref() {
            while let Some(request) = guard.try_recv_activate() {
                look_again(&self.view, &self.backend);
                if let Some(message) = request.message {
                    self.view.snapshot.status_message = Some(message);
                }
            }
        }

        while let Ok(ev) = self.portal_rx.try_recv() {
            match ev {
                PortalEvent::Theme(scheme) => self.view.snapshot.theme = scheme,
                PortalEvent::Tray(tray) => self.view.snapshot.tray = tray,
                PortalEvent::TrayRunning(running) => {
                    self.view.snapshot.tray_running = running;
                    // Its menu can also remove it from login.
                    self.backend.send(BackendCommand::ReadStartup);
                }
            }
        }

        while let Ok(ev) = self.backend_rx.try_recv() {
            match ev {
                BackendEvent::Snapshot {
                    fetched,
                    config,
                    fetched_at,
                } => {
                    let fetched = *fetched;
                    let s = &mut self.view.snapshot;
                    s.connection = fetched.connection;
                    s.state = fetched.state;
                    s.state_fetched_at = Some(fetched_at);
                    if let Some(players) = fetched.players {
                        s.players = players;
                    }
                    if let Some(icons) = fetched.icons {
                        s.icons = icons;
                    }
                    s.problem = fetched.problem;
                    if let Some(settings) = fetched.settings {
                        s.settings = Some(settings);
                        self.view.forms.refreshed();
                    }
                    let s = &mut self.view.snapshot;
                    s.config = config;
                    if let Some(tr) = s.transition {
                        let done = match tr {
                            PowerTransition::Starting => s.connection == ServiceConnection::Running,
                            PowerTransition::Stopping => s.connection == ServiceConnection::Stopped,
                        };
                        if done {
                            s.transition = None;
                        }
                    }
                }
                BackendEvent::PlayerUpdated { id, now, error } => {
                    if let Some(now) = now {
                        self.view.player_renamed(&id, &now);
                    }
                    self.view.snapshot.busy_players.retain(|b| b != &id);
                    if error.is_some() {
                        self.view.snapshot.status_message = error;
                    }
                }
                BackendEvent::PowerDone { starting, result } => {
                    self.view.forms.service_restarted();
                    let s = &mut self.view.snapshot;
                    s.transition = None;
                    match result {
                        Ok(msg) => {
                            if !msg.is_empty()
                                && msg != "mprisence is running"
                                && msg != "mprisence stopped"
                            {
                                s.status_message = Some(msg);
                            } else {
                                s.status_message = None;
                            }
                        }
                        Err(err) => {
                            let verb = if starting { "start" } else { "stop" };
                            s.status_message = Some(format!("Could not {verb}: {err}"));
                        }
                    }
                }
                BackendEvent::Restored { result, can_undo } => {
                    self.view.restored(result, can_undo);
                }
                BackendEvent::RestoreUndone(result) => {
                    let message = match result {
                        Ok(()) => "Undone".to_string(),
                        Err(err) => err,
                    };
                    self.view.forms.saved = Some(Saved {
                        ticket: 0,
                        text: message,
                        undo: Undo::None,
                    });
                }
                BackendEvent::Written { ticket, result } => {
                    self.view.forms.written(ticket, result);
                }
                BackendEvent::Startup { login, tray, error } => {
                    self.view.snapshot.login = Some(login);
                    self.view.snapshot.tray_wanted = tray;
                    if let Some((setting, reason)) = error {
                        self.view.forms.errors.insert(store::key(setting), reason);
                    }
                }
                BackendEvent::BridgeStatus(status) => {
                    self.view.snapshot.bridge = Some(status);
                }
                BackendEvent::BridgeInstalled { report, status } => {
                    self.view.snapshot.bridge_setup_error = report.error();
                    self.view.snapshot.bridge = Some(status);
                }
                BackendEvent::AppMenuStatus(status) => {
                    self.view.snapshot.app_menu = status;
                }
                BackendEvent::AppMenuChanged { result, status } => {
                    self.view.snapshot.app_menu = status;
                    if let Err(error) = result {
                        if let Some(menu) = self.view.snapshot.app_menu.as_mut() {
                            menu.error = Some(error);
                        }
                    }
                }
                BackendEvent::ProblemReport(text) => {
                    self.view.problem_report_ready(text);
                }
                BackendEvent::UninstallFinished(outcome) => {
                    self.view.uninstall_finished(outcome);
                }
                BackendEvent::Card(reply) => self.view.card.reply(reply),
                BackendEvent::Players(reply) => {
                    if let players::Reply::Picture { url, result } = &reply {
                        self.view.card.picture_checked(url, result);
                    }
                    let view = &mut self.view;
                    view.players
                        .answered(reply, &mut view.forms, &view.snapshot);
                }
                BackendEvent::Error(err) => {
                    self.view.snapshot.status_message = Some(err);
                }
            }
        }
    }

    fn handle_actions(&mut self, actions: Vec<UiAction>) {
        if self.view.skip_close_guard {
            return;
        }
        for action in actions {
            match action {
                UiAction::TogglePower(start) => {
                    self.view.snapshot.status_message = None;
                    self.view.snapshot.transition = Some(if start {
                        PowerTransition::Starting
                    } else {
                        PowerTransition::Stopping
                    });
                    self.backend.send(if start {
                        BackendCommand::StartService
                    } else {
                        BackendCommand::StopService
                    });
                }
                UiAction::TogglePlayer { id, shown } => {
                    if !self.view.snapshot.busy_players.contains(&id) {
                        self.view.snapshot.busy_players.push(id.clone());
                    }
                    self.backend
                        .send(BackendCommand::SetPlayerShown { id, shown });
                }
                UiAction::OpenConfigFile => {
                    let path = self.view.snapshot.config.path.clone();
                    self.backend.send(BackendCommand::OpenPath(path));
                }
                UiAction::RecheckConfig => {
                    self.view.snapshot.status_message = None;
                    self.backend.send(BackendCommand::Refresh);
                }
                UiAction::BackupAndUseDefaults => {
                    self.backend.send(BackendCommand::RestoreDefaults);
                }
                UiAction::RestartService => {
                    self.view.snapshot.status_message = None;
                    self.view.snapshot.transition = Some(PowerTransition::Starting);
                    self.backend.send(BackendCommand::RestartService);
                }
                UiAction::CloseTrayNote => {
                    self.view.snapshot.tray_note_closed = true;
                    if let Some(marker) = tray_note_marker() {
                        let written = marker
                            .parent()
                            .map_or(Ok(()), std::fs::create_dir_all)
                            .and_then(|()| std::fs::write(&marker, ""));
                        if let Err(err) = written {
                            log::warn!("Could not remember the closed note: {err}");
                        }
                    }
                }
                UiAction::Write { ticket, changes } => {
                    self.backend.send(BackendCommand::Write { ticket, changes });
                }
                UiAction::Undo {
                    ticket,
                    token,
                    changes,
                } => {
                    self.backend.send(BackendCommand::Undo {
                        ticket,
                        token,
                        changes,
                    });
                }
                UiAction::RestoreDefaults => {
                    self.backend.send(BackendCommand::RestoreDefaults);
                }
                UiAction::UndoRestore => self.backend.send(BackendCommand::UndoRestore),
                UiAction::SetLogin(on) => self.backend.send(BackendCommand::SetLogin(on)),
                UiAction::SetTray(on) => self.backend.send(BackendCommand::SetTray(on)),
                UiAction::ReadStartup => {
                    self.backend.send(BackendCommand::ReadStartup);
                    self.backend.send(BackendCommand::ReadBrowserStatus);
                }
                UiAction::OpenBrowserHelp => {
                    self.backend
                        .send(BackendCommand::OpenPath(BROWSER_HELP_URL.to_string()));
                }
                UiAction::SetUpBrowser => {
                    self.backend.send(BackendCommand::SetUpBrowser);
                }
                UiAction::SetAppMenu(on) => {
                    self.backend.send(BackendCommand::SetAppMenu(on));
                }
                UiAction::MakeProblemReport => {
                    let snapshot = self.view.open_problem_report();
                    self.backend
                        .send(BackendCommand::MakeProblemReport(snapshot));
                }
                UiAction::OpenLogsFolder => {
                    self.backend.send(BackendCommand::OpenLogsFolder);
                }
                UiAction::OpenGitHubIssue => {
                    self.backend.send(BackendCommand::OpenPath(
                        crate::report::ISSUES_URL.to_string(),
                    ));
                }
                UiAction::OpenUninstall => {
                    self.view.open_uninstall();
                }
                UiAction::Uninstall => {
                    if self.view.begin_uninstall() {
                        self.backend.send(BackendCommand::Uninstall);
                    }
                }
                UiAction::Players(request) => {
                    self.backend.send(BackendCommand::Players(request));
                }
                UiAction::Card(action) => self.backend.send(BackendCommand::Card(action)),
                UiAction::OpenExtensionUrl => {
                    self.backend
                        .send(BackendCommand::OpenPath(EXTENSION_URL.to_string()));
                }
            }
        }
    }
}

impl eframe::App for DesktopApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.drain_events();
        if self.view.close_after_uninstall {
            self.view.close_after_uninstall = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        let now = Instant::now();
        let actions = self.view.show(ui, now);
        self.handle_actions(actions);

        let focused = ctx.input(|i| i.focused);
        let seen = (focused, self.view.page());
        if let Some((had_focus, page)) = self.seen.replace(seen) {
            if (focused && !had_focus) || page != seen.1 {
                look_again(&self.view, &self.backend);
            }
        }

        if self.view.snapshot.has_ticking_progress() {
            let elapsed = now.saturating_duration_since(self.last_tick);
            if elapsed >= Duration::from_secs(1) {
                self.last_tick = now;
            }
            let wait = Duration::from_secs(1).saturating_sub(elapsed);
            ctx.request_repaint_after(wait.max(Duration::from_millis(50)));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(close) = self.close.as_mut() {
            close();
        }
    }
}
