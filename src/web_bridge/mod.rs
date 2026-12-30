mod active_source;
pub mod mpris;
mod native_messaging;
pub mod protocol;

use crate::player::native_browser_of;
use active_source::SourceRegistry;
use log::{debug, error, info, trace, warn};
use mpris::{MprisPublisher, PlayerManager, TaggedCommand};
use native_messaging::{read_message, send_message};
use protocol::{BridgeMessage, ExtMessage, SourceState};
use std::{
    io::stdout,
    path::{Path, PathBuf},
};
use tokio::io::BufReader;
use tokio::sync::mpsc;
use tokio::time::{interval, Duration};

pub const EXTENSION_ID: &str = "mprisence-bridge@lazykern.foo";
/// Chrome Web Store extension ID (store builds omit manifest `key`).
pub const CHROME_EXTENSION_ID: &str = "pnkkjbdopihogobhhjbgapbpfccinjjo";
/// Keyed dev/sideload build ID from `manifest.chromium.json`.
pub const CHROME_EXTENSION_ID_DEV: &str = "pphdmbejbipjlocngoefnmjoijcbdejf";
const FIREFOX_STORE_URL: &str = "https://addons.mozilla.org/en-US/firefox/addon/mprisence-bridge/";
const CHROME_STORE_URL: &str =
    "https://chromewebstore.google.com/detail/pnkkjbdopihogobhhjbgapbpfccinjjo";
pub const HOST_NAME: &str = "mprisence.web.bridge";
const HOST_MANIFEST_FILENAME: &str = "mprisence.web.bridge.json";
const WRAPPER_FILENAME: &str = "mprisence-web-host";
const WRAPPER_HEADER: &str = "#!/bin/sh\n";
const WRAPPER_PREFIX: &str = "exec ";
const WRAPPER_SUFFIX: &str = " mprisence \"$@\"\n";
const BRIDGE_LOG_PATH: &str = "/tmp/bridge-stderr.log";

pub fn init_host_logging() {
    let _ = std::fs::create_dir_all("/tmp");
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(BRIDGE_LOG_PATH)
        .expect("open bridge log file");

    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("debug"))
        .target(env_logger::Target::Pipe(Box::new(log_file)))
        .try_init();
}

pub fn looks_like_native_host_invocation(args: &[String]) -> bool {
    !args.is_empty()
        && args.iter().any(|arg| {
            arg == EXTENSION_ID
                || arg == CHROME_EXTENSION_ID
                || arg == CHROME_EXTENSION_ID_DEV
                || arg.starts_with("chrome-extension://")
                || arg.ends_with(HOST_MANIFEST_FILENAME)
                || arg.contains(&format!("/{HOST_MANIFEST_FILENAME}"))
        })
}

pub fn is_explicit_host_command(args: &[String]) -> bool {
    matches!(args, [web, host, ..] if web == "web" && host == "host")
}

pub async fn run_host() {
    info!("Starting mprisence web bridge (multi-player)");

    let local_set = tokio::task::LocalSet::new();
    local_set
        .run_until(async {
            run_host_inner().await;
        })
        .await;
}

async fn run_host_inner() {
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<TaggedCommand>(64);

    let mut registry = SourceRegistry::new();
    let mut players = PlayerManager::new();

    let stdin = tokio::io::stdin();
    let mut stdin_reader = BufReader::new(stdin);

    let mut heartbeat_timer = interval(Duration::from_secs(2));

    loop {
        tokio::select! {
            msg_result = read_message(&mut stdin_reader) => {
                match msg_result {
                    Ok(Some(bytes)) => {
                        match serde_json::from_slice::<ExtMessage>(&bytes) {
                            Ok(ext_msg) => {
                                trace!("← ext: {}", String::from_utf8_lossy(
                                    &bytes[..bytes.len().min(200)]));
                                handle_extension_message(ext_msg, &mut registry,
                                    &mut players, &mut stdout(), &cmd_tx).await;
                            }
                            Err(e) => warn!("Failed to parse: {e}"),
                        }
                    }
                    Ok(None) => { info!("Browser disconnected (EOF)"); break; }
                    Err(e) => { error!("stdin error: {e}"); break; }
                }
            }

            Some((source_id, cmd)) = cmd_rx.recv() => {
                trace!("← MPRIS cmd from {source_id}: {cmd:?}");
                let msg = bridge_command_for(&source_id, &cmd);
                if let Err(e) = send_message(&mut stdout(), &msg) {
                    warn!("Failed to send command: {e}");
                }
            }

            _ = heartbeat_timer.tick() => {
                let removed = registry.prune_stale();
                for id in &removed {
                    players.remove_player(id);
                }
            }
        }
    }

    info!("Bridge shutting down");
}

