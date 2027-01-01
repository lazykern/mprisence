use super::{
    CHROME_EXTENSION_ID, CHROME_EXTENSION_ID_DEV, EXTENSION_ID, HOST_MANIFEST_FILENAME, HOST_NAME,
    WRAPPER_FILENAME, WRAPPER_HEADER, WRAPPER_PREFIX, WRAPPER_SUFFIX,
};
use crate::service;
use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeState {
    NotSetUp,
    Ready,
    Stale,
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserStatus {
    pub browser: String,
    pub state: BridgeState,
    pub manifest_path: PathBuf,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BridgeStatus {
    pub browsers: Vec<BrowserStatus>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallResult {
    pub browser: String,
    pub manifest_path: PathBuf,
    pub result: Result<(), String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReport {
    pub binary: Result<PathBuf, String>,
    pub results: Vec<InstallResult>,
    pub error: Option<String>,
}

impl InstallReport {
    pub fn error(&self) -> Option<String> {
        if let Some(error) = &self.error {
            return Some(error.clone());
        }
        if let Err(error) = &self.binary {
            return Some(error.clone());
        }
        self.results.iter().find_map(|result| {
            result
                .result
                .as_ref()
                .err()
                .map(|error| format!("{}: {error}", result.browser))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    pub binary: Result<PathBuf, String>,
    pub status: BridgeStatus,
    pub dbus_available: bool,
    pub competing_players: Result<Vec<String>, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallReport {
    pub removed: Vec<(String, PathBuf)>,
    pub missing: Vec<(String, PathBuf)>,
    pub wrapper_removed: Option<PathBuf>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppImageUninstallReport {
    pub removed: Vec<PathBuf>,
    pub wrapper_removed: Option<PathBuf>,
    pub errors: Vec<String>,
}

pub fn wrapper_path() -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join("mprisence").join(WRAPPER_FILENAME))
}

fn quote_shell_arg(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn render_wrapper(appimage: &Path) -> Result<String, String> {
    let value = appimage
        .to_str()
        .ok_or_else(|| "AppImage path is not valid UTF-8".to_string())?;
    if value.contains(['\n', '\r']) {
        return Err("AppImage path contains a newline".to_string());
    }
    Ok(format!(
        "{WRAPPER_HEADER}{WRAPPER_PREFIX}{}{WRAPPER_SUFFIX}",
        quote_shell_arg(value)
    ))
}

pub fn parse_wrapper_target(content: &str) -> Option<PathBuf> {
    let rest = content
        .strip_prefix(WRAPPER_HEADER)?
        .strip_prefix(WRAPPER_PREFIX)?
        .strip_suffix(WRAPPER_SUFFIX)?;
    let inner = rest.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(PathBuf::from(inner.replace("'\\''", "'")))
}

fn write_wrapper_at(path: &Path, appimage: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create wrapper dir: {e}"))?;
    }
    let content = render_wrapper(appimage)?;
    fs::write(path, content).map_err(|e| format!("write web host wrapper: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod web host wrapper: {e}"))?;
    }
    Ok(())
}

fn write_wrapper(appimage: &Path) -> Result<PathBuf, String> {
    let path = wrapper_path().ok_or_else(|| "could not resolve user data directory".to_string())?;
    write_wrapper_at(&path, appimage)?;
    Ok(path)
}

pub fn manifest_binary() -> Result<PathBuf, String> {
    if let Some(appimage) = crate::appimage::path() {
        return write_wrapper(&appimage);
    }
    service::find_mprisence_exe()
}

fn doctor_binary() -> Result<PathBuf, String> {
    if crate::appimage::path().is_some() {
        return wrapper_path().ok_or_else(|| "could not resolve user data directory".to_string());
    }
    service::find_mprisence_exe()
}

pub fn repair_appimage_wrapper() -> Result<bool, String> {
    let Some(appimage) = crate::appimage::path() else {
        return Ok(false);
    };
    repair_wrapper_at(wrapper_path().as_deref(), &appimage)
}

fn repair_wrapper_at(path: Option<&Path>, appimage: &Path) -> Result<bool, String> {
    let Some(path) = path else {
        return Ok(false);
    };
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(false);
    };
    if !metadata.file_type().is_file() {
        return Ok(false);
    }
    let content = fs::read_to_string(path).map_err(|e| format!("read web host wrapper: {e}"))?;
    let Some(target) = parse_wrapper_target(&content) else {
        return Ok(false);
    };
    if target.exists() {
        return Ok(false);
    }
    write_wrapper_at(path, appimage)?;
    Ok(true)
}

fn home_dir() -> Result<PathBuf, String> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
        .ok_or_else(|| "Could not resolve the home folder.".to_string())
}

fn config_root() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(path);
    }
    Ok(home_dir()?.join(".config"))
}

fn manifest_dir_firefox() -> Result<PathBuf, String> {
    Ok(home_dir()?.join(".mozilla/native-messaging-hosts"))
}

fn manifest_dir_chromium() -> Result<PathBuf, String> {
    Ok(config_root()?.join("chromium/NativeMessagingHosts"))
}

fn manifest_dir_google_chrome() -> Result<PathBuf, String> {
    Ok(config_root()?.join("google-chrome/NativeMessagingHosts"))
}

fn chromium_manifest_targets() -> Result<Vec<(String, PathBuf)>, String> {
    let config_root = config_root()?;
    let mut targets = BTreeMap::<String, PathBuf>::new();
    targets.insert("Chromium".into(), manifest_dir_chromium()?);
    targets.insert("Google Chrome".into(), manifest_dir_google_chrome()?);

    if let Ok(entries) = fs::read_dir(&config_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let is_chrome_family = name == "chromium"
                || name.starts_with("chromium-")
                || name == "google-chrome"
                || name.starts_with("google-chrome-");
            if !is_chrome_family {
                continue;
            }
            let label = if name == "chromium" {
                "Chromium".to_string()
            } else if name == "google-chrome" {
                "Google Chrome".to_string()
            } else {
                format!("Chrome profile root {name}")
            };
            targets.insert(label, path.join("NativeMessagingHosts"));
        }
    }
    Ok(targets.into_iter().collect())
}

pub fn manifest_targets() -> Result<Vec<(String, PathBuf)>, String> {
    let mut targets = vec![("Firefox".to_string(), manifest_dir_firefox()?)];
    targets.extend(chromium_manifest_targets()?);
    Ok(targets)
}

fn all_manifest_dirs() -> Result<Vec<PathBuf>, String> {
    Ok(manifest_targets()?
        .into_iter()
        .map(|(_, dir)| dir)
        .collect())
}

fn any_manifest_uses(target: &Path) -> bool {
    let Some(target_str) = target.to_str() else {
        return false;
    };
    all_manifest_dirs().is_ok_and(|dirs| {
        dirs.into_iter().any(|dir| {
            let Ok(content) = fs::read_to_string(dir.join(HOST_MANIFEST_FILENAME)) else {
                return false;
            };
            serde_json::from_str::<serde_json::Value>(&content)
                .ok()
                .and_then(|manifest| {
                    manifest
                        .get("path")?
                        .as_str()
                        .map(|path| path == target_str)
                })
                .unwrap_or(false)
        })
    })
}

#[derive(Debug)]
enum TargetProblem {
    Stale(String),
    Unreadable(String),
}

fn inspect_target(binary_path: &str) -> Result<(), TargetProblem> {
    let path = Path::new(binary_path);
    match fs::metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(TargetProblem::Stale("binary missing/stale".to_string()));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(TargetProblem::Stale("binary missing/stale".to_string()));
        }
        Err(error) => {
            return Err(TargetProblem::Unreadable(format!(
                "could not read binary: {error}"
            )));
        }
    }
    if let Ok(content) = fs::read_to_string(path) {
        if let Some(target) = parse_wrapper_target(&content) {
            if !target.is_file() {
                return Err(TargetProblem::Stale(format!(
                    "AppImage missing: {}",
                    target.display()
                )));
            }
        }
    }
    Ok(())
}

