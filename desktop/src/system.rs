//! Start at login and the tray icon, which live outside config.toml.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dbus::blocking::Connection;
use mprisence::autostart::{self, Method};

use crate::ipc::spawn_reaped;
use crate::portal::tray_is_running;
use crate::single_instance::{TRAY_BUS_NAME, TRAY_IFACE, TRAY_OBJ_PATH};

const TRAY_ENTRY: &str = "io.github.lazykern.mprisence.Tray.desktop";

pub fn login_enabled() -> bool {
    autostart::status().enabled()
}

/// Only changes what happens at the next login.
pub fn set_login(on: bool) -> Result<(), String> {
    let done = if on {
        autostart::enable(Method::Auto, true)
    } else {
        autostart::disable(true)
    };
    done.map(|_| ()).map_err(|e| e.to_string())
}

fn autostart_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|dir| dir.join("autostart"))
}

fn tray_entry() -> Option<PathBuf> {
    autostart_dir().map(|dir| dir.join(TRAY_ENTRY))
}

pub fn tray_at_login() -> bool {
    tray_entry().is_some_and(|path| path.exists())
}

fn render_tray_entry(executable: &str) -> Result<String, String> {
    let quoted = autostart::quote_desktop_exec(Path::new(executable)).map_err(|e| e.to_string())?;
    Ok(format!(
        "# {}\n[Desktop Entry]\nType=Application\nName=mprisence tray icon\nExec={quoted} --tray\nTerminal=false\nNoDisplay=true\n",
        autostart::MANAGED_MARKER
    ))
}

pub fn remove_tray_entry() -> Result<(), String> {
    let Some(path) = tray_entry() else {
        return Ok(());
    };
    let executable = mprisence::appimage::path()
        .map(Ok)
        .unwrap_or_else(std::env::current_exe)
        .map_err(|e| e.to_string())?;
    remove_tray_entry_at(&path, &|content| {
        tray_entry_targets_self(content, &executable)
    })
    .map(|_| ())
}

/// The entry targets the program this process runs as, so its own Quit and
/// the settings toggle may remove it. Foreign files and symlinks stay.
fn tray_entry_targets_self(content: &str, executable: &Path) -> bool {
    if !mprisence::autostart::tray_entry_is_managed(content) {
        return false;
    }
    let Some(value) = content.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim() == "Exec").then_some(value)
    }) else {
        return false;
    };
    let Some((program, args)) = mprisence::autostart::parse_desktop_exec(value) else {
        return false;
    };
    args == ["--tray"] && mprisence::autostart::same_file(&program, executable)
}

pub fn remove_tray_entry_for_uninstall() -> Result<bool, String> {
    let Some(path) = tray_entry() else {
        return Ok(false);
    };
    remove_tray_entry_at(&path, &|content| {
        mprisence::autostart::entry_points_at_our_appimage(
            content,
            "Exec",
            mprisence::autostart::EntryKind::Tray,
            mprisence::appimage::path().as_deref(),
        )
    })
}

fn remove_tray_entry_at(path: &Path, ours: &dyn Fn(&str) -> bool) -> Result<bool, String> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("Could not read {}: {error}", path.display())),
    };
    if !metadata.file_type().is_file() {
        return Ok(false);
    }
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if !ours(&content) {
        return Ok(false);
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("Could not remove {}: {error}", path.display())),
    }
}

fn quit_tray(conn: Option<&Connection>) -> Result<(), String> {
    let Some(conn) = conn else {
        return Ok(());
    };
    let proxy = conn.with_proxy(TRAY_BUS_NAME, TRAY_OBJ_PATH, Duration::from_secs(2));
    let result: Result<(), dbus::Error> = proxy.method_call(TRAY_IFACE, "Quit", ());
    result.map_err(|error| format!("Could not stop the tray icon: {error}"))
}

pub fn stop_tray_for_uninstall(conn: Option<&Connection>) -> Result<(), String> {
    let Some(conn) = conn else {
        return Ok(());
    };
    if !tray_is_running(conn) {
        return Ok(());
    }
    // Only quit a tray that runs from this AppImage; anything unreadable
    // stays running and is not an error.
    let ours = match (tray_pid(conn), mprisence::appimage::path()) {
        (Some(pid), Some(appimage)) => mprisence::appimage::process_runs_from(pid, &appimage),
        _ => false,
    };
    if ours {
        quit_tray(Some(conn))?;
    }
    Ok(())
}

fn tray_pid(conn: &Connection) -> Option<u32> {
    let proxy = conn.with_proxy(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        Duration::from_secs(2),
    );
    let (pid,): (u32,) = proxy
        .method_call(
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            (TRAY_BUS_NAME,),
        )
        .ok()?;
    Some(pid)
}

fn add_tray_entry(executable: &str) -> Result<(), String> {
    let path = tray_entry().ok_or("No home folder.")?;
    let entry = render_tray_entry(executable)?;
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, entry))
        .map_err(|err| format!("Could not write {}: {err}", path.display()))
}