fn bridge_command_for(source_id: &str, cmd: &mpris::MprisCommand) -> BridgeMessage {
    use mpris::MprisCommand;
    let command = match cmd {
        MprisCommand::PlayPause => protocol::CommandKind::PlayPause,
        MprisCommand::Play => protocol::CommandKind::Play,
        MprisCommand::Pause => protocol::CommandKind::Pause,
        MprisCommand::Next => protocol::CommandKind::Next,
        MprisCommand::Previous => protocol::CommandKind::Previous,
        MprisCommand::SetPosition(_) => protocol::CommandKind::SetPosition,
        MprisCommand::Stop => protocol::CommandKind::Pause,
    };
    let position_ms = match cmd {
        MprisCommand::SetPosition(us) if *us >= 0 => Some((*us / 1000) as u64),
        _ => None,
    };
    BridgeMessage::Command {
        source_id: source_id.to_string(),
        command,
        position_ms,
    }
}

async fn handle_extension_message(
    msg: ExtMessage,
    registry: &mut SourceRegistry,
    players: &mut PlayerManager,
    stdout: &mut impl std::io::Write,
    cmd_tx: &mpsc::Sender<TaggedCommand>,
) {
    match msg {
        ExtMessage::Hello {
            browser,
            extension_version,
            protocol,
            git_sha,
            extension_fingerprint,
        } => {
            info!("Extension connected: {browser:?} v{extension_version}");

            if protocol != protocol::PROTOCOL_VERSION {
                warn!(
                    "Protocol mismatch: extension protocol={protocol}, bridge protocol={}",
                    protocol::PROTOCOL_VERSION
                );
            }
            if let Some(sha) = &git_sha {
                info!("Extension git SHA: {sha}");
            }
            if let Some(fp) = &extension_fingerprint {
                info!("Extension fingerprint: {fp}");
            }

            let hello = BridgeMessage::Hello {
                bridge_version: env!("CARGO_PKG_VERSION").to_string(),
                protocol: protocol::PROTOCOL_VERSION,
                git_sha: option_env!("GIT_SHA").map(str::to_string),
            };
            if let Err(e) = send_message(stdout, &hello) {
                warn!("Failed to send hello: {e}");
            }
        }

        ExtMessage::Update {
            source_id,
            url,
            origin,
            site,
            playback,
            metadata,
            capabilities,
            canonical_url,
        } => {
            let site_for_player = site.clone();
            let state = SourceState {
                source_id: source_id.clone(),
                url,
                origin,
                site,
                playback,
                metadata,
                capabilities,
                canonical_url,
                last_seen: std::time::Instant::now(),
            };

            registry.upsert(state);

            let had_player_before = players.has_player(&source_id);
            let current_count = players.player_count();
            debug!("ensuring player for {source_id} site={site_for_player} (had={had_player_before} total_players={current_count})");
            match players
                .ensure_player(&source_id, &site_for_player, cmd_tx)
                .await
            {
                Some(publisher) => {
                    if !had_player_before {
                        info!(
                            "PlayerManager: new player created for {source_id}, bus={}",
                            publisher.bus_name()
                        );
                    }
                    if let Some(state) = registry.get(&source_id) {
                        publisher.publish(Some(state)).await;
                    }
                }
                None => {
                    warn!("No MPRIS player for {source_id} (ensure_player returned None)");
                }
            }
        }

        ExtMessage::Remove { source_id } => {
            debug!("Source removed: {source_id}");
            registry.remove(&source_id);
            players.remove_player(&source_id);
        }
    }
}

fn wrapper_path() -> Option<PathBuf> {
    dirs::data_dir().map(|dir| dir.join("mprisence").join(WRAPPER_FILENAME))
}

fn quote_shell_arg(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn render_wrapper(appimage: &Path) -> Result<String, String> {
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

fn parse_wrapper_target(content: &str) -> Option<PathBuf> {
    let rest = content
        .strip_prefix(WRAPPER_HEADER)?
        .strip_prefix(WRAPPER_PREFIX)?
        .strip_suffix(WRAPPER_SUFFIX)?;
    let inner = rest.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(PathBuf::from(inner.replace("'\\''", "'")))
}

fn write_wrapper(appimage: &Path) -> Result<PathBuf, String> {
    let path = wrapper_path().ok_or_else(|| "could not resolve user data directory".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create wrapper dir: {e}"))?;
    }
    let content = render_wrapper(appimage)?;
    std::fs::write(&path, content).map_err(|e| format!("write web host wrapper: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod web host wrapper: {e}"))?;
    }
    Ok(path)
}

fn manifest_binary() -> PathBuf {
    if let Some(appimage) = crate::appimage::path() {
        return write_wrapper(&appimage).expect("could not write web host wrapper");
    }
    std::env::current_exe().expect("could not resolve bridge binary path")
}

fn all_manifest_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![manifest_dir_firefox()];
    dirs.extend(chromium_manifest_targets().into_iter().map(|(_, dir)| dir));
    dirs
}

