mod status;
mod view;

pub use view::View;

use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use dbus::blocking::Connection;
use egui::{Context, Ui};

use crate::ipc::{BackendClient, BackendCommand, BackendEvent};
use crate::model::{
    AppSnapshot, ColorScheme, PowerTransition, ServiceConnection, UiAction, EXTENSION_URL,
};
use crate::portal::{read_initial_theme, PortalEvent, PortalWatcher};
use crate::single_instance::InstanceGuard;

fn tray_note_marker() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join("mprisence-desktop").join("tray-note-closed"))
}

pub struct DesktopApp {
    view: View,
    backend: BackendClient,
    backend_rx: mpsc::Receiver<BackendEvent>,
    _portal: PortalWatcher,
    portal_rx: mpsc::Receiver<PortalEvent>,
    instance: Option<InstanceGuard>,
    last_tick: Instant,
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

        let (portal_tx, portal_rx) = mpsc::channel();
        let wake_p = {
            let c = ctx.clone();
            Arc::new(move || c.request_repaint())
        };
        let portal = PortalWatcher::spawn(portal_tx, wake_p);

        let mut snapshot = AppSnapshot {
            status_message: message,
            tray_note_closed: tray_note_marker().is_some_and(|p| p.exists()),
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
        }
    }

    pub fn on_close(&mut self, close: impl FnMut() + 'static) {
        self.close = Some(Box::new(close));
    }

    fn drain_events(&mut self) {
        if let Some(guard) = self.instance.as_ref() {
            while let Some(request) = guard.try_recv_activate() {
                if let Some(message) = request.message {
                    self.view.snapshot.status_message = Some(message);
                }
            }
        }

        while let Ok(ev) = self.portal_rx.try_recv() {
            match ev {
                PortalEvent::Theme(scheme) => self.view.snapshot.theme = scheme,
                PortalEvent::Tray(tray) => self.view.snapshot.tray = tray,
                PortalEvent::TrayRunning(running) => self.view.snapshot.tray_running = running,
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
                BackendEvent::PlayerUpdated { id, error } => {
                    self.view.snapshot.busy_players.retain(|b| b != &id);
                    if error.is_some() {
                        self.view.snapshot.status_message = error;
                    }
                }
                BackendEvent::PowerDone { starting, result } => {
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
                BackendEvent::Restored { result, .. } => match result {
                    Ok(msg) => self.view.snapshot.status_message = Some(msg),
                    Err(err) => self.view.snapshot.status_message = Some(err),
                },
                BackendEvent::Written { .. }
                | BackendEvent::RestoreUndone(_)
                | BackendEvent::Startup { .. } => {}
                BackendEvent::Error(err) => {
                    self.view.snapshot.status_message = Some(err);
                }
            }
        }
    }

    fn handle_actions(&mut self, actions: Vec<UiAction>) {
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
        let now = Instant::now();
        let actions = self.view.show(ui, now);
        self.handle_actions(actions);

        // Repaint once a second ONLY while a progress bar is visible and playing.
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