/// On starts the icon now and at login, off stops it and removes that.
pub fn set_tray(conn: Option<&Connection>, on: bool) -> Result<(), String> {
    if on {
        let exe = mprisence::appimage::path()
            .map(Ok)
            .unwrap_or_else(std::env::current_exe)
            .map_err(|e| e.to_string())?;
        add_tray_entry(&exe.to_string_lossy())?;
        if conn.is_some_and(tray_is_running) {
            return Ok(());
        }
        let mut command = Command::new(&exe);
        command.arg("--tray");
        spawn_reaped(command).map_err(|e| format!("Could not start the tray icon: {e}"))
    } else {
        remove_tray_entry()?;
        let _ = quit_tray(conn);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{remove_tray_entry_at, render_tray_entry, tray_entry_targets_self};
    use std::fs;
    use std::path::Path;

    #[test]
    fn tray_entry_quotes_special_appimage_path() {
        let entry = render_tray_entry("/home/My Apps/mprisence %1 $HOME \"q\".AppImage").unwrap();
        assert!(entry.contains(
            "Exec=\"/home/My Apps/mprisence %%1 \\\\$HOME \\\\\"q\\\\\".AppImage\" --tray"
        ));
        assert!(!entry.contains("/tmp/.mount_"));
    }

    #[test]
    fn uninstall_removes_our_tray_entry_and_leaves_a_foreign_one() {
        let root =
            std::env::temp_dir().join(format!("mprisence-tray-uninstall-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let current = root.join("mprisence");
        fs::write(&current, b"appimage").unwrap();
        let ours = root.join("ours.desktop");
        let foreign = root.join("foreign.desktop");
        let packaged = root.join("packaged.desktop");
        fs::write(&ours, render_tray_entry(current.to_str().unwrap()).unwrap()).unwrap();
        fs::write(
            &foreign,
            "[Desktop Entry]\nName=Custom\nExec=/custom/tray\n",
        )
        .unwrap();
        fs::write(
            &packaged,
            render_tray_entry("/usr/bin/mprisence-desktop").unwrap(),
        )
        .unwrap();

        let uninstall_ours = |content: &str| {
            mprisence::autostart::entry_points_at_our_appimage(
                content,
                "Exec",
                mprisence::autostart::EntryKind::Tray,
                Some(&current),
            )
        };
        assert!(uninstall_ours(&fs::read_to_string(&ours).unwrap()));
        assert!(!uninstall_ours(&fs::read_to_string(&foreign).unwrap()));
        assert!(
            !uninstall_ours(&fs::read_to_string(&packaged).unwrap()),
            "a packaged tray entry is not ours"
        );
        assert_eq!(remove_tray_entry_at(&ours, &uninstall_ours), Ok(true));
        assert_eq!(remove_tray_entry_at(&foreign, &uninstall_ours), Ok(false));
        assert_eq!(remove_tray_entry_at(&packaged, &uninstall_ours), Ok(false));
        assert!(!ours.exists());
        assert!(foreign.exists());
        assert!(packaged.exists());
        assert_eq!(remove_tray_entry_at(&ours, &uninstall_ours), Ok(false));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn quit_removes_only_the_entry_targeting_this_program() {
        let root = std::env::temp_dir().join(format!("mprisence-tray-quit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let exe = root.join("mprisence-desktop");
        fs::write(&exe, b"bin").unwrap();
        let ours = root.join("ours.desktop");
        let other = root.join("other.desktop");
        fs::write(&ours, render_tray_entry(exe.to_str().unwrap()).unwrap()).unwrap();
        fs::write(
            &other,
            render_tray_entry("/usr/bin/mprisence-desktop").unwrap(),
        )
        .unwrap();

        let targets_self = |content: &str| tray_entry_targets_self(content, &exe);
        assert!(targets_self(&fs::read_to_string(&ours).unwrap()));
        assert!(!targets_self(&fs::read_to_string(&other).unwrap()));
        assert_eq!(remove_tray_entry_at(&ours, &targets_self), Ok(true));
        assert_eq!(remove_tray_entry_at(&other, &targets_self), Ok(false));
        assert!(other.exists());

        // A symlink at the entry path is never removed.
        let link = root.join("link.desktop");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert_eq!(remove_tray_entry_at(&link, &targets_self), Ok(false));
        assert!(other.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tray_entry_targets_self_parses_quoted_paths() {
        let entry = render_tray_entry("/home/My Apps/mprisence \"q\".AppImage").unwrap();
        assert!(tray_entry_targets_self(
            &entry,
            Path::new("/home/My Apps/mprisence \"q\".AppImage")
        ));
        assert!(!tray_entry_targets_self(
            &entry,
            Path::new("/other/AppImage")
        ));
    }
}
