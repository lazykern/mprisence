use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{appimage, autostart};

const DESKTOP_FILENAME: &str = "io.github.lazykern.mprisence.desktop";
const PNG_RELATIVE: &str = "icons/hicolor/256x256/apps/io.github.lazykern.mprisence.png";
const SVG_RELATIVE: &str = "icons/hicolor/scalable/apps/io.github.lazykern.mprisence.svg";
const FOREIGN_ENTRY: &str = "another menu entry with this name already exists";
const DESKTOP_TEMPLATE: &str =
    include_str!("../packaging/desktop/io.github.lazykern.mprisence.desktop");
const PNG_ICON: &[u8] = include_bytes!("../packaging/desktop/io.github.lazykern.mprisence.png");
const SVG_ICON: &[u8] = include_bytes!("../packaging/desktop/io.github.lazykern.mprisence.svg");

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub installed: bool,
    /// Another entry with this name exists and is not ours.
    pub foreign: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
struct Paths {
    data_home: PathBuf,
    appimage: PathBuf,
}

impl Paths {
    fn desktop(&self) -> PathBuf {
        self.data_home.join("applications").join(DESKTOP_FILENAME)
    }

    fn png(&self) -> PathBuf {
        self.data_home.join(PNG_RELATIVE)
    }

    fn svg(&self) -> PathBuf {
        self.data_home.join(SVG_RELATIVE)
    }
}

fn home_dir() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .ok_or_else(|| "could not resolve the home folder".to_string())
}

fn data_home() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(path);
    }
    Ok(home_dir()?.join(".local/share"))
}

fn paths() -> Result<Paths, String> {
    let appimage = appimage::path().ok_or_else(|| "not running from an AppImage".to_string())?;
    Ok(Paths {
        data_home: data_home()?,
        appimage,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Missing,
    /// Not a regular file, or content that is not ours.
    Foreign,
    File(String),
}

fn read_entry(path: &Path) -> Result<Entry, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_file() => Ok(Entry::Foreign),
        Ok(_) => fs::read_to_string(path)
            .map(Entry::File)
            .map_err(|error| format!("could not read {}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Entry::Missing),
        Err(error) => Err(format!("could not read {}: {error}", path.display())),
    }
}

fn managed(content: &str) -> bool {
    content.contains(autostart::MANAGED_MARKER)
}

fn status_at(paths: &Paths) -> Status {
    match read_entry(&paths.desktop()) {
        Ok(Entry::Missing) => Status::default(),
        Ok(Entry::File(content)) if managed(&content) => Status {
            installed: true,
            ..Status::default()
        },
        Ok(Entry::File(_)) | Ok(Entry::Foreign) => Status {
            foreign: true,
            ..Status::default()
        },
        Err(error) => Status {
            error: Some(error),
            ..Status::default()
        },
    }
}

pub fn status() -> Option<Status> {
    let appimage = appimage::path()?;
    let paths = match data_home() {
        Ok(data_home) => Paths {
            data_home,
            appimage,
        },
        Err(error) => {
            return Some(Status {
                error: Some(error),
                ..Status::default()
            });
        }
    };
    Some(status_at(&paths))
}

fn desktop_string(path: &Path) -> Result<String, String> {
    let value = path
        .to_str()
        .ok_or_else(|| "AppImage path is not valid UTF-8".to_string())?;
    if value.contains('\0') {
        return Err("AppImage path contains a null byte".to_string());
    }
    Ok(value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t"))
}

fn unescape_desktop_string(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        match chars.next() {
            Some('s') => output.push(' '),
            Some('n') => output.push('\n'),
            Some('r') => output.push('\r'),
            Some('t') => output.push('\t'),
            Some('\\') => output.push('\\'),
            Some(other) => output.push(other),
            None => output.push('\\'),
        }
    }
    output
}

fn render(appimage: &Path) -> Result<String, String> {
    let exec = autostart::quote_desktop_exec(appimage).map_err(|error| error.to_string())?;
    let try_exec = desktop_string(appimage)?;
    let mut output = format!("# {}\n", autostart::MANAGED_MARKER);
    for line in DESKTOP_TEMPLATE.lines() {
        if line.starts_with("Exec=") {
            output.push_str(&format!("Exec={exec}\nTryExec={try_exec}\n"));
        } else {
            output.push_str(line);
            output.push('\n');
        }
    }
    Ok(output)
}

fn write_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    fs::write(path, contents)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn write_icons(paths: &Paths) -> Result<(), String> {
    write_file(&paths.png(), PNG_ICON)?;
    write_file(&paths.svg(), SVG_ICON)
}

fn update_database(data_home: &Path, run: bool) {
    if !run {
        return;
    }
    let mut command = Command::new("update-desktop-database");
    command.arg(data_home.join("applications"));
    appimage::strip_env(&mut command);
    let _ = command.output();
}

fn add_at(paths: &Paths, run_update: bool) -> Result<(), String> {
    match read_entry(&paths.desktop())? {
        Entry::Missing => {}
        Entry::File(content) if managed(&content) => {}
        Entry::File(_) | Entry::Foreign => return Err(FOREIGN_ENTRY.to_string()),
    }
    write_icons(paths)?;
    write_file(&paths.desktop(), render(&paths.appimage)?.as_bytes())?;
    update_database(&paths.data_home, run_update);
    Ok(())
}

pub fn add() -> Result<(), String> {
    add_at(&paths()?, true)
}

fn remove_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("could not remove {}: {error}", path.display())),
    }
}

