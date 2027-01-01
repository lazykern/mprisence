use clap::{ArgGroup, Parser, Subcommand, ValueEnum};
use mpris::PlaybackStatus;
use mprisence::{
    autostart,
    config::{
        edit::{config_path, load_config_fresh},
        get_config,
        schema::{ActivityType, PlayerConfig, SourceRoute, StatusDisplayType, WebPlayerConfig},
    },
    error::Error,
    player::listing::{discover_players, ListedPlayer},
    players, service,
    utils::{format_playback_status_icon, normalize_player_identity},
};
use std::{cmp::Ordering, collections::HashSet, time::Duration};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum AutostartMethod {
    #[default]
    Auto,
    Systemd,
    Desktop,
}

impl From<AutostartMethod> for autostart::Method {
    fn from(method: AutostartMethod) -> Self {
        match method {
            AutostartMethod::Auto => autostart::Method::Auto,
            AutostartMethod::Systemd => autostart::Method::Systemd,
            AutostartMethod::Desktop => autostart::Method::Desktop,
        }
    }
}

#[derive(Parser)]
#[command(name = "mprisence")]
#[command(about = "Discord Rich Presence for MPRIS media players")]
#[command(version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Start mprisence in the background
    Start,
    /// Stop the running mprisence process
    Stop,
    /// Show whether mprisence is running and how it is configured
    Status {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    Players {
        #[command(subcommand)]
        command: PlayersCommand,
    },
    /// Enable, disable, or inspect login autostart
    Autostart {
        #[command(subcommand)]
        command: Option<AutostartCommand>,
    },
    Config {
        #[command(subcommand)]
        command: Option<ConfigCommand>,
    },
    Web {
        #[command(subcommand)]
        command: WebCommand,
    },
    Version {
        #[command(subcommand)]
        command: Option<VersionCommand>,
    },
}

#[derive(Subcommand)]
pub enum ConfigCommand {
    /// Print the resolved configuration (default)
    Show,
}

#[derive(Subcommand)]
pub enum AutostartCommand {
    /// Start mprisence now and after future logins
    Enable {
        /// Backend to use. Auto prefers a systemd user service.
        #[arg(long, value_enum, default_value_t)]
        method: AutostartMethod,
        /// Change login start only without starting now
        #[arg(long)]
        login_only: bool,
    },
    /// Stop mprisence and disable every detected autostart method
    Disable {
        /// Change login start only without stopping now
        #[arg(long)]
        login_only: bool,
    },
    /// Show the configured method and current runtime state
    Status,
    /// Restart the systemd user service
    Restart,
}

#[derive(Subcommand)]
pub enum WebCommand {
    Install {
        #[arg(short, long)]
        browser: Vec<String>,
    },
    Uninstall {
        #[arg(short, long)]
        browser: Vec<String>,
    },
    Doctor,
    #[command(hide = true)]
    Host,
    #[command(hide = true)]
    DebugFakePlayer {
        #[arg(long, default_value = "web_debug")]
        mpris_name: String,
    },
}