fn inspect_manifest(browser: String, dir: PathBuf) -> BrowserStatus {
    let manifest_path = dir.join(HOST_MANIFEST_FILENAME);
    let content = match fs::read_to_string(&manifest_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return BrowserStatus {
                browser,
                state: BridgeState::NotSetUp,
                manifest_path,
                reason: None,
            };
        }
        Err(error) => {
            return BrowserStatus {
                browser,
                state: BridgeState::Unreadable,
                manifest_path,
                reason: Some(format!("read error: {error}")),
            };
        }
    };
    let manifest = match serde_json::from_str::<serde_json::Value>(&content) {
        Ok(manifest) => manifest,
        Err(error) => {
            return BrowserStatus {
                browser,
                state: BridgeState::Unreadable,
                manifest_path,
                reason: Some(format!("invalid JSON: {error}")),
            };
        }
    };
    let Some(binary) = manifest
        .get("path")
        .and_then(|path| path.as_str())
        .filter(|path| !path.is_empty())
    else {
        return BrowserStatus {
            browser,
            state: BridgeState::Unreadable,
            manifest_path,
            reason: Some("manifest has no path".to_string()),
        };
    };
    match inspect_target(binary) {
        Ok(()) => BrowserStatus {
            browser,
            state: BridgeState::Ready,
            manifest_path,
            reason: None,
        },
        Err(TargetProblem::Stale(reason)) => BrowserStatus {
            browser,
            state: BridgeState::Stale,
            manifest_path,
            reason: Some(reason),
        },
        Err(TargetProblem::Unreadable(reason)) => BrowserStatus {
            browser,
            state: BridgeState::Unreadable,
            manifest_path,
            reason: Some(reason),
        },
    }
}