fn any_manifest_uses(target: &Path) -> bool {
    let Some(target_str) = target.to_str() else {
        return false;
    };
    all_manifest_dirs().into_iter().any(|dir| {
        let Ok(content) = std::fs::read_to_string(dir.join(HOST_MANIFEST_FILENAME)) else {
            return false;
        };
        serde_json::from_str::<serde_json::Value>(&content)
            .ok()
            .and_then(|manifest| manifest.get("path")?.as_str().map(|p| p == target_str))
            .unwrap_or(false)
    })
}

fn check_manifest_target(binary_path: &str) -> Result<(), String> {
    let path = Path::new(binary_path);
    if !path.exists() {
        return Err("binary missing/stale".to_string());
    }
    if let Ok(content) = std::fs::read_to_string(path) {
        if let Some(target) = parse_wrapper_target(&content) {
            if !target.is_file() {
                return Err(format!("AppImage missing: {}", target.display()));
            }
        }
    }
    Ok(())
}

pub async fn install(browsers: Vec<String>) {
    let requested = |name: &str| browsers.is_empty() || browsers.iter().any(|b| b == name);
    let binary = manifest_binary();

    if requested("firefox") {
        install_firefox_manifest(&binary);
    }
    if requested("chromium") {
        install_chromium_manifest(&binary);
    }
    println!("Done. You may need to restart browser.");
    println!();
    println!("Install the extension if you haven't:");
    println!("  Firefox:  {FIREFOX_STORE_URL}");
    println!("  Chrome:   {CHROME_STORE_URL}");
}

fn manifest_dir_firefox() -> PathBuf {
    let home = std::env::var_os("HOME").expect("$HOME not set");
    PathBuf::from(home).join(".mozilla/native-messaging-hosts")
}

fn manifest_dir_chromium() -> PathBuf {
    let home = std::env::var_os("HOME").expect("$HOME not set");
    PathBuf::from(home).join(".config/chromium/NativeMessagingHosts")
}

fn manifest_dir_google_chrome() -> PathBuf {
    let home = std::env::var_os("HOME").expect("$HOME not set");
    PathBuf::from(home).join(".config/google-chrome/NativeMessagingHosts")
}