#[derive(Subcommand)]
pub enum PlayersCommand {
    List {
        #[arg(short, long)]
        detailed: bool,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Show a player or website on Discord
    Enable {
        /// Player id from `players list --json`, or a plain name such as `vlc`
        id: String,
    },
    /// Hide a player or website from Discord
    Disable {
        /// Player id from `players list --json`, or a plain name such as `vlc`
        id: String,
    },
    /// Add a player or website to config.toml
    #[command(group(ArgGroup::new("target").required(true).multiple(false).args(["player", "website"])))]
    Add {
        /// Display name to show on Discord
        name: String,
        /// Player name or bus name to match
        #[arg(long)]
        player: Option<String>,
        /// Website address or host to match
        #[arg(long)]
        website: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum VersionCommand {
    Validate { version: String },
}

impl Command {
    pub fn requires_config(&self) -> bool {
        matches!(self, Command::Config { .. })
    }

    pub async fn execute(self) -> Result<(), Error> {
        match self {
            Command::Start => {
                let message = service::start().map_err(Error::Settings)?;
                println!("{message}");
            }
            Command::Stop => {
                let message = service::stop().map_err(Error::Settings)?;
                println!("{message}");
            }
            Command::Status { json } => {
                let status = players::get_status();
                if json {
                    println!(
                        "{}",
                        serde_json::to_string(&status)
                            .map_err(|e| Error::Settings(e.to_string()))?
                    );
                } else {
                    println!("Running   : {}", if status.running { "yes" } else { "no" });
                    println!(
                        "Autostart : {}",
                        if status.autostart {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    );
                    println!("Config    : {}", status.config_path);
                    println!("Version   : {}", status.version);
                }
            }
            Command::Players { command } => match command {
                PlayersCommand::List { detailed, json } => {
                    let path = config_path();
                    let cfg = load_config_fresh(&path).map_err(Error::Settings)?;
                    let (entries, warnings) = discover_players(&cfg).map_err(Error::Settings)?;
                    if json {
                        let out = players::PlayersOutput {
                            format: 1,
                            players: players::list_players(&cfg, &entries),
                            config_error: None,
                            config_error_line: None,
                        };
                        println!(
                            "{}",
                            serde_json::to_string(&out)
                                .map_err(|e| Error::Settings(e.to_string()))?
                        );
                        return Ok(());
                    }
                    for warning in warnings {
                        eprintln!("Warning: {}", warning);
                    }

                    if entries.is_empty() {
                        println!("No MPRIS players found");
                        return Ok(());
                    }

                    let duplicate_identity_ids: HashSet<&str> = entries
                        .iter()
                        .filter(|entry| entry.is_duplicate || entry.is_suppressed)
                        .map(|entry| entry.id.as_str())
                        .collect();

                    let total = entries.len();
                    let playing_count = entries
                        .iter()
                        .filter(|entry| {
                            !entry.is_duplicate
                                && entry.allowed
                                && matches!(entry.status, Some(PlaybackStatus::Playing))
                        })
                        .count();
                    let paused_count = entries
                        .iter()
                        .filter(|entry| {
                            !entry.is_duplicate
                                && entry.allowed
                                && matches!(entry.status, Some(PlaybackStatus::Paused))
                        })
                        .count();
                    let excluded_count = entries
                        .iter()
                        .filter(|entry| entry.config.ignore || !entry.allowed)
                        .count();
                    let duplicate_count = entries.iter().filter(|entry| entry.is_duplicate).count();

                    let divider = create_divider();

                    let mut summary_parts = vec![
                        format!("{} playing", playing_count),
                        format!("{} paused", paused_count),
                        format!("{} excluded", excluded_count),
                    ];
                    if duplicate_count > 0 {
                        summary_parts.push(format!("{} duplicate", duplicate_count));
                    }
                    println!("\nMPRIS players: {} ({})", total, summary_parts.join(", "));
                    println!("{}", divider);
                    for entry in &entries {
                        let identity_display = if duplicate_identity_ids.contains(entry.id.as_str())
                        {
                            format!("{} ({})", entry.identity, entry.player_bus_name)
                        } else {
                            entry.identity.clone()
                        };
                        let summary_title = format_summary_title(entry);
                        println!(
                            "{} {} {} [{}]",
                            status_icon(
                                entry.status.as_ref(),
                                entry.config.ignore,
                                entry.allowed,
                                entry.is_duplicate
                            ),
                            format_cell(&identity_display, NAME_COLUMN_WIDTH),
                            format_cell(&summary_title, TITLE_COLUMN_WIDTH),
                            detail_status_text(
                                entry.status.as_ref(),
                                entry.config.ignore,
                                entry.allowed,
                                entry.is_duplicate
                            )
                        );
                    }

                    if detailed {
                        println!("\nDetails");
                        println!("{}", divider);

                        for (index, entry) in entries.iter().enumerate() {
                            println!(
                                "{} {}  [{}]",
                                status_icon(
                                    entry.status.as_ref(),
                                    entry.config.ignore,
                                    entry.allowed,
                                    entry.is_duplicate
                                ),
                                entry.identity,
                                detail_status_text(
                                    entry.status.as_ref(),
                                    entry.config.ignore,
                                    entry.allowed,
                                    entry.is_duplicate
                                )
                            );
                            if let Some(title) = &entry.title {
                                println!("  Title    : {}", title);
                            }
                            if let Some(artists) = &entry.artists {
                                if !artists.is_empty() {
                                    println!("  Artists  : {}", format_artists(artists));
                                }
                            }
                            if let Some(album) = &entry.album {
                                println!("  Album    : {}", album);
                            }
                            if let Some(length) = entry.length {
                                println!("  Length   : {}", format_track_length(length));
                            }
                            if let Some(url) = &entry.url {
                                println!("  URL      : {}", url);
                            }
                            if let Some((key, wp)) = &entry.web_player_match {
                                println!("  Web Player: {}", format_web_player_match(key, wp));
                            }
                            if let Some(matched) = entry.player_matches.last() {
                                println!("  Config   : {}", matched.config_key);
                                println!(
                                    "  Matched  : {:?} \"{}\" via \"{}\"{}",
                                    matched.target,
                                    matched.matched_value,
                                    matched.pattern,
                                    if matched.legacy {
                                        " (deprecated implicit match)"
                                    } else {
                                        ""
                                    }
                                );
                            }
                            println!("  Route    : {}", format_source_route(entry.route));
                            println!(
                                "  Presence : {}",
                                format_presence(
                                    &entry.config,
                                    entry.url.as_deref(),
                                    entry.allowed,
                                    entry.is_duplicate
                                )
                            );
                            println!("  ID       : {}", entry.id);
                            println!("  Bus Name : {}", entry.player_bus_name);

                            if index + 1 < entries.len() {
                                println!();
                            }
                        }
                    }
                }
                PlayersCommand::Enable { id } => {
                    let msg = players::set_player_enabled(&id, true).map_err(Error::Settings)?;
                    println!("{msg}");
                }
                PlayersCommand::Disable { id } => {
                    let msg = players::set_player_enabled(&id, false).map_err(Error::Settings)?;
                    println!("{msg}");
                }
                PlayersCommand::Add {
                    name,
                    player,
                    website,
                } => {
                    let msg = players::add_source(&name, player.as_deref(), website.as_deref())
                        .map_err(Error::Settings)?;
                    println!("{msg}");
                }
            },
            Command::Autostart { command } => {
                let current = match command.unwrap_or(AutostartCommand::Status) {
                    AutostartCommand::Enable { method, login_only } => {
                        autostart::enable(method.into(), login_only)?
                    }
                    AutostartCommand::Disable { login_only } => autostart::disable(login_only)?,
                    AutostartCommand::Status => autostart::status(),
                    AutostartCommand::Restart => autostart::restart()?,
                };
                autostart::print_status(&current);
            }
            Command::Config { command } => match command.unwrap_or(ConfigCommand::Show) {
                ConfigCommand::Show => {
                    let config = get_config();
                    let config_path = config.config_path();

                    println!("\n{} )", config_path.display());
                    println!("{}", create_divider());

                    println!("\nGeneral");
                    print_key_value("interval", format!("{} ms", config.interval()));
                    print_key_value("config_path", config_path.display());
                    print_key_value("allowed_players", format_vector(&config.allowed_players()));
                    print_key_value("web_player_enabled", config.web_player_enabled());

                    let activity_config = config.activity_type_config();
                    println!("\nActivity");
                    print_key_value(
                        "default_type",
                        format_activity_type(Some(activity_config.default)),
                    );
                    print_key_value(
                        "use_content_type",
                        format_bool(activity_config.use_content_type),
                    );

                    let time_config = config.time_config();
                    println!("\nTime Display");
                    print_key_value("show_time", format_bool(time_config.show));
                    print_key_value("as_elapsed", format_bool(time_config.as_elapsed));

                    let cover_config = config.cover_config();
                    println!("\nCover Art");
                    print_key_value("providers", format_vector(&cover_config.provider.provider));
                    print_key_value(
                        "imgbb_expiration",
                        format!("{} s", cover_config.provider.imgbb.expiration),
                    );
                    let key_state = if cover_config.provider.imgbb.api_key.is_some() {
                        "set"
                    } else {
                        "not set"
                    };
                    print_key_value("imgbb_api_key", key_state);
                    print_key_value("mb_min_score", cover_config.provider.musicbrainz.min_score);
                    print_key_value("local_search_depth", cover_config.local_search_depth);
                    print_key_value(
                        "cache_max_size",
                        format!("{} MiB", cover_config.cache.max_size_mb),
                    );
                    print_key_value("cache_max_entries", cover_config.cache.max_entries);
                    print_key_value(
                        "cache_recheck",
                        format!("{} h", cover_config.cache.ttl_hours),
                    );
                    print_key_value("file_names", format_vector(&cover_config.file_names));

                    let template_config = config.template_config();
                    println!("\nTemplates");
                    print_key_value("details", template_config.details.as_ref());
                    print_key_value("state", template_config.state.as_ref());
                    print_key_value("large_text", template_config.large_text.as_ref());
                    print_key_value("small_text", template_config.small_text.as_ref());

                    let mut player_configs: Vec<(String, PlayerConfig)> =
                        config.player_configs().into_iter().collect();
                    let player_patterns = config.player_match_patterns();
                    player_configs.sort_by(|a, b| compare_player_keys(a.0.as_str(), b.0.as_str()));

                    println!("\nOverrides Detail");
                    println!("{}", create_divider());
                    if player_configs.is_empty() {
                        println!("  (none)");
                    } else {
                        for (index, (identity, cfg)) in player_configs.iter().enumerate() {
                            let display = player_config_display_name(identity);
                            println!("{} {}", player_config_icon(cfg.ignore), display);
                            if let Some(patterns) = player_patterns.get(identity) {
                                print_nested_key_value("match_patterns", patterns.join(", "), 4);
                            }
                            if let Some(name) = cfg.name.as_deref() {
                                print_nested_key_value("name", name, 4);
                            }
                            print_nested_key_value("app_id", &cfg.app_id, 4);
                            print_nested_key_value(
                                "allow_streaming",
                                format_bool(cfg.allow_streaming),
                                4,
                            );
                            print_nested_key_value(
                                "status_display_type",
                                format_status_display_type(cfg.status_display_type),
                                4,
                            );
                            print_nested_key_value("show_icon", format_bool(cfg.show_icon), 4);
                            print_nested_key_value("ignore", format_bool(cfg.ignore), 4);
                            print_nested_key_value("icon", &cfg.icon, 4);
                            if let Some(activity_type) = cfg.override_activity_type {
                                print_nested_key_value(
                                    "activity_type",
                                    format_activity_type(Some(activity_type)),
                                    4,
                                );
                            }

                            if index + 1 < player_configs.len() {
                                println!();
                            }
                        }
                    }

                    let mut web_player_configs: Vec<(String, WebPlayerConfig)> =
                        config.web_player_configs().into_iter().collect();
                    web_player_configs.sort_by(|a, b| a.0.cmp(&b.0));

                    println!("\nWeb Players");
                    println!("{}", create_divider());
                    if web_player_configs.is_empty() {
                        println!("  (none)");
                    } else {
                        for (index, (key, cfg)) in web_player_configs.iter().enumerate() {
                            println!("{} {}", player_config_icon(cfg.ignore), key);
                            if cfg.match_patterns.len() == 1 {
                                print_nested_key_value("match_pattern", &cfg.match_patterns[0], 4);
                            } else if !cfg.match_patterns.is_empty() {
                                print_nested_key_value(
                                    "match_patterns",
                                    cfg.match_patterns.join(", "),
                                    4,
                                );
                            }
                            if let Some(name) = cfg.name.as_deref() {
                                print_nested_key_value("name", name, 4);
                            }
                            if let Some(app_id) = cfg.app_id.as_deref() {
                                print_nested_key_value("app_id", app_id, 4);
                            } else {
                                print_nested_key_value("app_id", "(inherits from player)", 4);
                            }
                            if let Some(icon) = cfg.icon.as_deref() {
                                print_nested_key_value("icon", icon, 4);
                            }
                            if let Some(show_icon) = cfg.show_icon {
                                print_nested_key_value("show_icon", format_bool(show_icon), 4);
                            }
                            print_nested_key_value("ignore", format_bool(cfg.ignore), 4);
                            if let Some(sdt) = cfg.status_display_type {
                                print_nested_key_value(
                                    "status_display_type",
                                    format_status_display_type(sdt),
                                    4,
                                );
                            }
                            if let Some(activity_type) = cfg.override_activity_type {
                                print_nested_key_value(
                                    "activity_type",
                                    format_activity_type(Some(activity_type)),
                                    4,
                                );
                            }

                            if index + 1 < web_player_configs.len() {
                                println!();
                            }
                        }
                    }
                }
            },
            Command::Web { command } => match command {
                WebCommand::Install { browser } => {
                    let report = mprisence::web_bridge::install(browser).await;
                    print_install_report(&report);
                    if let Some(error) = report.error() {
                        return Err(Error::Settings(error));
                    }
                }
                WebCommand::Uninstall { browser } => {
                    let report = mprisence::web_bridge::uninstall(browser).await;
                    print_uninstall_report(&report);
                    if let Some(error) = report.error {
                        return Err(Error::Settings(error));
                    }
                }
                WebCommand::Doctor => {
                    print_doctor_report(&mprisence::web_bridge::doctor().await);
                }
                WebCommand::Host => mprisence::web_bridge::run_host().await,
                WebCommand::DebugFakePlayer { mpris_name } => {
                    mprisence::web_bridge::debug_fake_player(mpris_name).await
                }
            },
            Command::Version { command } => match command {
                Some(VersionCommand::Validate { version }) => {
                    match mprisence::utils::validate_version(&version) {
                        Ok(normalized) => {
                            println!("Version '{}' is valid", normalized);
                            println!("Normalized: {}", normalized);
                        }
                        Err(e) => {
                            eprintln!("Error: {}", e);
                            std::process::exit(1);
                        }
                    }
                }
                None => {
                    println!("mprisence {}", env!("CARGO_PKG_VERSION"));
                }
            },
        }
        Ok(())
    }
}

fn print_install_report(report: &mprisence::web_bridge::InstallReport) {
    if let Err(error) = &report.binary {
        println!("✗ Binary: {error}");
    }
    if let Some(error) = &report.error {
        println!("✗ {error}");
    }
    for result in &report.results {
        match &result.result {
            Ok(()) => println!("✓ {}: {}", result.browser, result.manifest_path.display()),
            Err(error) => println!(
                "✗ {}: {} ({error})",
                result.browser,
                result.manifest_path.display()
            ),
        }
    }
    if report.error().is_none() {
        println!("Done. You may need to restart browser.");
        println!();
        println!("Install the extension if you haven't:");
        println!("  Firefox:  {}", mprisence::web_bridge::FIREFOX_STORE_URL);
        println!("  Chrome:   {}", mprisence::web_bridge::CHROME_STORE_URL);
    }
}

fn print_uninstall_report(report: &mprisence::web_bridge::UninstallReport) {
    for (browser, path) in &report.removed {
        println!("✗ Removed {browser}: {}", path.display());
    }
    for (browser, path) in &report.missing {
        println!("  {browser} manifest not found: {}", path.display());
    }
    if let Some(path) = &report.wrapper_removed {
        println!("✗ Removed wrapper: {}", path.display());
    }
    if let Some(error) = &report.error {
        println!("✗ {error}");
    }
}

fn print_doctor_report(report: &mprisence::web_bridge::DoctorReport) {
    use mprisence::web_bridge::BridgeState;

    println!("🧑‍⚕️ mprisence web doctor\n");
    match &report.binary {
        Ok(path) => println!("✓ Binary: {}", path.display()),
        Err(error) => println!("✗ Binary: {error}"),
    }
    if let Some(error) = &report.status.error {
        println!("✗ Could not inspect browser manifests: {error}");
    }
    for browser in &report.status.browsers {
        let path = browser.manifest_path.display();
        match browser.state {
            BridgeState::NotSetUp => {
                println!("✗ {} manifest: not found at {path}", browser.browser)
            }
            BridgeState::Ready => println!("✓ {} manifest: {path} (binary OK)", browser.browser),
            BridgeState::Stale => println!(
                "⚠ {} manifest: {path} ({})",
                browser.browser,
                browser.reason.as_deref().unwrap_or("binary missing/stale")
            ),
            BridgeState::Unreadable => println!(
                "✗ {} manifest: {path} ({})",
                browser.browser,
                browser.reason.as_deref().unwrap_or("read error")
            ),
        }
    }
    if report.dbus_available {
        println!("✓ D-Bus session bus: available");
    } else {
        println!("✗ D-Bus session bus: DBUS_SESSION_BUS_ADDRESS not set");
    }
    match &report.competing_players {
        Ok(names) if names.is_empty() => println!("✓ No competing browser MPRIS players detected"),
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
        Err(error) => println!("⚠ Could not scan D-Bus for competing players: {error}"),
    }
}

const NAME_COLUMN_WIDTH: usize = 32;
const TITLE_COLUMN_WIDTH: usize = 36;
const DIVIDER_WIDTH: usize = 56;
const CONFIG_KEY_WIDTH: usize = 18;

fn format_source_route(route: SourceRoute) -> &'static str {
    match route {
        SourceRoute::Native => "native player",
        SourceRoute::WebPlayer => "web player",
        SourceRoute::UnmatchedWeb => "unmatched web URL",
    }
}

fn create_divider() -> String {
    "─".repeat(DIVIDER_WIDTH)
}

fn status_icon(
    status: Option<&PlaybackStatus>,
    ignored: bool,
    allowed: bool,
    is_duplicate: bool,
) -> &'static str {
    if ignored || !allowed {
        "✖"
    } else if is_duplicate {
        "⊘"
    } else if let Some(status) = status {
        format_playback_status_icon(*status)
    } else {
        "?"
    }
}

fn playback_status_word(status: Option<&PlaybackStatus>) -> Option<&'static str> {
    match status {
        Some(PlaybackStatus::Playing) => Some("playing"),
        Some(PlaybackStatus::Paused) => Some("paused"),
        Some(PlaybackStatus::Stopped) => Some("stopped"),
        None => None,
    }
}

fn detail_status_text(
    status: Option<&PlaybackStatus>,
    ignored: bool,
    allowed: bool,
    is_duplicate: bool,
) -> String {
    let mut parts = Vec::new();
    if let Some(word) = playback_status_word(status) {
        parts.push(word.to_string());
    }
    if ignored {
        parts.push("ignored".to_string());
    }
    if !allowed {
        parts.push("disallowed".to_string());
    }
    if is_duplicate {
        parts.push("duplicate, skipped".to_string());
    }

    if parts.is_empty() {
        "unknown".to_string()
    } else {
        parts.join(", ")
    }
}

fn format_cell(value: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }

