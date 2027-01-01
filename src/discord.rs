#[cfg(unix)]
use discord_rich_presence::{activity::Activity, error::Error as IpcError, DiscordIpc};
use log::{debug, trace, warn};
use serde::Serialize;
#[cfg(unix)]
use serde_json::{json, Value};
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::collections::VecDeque;
use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(unix)]
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::thread::{self, JoinHandle};
#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;
use std::time::SystemTime;

#[cfg(unix)]
const MAX_IPC_FRAME_LEN: usize = 64 * 1024;
#[cfg(unix)]
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(unix)]
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(unix)]
const MAX_REFUSAL_REASON_UTF16: usize = 200;
/// Pause after each send that got no answer. The activity is given up on after
/// the last one.
#[cfg(unix)]
const RETRY_PAUSES: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
];
/// Discord takes 5 updates in 20 seconds, so a retry leaves one of them free.
#[cfg(unix)]
const RATE_WINDOW: Duration = Duration::from_secs(20);
#[cfg(unix)]
const MAX_SENDS_BEFORE_RETRY: usize = 4;
#[cfg(unix)]
const MAX_SENDS_PER_WINDOW: usize = 5;

/// Display name and optional avatar link from Discord's IPC `READY` frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscordUser {
    pub name: String,
    pub avatar_url: Option<String>,
}

/// Latest Discord response to `SET_ACTIVITY` on a player's IPC connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscordActivityStatus {
    Waiting,
    Accepted,
    Refused(String),
}

#[cfg(unix)]
#[derive(Debug)]
struct ReplyState {
    latest_nonce: Option<String>,
    status: DiscordActivityStatus,
    user: Option<DiscordUser>,
    last_logged_refusal: Option<String>,
    next_seq: u64,
    delivery: Delivery,
}

/// What it takes to decide on a resend. It outlives a reconnection.
#[cfg(unix)]
#[derive(Debug, Default)]
struct Delivery {
    /// Sends within the rate window, oldest first.
    sent: VecDeque<Instant>,
    unanswered: bool,
    /// When Discord closed the connection.
    lost: Option<Instant>,
    retries: usize,
    retrying: bool,
    /// When the last retry began, which may not have led to a send.
    retried_at: Option<Instant>,
}

#[cfg(unix)]
impl Default for ReplyState {
    fn default() -> Self {
        Self {
            latest_nonce: None,
            status: DiscordActivityStatus::Waiting,
            user: None,
            last_logged_refusal: None,
            next_seq: 1,
            delivery: Delivery::default(),
        }
    }
}

#[cfg(unix)]
impl ReplyState {
    fn begin_activity(&mut self) -> String {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        let nonce = format!("mprisence-{}-{seq}", std::process::id());
        self.latest_nonce = Some(nonce.clone());
        self.status = DiscordActivityStatus::Waiting;
        self.record_send(Instant::now());
        nonce
    }

    fn record_send(&mut self, now: Instant) {
        let delivery = &mut self.delivery;
        if !std::mem::take(&mut delivery.retrying) {
            delivery.retries = 0;
        }
        delivery.unanswered = true;
        delivery
            .sent
            .retain(|sent| now.duration_since(*sent) < RATE_WINDOW);
        delivery.sent.push_back(now);
    }

    /// Whether the last activity should be sent again: Discord neither
    /// accepted nor refused it, or closed the connection since.
    fn retry_due(&self, now: Instant) -> bool {
        self.retry_at().is_some_and(|at| now >= at)
    }

    fn retry_at(&self) -> Option<Instant> {
        let delivery = &self.delivery;
        if matches!(self.status, DiscordActivityStatus::Refused(_))
            || !(delivery.unanswered || delivery.lost.is_some())
        {
            return None;
        }
        let pause = RETRY_PAUSES.get(delivery.retries)?;
        let latest = delivery.sent.back().copied().max(delivery.retried_at)?;
        [
            Some(latest + *pause),
            self.room_at(MAX_SENDS_BEFORE_RETRY),
            delivery.lost,
        ]
        .into_iter()
        .flatten()
        .max()
    }

    /// When fewer than `limit` sends will be left in the rate window.
    fn room_at(&self, limit: usize) -> Option<Instant> {
        let sent = &self.delivery.sent;
        let index = sent.len().checked_sub(limit)?;
        Some(sent[index] + RATE_WINDOW)
    }

    fn recent_sends(&self, now: Instant) -> usize {
        self.delivery
            .sent
            .iter()
            .filter(|sent| now.duration_since(**sent) < RATE_WINDOW)
            .count()
    }

    fn start_retry(&mut self, now: Instant) {
        self.delivery.retried_at = Some(now);
        self.delivery.retries += 1;
        self.delivery.retrying = true;
    }

    fn clear_pending(&mut self) {
        self.delivery.unanswered = false;
        self.delivery.retrying = false;
        self.latest_nonce = None;
        self.status = DiscordActivityStatus::Waiting;
    }

    fn reset(&mut self) {
        self.latest_nonce = None;
        self.status = DiscordActivityStatus::Waiting;
        self.user = None;
        self.last_logged_refusal = None;
    }

    fn record_reply(&mut self, nonce: Option<String>, result: Result<(), String>) -> bool {
        let prev = self.status.clone();
        match result {
            Ok(()) => {
                if nonce.is_some() && nonce.as_deref() == self.latest_nonce.as_deref() {
                    self.status = DiscordActivityStatus::Accepted;
                    self.delivery.unanswered = false;
                    self.delivery.retries = 0;
                    self.last_logged_refusal = None;
                }
            }
            Err(reason) => {
                let matches = match nonce.as_deref() {
                    Some(n) => self.latest_nonce.as_deref() == Some(n),
                    None => self.latest_nonce.is_some(),
                };
                if !matches {
                    return false;
                }
                self.status = DiscordActivityStatus::Refused(reason.clone());
                self.delivery.unanswered = false;
                if self.last_logged_refusal.as_deref() != Some(reason.as_str()) {
                    warn!("Discord refused activity update");
                    debug!("Discord refused activity update: {reason}");
                    self.last_logged_refusal = Some(reason);
                }
            }
        }
        self.status != prev
    }
}