pub fn status() -> BridgeStatus {
    match manifest_targets() {
        Ok(targets) => BridgeStatus {
            browsers: targets
                .into_iter()
                .map(|(browser, dir)| inspect_manifest(browser, dir))
                .collect(),
            error: None,
        },
        Err(error) => BridgeStatus {
            browsers: Vec::new(),
            error: Some(error),
        },
    }
}

fn manifest_json(browser: &str, binary: &Path) -> Result<String, String> {
    let binary = binary
        .to_str()
        .ok_or_else(|| "binary path is not UTF-8".to_string())?;
    let manifest = if browser == "Firefox" {
        serde_json::json!({
            "name": HOST_NAME,
            "description": "mprisence - sends browser media to MPRIS",
            "path": binary,
            "type": "stdio",
            "allowed_extensions": [EXTENSION_ID],
        })
    } else {
        serde_json::json!({
            "name": HOST_NAME,
            "description": "mprisence - sends browser media to MPRIS",
            "path": binary,
            "type": "stdio",
            "allowed_origins": [
                format!("chrome-extension://{CHROME_EXTENSION_ID}/"),
                format!("chrome-extension://{CHROME_EXTENSION_ID_DEV}/"),
            ],
        })
    };
    serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())
}

fn write_manifest(browser: &str, dir: &Path, binary: &Path) -> Result<PathBuf, String> {
    let path = dir.join(HOST_MANIFEST_FILENAME);
    let content = manifest_json(browser, binary)?;
    fs::create_dir_all(dir).map_err(|e| format!("create manifest dir: {e}"))?;
    fs::write(&path, content).map_err(|e| format!("write manifest: {e}"))?;
    Ok(path)
}

fn install_targets(
    browsers: &[String],
    binary: &Path,
    targets: Vec<(String, PathBuf)>,
) -> Vec<InstallResult> {
    let requested =
        |name: &str| browsers.is_empty() || browsers.iter().any(|browser| browser == name);
    let mut results = Vec::new();
    for (browser, dir) in targets {
        let family = if browser == "Firefox" {
            "firefox"
        } else {
            "chromium"
        };
        if !requested(family) {
            continue;
        }
        let manifest_path = dir.join(HOST_MANIFEST_FILENAME);
        let result = write_manifest(&browser, &dir, binary).map(|_| ());
        results.push(InstallResult {
            browser,
            manifest_path,
            result,
        });
    }
    results
}