    let truncated = truncate_value(value, width);
    format!("{:<width$}", truncated, width = width)
}

fn format_summary_title(entry: &ListedPlayer) -> String {
    match (&entry.title, &entry.album) {
        (Some(title), Some(album)) if !title.is_empty() && !album.is_empty() => {
            format!("{} - {}", title, album)
        }
        (Some(title), _) if !title.is_empty() => title.clone(),
        (None, Some(album)) if !album.is_empty() => album.clone(),
        _ => "-".to_string(),
    }
}

fn truncate_value(value: &str, width: usize) -> String {
    if value.chars().count() <= width {
        return value.to_string();
    }

    if width <= 3 {
        return ".".repeat(width);
    }

    let mut truncated: String = value.chars().take(width - 3).collect();
    truncated.push_str("...");
    truncated
}

fn format_artists(artists: &[String]) -> String {
    artists.join(" • ")
}

fn format_track_length(duration: Duration) -> String {
    let total_seconds = duration.as_secs();
    format!("{:02}:{:02}", total_seconds / 60, total_seconds % 60)
}

fn format_web_player_match(key: &str, website: &WebPlayerConfig) -> String {
    let pattern_summary = if website.match_patterns.is_empty() {
        "no patterns".to_string()
    } else if website.match_patterns.len() == 1 {
        format!("matched \"{}\"", website.match_patterns[0])
    } else {
        format!("patterns: {}", website.match_patterns.join(", "))
    };
    format!("{} ({})", key, pattern_summary)
}

