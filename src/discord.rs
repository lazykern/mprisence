#[cfg(unix)]
use discord_rich_presence::{error::Error as IpcError, DiscordIpc};
use log::{debug, trace};
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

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
}

#[cfg(unix)]
impl DiscordClient {
    pub fn new<T: AsRef<str>>(client_id: T) -> Self {
        Self {
            client_id: client_id.as_ref().to_string(),
            socket: None,
            connected_socket: None,
            search_dirs: None,
        }
    }

    #[cfg(test)]
    pub fn with_search_dirs<T: AsRef<str>>(client_id: T, search_dirs: Vec<PathBuf>) -> Self {
        Self {
            client_id: client_id.as_ref().to_string(),
            socket: None,
            connected_socket: None,
            search_dirs: Some(search_dirs),
        }
    }

    pub fn connected_socket(&self) -> Option<&IpcSocket> {
        self.connected_socket.as_ref()
    }

    fn candidate_dirs(&self) -> Vec<PathBuf> {
        self.search_dirs
            .clone()
            .unwrap_or_else(search_dirs_from_env)
    }

    fn connect_first(&mut self, do_handshake: bool) -> Result<(), IpcError> {
        self.socket = None;
        self.connected_socket = None;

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
                    self.socket = Some(socket);
                    self.connected_socket = Some((pipe, modified));
                    if !do_handshake {
                        return Ok(());
                    }
                    match self.send_handshake() {
                        Ok(()) => return Ok(()),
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
        if self.socket.is_some() {
            let _ = self.send(serde_json::json!({}), 2);
        }
        self.connected_socket = None;
        if let Some(mut socket) = self.socket.take() {
            let flush_result = socket.flush().map_err(IpcError::FlushError);
            let _ = socket.shutdown(Shutdown::Both);
            flush_result?;
        }
        Ok(())
    }
}

#[cfg(not(unix))]
pub use discord_rich_presence::DiscordIpcClient as DiscordClient;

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
}