pub fn install_blocking(browsers: &[String]) -> InstallReport {
    let binary = manifest_binary();
    let mut report = InstallReport {
        binary,
        results: Vec::new(),
        error: None,
    };
    let Ok(binary_path) = report.binary.clone() else {
        return report;
    };
    let targets = match manifest_targets() {
        Ok(targets) => targets,
        Err(error) => {
            report.error = Some(error);
            return report;
        }
    };
    report.results = install_targets(browsers, &binary_path, targets);
    report
}

pub async fn install(browsers: Vec<String>) -> InstallReport {
    install_blocking(&browsers)
}

pub fn uninstall_blocking(browsers: &[String]) -> UninstallReport {
    let mut report = UninstallReport::default();
    let targets = match manifest_targets() {
        Ok(targets) => targets,
        Err(error) => {
            report.error = Some(error);
            return report;
        }
    };
    let requested =
        |name: &str| browsers.is_empty() || browsers.iter().any(|browser| browser == name);
    for (browser, dir) in targets {
        let family = if browser == "Firefox" {
            "firefox"
        } else {
            "chromium"
        };
        if !requested(family) {
            continue;
        }
        let path = dir.join(HOST_MANIFEST_FILENAME);
        if path.exists() {
            if fs::remove_file(&path).is_ok() {
                report.removed.push((browser, path));
            }
        } else {
            report.missing.push((browser, path));
        }
    }
    if let Some(wrapper) = wrapper_path() {
        if wrapper.exists() && !any_manifest_uses(&wrapper) && fs::remove_file(&wrapper).is_ok() {
            report.wrapper_removed = Some(wrapper);
        }
    }
    report
}

pub fn uninstall_appimage_blocking() -> AppImageUninstallReport {
    let Some(appimage) = crate::appimage::path() else {
        return AppImageUninstallReport {
            errors: vec!["not running from an AppImage".to_string()],
            ..Default::default()
        };
    };
    let targets = match manifest_targets() {
        Ok(targets) => targets,
        Err(error) => {
            return AppImageUninstallReport {
                errors: vec![error],
                ..Default::default()
            };
        }
    };
    uninstall_appimage_at(targets, wrapper_path().as_deref(), &appimage)
}

fn uninstall_appimage_at(
    targets: Vec<(String, PathBuf)>,
    wrapper: Option<&Path>,
    appimage: &Path,
) -> AppImageUninstallReport {
    let mut report = AppImageUninstallReport::default();
    let Some(wrapper) = wrapper else {
        report
            .errors
            .push("could not resolve the browser wrapper path".to_string());
        return report;
    };
    if fs::symlink_metadata(wrapper).is_ok() && !appimage_wrapper_is_ours(wrapper, appimage) {
        return report;
    }

    for (browser, dir) in &targets {
        let path = dir.join(HOST_MANIFEST_FILENAME);
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                report.errors.push(format!(
                    "could not read the {browser} manifest {}: {error}",
                    path.display()
                ));
                continue;
            }
        };
        let manifest = match serde_json::from_str::<serde_json::Value>(&content) {
            Ok(manifest) => manifest,
            // Not JSON we wrote, so it cannot be ours to remove.
            Err(_) => continue,
        };
        let Some(binary) = manifest.get("path").and_then(|path| path.as_str()) else {
            continue;
        };
        if !same_path(Path::new(binary), wrapper) {
            continue;
        }
        if fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.file_type().is_file()) {
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => report.removed.push(path),
            Err(error) => report.errors.push(format!(
                "could not remove the {browser} manifest {}: {error}",
                path.display()
            )),
        }
    }

    if !appimage_wrapper_is_ours(wrapper, appimage) || manifest_uses_path(&targets, wrapper) {
        return report;
    }
    match fs::remove_file(wrapper) {
        Ok(()) => report.wrapper_removed = Some(wrapper.to_path_buf()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => report.errors.push(format!(
            "could not remove the browser wrapper {}: {error}",
            wrapper.display()
        )),
    }
    report
}

fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || match (fs::canonicalize(left), fs::canonicalize(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
}

fn appimage_wrapper_is_ours(wrapper: &Path, appimage: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(wrapper) else {
        return false;
    };
    if !metadata.file_type().is_file() {
        return false;
    }
    let Ok(content) = fs::read_to_string(wrapper) else {
        return false;
    };
    let Some(target) = parse_wrapper_target(&content) else {
        return false;
    };
    crate::autostart::entry_file_is_ours(&target, Some(appimage))
}

fn manifest_uses_path(targets: &[(String, PathBuf)], binary: &Path) -> bool {
    targets.iter().any(|(_, dir)| {
        let path = dir.join(HOST_MANIFEST_FILENAME);
        let content = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        };
        let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&content) else {
            return true;
        };
        manifest
            .get("path")
            .and_then(|path| path.as_str())
            .is_some_and(|path| same_path(Path::new(path), binary))
    })
}

pub async fn uninstall(browsers: Vec<String>) -> UninstallReport {
    uninstall_blocking(&browsers)
}

pub async fn doctor() -> DoctorReport {
    DoctorReport {
        binary: doctor_binary(),
        status: status(),
        dbus_available: env::var("DBUS_SESSION_BUS_ADDRESS").is_ok(),
        competing_players: scan_competing_mpris().await,
    }
}

async fn scan_competing_mpris() -> Result<Vec<String>, String> {
    use mpris_server::zbus;
    const PREFIX: &str = "org.mpris.MediaPlayer2.";

    let conn = zbus::Connection::session()
        .await
        .map_err(|e| e.to_string())?;
    let proxy = zbus::fdo::DBusProxy::new(&conn)
        .await
        .map_err(|e| e.to_string())?;
    let names = proxy.list_names().await.map_err(|e| e.to_string())?;
    let mut hits = Vec::new();
    for name in names {
        let full = name.as_str();
        let Some(suffix) = full.strip_prefix(PREFIX) else {
            continue;
        };
        if suffix.starts_with("mprisence_") {
            continue;
        }
        if is_browser_integration(suffix) {
            hits.push(full.to_string());
        }
    }
    hits.sort();
    hits.dedup();
    Ok(hits)
}