fn chromium_manifest_targets() -> Vec<(String, PathBuf)> {
    let home = std::env::var_os("HOME").expect("$HOME not set");
    let config_root = PathBuf::from(home).join(".config");

    let mut targets = std::collections::BTreeMap::<String, PathBuf>::new();
    targets.insert("Chromium".into(), manifest_dir_chromium());
    targets.insert("Google Chrome".into(), manifest_dir_google_chrome());

    if let Ok(entries) = std::fs::read_dir(&config_root) {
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

    targets.into_iter().collect()
}

fn install_firefox_manifest(binary: &Path) {
    let dir = manifest_dir_firefox();
    let path = dir.join(HOST_MANIFEST_FILENAME);

    let manifest = serde_json::json!({
        "name": HOST_NAME,
        "description": "mprisence - sends browser media to MPRIS",
        "path": binary.to_str().expect("binary path is not UTF-8"),
        "type": "stdio",
        "allowed_extensions": [EXTENSION_ID],
    });

    std::fs::create_dir_all(&dir).expect("create native-messaging-hosts dir");
    std::fs::write(&path, serde_json::to_string_pretty(&manifest).unwrap())
        .expect("write Firefox native messaging manifest");

    println!("✓ Firefox: {}", path.display());
}

fn install_chromium_manifest(binary: &Path) {
    let manifest = serde_json::json!({
        "name": HOST_NAME,
        "description": "mprisence - sends browser media to MPRIS",
        "path": binary.to_str().expect("binary path is not UTF-8"),
        "type": "stdio",
        "allowed_origins": [
            format!("chrome-extension://{CHROME_EXTENSION_ID}/"),
            format!("chrome-extension://{CHROME_EXTENSION_ID_DEV}/"),
        ],
    });

    for (browser, dir) in chromium_manifest_targets() {
        let path = dir.join(HOST_MANIFEST_FILENAME);
        std::fs::create_dir_all(&dir).expect("create NativeMessagingHosts dir");
        std::fs::write(&path, serde_json::to_string_pretty(&manifest).unwrap())
            .expect("write Chromium native messaging manifest");
        println!("✓ {browser}: {}", path.display());
    }
}

pub async fn uninstall(browsers: Vec<String>) {
    let requested = |name: &str| browsers.is_empty() || browsers.iter().any(|b| b == name);

    if requested("firefox") {
        let path = manifest_dir_firefox().join(HOST_MANIFEST_FILENAME);
        if path.exists() {
            std::fs::remove_file(&path).ok();
            println!("✗ Removed Firefox: {}", path.display());
        } else {
            println!("  Firefox manifest not found: {}", path.display());
        }
    }
    if requested("chromium") {
        for (browser, dir) in chromium_manifest_targets() {
            let path = dir.join(HOST_MANIFEST_FILENAME);
            if path.exists() {
                std::fs::remove_file(&path).ok();
                println!("✗ Removed {browser}: {}", path.display());
            } else {
                println!("  {browser} manifest not found: {}", path.display());
            }
        }
    }
    if let Some(wrapper) = wrapper_path() {
        if wrapper.exists() && !any_manifest_uses(&wrapper) {
            std::fs::remove_file(&wrapper).ok();
            println!("✗ Removed wrapper: {}", wrapper.display());
        }
    }
}

pub async fn doctor() {
    println!("🧑‍⚕️ mprisence web doctor\n");

    let binary = crate::appimage::path().or_else(|| std::env::current_exe().ok());
    match &binary {
        Some(p) => println!("✓ Binary: {}", p.display()),
        None => println!("✗ Binary: could not resolve"),
    }

    let mut targets = vec![("Firefox".to_string(), manifest_dir_firefox())];
    targets.extend(chromium_manifest_targets());

    for (browser, dir) in targets {
        let manifest_path = dir.join(HOST_MANIFEST_FILENAME);
        if manifest_path.exists() {
            match std::fs::read_to_string(&manifest_path) {
                Ok(content) => {
                    if let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&content) {
                        match manifest.get("path").and_then(|p| p.as_str()) {
                            Some(p) => match check_manifest_target(p) {
                                Ok(()) => println!(
                                    "✓ {browser} manifest: {} (binary OK)",
                                    manifest_path.display()
                                ),
                                Err(reason) => println!(
                                    "⚠ {browser} manifest: {} ({reason})",
                                    manifest_path.display()
                                ),
                            },
                            None => println!(
                                "⚠ {browser} manifest: {} (binary missing/stale)",
                                manifest_path.display()
                            ),
                        }
                    } else {
                        println!(
                            "⚠ {browser} manifest: {} (invalid JSON)",
                            manifest_path.display()
                        );
                    }
                }
                Err(e) => println!(
                    "✗ {browser} manifest: {} (read error: {e})",
                    manifest_path.display()
                ),
            }
        } else {
            println!(
                "✗ {browser} manifest: not found at {}",
                manifest_path.display()
            );
        }
    }

    let dbus_ok = std::env::var("DBUS_SESSION_BUS_ADDRESS").is_ok();
    if dbus_ok {
        println!("✓ D-Bus session bus: available");
    } else {
        println!("✗ D-Bus session bus: DBUS_SESSION_BUS_ADDRESS not set");
    }

    match scan_competing_mpris().await {
        Ok(names) if names.is_empty() => {
            println!("✓ No competing browser MPRIS players detected");
        }
        Ok(names) => {
            println!(
                "⚠ Competing MPRIS player(s) present alongside mprisence: {}",
                names.join(", ")
            );
            println!("  These publish the SAME media as the bridge → duplicate players.");
            println!("  Disable the browser's built-in integration to remove duplicates:");
            println!("    Firefox:  set media.hardwaremediakeys.enabled = false in about:config");
            println!("    Chromium: launch with --disable-features=HardwareMediaKeyHandling,MediaSessionService");
            println!("    Plasma:   disable the 'Plasma Integration' browser extension");
        }
        Err(e) => println!("⚠ Could not scan D-Bus for competing players: {e}"),
    }
}

/// List well-known MPRIS bus names owned by browsers / other integrations that
/// publish the SAME web media the bridge does (Firefox, Chromium-family, KDE
/// Plasma Browser Integration). mprisence's own players (`mprisence_*`) and
/// unrelated players (mpd, etc.) are excluded.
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
            continue; // our own players
        }
        if is_browser_integration(suffix) {
            hits.push(full.to_string());
        }
    }
    hits.sort();
    hits.dedup();
    Ok(hits)
}