fn remove_at(paths: &Paths, foreign_is_error: bool, run_update: bool) -> Result<bool, String> {
    let content = match read_entry(&paths.desktop())? {
        Entry::Missing => return Ok(false),
        Entry::Foreign => {
            return if foreign_is_error {
                Err(FOREIGN_ENTRY.to_string())
            } else {
                Ok(false)
            };
        }
        Entry::File(content) => content,
    };
    if !managed(&content) {
        return if foreign_is_error {
            Err(FOREIGN_ENTRY.to_string())
        } else {
            Ok(false)
        };
    }
    remove_file(&paths.png())?;
    remove_file(&paths.svg())?;
    remove_file(&paths.desktop())?;
    update_database(&paths.data_home, run_update);
    Ok(true)
}

pub fn remove() -> Result<(), String> {
    remove_at(&paths()?, true, true).map(|_| ())
}

pub fn remove_if_managed() -> Result<bool, String> {
    let paths = paths()?;
    if !entry_targets_our_appimage(&paths)? {
        return Ok(false);
    }
    remove_at(&paths, false, true)
}

/// The menu entry names this AppImage or a file that is gone, so Uninstall
/// may remove it. Entries pointing at another existing program stay.
fn entry_targets_our_appimage(paths: &Paths) -> Result<bool, String> {
    let Entry::File(content) = read_entry(&paths.desktop())? else {
        return Ok(false);
    };
    if !managed(&content) {
        return Ok(false);
    }
    let program = entry_value(&content, "TryExec")
        .map(unescape_desktop_string)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            entry_value(&content, "Exec").and_then(|value| {
                autostart::parse_desktop_exec(value)
                    .map(|(program, _)| program.to_string_lossy().into_owned())
            })
        });
    let Some(program) = program else {
        return Ok(false);
    };
    Ok(autostart::entry_file_is_ours(
        Path::new(&program),
        Some(&paths.appimage),
    ))
}

fn entry_value<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    content.lines().find_map(|line| {
        let (candidate, value) = line.split_once('=')?;
        (candidate.trim() == key).then_some(value)
    })
}

fn repair_at(paths: &Paths, run_update: bool) -> Result<bool, String> {
    let content = match read_entry(&paths.desktop())? {
        Entry::Missing | Entry::Foreign => return Ok(false),
        Entry::File(content) => content,
    };
    if !managed(&content) {
        return Ok(false);
    }
    let Some(target) = entry_value(&content, "TryExec").map(unescape_desktop_string) else {
        return Ok(false);
    };
    match fs::metadata(&target) {
        Ok(metadata) if metadata.is_file() => return Ok(false),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("could not read {target}: {error}")),
    }
    write_file(&paths.desktop(), render(&paths.appimage)?.as_bytes())?;
    update_database(&paths.data_home, run_update);
    Ok(true)
}