fn format_presence(
    config: &PlayerConfig,
    url: Option<&str>,
    allowed: bool,
    is_duplicate: bool,
) -> String {
    if !allowed {
        "disallowed by allowed_players".to_string()
    } else if config.ignore {
        format!("ignored (app_id = {})", config.app_id)
    } else if is_duplicate {
        "skipped (duplicate bus name for same identity)".to_string()
    } else if config.blocks_streaming(url) {
        "blocked, online music is off (allow_streaming = false)".to_string()
    } else {
        format!("enabled (allow_streaming = {})", config.allow_streaming)
    }
}

fn print_key_value(key: &str, value: impl std::fmt::Display) {
    print_key_value_with_indent(2, key, value);
}

fn print_nested_key_value(key: &str, value: impl std::fmt::Display, indent: usize) {
    print_key_value_with_indent(indent, key, value);
}

fn print_key_value_with_indent(indent: usize, key: &str, value: impl std::fmt::Display) {
    let indent_space = " ".repeat(indent);
    println!(
        "{}{: <width$}: {}",
        indent_space,
        key,
        value,
        width = CONFIG_KEY_WIDTH
    );
}

fn format_bool(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

fn format_vector(values: &[String]) -> String {
    if values.is_empty() {
        "[]".to_string()
    } else {
        let joined = values
            .iter()
            .map(|value| format!("\"{}\"", value))
            .collect::<Vec<_>>()
            .join(", ");
        format!("[{}]", joined)
    }
}

fn format_activity_type(activity: Option<ActivityType>) -> String {
    activity
        .map(|value| format!("{:?}", value).to_lowercase())
        .unwrap_or_else(|| "-".to_string())
}

fn format_status_display_type(display_type: StatusDisplayType) -> String {
    format!("{:?}", display_type).to_lowercase()
}

fn compare_player_keys(a: &str, b: &str) -> Ordering {
    match (a == "default", b == "default") {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => a.cmp(b),
    }
}

fn player_config_icon(ignored: bool) -> &'static str {
    if ignored {
        "✖"
    } else {
        "▶"
    }
}

fn player_config_display_name(identity: &str) -> String {
    if identity == "default" {
        "default".to_string()
    } else {
        normalize_player_identity(identity)
    }
}