/// True for MPRIS suffixes belonging to a browser or web-media integration
/// that mirrors the bridge (not a standalone media app like mpd/vlc).
fn is_browser_integration(suffix: &str) -> bool {
    native_browser_of(suffix).is_some()
}

pub async fn debug_fake_player(mpris_name: String) {
    let local_set = tokio::task::LocalSet::new();
    local_set
        .run_until(async move {
            debug_fake_player_inner(mpris_name).await;
            futures::future::pending::<()>().await;
        })
        .await;
}

async fn debug_fake_player_inner(mpris_name: String) {
    info!("Starting fake test player: {mpris_name}");

    let (cmd_tx, mut _cmd_rx) = mpsc::channel::<TaggedCommand>(64);

    let publisher = MprisPublisher::new(&mpris_name, "debug:fake:1", cmd_tx)
        .await
        .unwrap();
    let run_task = publisher.run_task();
    let _handle = tokio::task::spawn_local(run_task);

    use protocol::*;
    let fake_source = SourceState {
        source_id: "debug:fake:1".into(),
        url: "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into(),
        origin: "https://music.youtube.com".into(),
        site: "youtube_music".into(),
        playback: PlaybackState {
            status: Status::Playing,
            position_ms: 42000,
            duration_ms: 212000,
        },
        metadata: MediaMetadata {
            title: Some("Never Gonna Give You Up".into()),
            artist: vec!["Rick Astley".into()],
            album: Some("Whenever You Need Somebody".into()),
            album_artist: vec!["Rick Astley".into()],
            art_url: Some(
                "https://upload.wikimedia.org/wikipedia/en/5/53/Rick_Astley_-_Never_Gonna_Give_You_Up.png"
                    .into(),
            ),
            track_id: Some("debug:rickroll".into()),
        },
        capabilities: Capabilities {
            play_pause: true,
            next: true,
            previous: true,
            seek: true,
            set_position: true,
        },
        canonical_url: Some("https://music.youtube.com/watch?v=dQw4w9WgXcQ".into()),
        last_seen: std::time::Instant::now(),
    };

    info!("Publishing fake player...");
    publisher.publish(Some(&fake_source)).await;
    info!("Fake player published! Check with: playerctl metadata");
    info!("Running...");
}

#[cfg(test)]
mod doctor_tests {
    use super::is_browser_integration;
    use std::path::Path;

    #[test]
    fn flags_browser_and_plasma_integrations() {
        assert!(is_browser_integration("firefox"));
        assert!(is_browser_integration("firefox.instance_1_72"));
        assert!(is_browser_integration("plasma-browser-integration"));
        assert!(is_browser_integration("chromium.instance12345"));
        assert!(is_browser_integration("chrome.instance99"));
        assert!(is_browser_integration("brave.instance1"));
        assert!(is_browser_integration("edge.instance7"));
    }

    #[test]
    fn ignores_standalone_media_apps() {
        assert!(!is_browser_integration("mpd"));
        assert!(!is_browser_integration("vlc"));
        assert!(!is_browser_integration("spotify"));
        // our own players are filtered before this check, but be safe:
        assert!(!is_browser_integration("mprisence_web.youtube.pabc"));
        // substring must not false-match (e.g. a player literally named "chromed")
        assert!(!is_browser_integration("chromed"));
    }

    #[test]
    fn wrapper_quotes_special_appimage_paths_and_round_trips() {
        let appimage = Path::new("/home/My App's/mprisence %1 $HOME \"q\".AppImage");
        let content = super::render_wrapper(appimage).unwrap();
        assert!(content.starts_with("#!/bin/sh\nexec '"));
        assert!(content.ends_with("' mprisence \"$@\"\n"));
        assert!(!content.contains("/tmp/.mount_"));
        assert_eq!(
            super::parse_wrapper_target(&content).as_deref(),
            Some(appimage)
        );
    }

    #[test]
    fn doctor_check_reports_missing_appimage_in_wrapper() {
        let dir =
            std::env::temp_dir().join(format!("mprisence-web-doctor-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.AppImage");
        let wrapper = dir.join("wrapper");
        std::fs::write(&wrapper, super::render_wrapper(&missing).unwrap()).unwrap();

        let err = super::check_manifest_target(wrapper.to_str().unwrap()).unwrap_err();
        assert!(err.contains("AppImage missing"), "{err}");

        std::fs::write(&missing, b"").unwrap();
        assert!(super::check_manifest_target(wrapper.to_str().unwrap()).is_ok());

        std::fs::remove_dir_all(dir).unwrap();
    }
}
