use log::{debug, trace};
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

/// The socket a new connection would use. A restarted Discord binds a new file,
/// so a different value means the open connections need replacing.
pub fn current_socket() -> Option<IpcSocket> {
    find_socket(&runtime_dir())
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