#[cfg(unix)]
fn clean_single_line(raw: &str, max_utf16: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return "unknown error".to_string();
    }
    if collapsed.encode_utf16().count() <= max_utf16 {
        return collapsed;
    }
    let budget = max_utf16.saturating_sub(1);
    let mut used = 0;
    let mut end = 0;
    for (idx, ch) in collapsed.char_indices() {
        let width = ch.len_utf16();
        if used + width > budget {
            break;
        }
        used += width;
        end = idx + ch.len_utf8();
    }
    format!("{}…", &collapsed[..end])
}

#[cfg(unix)]
fn clean_refusal_reason(payload: &Value) -> String {
    let data = payload.get("data");
    let code = data.and_then(|d| d.get("code")).and_then(|c| match c {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        _ => None,
    });
    let message = data
        .and_then(|d| d.get("message"))
        .and_then(Value::as_str)
        .or_else(|| payload.get("message").and_then(Value::as_str))
        .unwrap_or("");
    let raw = match (code, message.trim().is_empty()) {
        (Some(code), false) => format!("code {code}: {message}"),
        (Some(code), true) => format!("code {code}"),
        (None, false) => message.to_string(),
        (None, true) => "unknown error".to_string(),
    };
    clean_single_line(&raw, MAX_REFUSAL_REASON_UTF16)
}

