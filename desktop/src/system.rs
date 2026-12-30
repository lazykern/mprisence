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
        "[Desktop Entry]\nType=Application\nName=mprisence tray icon\nExec={quoted} --tray\nTerminal=false\nNoDisplay=true\n"
    ))
}

pub fn remove_tray_entry() -> Result<(), String> {
    let Some(path) = tray_entry() else {
        return Ok(());
    };
    match std::fs::remove_file(&path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("Could not remove {}: {err}", path.display()))
        }
        _ => Ok(()),
    }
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
        if let Some(conn) = conn {
            let proxy = conn.with_proxy(TRAY_BUS_NAME, TRAY_OBJ_PATH, Duration::from_secs(2));
            let _: Result<(), dbus::Error> = proxy.method_call(TRAY_IFACE, "Quit", ());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::render_tray_entry;

    #[test]
    fn tray_entry_quotes_special_appimage_path() {
        let entry = render_tray_entry("/home/My Apps/mprisence %1 $HOME \"q\".AppImage").unwrap();
        assert!(entry.contains(
            "Exec=\"/home/My Apps/mprisence %%1 \\\\$HOME \\\\\"q\\\\\".AppImage\" --tray"
        ));
        assert!(!entry.contains("/tmp/.mount_"));
    }
}
