mod active_source;
pub mod mpris;
mod native_messaging;
pub mod protocol;
mod setup;

pub use setup::{
    check_manifest_target, doctor, install, install_blocking, manifest_binary, manifest_targets,
    parse_wrapper_target, render_wrapper, repair_appimage_wrapper, status, uninstall,
    uninstall_appimage_blocking, uninstall_blocking, wrapper_path, AppImageUninstallReport,
    BridgeState, BridgeStatus, BrowserStatus, DoctorReport, InstallReport, InstallResult,
    UninstallReport,
};

use active_source::SourceRegistry;
use log::{debug, error, info, trace, warn};
use mpris::{MprisPublisher, PlayerManager, TaggedCommand};
use native_messaging::{read_message, send_message};
use protocol::{BridgeMessage, ExtMessage, SourceState};
use std::io::stdout;
use tokio::io::BufReader;
use tokio::sync::mpsc;
use tokio::time::{interval, Duration};

pub const EXTENSION_ID: &str = "mprisence-bridge@lazykern.foo";
/// Chrome Web Store extension ID (store builds omit manifest `key`).
pub const CHROME_EXTENSION_ID: &str = "pnkkjbdopihogobhhjbgapbpfccinjjo";
/// Keyed dev/sideload build ID from `manifest.chromium.json`.
pub const CHROME_EXTENSION_ID_DEV: &str = "pphdmbejbipjlocngoefnmjoijcbdejf";
pub const FIREFOX_STORE_URL: &str =
    "https://addons.mozilla.org/en-US/firefox/addon/mprisence-bridge/";
pub const CHROME_STORE_URL: &str =
    "https://chromewebstore.google.com/detail/pnkkjbdopihogobhhjbgapbpfccinjjo";
pub const HOST_NAME: &str = "mprisence.web.bridge";
pub(crate) const HOST_MANIFEST_FILENAME: &str = "mprisence.web.bridge.json";
pub(crate) const WRAPPER_FILENAME: &str = "mprisence-web-host";
pub(crate) const WRAPPER_HEADER: &str = "#!/bin/sh\n";
pub(crate) const WRAPPER_PREFIX: &str = "exec ";
pub(crate) const WRAPPER_SUFFIX: &str = " mprisence \"$@\"\n";

pub fn init_host_logging() {
    crate::logfile::init_bridge();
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
                            Err(_) => warn!("Failed to parse a browser message"),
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
                    warn!("No MPRIS player could be created");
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