fn is_browser_integration(suffix: &str) -> bool {
    crate::player::native_browser_of(suffix).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = env::temp_dir().join(format!(
            "mprisence-bridge-setup-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn flags_browser_and_plasma_integrations() {
        for name in [
            "firefox",
            "firefox.instance_1_72",
            "plasma-browser-integration",
            "chromium.instance12345",
            "chrome.instance99",
            "brave.instance1",
            "edge.instance7",
        ] {
            assert!(is_browser_integration(name));
        }
    }

    #[test]
    fn ignores_standalone_media_apps() {
        for name in [
            "mpd",
            "vlc",
            "spotify",
            "mprisence_web.youtube.pabc",
            "chromed",
        ] {
            assert!(!is_browser_integration(name));
        }
    }

    #[test]
    fn wrapper_quotes_special_appimage_paths_and_round_trips() {
        let appimage = Path::new("/home/My App's/mprisence %1 $HOME \"q\".AppImage");
        let content = render_wrapper(appimage).unwrap();
        assert!(content.starts_with("#!/bin/sh\nexec '"));
        assert!(content.ends_with("' mprisence \"$@\"\n"));
        assert!(!content.contains("/tmp/.mount_"));
        assert_eq!(parse_wrapper_target(&content).as_deref(), Some(appimage));
    }

    #[test]
    fn missing_wrapper_target_is_stale_and_existing_target_is_ready() {
        let dir = temp_dir("target");
        let missing = dir.join("missing.AppImage");
        let wrapper = dir.join("wrapper");
        fs::write(&wrapper, render_wrapper(&missing).unwrap()).unwrap();
        assert!(matches!(
            inspect_target(wrapper.to_str().unwrap()),
            Err(TargetProblem::Stale(_))
        ));
        fs::write(&missing, b"").unwrap();
        assert!(inspect_target(wrapper.to_str().unwrap()).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_or_pathless_manifest_is_unreadable() {
        let dir = temp_dir("unreadable");
        let path = dir.join(HOST_MANIFEST_FILENAME);
        fs::write(&path, "not json").unwrap();
        assert_eq!(
            inspect_manifest("Firefox".into(), dir.clone()).state,
            BridgeState::Unreadable
        );
        fs::write(&path, "{}").unwrap();
        assert_eq!(
            inspect_manifest("Firefox".into(), dir.clone()).state,
            BridgeState::Unreadable
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repair_rewrites_only_a_recognized_wrapper_with_a_missing_target() {
        let dir = temp_dir("repair");
        let wrapper = dir.join("wrapper");
        let missing = dir.join("missing.AppImage");
        let current = dir.join("current.AppImage");
        fs::write(&current, b"new").unwrap();
        fs::write(&wrapper, render_wrapper(&missing).unwrap()).unwrap();
        assert_eq!(repair_wrapper_at(Some(&wrapper), &current), Ok(true));
        assert_eq!(
            parse_wrapper_target(&fs::read_to_string(&wrapper).unwrap()),
            Some(current.clone())
        );

        let existing = dir.join("existing.AppImage");
        fs::write(&existing, b"old").unwrap();
        fs::write(&wrapper, render_wrapper(&existing).unwrap()).unwrap();
        assert_eq!(repair_wrapper_at(Some(&wrapper), &current), Ok(false));
        assert_eq!(
            parse_wrapper_target(&fs::read_to_string(&wrapper).unwrap()),
            Some(existing)
        );

        fs::write(&wrapper, "unrecognised").unwrap();
        assert_eq!(repair_wrapper_at(Some(&wrapper), &current), Ok(false));
        assert_eq!(fs::read_to_string(&wrapper).unwrap(), "unrecognised");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stale_manifest_becomes_ready_after_setup() {
        let dir = temp_dir("stale");
        let binary = dir.join("mprisence");
        fs::write(&binary, b"binary").unwrap();
        let missing = dir.join("removed-mprisence");
        let manifest = dir.join(HOST_MANIFEST_FILENAME);
        fs::write(&manifest, serde_json::json!({"path": missing}).to_string()).unwrap();
        assert_eq!(
            inspect_manifest("Firefox".into(), dir.clone()).state,
            BridgeState::Stale
        );
        write_manifest("Firefox", &dir, &binary).unwrap();
        assert_eq!(
            inspect_manifest("Firefox".into(), dir.clone()).state,
            BridgeState::Ready
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn manifests_name_the_cli_binary_and_appimage_uses_the_wrapper() {
        let manifest = manifest_json("Firefox", Path::new("/usr/bin/mprisence")).unwrap();
        assert!(manifest.contains("\"/usr/bin/mprisence\""));
        assert!(!manifest.contains("mprisence-desktop"));
        let wrapper = render_wrapper(Path::new("/opt/mprisence.AppImage")).unwrap();
        assert!(wrapper.contains(" mprisence \"$@\""));
    }

    #[test]
    fn one_unwritable_manifest_does_not_stop_the_other_browser() {
        let dir = temp_dir("partial");
        let binary = dir.join("mprisence");
        fs::write(&binary, b"binary").unwrap();
        let chromium = dir.join("chromium");
        fs::write(dir.join("blocked"), b"file").unwrap();
        let targets = vec![
            ("Firefox".to_string(), dir.join("blocked")),
            ("Chromium".to_string(), chromium),
        ];
        let results = install_targets(&[], &binary, targets);
        assert!(results[0].result.is_err());
        assert!(results[1].result.is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn appimage_uninstall_removes_only_our_manifests_and_wrapper() {
        let dir = temp_dir("appimage-uninstall");
        let appimage = dir.join("current.AppImage");
        let wrapper = dir.join("wrapper");
        fs::write(&appimage, b"appimage").unwrap();
        fs::write(&wrapper, render_wrapper(&appimage).unwrap()).unwrap();
        let ours = dir.join("ours");
        let other = dir.join("other");
        write_manifest("Firefox", &ours, &wrapper).unwrap();
        write_manifest("Chromium", &other, Path::new("/usr/bin/mprisence")).unwrap();
        let other_manifest = other.join(HOST_MANIFEST_FILENAME);
        let targets = vec![
            ("Firefox".to_string(), ours.clone()),
            ("Chromium".to_string(), other.clone()),
        ];

        let report = uninstall_appimage_at(targets.clone(), Some(&wrapper), &appimage);
        assert!(report.errors.is_empty());
        assert_eq!(report.removed, vec![ours.join(HOST_MANIFEST_FILENAME)]);
        assert_eq!(report.wrapper_removed, Some(wrapper.clone()));
        assert!(!ours.join(HOST_MANIFEST_FILENAME).exists());
        assert!(other_manifest.exists());
        assert!(!wrapper.exists());

        let second = uninstall_appimage_at(targets, Some(&wrapper), &appimage);
        assert!(second.errors.is_empty());
        assert!(second.removed.is_empty());
        assert!(other_manifest.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn appimage_uninstall_leaves_a_foreign_wrapper_and_its_manifest() {
        let dir = temp_dir("foreign-wrapper");
        let appimage = dir.join("current.AppImage");
        let wrapper = dir.join("wrapper");
        let manifests = dir.join("manifests");
        fs::write(&appimage, b"appimage").unwrap();
        fs::write(&wrapper, "not our wrapper").unwrap();
        write_manifest("Firefox", &manifests, &wrapper).unwrap();
        let manifest = manifests.join(HOST_MANIFEST_FILENAME);
        let targets = vec![("Firefox".to_string(), manifests)];

        let report = uninstall_appimage_at(targets, Some(&wrapper), &appimage);
        assert!(report.errors.is_empty());
        assert!(report.removed.is_empty());
        assert!(wrapper.exists());
        assert!(manifest.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_wrapper_path_is_an_error_and_preserves_manifests() {
        let dir = temp_dir("missing-wrapper-path");
        let appimage = dir.join("current.AppImage");
        let manifests = dir.join("manifests");
        let wrapper = dir.join("wrapper");
        fs::write(&appimage, b"appimage").unwrap();
        write_manifest("Firefox", &manifests, &wrapper).unwrap();
        let manifest = manifests.join(HOST_MANIFEST_FILENAME);
        let targets = vec![("Firefox".to_string(), manifests)];

        let report = uninstall_appimage_at(targets, None, &appimage);
        assert_eq!(
            report.errors,
            vec!["could not resolve the browser wrapper path".to_string()]
        );
        assert!(manifest.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_invalid_manifest_is_skipped_and_keeps_the_wrapper() {
        let dir = temp_dir("invalid-manifest");
        let appimage = dir.join("current.AppImage");
        let wrapper = dir.join("wrapper");
        let manifests = dir.join("manifests");
        fs::write(&appimage, b"appimage").unwrap();
        fs::write(&wrapper, render_wrapper(&appimage).unwrap()).unwrap();
        fs::create_dir_all(&manifests).unwrap();
        fs::write(manifests.join(HOST_MANIFEST_FILENAME), "not json").unwrap();
        let targets = vec![("Firefox".to_string(), manifests.clone())];

        let report = uninstall_appimage_at(targets, Some(&wrapper), &appimage);
        assert!(report.errors.is_empty());
        assert!(wrapper.exists());
        assert!(manifests.join(HOST_MANIFEST_FILENAME).exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unreadable_manifest_keeps_the_wrapper_and_reports_the_error() {
        let dir = temp_dir("unreadable-manifest");
        let appimage = dir.join("current.AppImage");
        let wrapper = dir.join("wrapper");
        let manifests = dir.join("manifests");
        fs::write(&appimage, b"appimage").unwrap();
        fs::write(&wrapper, render_wrapper(&appimage).unwrap()).unwrap();
        // A directory at the manifest path cannot be read as a file.
        fs::create_dir_all(manifests.join(HOST_MANIFEST_FILENAME)).unwrap();
        let targets = vec![("Firefox".to_string(), manifests)];

        let report = uninstall_appimage_at(targets, Some(&wrapper), &appimage);
        assert_eq!(report.errors.len(), 1);
        assert!(wrapper.exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