pub fn repair() -> Result<bool, String> {
    if appimage::path().is_none() {
        return Ok(false);
    }
    repair_at(&paths()?, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "mprisence appmenu {label} {}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn paths(root: &Path, appimage: &Path) -> Paths {
        Paths {
            data_home: root.join("data home"),
            appimage: appimage.to_path_buf(),
        }
    }

    fn validate(path: &Path) {
        let Ok(output) = Command::new("desktop-file-validate").arg(path).output() else {
            return;
        };
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn add_and_remove_write_only_the_menu_files() {
        let root = scratch_dir("round trip");
        let appimage = root.join("My App %1 $HOME \"quoted\".AppImage");
        fs::write(&appimage, b"appimage").unwrap();
        let paths = paths(&root, &appimage);
        let unrelated = paths.data_home.join("applications/keep.desktop");
        fs::create_dir_all(unrelated.parent().unwrap()).unwrap();
        fs::write(&unrelated, "keep").unwrap();

        add_at(&paths, false).unwrap();
        let entry = fs::read_to_string(paths.desktop()).unwrap();
        assert!(entry.contains(autostart::MANAGED_MARKER));
        assert!(entry.contains("TryExec="));
        assert!(!entry.contains("TryExec=\""));
        assert!(entry.contains("%1 $HOME \"quoted\".AppImage"));
        assert_eq!(fs::read(paths.png()).unwrap(), PNG_ICON);
        assert_eq!(fs::read(paths.svg()).unwrap(), SVG_ICON);
        assert!(status_at(&paths).installed);
        validate(&paths.desktop());

        assert_eq!(remove_at(&paths, true, false), Ok(true));
        assert!(!paths.desktop().exists());
        assert!(!paths.png().exists());
        assert!(!paths.svg().exists());
        assert!(unrelated.exists());
        assert_eq!(remove_at(&paths, true, false), Ok(false));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_foreign_entry_is_never_changed() {
        let root = scratch_dir("foreign");
        let appimage = root.join("current.AppImage");
        fs::write(&appimage, b"appimage").unwrap();
        let paths = paths(&root, &appimage);
        fs::create_dir_all(paths.desktop().parent().unwrap()).unwrap();
        fs::create_dir_all(paths.png().parent().unwrap()).unwrap();
        fs::create_dir_all(paths.svg().parent().unwrap()).unwrap();
        let original = "[Desktop Entry]\nName=Custom\nExec=/custom/mprisence\n";
        fs::write(paths.desktop(), original).unwrap();
        fs::write(paths.png(), b"custom png").unwrap();
        fs::write(paths.svg(), b"custom svg").unwrap();

        assert_eq!(add_at(&paths, false), Err(FOREIGN_ENTRY.to_string()));
        assert_eq!(repair_at(&paths, false), Ok(false));
        assert_eq!(
            remove_at(&paths, true, false),
            Err(FOREIGN_ENTRY.to_string())
        );
        assert_eq!(remove_at(&paths, false, false), Ok(false));
        assert_eq!(fs::read_to_string(paths.desktop()).unwrap(), original);
        assert_eq!(fs::read(paths.png()).unwrap(), b"custom png");
        assert_eq!(fs::read(paths.svg()).unwrap(), b"custom svg");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repair_rewrites_only_a_managed_entry_whose_target_is_missing() {
        let root = scratch_dir("repair");
        let missing = root.join("missing.AppImage");
        let current = root.join("current.AppImage");
        let existing = root.join("existing.AppImage");
        fs::write(&current, b"current").unwrap();
        fs::write(&existing, b"existing").unwrap();
        let paths = paths(&root, &current);
        fs::create_dir_all(paths.desktop().parent().unwrap()).unwrap();
        fs::write(paths.desktop(), render(&missing).unwrap()).unwrap();

        assert_eq!(repair_at(&paths, false), Ok(true));
        let repaired = fs::read_to_string(paths.desktop()).unwrap();
        assert!(repaired.contains(&format!("TryExec={}", current.display())));

        fs::write(paths.desktop(), render(&existing).unwrap()).unwrap();
        let before = fs::read_to_string(paths.desktop()).unwrap();
        assert_eq!(repair_at(&paths, false), Ok(false));
        assert_eq!(fs::read_to_string(paths.desktop()).unwrap(), before);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_symlinked_entry_is_foreign_but_not_an_error() {
        let root = scratch_dir("symlink");
        let appimage = root.join("current.AppImage");
        fs::write(&appimage, b"appimage").unwrap();
        let paths = paths(&root, &appimage);
        fs::create_dir_all(paths.desktop().parent().unwrap()).unwrap();
        let target = root.join("target.desktop");
        fs::write(&target, "[Desktop Entry]\nName=Custom\n").unwrap();
        std::os::unix::fs::symlink(&target, paths.desktop()).unwrap();

        let status = status_at(&paths);
        assert!(status.foreign);
        assert!(status.error.is_none());
        assert_eq!(repair_at(&paths, false), Ok(false));
        assert_eq!(remove_at(&paths, false, false), Ok(false));
        assert_eq!(
            remove_at(&paths, true, false),
            Err(FOREIGN_ENTRY.to_string())
        );
        assert_eq!(add_at(&paths, false), Err(FOREIGN_ENTRY.to_string()));
        assert!(target.exists());
        assert!(paths.desktop().exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unreadable_entry_returns_an_error() {
        let root = scratch_dir("unreadable");
        let appimage = root.join("current.AppImage");
        fs::write(&appimage, b"appimage").unwrap();
        let paths = paths(&root, &appimage);
        fs::create_dir_all(paths.desktop().parent().unwrap()).unwrap();
        fs::write(paths.desktop(), b"not readable").unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(paths.desktop()).unwrap().permissions();
        perms.set_mode(0o000);
        fs::set_permissions(paths.desktop(), perms).unwrap();
        let result = entry_targets_our_appimage(&paths);
        let mut restore = fs::metadata(paths.desktop()).unwrap().permissions();
        restore.set_mode(0o644);
        fs::set_permissions(paths.desktop(), restore).unwrap();
        if unsafe { libc::geteuid() } != 0 {
            assert!(result.is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn desktop_strings_round_trip_special_paths() {
        let path = Path::new("/home/My Apps/a\\b %1 $HOME \"q\".AppImage");
        let encoded = desktop_string(path).unwrap();
        assert_eq!(unescape_desktop_string(&encoded), path.to_str().unwrap());
        assert!(!encoded.contains("\\\""));
        let entry = render(path).unwrap();
        assert!(entry.contains("Exec="));
        assert!(entry.contains("TryExec="));
    }
}