#[cfg(unix)]
fn parse_ready_user(payload: &Value) -> Option<DiscordUser> {
    if payload.get("evt").and_then(Value::as_str) != Some("READY") {
        return None;
    }
    let user = payload.get("data")?.get("user")?;
    let non_empty = |key| {
        user.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let name = non_empty("global_name")
        .or_else(|| non_empty("username"))?
        .to_string();
    let valid_part = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    let avatar_url = match (non_empty("id"), non_empty("avatar")) {
        (Some(id), Some(avatar)) if valid_part(id) && valid_part(avatar) => Some(format!(
            "https://cdn.discordapp.com/avatars/{id}/{avatar}.png?size=64"
        )),
        _ => None,
    };
    Some(DiscordUser { name, avatar_url })
}

#[cfg(unix)]
fn parse_activity_reply(payload: &Value) -> Option<(Option<String>, Result<(), String>)> {
    let cmd = payload.get("cmd").and_then(Value::as_str);
    if cmd.is_some_and(|c| c != "SET_ACTIVITY") {
        return None;
    }
    let nonce = payload
        .get("nonce")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if payload.get("evt").and_then(Value::as_str) == Some("ERROR") {
        return Some((nonce, Err(clean_refusal_reason(payload))));
    }
    if cmd == Some("SET_ACTIVITY") && nonce.is_some() {
        return Some((nonce, Ok(())));
    }
    None
}

#[cfg(unix)]
fn spawn_reply_reader(
    mut stream: UnixStream,
    reply_state: Arc<Mutex<ReplyState>>,
    status_notify: Option<Arc<tokio::sync::Notify>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut header = [0u8; 8];
        loop {
            if let Err(err) = stream.read_exact(&mut header) {
                debug!("Discord IPC reply reader stopped: {}", err);
                break;
            }
            let opcode = u32::from_le_bytes(header[0..4].try_into().unwrap());
            let length = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
            if length > MAX_IPC_FRAME_LEN {
                warn!(
                    "Stopping Discord IPC reply reader: oversized frame ({} bytes)",
                    length
                );
                break;
            }
            let mut body = vec![0u8; length];
            if let Err(err) = stream.read_exact(&mut body) {
                debug!(
                    "Discord IPC reply reader stopped while reading body: {}",
                    err
                );
                break;
            }
            if opcode == 2 {
                debug!("Discord IPC sent close frame");
                break;
            }
            if opcode != 1 {
                continue;
            }
            match serde_json::from_slice::<Value>(&body) {
                Ok(payload) => {
                    if let Some(user) = parse_ready_user(&payload) {
                        let changed = reply_state
                            .lock()
                            .map(|mut state| {
                                if state.user.as_ref() != Some(&user) {
                                    state.user = Some(user);
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if changed {
                            if let Some(notify) = &status_notify {
                                notify.notify_one();
                            }
                        }
                    } else if let Some((nonce, result)) = parse_activity_reply(&payload) {
                        let changed = reply_state
                            .lock()
                            .map(|mut state| state.record_reply(nonce, result))
                            .unwrap_or(false);
                        if changed {
                            if let Some(notify) = &status_notify {
                                notify.notify_one();
                            }
                        }
                    }
                }
                Err(err) => debug!("Ignoring malformed Discord IPC reply: {}", err),
            }
        }
        // `stop_reader` takes this back when the end was our own doing.
        if let Ok(mut state) = reply_state.lock() {
            state.delivery.lost = Some(Instant::now());
            state.user = None;
            if state.status == DiscordActivityStatus::Accepted {
                state.status = DiscordActivityStatus::Waiting;
            }
        }
        if let Some(notify) = &status_notify {
            notify.notify_one();
        }
    })
}

static DISCORD_CONNECTION_ERROR_LOGGED: AtomicBool = AtomicBool::new(false);

fn get_discord_lock_path() -> Option<PathBuf> {
    if cfg!(windows) {
        dirs::config_dir().map(|p| p.join("discord").join("SingletonLock"))
    } else {
        None
    }
}

#[cfg(unix)]
const IPC_ENV_KEYS: [&str; 4] = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"];

/// The subdirectories `discord-rich-presence` searches for a socket.
const IPC_SUBPATHS: [&str; 7] = [
    "",
    "app/com.discordapp.Discord",
    "app/dev.vencord.Vesktop",
    ".flatpak/com.discordapp.Discord/xdg-run",
    ".flatpak/dev.vencord.Vesktop/xdg-run",
    "snap.discord-canary",
    "snap.discord",
];

pub type IpcSocket = (PathBuf, SystemTime);

#[cfg(unix)]
fn search_dirs_from<F>(mut get_var: F) -> Vec<PathBuf>
where
    F: FnMut(&str) -> Option<String>,
{
    let snap_flag = get_var("SNAP").is_some();
    debug!("find_pipe: snap_flag is {}", snap_flag);

    let mut dirs = Vec::new();
    for key in IPC_ENV_KEYS {
        let Some(val) = get_var(key) else {
            continue;
        };
        let base_path = if snap_flag && key == IPC_ENV_KEYS[0] {
            let path = val.rsplit_once('/').map_or("", |(parent, _)| parent);
            PathBuf::from(path)
        } else {
            PathBuf::from(val)
        };
        if base_path.is_dir() {
            dirs.push(base_path);
        }
    }
    dirs
}

#[cfg(unix)]
fn search_dirs_from_env() -> Vec<PathBuf> {
    search_dirs_from(|key| env::var(key).ok())
}

#[cfg(unix)]
fn candidate_sockets(base_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for base_path in base_dirs {
        if !base_path.is_dir() {
            continue;
        }
        for i in 0..10 {
            let pipe_name = format!("discord-ipc-{i}");
            for subpath in IPC_SUBPATHS {
                let pipe_path = base_path.join(subpath).join(&pipe_name);
                if pipe_path.exists() {
                    paths.push(pipe_path);
                }
            }
        }
    }
    paths
}

#[cfg(unix)]
fn is_io_error(err: &IpcError) -> bool {
    matches!(
        err,
        IpcError::ReadError(_) | IpcError::WriteError(_) | IpcError::FlushError(_)
    )
}

#[cfg(unix)]
#[derive(Debug)]
pub struct DiscordClient {
    pub client_id: String,
    socket: Option<UnixStream>,
    connected_socket: Option<IpcSocket>,
    search_dirs: Option<Vec<PathBuf>>,
    reply_state: Arc<Mutex<ReplyState>>,
    status_notify: Option<Arc<tokio::sync::Notify>>,
    reader: Option<(UnixStream, JoinHandle<()>)>,
}

#[cfg(unix)]
impl DiscordClient {
    pub fn new<T: AsRef<str>>(client_id: T) -> Self {
        Self {
            client_id: client_id.as_ref().to_string(),
            socket: None,
            connected_socket: None,
            search_dirs: None,
            reply_state: Arc::new(Mutex::new(ReplyState::default())),
            status_notify: None,
            reader: None,
        }
    }

    pub fn set_status_notify(&mut self, notify: Arc<tokio::sync::Notify>) {
        self.status_notify = Some(notify);
    }

    #[cfg(test)]
    pub fn with_search_dirs<T: AsRef<str>>(client_id: T, search_dirs: Vec<PathBuf>) -> Self {
        Self {
            client_id: client_id.as_ref().to_string(),
            socket: None,
            connected_socket: None,
            search_dirs: Some(search_dirs),
            reply_state: Arc::new(Mutex::new(ReplyState::default())),
            status_notify: None,
            reader: None,
        }
    }

    pub fn connected_socket(&self) -> Option<&IpcSocket> {
        self.connected_socket.as_ref()
    }

    pub fn activity_status(&self) -> DiscordActivityStatus {
        self.reply_state
            .lock()
            .map(|state| state.status.clone())
            .unwrap_or(DiscordActivityStatus::Waiting)
    }

    pub fn user(&self) -> Option<DiscordUser> {
        self.reply_state.lock().ok()?.user.clone()
    }

    pub fn set_activity_tracked(&mut self, activity: Activity) -> Result<(), IpcError> {
        let nonce = self
            .reply_state
            .lock()
            .map(|mut state| state.begin_activity())
            .unwrap_or_else(|_| format!("mprisence-{}", std::process::id()));
        let payload = json!({
            "cmd": "SET_ACTIVITY",
            "args": {
                "pid": std::process::id(),
                "activity": activity,
            },
            "nonce": nonce,
        });
        self.send(payload, 1)
    }

    pub fn connection_lost(&self) -> bool {
        self.reply_state
            .lock()
            .is_ok_and(|state| state.delivery.lost.is_some())
    }

    /// Whether one more update stays within Discord's rate limit.
    pub fn may_send(&self) -> bool {
        self.reply_state
            .lock()
            .is_ok_and(|state| state.recent_sends(Instant::now()) < MAX_SENDS_PER_WINDOW)
    }

    pub fn retry_due(&self) -> bool {
        self.reply_state
            .lock()
            .is_ok_and(|state| state.retry_due(Instant::now()))
    }

    pub fn retry_at(&self) -> Option<Instant> {
        self.reply_state.lock().ok()?.retry_at()
    }

    pub fn send_room_at(&self) -> Option<Instant> {
        self.reply_state.lock().ok()?.room_at(MAX_SENDS_PER_WINDOW)
    }

    /// Counts the next send as a resend of the last one.
    pub fn start_retry(&mut self) {
        if let Ok(mut state) = self.reply_state.lock() {
            state.start_retry(Instant::now());
        }
    }

    pub fn clear_pending(&mut self) {
        if let Ok(mut state) = self.reply_state.lock() {
            state.clear_pending();
        }
    }

    pub fn clear_activity_tracked(&mut self) -> Result<(), IpcError> {
        self.clear_pending();
        self.clear_activity()
    }

    fn stop_reader(&mut self) {
        if let Some((socket, handle)) = self.reader.take() {
            let _ = socket.shutdown(Shutdown::Both);
            let _ = handle.join();
            if let Ok(mut state) = self.reply_state.lock() {
                state.delivery.lost = None;
            }
        }
    }

    fn start_reader(&mut self) {
        self.stop_reader();
        let Some(socket) = self.socket.as_ref() else {
            return;
        };
        let (Ok(read_stream), Ok(stop_handle)) = (socket.try_clone(), socket.try_clone()) else {
            debug!("Failed to clone Discord IPC socket for reply reader");
            return;
        };
        let handle = spawn_reply_reader(
            read_stream,
            self.reply_state.clone(),
            self.status_notify.clone(),
        );
        self.reader = Some((stop_handle, handle));
    }

    fn candidate_dirs(&self) -> Vec<PathBuf> {
        self.search_dirs
            .clone()
            .unwrap_or_else(search_dirs_from_env)
    }

    fn handshake(&mut self) -> Result<(), IpcError> {
        self.send(
            json!({
                "v": 1,
                "client_id": self.get_client_id()
            }),
            0,
        )?;
        let (opcode, payload) = self.recv()?;
        if opcode == 1 {
            let user = parse_ready_user(&payload);
            if let Ok(mut state) = self.reply_state.lock() {
                state.user = user;
            }
        }
        Ok(())
    }

    fn connect_first(&mut self, do_handshake: bool) -> Result<(), IpcError> {
        self.stop_reader();
        self.socket = None;
        self.connected_socket = None;
        if let Ok(mut state) = self.reply_state.lock() {
            state.reset();
        }

        let candidates = candidate_sockets(&self.candidate_dirs());
        if candidates.is_empty() {
            log::warn!("find_pipe: could not find pipe");
            return Err(IpcError::IPCNotFound);
        }

        for pipe in candidates {
            let modified = match pipe.metadata().and_then(|m| m.modified()) {
                Ok(modified) => modified,
                Err(err) => {
                    debug!("connect_ipc: {}", err);
                    continue;
                }
            };
            match UnixStream::connect(&pipe) {
                Ok(socket) => {
                    debug!("find_pipe: found pipe at {}", pipe.display());
                    if let Err(err) = socket
                        .set_write_timeout(Some(WRITE_TIMEOUT))
                        .and_then(|_| socket.set_read_timeout(Some(HANDSHAKE_TIMEOUT)))
                    {
                        debug!("Failed to set Discord IPC socket timeouts: {}", err);
                    }
                    self.socket = Some(socket);
                    self.connected_socket = Some((pipe, modified));
                    let greeted = if do_handshake {
                        self.handshake()
                    } else {
                        Ok(())
                    };
                    match greeted {
                        Ok(()) => {
                            if let Some(socket) = &self.socket {
                                let _ = socket.set_read_timeout(None);
                            }
                            self.start_reader();
                            return Ok(());
                        }
                        Err(err) if is_io_error(&err) => {
                            debug!("connect_ipc: {}", err);
                            self.socket = None;
                            self.connected_socket = None;
                        }
                        Err(err) => {
                            self.socket = None;
                            self.connected_socket = None;
                            return Err(err);
                        }
                    }
                }
                Err(err) => debug!("connect_ipc: {}", err),
            }
        }

        Err(IpcError::IPCConnectionFailed)
    }
}

#[cfg(unix)]
impl Drop for DiscordClient {
    fn drop(&mut self) {
        self.stop_reader();
        if let Some(socket) = self.socket.as_ref() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

#[cfg(unix)]
impl DiscordIpc for DiscordClient {
    fn connect(&mut self) -> Result<(), IpcError> {
        self.connect_first(true)
    }

    fn reconnect(&mut self) -> Result<(), IpcError> {
        let _ = self.close();
        self.connect()
    }

    fn get_client_id(&self) -> &str {
        &self.client_id
    }

    fn connect_ipc(&mut self) -> Result<(), IpcError> {
        self.connect_first(false)
    }

    fn write(&mut self, data: &[u8]) -> Result<(), IpcError> {
        let socket = self.socket.as_mut().ok_or(IpcError::NotConnected)?;
        socket.write_all(data).map_err(IpcError::WriteError)
    }

    fn read(&mut self, buffer: &mut [u8]) -> Result<(), IpcError> {
        let socket = self.socket.as_mut().ok_or(IpcError::NotConnected)?;
        socket.read_exact(buffer).map_err(IpcError::ReadError)
    }

    fn close(&mut self) -> Result<(), IpcError> {
        if let Ok(mut state) = self.reply_state.lock() {
            state.reset();
        }
        if self.socket.is_some() {
            let _ = self.send(serde_json::json!({}), 2);
        }
        self.connected_socket = None;
        let flushed = match self.socket.take() {
            Some(mut socket) => {
                let flushed = socket.flush().map_err(IpcError::FlushError);
                let _ = socket.shutdown(Shutdown::Both);
                flushed
            }
            None => Ok(()),
        };
        self.stop_reader();
        flushed
    }
}

#[cfg(not(unix))]
#[derive(Debug)]
pub struct DiscordClient(discord_rich_presence::DiscordIpcClient);

#[cfg(not(unix))]
impl DiscordClient {
    pub fn new<T: AsRef<str>>(client_id: T) -> Self {
        Self(discord_rich_presence::DiscordIpcClient::new(client_id))
    }

    pub fn set_status_notify(&mut self, _notify: Arc<tokio::sync::Notify>) {}

    pub fn activity_status(&self) -> DiscordActivityStatus {
        DiscordActivityStatus::Waiting
    }

    pub fn user(&self) -> Option<DiscordUser> {
        None
    }

    pub fn set_activity_tracked(
        &mut self,
        activity: discord_rich_presence::activity::Activity,
    ) -> Result<(), discord_rich_presence::error::Error> {
        discord_rich_presence::DiscordIpc::set_activity(&mut self.0, activity)
    }

    pub fn connection_lost(&self) -> bool {
        false
    }

    pub fn may_send(&self) -> bool {
        true
    }

    pub fn retry_at(&self) -> Option<std::time::Instant> {
        None
    }

    pub fn send_room_at(&self) -> Option<std::time::Instant> {
        None
    }

    pub fn retry_due(&self) -> bool {
        false
    }

    pub fn start_retry(&mut self) {}

    pub fn clear_pending(&mut self) {}

    pub fn clear_activity_tracked(&mut self) -> Result<(), discord_rich_presence::error::Error> {
        discord_rich_presence::DiscordIpc::clear_activity(&mut self.0)
    }
}

#[cfg(not(unix))]
impl discord_rich_presence::DiscordIpc for DiscordClient {
    fn get_client_id(&self) -> &str {
        self.0.get_client_id()
    }

    fn connect_ipc(&mut self) -> Result<(), discord_rich_presence::error::Error> {
        self.0.connect_ipc()
    }

    fn write(&mut self, data: &[u8]) -> Result<(), discord_rich_presence::error::Error> {
        self.0.write(data)
    }

    fn read(&mut self, buffer: &mut [u8]) -> Result<(), discord_rich_presence::error::Error> {
        self.0.read(buffer)
    }

    fn close(&mut self) -> Result<(), discord_rich_presence::error::Error> {
        self.0.close()
    }
}

// Searches in the order `discord-rich-presence` does, and only stats the files
// because a probe connection can make the server clear the presence.
fn find_socket(runtime_dir: &Path) -> Option<IpcSocket> {
    (0..=9)
        .flat_map(|i| {
            IPC_SUBPATHS
                .iter()
                .map(move |subpath| runtime_dir.join(subpath).join(format!("discord-ipc-{}", i)))
        })
        .find_map(|path| {
            let modified = path.metadata().and_then(|m| m.modified()).ok()?;
            Some((path, modified))
        })
}

fn runtime_dir() -> PathBuf {
    match env::var("XDG_RUNTIME_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => PathBuf::from("/tmp"),
    }
}

pub fn socket_changed(socket: &IpcSocket) -> bool {
    let (path, modified) = socket;
    path.metadata().and_then(|m| m.modified()).ok() != Some(*modified)
}

pub fn is_discord_running() -> bool {
    if cfg!(unix) {
        let runtime_dir = runtime_dir();

        if let Some((socket_path, _)) = find_socket(&runtime_dir) {
            trace!("IPC socket found at {:?}", socket_path);
            DISCORD_CONNECTION_ERROR_LOGGED.store(false, Ordering::Relaxed);
            return true;
        }

        debug!("No Discord IPC socket found. Assuming not running.");

        if !DISCORD_CONNECTION_ERROR_LOGGED.load(Ordering::Relaxed)
            && DISCORD_CONNECTION_ERROR_LOGGED
                .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            log::info!(
                "Could not find a Discord IPC socket for a normal, Flatpak or Snap install in {}. Presence updates will be disabled until connection succeeds.",
                runtime_dir.display()
            );
        }
        false
    } else if let Some(lock_path) = get_discord_lock_path() {
        match std::fs::symlink_metadata(&lock_path) {
            Ok(_) => {
                trace!("Discord SingletonLock found at {:?}", lock_path);
                true
            }
            Err(_) => {
                trace!("Discord SingletonLock not found at {:?}", lock_path);
                false
            }
        }
    } else {
        trace!("Could not determine Discord check method on non-unix, assuming running");
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::net::UnixListener;

    fn temp_runtime_dir(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("mprisence-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(dir: &Path, relative: &str) -> PathBuf {
        let path = dir.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "").unwrap();
        path
    }

    fn found(dir: &Path) -> Option<PathBuf> {
        find_socket(dir).map(|(path, _)| path)
    }

    #[test]
    fn finds_the_socket_of_every_install() {
        let dir = temp_runtime_dir("installs");
        for subpath in [
            "",
            "app/com.discordapp.Discord",
            "app/dev.vencord.Vesktop",
            ".flatpak/com.discordapp.Discord/xdg-run",
            ".flatpak/dev.vencord.Vesktop/xdg-run",
            "snap.discord-canary",
            "snap.discord",
        ] {
            for i in [0, 9] {
                let path = touch(
                    &dir,
                    &Path::new(subpath)
                        .join(format!("discord-ipc-{i}"))
                        .to_string_lossy(),
                );
                assert_eq!(found(&dir), Some(path.clone()));
                fs::remove_file(path).unwrap();
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn picks_the_socket_the_ipc_crate_would() {
        let dir = temp_runtime_dir("order");
        let normal_1 = touch(&dir, "discord-ipc-1");
        assert_eq!(found(&dir), Some(normal_1));

        let snap_0 = touch(&dir, "snap.discord/discord-ipc-0");
        assert_eq!(found(&dir), Some(snap_0.clone()));

        touch(&dir, "discord-ipc-2");
        touch(&dir, "snap.discord/discord-ipc-1");
        assert_eq!(found(&dir), Some(snap_0));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rebound_socket_is_a_different_socket() {
        let dir = temp_runtime_dir("rebind");
        let path = dir.join("discord-ipc-0");
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();

        let running = find_socket(&dir);
        assert_eq!(find_socket(&dir), running);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        drop(listener);
        assert_eq!(find_socket(&dir), running);

        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::remove_file(&path).unwrap();
        let _restarted = UnixListener::bind(&path).unwrap();
        assert_ne!(find_socket(&dir), running);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(all(test, unix))]
mod unix_client_tests {
    use super::*;
    use std::fs;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = env::temp_dir().join(format!(
                "mprisence-ipc-{}-{}-{}",
                name,
                std::process::id(),
                nanos
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn bind_dead_socket(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let listener = UnixListener::bind(path).unwrap();
        drop(listener);
    }

    struct FakeDiscord {
        connections: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl FakeDiscord {
        fn start(path: &Path, respond_handshake: bool) -> Self {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            let listener = UnixListener::bind(path).unwrap();
            listener.set_nonblocking(true).unwrap();

            let connections = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let conn_count = connections.clone();
            let stop_flag = stop.clone();

            let handle = thread::spawn(move || {
                while !stop_flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            conn_count.fetch_add(1, Ordering::SeqCst);
                            let mut header = [0u8; 8];
                            if stream.read_exact(&mut header).is_err() {
                                continue;
                            }
                            let opcode = u32::from_le_bytes(header[0..4].try_into().unwrap());
                            let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
                            let mut payload = vec![0u8; len];
                            if stream.read_exact(&mut payload).is_err() {
                                continue;
                            }
                            if opcode != 0 || !respond_handshake {
                                continue;
                            }
                            let body = b"{}";
                            let mut reply = Vec::with_capacity(8 + body.len());
                            reply.extend_from_slice(&1u32.to_le_bytes());
                            reply.extend_from_slice(&(body.len() as u32).to_le_bytes());
                            reply.extend_from_slice(body);
                            let _ = stream.write_all(&reply);

                            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                            let mut buf = [0u8; 1024];
                            while !stop_flag.load(Ordering::Relaxed) {
                                match stream.read(&mut buf) {
                                    Ok(0) => break,
                                    Ok(_) => continue,
                                    Err(err)
                                        if matches!(
                                            err.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                        ) =>
                                    {
                                        continue;
                                    }
                                    Err(_) => break,
                                }
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                connections,
                stop,
                handle: Some(handle),
            }
        }

        fn connection_count(&self) -> usize {
            self.connections.load(Ordering::SeqCst)
        }

        fn shutdown(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for FakeDiscord {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn an_unanswered_activity_is_resent_with_growing_pauses_then_dropped() {
        let start = Instant::now();
        let mut state = ReplyState::default();
        assert!(!state.retry_due(start), "nothing sent yet");
        state.record_send(start);
        assert!(!state.retry_due(after(start, 4)));
        let mut at = 0;
        for pause in [5, 10, 20] {
            at += pause;
            assert!(!state.retry_due(after(start, at - 1)), "{at}");
            assert!(state.retry_due(after(start, at)), "{at}");
            state.start_retry(after(start, at));
            state.record_send(after(start, at));
        }
        assert!(!state.retry_due(after(start, 600)));
        state.record_send(after(start, 600));
        assert!(
            state.retry_due(after(start, 605)),
            "a new activity starts over"
        );
    }

    #[test]
    fn a_retry_leaves_room_under_the_rate_limit() {
        let start = Instant::now();
        let mut state = ReplyState::default();
        for second in 0..4 {
            state.record_send(after(start, second));
        }
        assert!(!state.retry_due(after(start, 9)));
        assert_eq!(state.recent_sends(after(start, 9)), 4);
        assert_eq!(state.recent_sends(after(start, 21)), 2);
        assert!(state.retry_due(after(start, 20)));
    }

    #[test]
    fn answered_refused_and_cleared_activities_are_not_resent() {
        let start = Instant::now();
        for end in [
            |s: &mut ReplyState, n: String| {
                s.record_reply(Some(n), Ok(()));
            },
            |s: &mut ReplyState, n: String| {
                s.record_reply(Some(n), Err("no".to_string()));
                s.delivery.lost = Some(Instant::now());
            },
            |s: &mut ReplyState, _| s.clear_pending(),
        ] {
            let mut state = ReplyState::default();
            let nonce = state.begin_activity();
            end(&mut state, nonce);
            assert!(!state.retry_due(after(start, 60)));
        }
    }

    #[test]
    fn a_closed_socket_is_noticed_and_only_then() {
        let dir = TempDir::new("closed-by-discord");
        let listener = UnixListener::bind(dir.path().join("discord-ipc-0")).unwrap();
        let (close, closing) = std::sync::mpsc::channel::<()>();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut header = [0u8; 8];
                stream.read_exact(&mut header).unwrap();
                let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
                stream.read_exact(&mut vec![0u8; len]).unwrap();
                stream.write_all(&1u32.to_le_bytes()).unwrap();
                stream.write_all(&2u32.to_le_bytes()).unwrap();
                stream.write_all(b"{}").unwrap();
                let _ = closing.recv();
            }
        });

        let notify = Arc::new(tokio::sync::Notify::new());
        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        client.set_status_notify(notify);
        client.connect().unwrap();
        assert!(!client.connection_lost());
        close.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !client.connection_lost() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(client.connection_lost());

        client.reconnect().unwrap();
        assert!(!client.connection_lost());
        client.close().unwrap();
        assert!(!client.connection_lost(), "closing it ourselves is no loss");
        close.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn close_returns_while_discord_stays_silent_and_open() {
        let dir = TempDir::new("silent-open");
        let listener = UnixListener::bind(dir.path().join("discord-ipc-0")).unwrap();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut header = [0u8; 8];
            stream.read_exact(&mut header).unwrap();
            let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
            stream.read_exact(&mut vec![0u8; len]).unwrap();
            stream.write_all(&1u32.to_le_bytes()).unwrap();
            stream.write_all(&2u32.to_le_bytes()).unwrap();
            stream.write_all(b"{}").unwrap();
            let _ = held.recv();
        });

        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        client.connect().unwrap();
        let (done, closed) = std::sync::mpsc::channel();
        let closer = thread::spawn(move || {
            client.close().unwrap();
            done.send(client).unwrap();
        });
        let client = closed.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(client.reader.is_none());

        closer.join().unwrap();
        release.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn dead_normal_socket_does_not_block_live_snap_socket() {
        let dir = TempDir::new("dead-normal-live-snap");
        bind_dead_socket(&dir.path().join("discord-ipc-0"));
        let snap_path = dir.path().join("snap.discord/discord-ipc-0");
        let snap = FakeDiscord::start(&snap_path, true);

        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        client.connect().unwrap();

        assert_eq!(client.connected_socket().map(|(p, _)| p), Some(&snap_path));
        assert_eq!(snap.connection_count(), 1);
    }

    #[test]
    fn only_live_normal_socket_opens_one_connection() {
        let dir = TempDir::new("only-live-normal");
        let normal_path = dir.path().join("discord-ipc-0");
        let normal = FakeDiscord::start(&normal_path, true);

        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        client.connect().unwrap();

        assert_eq!(
            client.connected_socket().map(|(p, _)| p),
            Some(&normal_path)
        );
        assert_eq!(normal.connection_count(), 1);
    }

    #[test]
    fn two_live_sockets_uses_first_in_order_without_touching_second() {
        let dir = TempDir::new("two-live");
        let normal_path = dir.path().join("discord-ipc-0");
        let snap_path = dir.path().join("snap.discord/discord-ipc-0");
        let normal = FakeDiscord::start(&normal_path, true);
        let snap = FakeDiscord::start(&snap_path, true);

        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        client.connect().unwrap();

        assert_eq!(
            client.connected_socket().map(|(p, _)| p),
            Some(&normal_path)
        );
        assert_eq!(normal.connection_count(), 1);
        assert_eq!(snap.connection_count(), 0);
    }

    #[test]
    fn only_dead_sockets_errors_and_later_live_socket_connects() {
        let dir = TempDir::new("only-dead");
        bind_dead_socket(&dir.path().join("discord-ipc-0"));
        bind_dead_socket(&dir.path().join("snap.discord/discord-ipc-0"));

        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        let err = client.connect().unwrap_err();
        assert!(matches!(err, IpcError::IPCConnectionFailed));
        assert!(client.connected_socket().is_none());

        let snap_1 = dir.path().join("snap.discord/discord-ipc-1");
        let live = FakeDiscord::start(&snap_1, true);
        client.connect().unwrap();

        assert_eq!(client.connected_socket().map(|(p, _)| p), Some(&snap_1));
        assert_eq!(live.connection_count(), 1);
    }

    #[test]
    fn restart_at_live_snap_path_is_detected_with_dead_normal_socket_present() {
        let dir = TempDir::new("snap-restart");
        bind_dead_socket(&dir.path().join("discord-ipc-0"));
        let snap_path = dir.path().join("snap.discord/discord-ipc-0");
        let mut first = FakeDiscord::start(&snap_path, true);

        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        client.connect().unwrap();
        let initial_socket = client.connected_socket().cloned().unwrap();
        assert_eq!(initial_socket.0, snap_path);
        assert!(!socket_changed(&initial_socket));
        assert_eq!(first.connection_count(), 1);

        first.shutdown();
        fs::remove_file(&snap_path).unwrap();
        thread::sleep(Duration::from_millis(50));
        let second = FakeDiscord::start(&snap_path, true);

        assert!(socket_changed(&initial_socket));

        client.reconnect().unwrap();
        let reconnected_socket = client.connected_socket().cloned().unwrap();
        assert_eq!(reconnected_socket.0, snap_path);
        assert_ne!(reconnected_socket, initial_socket);
        assert!(!socket_changed(&reconnected_socket));
        assert_eq!(first.connection_count(), 1);
        assert_eq!(second.connection_count(), 1);
    }

    #[test]
    fn steady_state_with_dead_normal_socket_does_not_reconnect() {
        let dir = TempDir::new("steady-state");
        bind_dead_socket(&dir.path().join("discord-ipc-0"));
        let snap_path = dir.path().join("snap.discord/discord-ipc-0");
        let snap = FakeDiscord::start(&snap_path, true);

        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        client.connect().unwrap();
        assert_eq!(snap.connection_count(), 1);

        for _ in 0..5 {
            assert!(find_socket(dir.path()).is_some());
            assert!(!socket_changed(client.connected_socket().unwrap()));
        }

        assert_eq!(snap.connection_count(), 1);
    }

    #[test]
    fn handshake_io_failure_moves_to_next_candidate() {
        let dir = TempDir::new("handshake-io-fail");
        let normal_path = dir.path().join("discord-ipc-0");
        let snap_path = dir.path().join("snap.discord/discord-ipc-0");
        let dropping = FakeDiscord::start(&normal_path, false);
        let snap = FakeDiscord::start(&snap_path, true);

        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        client.connect().unwrap();

        assert_eq!(dropping.connection_count(), 1);
        assert_eq!(snap.connection_count(), 1);
        assert_eq!(client.connected_socket().map(|(p, _)| p), Some(&snap_path));
    }

    #[test]
    fn reconnect_works_when_unconnected_or_already_closed() {
        let dir = TempDir::new("reconnect-unconnected");
        let snap_path = dir.path().join("snap.discord/discord-ipc-0");
        let snap = FakeDiscord::start(&snap_path, true);

        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        client.reconnect().unwrap();
        assert_eq!(snap.connection_count(), 1);

        client.close().unwrap();
        client.close().unwrap();
        client.reconnect().unwrap();
        assert_eq!(snap.connection_count(), 2);
    }

    #[test]
    fn search_dirs_preserves_env_keys_and_snap_handling() {
        let root = TempDir::new("env-keys");
        let xdg = root.path().join("xdg");
        let snap_xdg = xdg.join("snap.discord");
        let tmpdir = root.path().join("tmpdir");
        let tmp = root.path().join("tmp");
        let temp = root.path().join("temp");
        for dir in [&snap_xdg, &tmpdir, &tmp, &temp] {
            fs::create_dir_all(dir).unwrap();
        }

        let dirs = search_dirs_from(|key| match key {
            "XDG_RUNTIME_DIR" => Some(xdg.to_string_lossy().into_owned()),
            "TMPDIR" => Some(tmpdir.to_string_lossy().into_owned()),
            "TMP" => Some(tmp.to_string_lossy().into_owned()),
            "TEMP" => Some(temp.to_string_lossy().into_owned()),
            _ => None,
        });
        assert_eq!(
            dirs,
            vec![xdg.clone(), tmpdir.clone(), tmp.clone(), temp.clone()]
        );

        let snap_dirs = search_dirs_from(|key| match key {
            "SNAP" => Some("/snap/discord".to_string()),
            "XDG_RUNTIME_DIR" => Some(snap_xdg.to_string_lossy().into_owned()),
            "TMPDIR" => Some(tmpdir.to_string_lossy().into_owned()),
            _ => None,
        });
        assert_eq!(snap_dirs, vec![xdg, tmpdir]);
    }

    #[test]
    fn reply_state_tracks_waiting_accepted_refused_and_ignores_stale() {
        let mut state = ReplyState::default();
        assert_eq!(state.status, DiscordActivityStatus::Waiting);

        let n1 = state.begin_activity();
        assert_eq!(state.status, DiscordActivityStatus::Waiting);

        // Stale nonce is ignored.
        assert!(!state.record_reply(Some("other-nonce".to_string()), Err("stale error".into())));
        assert_eq!(state.status, DiscordActivityStatus::Waiting);

        // Accepted reply updates state and clears refusal dedup.
        assert!(state.record_reply(Some(n1), Ok(())));
        assert_eq!(state.status, DiscordActivityStatus::Accepted);

        // Refusal updates state to Refused(clean reason).
        let n2 = state.begin_activity();
        assert!(state.record_reply(Some(n2), Err("code 4000: Invalid Payload".into())));
        assert_eq!(
            state.status,
            DiscordActivityStatus::Refused("code 4000: Invalid Payload".into())
        );

        // Missing nonce with newer active request is still recorded.
        let n3 = state.begin_activity();
        assert!(state.record_reply(None, Err("protocol error".into())));
        assert_eq!(
            state.status,
            DiscordActivityStatus::Refused("protocol error".into())
        );
        // Late accepted reply for n3 flips back to Accepted.
        assert!(state.record_reply(Some(n3), Ok(())));
        assert_eq!(state.status, DiscordActivityStatus::Accepted);
        // Duplicate accepted reply reports no status change.
        let mut dup_state = state;
        dup_state.latest_nonce = Some("dup".to_string());
        dup_state.status = DiscordActivityStatus::Accepted;
        assert!(!dup_state.record_reply(Some("dup".to_string()), Ok(())));
    }

    #[test]
    fn parses_and_cleans_discord_activity_replies() {
        let ok_reply = serde_json::json!({
            "cmd": "SET_ACTIVITY",
            "evt": null,
            "data": {},
            "nonce": "n1"
        });
        assert_eq!(
            parse_activity_reply(&ok_reply),
            Some(("n1".to_string().into(), Ok(())))
        );

        let err_reply = serde_json::json!({
            "cmd": "SET_ACTIVITY",
            "evt": "ERROR",
            "data": { "code": 4000, "message": "Invalid\n\t  Payload" },
            "nonce": "n2"
        });
        assert_eq!(
            parse_activity_reply(&err_reply),
            Some((
                Some("n2".to_string()),
                Err("code 4000: Invalid Payload".to_string())
            ))
        );

        // Unrelated command is ignored.
        let ready = serde_json::json!({
            "cmd": "DISPATCH",
            "evt": "READY",
            "data": {}
        });
        assert_eq!(parse_activity_reply(&ready), None);

        // Oversized refusal reason is truncated on one line with ellipsis.
        let long_msg = "err ".repeat(80);
        let cleaned = clean_single_line(&long_msg, MAX_REFUSAL_REASON_UTF16);
        assert!(cleaned.encode_utf16().count() <= MAX_REFUSAL_REASON_UTF16);
        assert!(cleaned.ends_with('…'));
        assert!(!cleaned.contains('\n'));
    }

    #[test]
    fn tracks_real_socket_replies_without_blocking_and_handles_silence() {
        let dir = TempDir::new("reply-tracking");
        let path = dir.path().join("discord-ipc-0");
        let listener = UnixListener::bind(&path).unwrap();
        let mode = Arc::new(std::sync::atomic::AtomicU8::new(0)); // 0=accept, 1=refuse, 2=silent
        let stop = Arc::new(AtomicBool::new(false));
        let server_mode = mode.clone();
        let server_stop = stop.clone();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let read_frame = |s: &mut UnixStream| -> Option<(u32, Value)> {
                let mut header = [0u8; 8];
                s.read_exact(&mut header).ok()?;
                let op = u32::from_le_bytes(header[0..4].try_into().unwrap());
                let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
                let mut body = vec![0u8; len];
                s.read_exact(&mut body).ok()?;
                Some((op, serde_json::from_slice(&body).ok()?))
            };
            let send_frame = |s: &mut UnixStream, v: Value| {
                let bytes = serde_json::to_vec(&v).unwrap();
                let mut frame = Vec::with_capacity(8 + bytes.len());
                frame.extend_from_slice(&1u32.to_le_bytes());
                frame.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                frame.extend_from_slice(&bytes);
                let _ = s.write_all(&frame);
            };
            let _ = read_frame(&mut stream); // handshake
            send_frame(
                &mut stream,
                json!({"cmd": "DISPATCH", "evt": "READY", "data": {}}),
            );

            while !server_stop.load(Ordering::Relaxed) {
                let Some((op, msg)) = read_frame(&mut stream) else {
                    break;
                };
                if op == 2 {
                    break;
                }
                let nonce = msg.get("nonce").cloned().unwrap_or(Value::Null);
                match server_mode.load(Ordering::Relaxed) {
                    0 => send_frame(
                        &mut stream,
                        json!({"cmd": "SET_ACTIVITY", "evt": null, "data": {}, "nonce": nonce}),
                    ),
                    1 => send_frame(
                        &mut stream,
                        json!({"cmd": "SET_ACTIVITY", "evt": "ERROR", "data": {"code": 4000, "message": "Bad\nActivity"}, "nonce": nonce}),
                    ),
                    _ => {} // silent
                }
            }
        });

        let wait_status = |client: &DiscordClient, expected: DiscordActivityStatus| {
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(2) {
                if client.activity_status() == expected {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(client.activity_status(), expected);
        };

        let mut client =
            DiscordClient::with_search_dirs("test-app", vec![dir.path().to_path_buf()]);
        client.connect().unwrap();

        client
            .set_activity_tracked(Activity::default().details("Song 1"))
            .unwrap();
        wait_status(&client, DiscordActivityStatus::Accepted);

        mode.store(1, Ordering::Relaxed);
        client
            .set_activity_tracked(Activity::default().details("Song 2"))
            .unwrap();
        wait_status(
            &client,
            DiscordActivityStatus::Refused("code 4000: Bad Activity".to_string()),
        );

        // Silent Discord: sending stays immediate and state stays Waiting with O(1) memory.
        mode.store(2, Ordering::Relaxed);
        let started = std::time::Instant::now();
        for i in 0..50 {
            client
                .set_activity_tracked(Activity::default().details("Silent"))
                .unwrap();
            let _ = i;
        }
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(client.activity_status(), DiscordActivityStatus::Waiting);
        assert!(client.reply_state.lock().unwrap().latest_nonce.is_some());

        stop.store(true, Ordering::Release);
        client.close().unwrap();
        let _ = server.join();
    }

    #[test]
    fn parses_ready_user_fields() {
        let full = json!({
            "cmd": "DISPATCH",
            "evt": "READY",
            "data": {
                "user": {
                    "id": "123456",
                    "username": "alice",
                    "global_name": "Alice Display",
                    "avatar": "a_hash09"
                }
            }
        });
        assert_eq!(
            parse_ready_user(&full),
            Some(DiscordUser {
                name: "Alice Display".into(),
                avatar_url: Some(
                    "https://cdn.discordapp.com/avatars/123456/a_hash09.png?size=64".into()
                ),
            })
        );

        let no_global_or_avatar = json!({
            "cmd": "DISPATCH",
            "evt": "READY",
            "data": {
                "user": {
                    "id": "123456",
                    "username": "alice",
                    "global_name": " ",
                    "avatar": null
                }
            }
        });
        assert_eq!(
            parse_ready_user(&no_global_or_avatar),
            Some(DiscordUser {
                name: "alice".into(),
                avatar_url: None,
            })
        );

        let bad_avatar = json!({
            "cmd": "DISPATCH",
            "evt": "READY",
            "data": {
                "user": {
                    "id": "123456",
                    "username": "alice",
                    "avatar": "../bad"
                }
            }
        });
        assert_eq!(
            parse_ready_user(&bad_avatar),
            Some(DiscordUser {
                name: "alice".into(),
                avatar_url: None,
            })
        );

        assert_eq!(parse_ready_user(&json!({})), None);
        assert_eq!(
            parse_ready_user(&json!({"evt": "ERROR", "data": {"user": {"username": "alice"}}})),
            None
        );
    }
}
