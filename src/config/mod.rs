use crate::player::{is_browser_source, is_mprisence_web_bridge_bus, BRIDGE_CONFIG_KEY};
use crate::utils::normalize_player_identity;
use figment::providers::{Format, Toml};
use figment::Figment;
use log::trace;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

const CONFIG_READY_TIMEOUT: Duration = Duration::from_millis(500);
const CONFIG_READY_POLL_INTERVAL: Duration = Duration::from_millis(25);

pub mod backup;
pub mod edit;
mod error;
pub mod schema;
#[cfg(test)]
mod secrets_tests;
pub mod settings;
pub mod undo;

pub use error::{ConfigError, Problem};
pub use schema::Config;

/// The message and line for a file that did not load. Neither holds text from the file.
pub fn config_error_with_line(path: &Path, err: &ConfigError) -> (String, Option<usize>) {
    let problem = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| syntax_problem(&text))
        .or_else(|| match err {
            ConfigError::Invalid(problem) => Some(problem.clone()),
            _ => None,
        });
    match problem {
        Some(problem) => (problem.file_message(), problem.line),
        None => (err.to_string(), None),
    }
}

fn syntax_problem(text: &str) -> Option<Problem> {
    let err = toml::from_str::<toml::Table>(text).err()?;
    Some(Problem::syntax(text, err.message(), err.span()))
}

fn find_line_for_figment_path(text: &str, path: &[String]) -> Option<usize> {
    let leaf = path.last()?;
    let target_section = if path.len() > 1 {
        Some(path[..path.len() - 1].join("."))
    } else {
        None
    };
    let mut current_section: Option<String> = None;
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(sec) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            current_section = Some(sec.trim().to_string());
            continue;
        }
        if current_section == target_section {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim().trim_matches('"') == leaf {
                    return Some(idx + 1);
                }
            }
        }
    }
    None
}

pub type ConfigChangeReceiver = broadcast::Receiver<ConfigChange>;
type ConfigChangeSender = broadcast::Sender<ConfigChange>;

#[derive(Debug, Clone)]
pub enum ConfigChange {
    Reloaded,
    Error(String),
}

pub struct ConfigManager {
    config: Arc<RwLock<Config>>,
    path: PathBuf,
    change_tx: ConfigChangeSender,
    last_error: RwLock<Option<(String, Option<usize>)>>,
}

static CONFIG: OnceLock<Arc<ConfigManager>> = OnceLock::new();

impl ConfigManager {
    fn new(config_path: PathBuf) -> Result<Self, ConfigError> {
        let config = load_config_from_file(&config_path)?;
        let (tx, _) = broadcast::channel(16);

        Ok(Self {
            config: Arc::new(RwLock::new(config)),
            path: config_path,
            change_tx: tx,
            last_error: RwLock::new(None),
        })
    }

    /// Construct from an in-memory `Config`. Used by the integration test crate;
    /// `#[allow(dead_code)]` because integration tests are compiled separately
    /// and the production binary build sees no caller.
    #[allow(dead_code)]
    pub fn new_with_config(mut config: Config) -> Self {
        config.rebuild_merged_player();
        config.rebuild_merged_web_player();
        config.precompile_patterns();
        let (tx, _) = broadcast::channel(16);

        Self {
            config: Arc::new(RwLock::new(config)),
            path: PathBuf::from("/tmp/test_config.toml"), // Dummy path
            change_tx: tx,
            last_error: RwLock::new(None),
        }
    }

    /// Used by the integration test crate (`tests/integration_tests.rs`);
    /// see `new_with_config` above for the `#[allow(dead_code)]` rationale.
    #[allow(dead_code)]
    pub fn create_with_templates(
        detail_template: &str,
        state_template: &str,
        large_text_template: &str,
        small_text_template: &str,
    ) -> Self {
        let mut default_config = Config::default();

        default_config.template.details = detail_template.into();
        default_config.template.state = state_template.into();
        default_config.template.large_text = large_text_template.into();
        default_config.template.small_text = small_text_template.into();

        Self::new_with_config(default_config)
    }

    pub fn interval(&self) -> u64 {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .interval
            .max(1)
    }

    pub fn event_driven(&self) -> bool {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .event_driven
    }

    pub fn fallback_poll_interval(&self) -> u64 {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .fallback_poll_interval
            .max(1)
    }

    pub fn allowed_players(&self) -> Vec<String> {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .allowed_players
            .clone()
    }

    pub fn web_player_enabled(&self) -> bool {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .web_player_enabled
    }

    pub fn resolve_source(
        &self,
        identity: &str,
        player_bus_name: &str,
        url: Option<&str>,
        title: Option<&str>,
    ) -> schema::SourceResolution {
        let guard = self
            .config
            .read()
            .expect("Failed to read config: RwLock poisoned");
        let is_bridge = is_mprisence_web_bridge_bus(player_bus_name);
        let known_web_source = is_bridge || is_browser_source(player_bus_name, identity);
        let (config_identity, config_bus) = if is_bridge {
            (BRIDGE_CONFIG_KEY, BRIDGE_CONFIG_KEY)
        } else {
            (identity, player_bus_name)
        };
        guard.resolve_classified_source(config_identity, config_bus, url, title, known_web_source)
    }

    pub fn is_source_allowed(
        &self,
        identity: &str,
        player_bus_name: &str,
        resolution: &schema::SourceResolution,
    ) -> bool {
        let keys: Vec<String> = resolution
            .player_matches
            .iter()
            .map(|matched| matched.config_key.clone())
            .collect();
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .is_source_allowed(
                identity,
                player_bus_name,
                &keys,
                resolution.web_player_key.as_deref(),
            )
    }

    pub fn activity_type_config(&self) -> schema::ActivityTypesConfig {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .activity_type
            .clone()
    }

    pub fn get_player_config(&self, identity: &str, player_bus_name: &str) -> schema::PlayerConfig {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .get_player_config(identity, player_bus_name)
    }

    /// Get player config using title-suffix inference when URL is unavailable.
    /// Returns (effective_config, suffix_to_strip).
    pub fn get_player_config_with_title_fallback(
        &self,
        identity: &str,
        player_bus_name: &str,
        url: Option<&str>,
        title: Option<&str>,
    ) -> (schema::PlayerConfig, Option<String>) {
        let resolution = self.resolve_source(identity, player_bus_name, url, title);
        (resolution.config, resolution.title_suffix)
    }

    pub fn web_player_configs(&self) -> HashMap<String, schema::WebPlayerConfig> {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .effective_web_player_configs()
    }

    /// Returns the matched web_player key and its resolved config for a URL,
    /// if any `[web_player.*]` entry applies.
    #[allow(dead_code)]
    pub fn matched_web_player_for_url(
        &self,
        url: Option<&str>,
    ) -> Option<(String, schema::WebPlayerConfig)> {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .matched_web_player_for_url(url)
    }

    pub fn time_config(&self) -> schema::TimeConfig {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .time
            .clone()
    }

    pub fn template_config(&self) -> schema::TemplateConfig {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .template
            .clone()
    }

    pub fn cover_config(&self) -> schema::CoverConfig {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .cover
            .clone()
    }

    pub fn player_configs(&self) -> HashMap<String, schema::PlayerConfig> {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .effective_player_configs()
    }

    pub fn player_match_patterns(&self) -> HashMap<String, Vec<String>> {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .effective_player_patterns()
    }

    pub fn config_path(&self) -> PathBuf {
        self.path.clone()
    }

    pub fn snapshot(&self) -> Config {
        self.config
            .read()
            .expect("Failed to read config: RwLock poisoned")
            .clone()
    }

    pub fn write(&self) -> Result<impl std::ops::DerefMut<Target = Config> + '_, ConfigError> {
        self.config
            .write()
            .map_err(|e| ConfigError::Lock(e.to_string()))
    }

    pub fn subscribe(&self) -> ConfigChangeReceiver {
        self.change_tx.subscribe()
    }

    pub fn reload(&self) -> Result<(), ConfigError> {
        log::info!("Reloading configuration from {}", self.path.display());

        wait_for_config_ready(&self.path);

        let new_config = match load_config_from_file(&self.path) {
            Ok(cfg) => cfg,
            Err(err) => {
                let info = config_error_with_line(&self.path, &err);
                if let Ok(mut guard) = self.last_error.write() {
                    *guard = Some(info);
                }
                return Err(err);
            }
        };

        let mut config = self.write()?;
        *config = new_config;
        if let Ok(mut guard) = self.last_error.write() {
            *guard = None;
        }

        let _ = self.change_tx.send(ConfigChange::Reloaded);
        Ok(())
    }

    /// The error for a file that loads but that the service cannot apply.
    pub fn apply_error(&self, reason: &str) -> (String, Option<usize>) {
        let templates = self.template_config();
        let lines = [
            ("details", &templates.details),
            ("state", &templates.state),
            ("large_text", &templates.large_text),
            ("small_text", &templates.small_text),
        ];
        for (key, source) in lines {
            if let Err(why) = crate::template::validate_template(source) {
                let path = ["template".to_string(), key.to_string()];
                let line = std::fs::read_to_string(&self.path)
                    .ok()
                    .and_then(|text| find_line_for_figment_path(&text, &path));
                // The reason can name what the line holds, so only the position goes on.
                let at = why.split(':').next().unwrap_or("syntax error");
                return (format!("config.toml has a mistake in {key}, {at}"), line);
            }
        }
        (reason.to_string(), None)
    }

    pub fn last_error(&self) -> Option<(String, Option<usize>)> {
        self.last_error.read().ok().and_then(|g| g.clone())
    }
}

pub fn initialize() -> Result<(), ConfigError> {
    log::info!("Initializing configuration system");
    let config_path = get_config_path()?;
    log::debug!("Config path: {:?}", config_path);

    ensure_config_exists(&config_path)?;

    let config_manager = ConfigManager::new(config_path.clone())?;
    let config_manager = Arc::new(config_manager);

    CONFIG
        .set(config_manager.clone())
        .map_err(|_| ConfigError::AlreadyInitialized)?;

    log::debug!("Setting up config file watcher");
    setup_file_watcher(config_path, config_manager)?;

    log::info!("Configuration system initialized successfully");
    Ok(())
}

pub fn get_config() -> Arc<ConfigManager> {
    CONFIG
        .get()
        .expect("Config not initialized. Call config::initialize() first")
        .clone()
}

fn setup_file_watcher(config_path: PathBuf, config: Arc<ConfigManager>) -> Result<(), ConfigError> {
    let watched_dir = config_path.parent().unwrap().to_path_buf(); // Get parent dir
    let config_filename = config_path.file_name().map(|f| f.to_os_string()); // Get filename

    if config_filename.is_none() {
        log::error!(
            "Could not extract filename from config path: {}",
            config_path.display()
        );
        return Err(ConfigError::IO(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Invalid config path",
        )));
    }
    let config_filename = config_filename.unwrap();

    const DEBOUNCE_DURATION: Duration = Duration::from_millis(150);
    const RETRY_DURATION: Duration = Duration::from_millis(250);
    const MAX_RETRIES: u32 = 4;

    std::thread::spawn(move || {
        let config_manager_clone = config.clone();
        let change_tx_clone = config.change_tx.clone();
        let (reload_tx, reload_rx) = std::sync::mpsc::channel::<()>();

        let mut watcher = RecommendedWatcher::new(
            move |res: Result<notify::Event, notify::Error>| match res {
                Ok(event) => {
                    trace!(
                        "File watcher event received: Kind={:?}, Paths={:?}",
                        event.kind,
                        event.paths
                    );

                    let is_relevant_event = event
                        .paths
                        .iter()
                        .any(|p| p.file_name() == Some(config_filename.as_os_str()));

                    let event_kind_matches = matches!(
                        event.kind,
                        notify::EventKind::Modify(_)
                            | notify::EventKind::Create(_)
                            | notify::EventKind::Remove(_)
                    );

                    if event_kind_matches && is_relevant_event {
                        log::debug!(
                            "Relevant file event detected for config: Kind={:?}, Paths={:?}",
                            event.kind,
                            event.paths
                        );
                        let _ = reload_tx.send(());
                    } else {
                        trace!(
                            "Ignoring non-relevant file event: Kind={:?}, Paths={:?}",
                            event.kind,
                            event.paths
                        );
                    }
                }
                Err(e) => {
                    log::error!("File watch error: {}", e);
                    let _ = change_tx_clone.send(ConfigChange::Error(e.to_string()));
                }
            },
            notify::Config::default(),
        )
        .expect("Failed to create watcher");

        watcher
            .watch(&watched_dir, RecursiveMode::NonRecursive)
            .expect("Failed to watch config directory");

        log::debug!(
            "Config file watcher thread started for directory: {:?}",
            watched_dir
        );

        let mut pending_deadline: Option<Instant> = None;
        let mut retries = 0u32;
        loop {
            let event = match pending_deadline {
                None => reload_rx.recv().ok().map(|()| true),
                Some(deadline) => match reload_rx
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    Ok(()) => Some(true),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Some(false),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
                },
            };
            match event {
                None => {
                    log::warn!("Config file watcher channel closed unexpectedly");
                    break;
                }
                Some(true) => {
                    pending_deadline = Some(Instant::now() + DEBOUNCE_DURATION);
                    retries = 0;
                }
                Some(false) => match config_manager_clone.reload() {
                    Ok(_) => {
                        pending_deadline = None;
                        retries = 0;
                        log::debug!("Config reloaded successfully");
                    }
                    Err(e) => {
                        log::warn!("Failed to reload config: {}", e);
                        let _ = config_manager_clone
                            .change_tx
                            .send(ConfigChange::Error(e.to_string()));
                        if retries < MAX_RETRIES {
                            retries += 1;
                            pending_deadline = Some(Instant::now() + RETRY_DURATION);
                        } else {
                            pending_deadline = None;
                            retries = 0;
                        }
                    }
                },
            }
        }
    });

    Ok(())
}

fn wait_for_config_ready(path: &Path) {
    if path.exists() {
        return;
    }

    let start = Instant::now();
    trace!(
        "Config file {} missing, waiting up to {:?} for it to reappear",
        path.display(),
        CONFIG_READY_TIMEOUT
    );

    while start.elapsed() < CONFIG_READY_TIMEOUT {
        std::thread::sleep(CONFIG_READY_POLL_INTERVAL);
        if path.exists() {
            trace!(
                "Config file {} detected again after {:?}",
                path.display(),
                start.elapsed()
            );
            return;
        }
    }

    trace!(
        "Config file {} still missing after waiting {:?}",
        path.display(),
        CONFIG_READY_TIMEOUT
    );
}

pub(crate) fn get_config_path() -> Result<PathBuf, ConfigError> {
    let config_dir = dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mprisence");

    std::fs::create_dir_all(&config_dir).map_err(ConfigError::IO)?;
    Ok(config_dir.join("config.toml"))
}

fn ensure_config_exists(path: &Path) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(ConfigError::IO)?;
    }
    Ok(())
}

pub(crate) fn load_default_config() -> Result<Config, ConfigError> {
    let mut cfg: Config = Figment::new()
        .merge(Toml::string(include_str!(
            "../../config/config.default.toml"
        )))
        .extract()
        .map_err(ConfigError::from)?;
    enforce_artwork_timeout_floor(&mut cfg, false);
    cfg.bundled_player = cfg.player.clone();
    cfg.bundled_web_player = cfg.web_player.clone();
    cfg.rebuild_merged_player();
    cfg.rebuild_merged_web_player();
    cfg.precompile_patterns();
    Ok(cfg)
}

/// The service rereads the file to answer requests, so what a load has to say
/// is said once for each content.
fn is_new_content(text: Option<&str>) -> bool {
    static SEEN: Mutex<Option<Option<String>>> = Mutex::new(None);
    let now = Some(text.map(str::to_string));
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::replace(&mut *seen, now.clone()) != now
}

pub fn load_config_from_file(path: &Path) -> Result<Config, ConfigError> {
    load_config(path, false)
}

/// Checks a file about to replace the settings file, which is not one yet.
fn load_candidate_config(path: &Path) -> Result<Config, ConfigError> {
    load_config(path, true)
}

fn load_config(path: &Path, quiet: bool) -> Result<Config, ConfigError> {
    let default_provider = Figment::new().merge(Toml::string(include_str!(
        "../../config/config.default.toml"
    )));
    let bundled: Config = default_provider
        .clone()
        .extract()
        .map_err(ConfigError::from)?;
    let mut figment = default_provider;
    let mut legacy_template_detail_override = None;
    let user_text = path
        .exists()
        .then(|| std::fs::read_to_string(path))
        .transpose()?;
    let first_time = !quiet && is_new_content(user_text.as_deref());
    if first_time {
        log::info!("Loading configuration from {}", path.display());
    }

    if let Some(text) = user_text.as_deref() {
        if let Some(problem) = syntax_problem(text) {
            return Err(ConfigError::Invalid(problem));
        }
        legacy_template_detail_override = read_legacy_template_detail_override(path);
        log::debug!("Merging user config from {}", path.display());
        let user_config = Figment::new().merge(Toml::file(path));
        figment = figment.merge(user_config);
    }

    let mut config: Config = figment
        .extract()
        .map_err(|e| ConfigError::Invalid(Problem::figment(&e, user_text.as_deref())))?;
    enforce_artwork_timeout_floor(&mut config, first_time);
    // These name what the file holds, so only a file that loads gets them.
    if first_time && path.exists() {
        warn_deprecated_template_config(path);
        warn_deprecated_player_matching(path, &bundled.player);
    }
    if let Some(legacy_details) = legacy_template_detail_override {
        config.template.details = legacy_details;
    }
    config.bundled_player = bundled.player;
    config.user_player = load_user_player_configs(path)?;
    config.user_player_patterns = collect_user_player_patterns(path)?;
    config.bundled_web_player = bundled.web_player;
    config.user_web_player = load_user_web_player_configs(path)?;
    config.rebuild_merged_player();
    config.rebuild_merged_web_player();
    config.compile_patterns(if first_time {
        log::Level::Warn
    } else {
        log::Level::Debug
    });
    Ok(config)
}

/// Parse a candidate user config from a TOML string with defaults merged in.
#[cfg(test)]
pub(crate) fn parse_config_str(user_toml: &str) -> Result<Config, ConfigError> {
    let figment = Figment::new()
        .merge(Toml::string(include_str!(
            "../../config/config.default.toml"
        )))
        .merge(Toml::string(user_toml));
    let mut config: Config = figment.extract().map_err(ConfigError::from)?;
    enforce_artwork_timeout_floor(&mut config, true);
    config.bundled_player = config.player.clone();
    config.bundled_web_player = config.web_player.clone();
    config.rebuild_merged_player();
    config.rebuild_merged_web_player();
    config.precompile_patterns();
    Ok(config)
}

fn enforce_artwork_timeout_floor(config: &mut Config, warn: bool) {
    let level = if warn {
        log::Level::Warn
    } else {
        log::Level::Debug
    };
    if config.interval == 0 {
        log::log!(
            level,
            "interval = 0 is invalid; using {} ms",
            schema::DEFAULT_INTERVAL
        );
        config.interval = schema::DEFAULT_INTERVAL;
    }
    if config.fallback_poll_interval == 0 {
        log::log!(
            level,
            "fallback_poll_interval = 0 is invalid; using {} ms",
            schema::DEFAULT_FALLBACK_POLL_INTERVAL
        );
        config.fallback_poll_interval = schema::DEFAULT_FALLBACK_POLL_INTERVAL;
    }
    if config.cover.artwork_timeout_ms < schema::MIN_ARTWORK_TIMEOUT_MS {
        log::log!(
            level,
            "cover.artwork_timeout_ms = {} is below the {} ms minimum; using {}",
            config.cover.artwork_timeout_ms,
            schema::MIN_ARTWORK_TIMEOUT_MS,
            schema::MIN_ARTWORK_TIMEOUT_MS
        );
        config.cover.artwork_timeout_ms = schema::MIN_ARTWORK_TIMEOUT_MS;
    }
}

fn read_legacy_template_detail_override(path: &Path) -> Option<Box<str>> {
    let contents = std::fs::read_to_string(path).ok()?;
    let parsed: toml::Value = toml::from_str(&contents).ok()?;
    let template_table = parsed.get("template")?.as_table()?;

    let has_details = template_table.contains_key("details");
    if has_details {
        return None;
    }

    template_table
        .get("detail")
        .and_then(|value| value.as_str())
        .map(|value| value.to_owned().into_boxed_str())
}

fn warn_deprecated_template_config(path: &Path) {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(_) => return,
    };

    let parsed: toml::Value = match toml::from_str(&contents) {
        Ok(value) => value,
        Err(_) => return,
    };

    let Some(template_table) = parsed.get("template").and_then(|v| v.as_table()) else {
        return;
    };

    let has_detail = template_table.contains_key("detail");
    let has_details = template_table.contains_key("details");

    if has_detail && has_details {
        log::warn!(
            "Both [template].detail (deprecated) and [template].details are set. Using [template].details."
        );
    } else if has_detail {
        log::warn!(
            "[template].detail is deprecated and will be removed in a future release. Use [template].details instead."
        );
    }
}

fn warn_deprecated_player_matching(
    path: &Path,
    bundled_players: &HashMap<String, schema::PlayerConfigLayer>,
) {
    let Ok(contents) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(parsed) = toml::from_str::<toml::Value>(&contents) else {
        return;
    };

    if let Some(players) = parsed.get("player").and_then(toml::Value::as_table) {
        for (key, value) in players {
            if key == "default" {
                continue;
            }
            let has_patterns = value.as_table().is_some_and(|table| {
                table.contains_key("match_pattern") || table.contains_key("match_patterns")
            });
            let inherits_bundled_patterns =
                bundled_players.contains_key(&normalize_player_identity(key));
            if !has_patterns && !inherits_bundled_patterns {
                log::warn!(
                    "[player.{}] uses its table key as a deprecated implicit match pattern; add match_patterns",
                    key
                );
            }
        }
    }

    if let Some(web_players) = parsed.get("web_player").and_then(toml::Value::as_table) {
        for (key, entry) in web_players {
            let Some(table) = entry.as_table() else {
                continue;
            };
            if table.contains_key("ignore_unmatched") {
                log::warn!(
                    "[web_player.{}] ignore_unmatched is no longer supported; web players with no matching rule are always hidden",
                    key
                );
            }
            if table.contains_key("allow_streaming") {
                log::warn!(
                    "[web_player.{}] allow_streaming is no longer supported; matched web players always allow streaming, so use ignore to hide the site",
                    key
                );
            }
            if key == "default" && table.contains_key("ignore") {
                log::warn!(
                    "[web_player.default] ignore is no longer supported; use top-level web_player_enabled = false to turn web players off"
                );
            }
        }
    }

    if let Some(entries) = parsed
        .get("allowed_players")
        .and_then(toml::Value::as_array)
    {
        for entry in entries.iter().filter_map(toml::Value::as_str) {
            let scoped = ["player:", "web_player:", "identity:", "bus:"]
                .iter()
                .any(|prefix| entry.starts_with(prefix));
            if !scoped {
                log::warn!(
                    "allowed_players entry '{}' uses deprecated unscoped matching; add player:, web_player:, identity:, or bus:",
                    entry
                );
            }
        }
    }
}

fn load_user_player_configs(
    path: &Path,
) -> Result<HashMap<String, schema::PlayerConfigLayer>, ConfigError> {
    if !path.exists() {
        return Ok(HashMap::new());
    }

    #[derive(serde::Deserialize)]
    struct PlayerOnly {
        #[serde(default)]
        #[serde(with = "schema::normalized_string")]
        player: HashMap<String, schema::PlayerConfigLayer>,
    }

    let contents = std::fs::read_to_string(path)?;
    let parsed: PlayerOnly = toml::from_str(&contents)?;
    Ok(parsed.player)
}

fn load_user_web_player_configs(
    path: &Path,
) -> Result<HashMap<String, schema::WebPlayerConfigLayer>, ConfigError> {
    if !path.exists() {
        return Ok(HashMap::new());
    }

    #[derive(serde::Deserialize)]
    struct WebPlayerOnly {
        #[serde(default)]
        #[serde(with = "schema::normalized_web_player_string")]
        web_player: HashMap<String, schema::WebPlayerConfigLayer>,
    }

    let contents = std::fs::read_to_string(path)?;
    let parsed: WebPlayerOnly = toml::from_str(&contents)?;
    Ok(parsed.web_player)
}

fn collect_user_player_patterns(path: &Path) -> Result<HashSet<String>, ConfigError> {
    if !path.exists() {
        return Ok(HashSet::new());
    }

    let contents = std::fs::read_to_string(path)?;
    let parsed: toml::Value = toml::from_str(&contents)?;
    let mut patterns = HashSet::new();

    if let Some(player_table) = parsed.get("player").and_then(|v| v.as_table()) {
        for key in player_table.keys() {
            patterns.insert(normalize_player_identity(key));
        }
    }

    Ok(patterns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_config_dir() -> TempDir {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time went backwards")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "mprisence-config-test-{}-{}",
            std::process::id(),
            unique
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("failed to create temp config dir");
        TempDir(dir)
    }

    #[test]
    fn reload_waits_for_config_file_to_reappear() {
        let temp_dir = temp_config_dir();
        let config_path = temp_dir.join("config.toml");

        fs::write(&config_path, "[player.default]\nshow_icon = false\n")
            .expect("failed to write initial config");

        let manager =
            ConfigManager::new(config_path.clone()).expect("failed to build config manager");

        fs::remove_file(&config_path).expect("failed to remove config file");

        let writer_path = config_path.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            fs::write(&writer_path, "[player.default]\nshow_icon = true\n")
                .expect("failed to write updated config");
        });

        manager
            .reload()
            .expect("reload should wait for config file to reappear");
        writer.join().expect("writer thread panicked");

        assert!(
            manager.get_player_config("default", "default").show_icon,
            "reload should pick up the updated config content"
        );
    }

    #[test]
    fn bundled_defaults_prefer_catbox() {
        let temp_dir = temp_config_dir();
        let config_path = temp_dir.join("missing-config.toml");

        let config = load_config_from_file(&config_path).expect("config should load");
        assert_eq!(
            config.cover.provider.provider,
            vec!["catbox".to_string(), "musicbrainz".to_string()]
        );
        assert!(!config.cover.provider.catbox.use_litter);
        assert_eq!(config.cover.provider.catbox.litter_hours, 24);
    }

    #[test]
    fn user_can_enable_catbox_litter_override() {
        let config = parse_config_str(
            r#"
[cover.provider.catbox]
use_litter = true
"#,
        )
        .expect("config should load");

        assert!(config.cover.provider.catbox.use_litter);
        assert_eq!(config.cover.provider.catbox.litter_hours, 24);
    }

    #[test]
    fn bundled_defaults_include_cover_cache_limits() {
        let config = parse_config_str("").expect("config should load");

        assert_eq!(config.cover.cache.max_size_mb, 32);
        assert_eq!(config.cover.cache.max_entries, 8192);
        assert_eq!(config.cover.cache.ttl_hours, 24);
    }

    #[test]
    fn user_can_override_cover_cache_limits() {
        let config = parse_config_str(
            r#"
[cover.cache]
max_size_mb = 64
max_entries = 2048
ttl_hours = 72
"#,
        )
        .expect("config should load");

        assert_eq!(config.cover.cache.max_size_mb, 64);
        assert_eq!(config.cover.cache.max_entries, 2048);
        assert_eq!(config.cover.cache.ttl_hours, 72);
    }

    #[test]
    fn cover_cache_limits_must_be_positive() {
        for key in ["max_size_mb", "max_entries", "ttl_hours"] {
            let source = format!("[cover.cache]\n{key} = 0\n");
            assert!(
                parse_config_str(&source).is_err(),
                "{key}=0 should be rejected"
            );
        }
    }

    #[test]
    fn bundled_player_presets_use_stable_keys_with_explicit_patterns() {
        let temp_dir = temp_config_dir();
        let config_path = temp_dir.join("missing-config.toml");
        let config = load_config_from_file(&config_path).expect("config should load");

        assert!(config.merged_player.contains_key("vlc"));
        assert!(!config.merged_player.contains_key("vlc_media_player"));
        let resolution = config.resolve_player_config("VLC Media Player", "vlc");
        assert_eq!(resolution.matches.last().unwrap().config_key, "vlc");
        assert!(!resolution.matches.last().unwrap().legacy);
    }

    #[test]
    fn legacy_player_key_override_still_layers_over_renamed_bundle() {
        let temp_dir = temp_config_dir();
        let config_path = temp_dir.join("config.toml");
        fs::write(
            &config_path,
            "[player.vlc_media_player]\nshow_icon = true\n",
        )
        .expect("failed to write config");

        let config = load_config_from_file(&config_path).expect("config should load");
        let resolved = config.get_player_config("VLC Media Player", "vlc");
        assert_eq!(resolved.app_id, "1124968989538402334");
        assert_eq!(resolved.name.as_deref(), Some("VLC Media Player"));
        assert!(resolved.show_icon);
    }

    #[test]
    fn bundled_presets_define_activity_names_and_keep_app_ids() {
        let config = parse_config_str("").expect("bundled default config is valid");

        for (key, layer) in &config.bundled_player {
            if key != "default" {
                assert!(
                    layer.name.as_deref().is_some_and(|name| !name.is_empty()),
                    "player.{key} has no activity name"
                );
            }
        }
        for (key, layer) in &config.bundled_web_player {
            if key != "default" {
                assert!(
                    layer.name.as_deref().is_some_and(|name| !name.is_empty()),
                    "web_player.{key} has no activity name"
                );
            }
        }

        let vlc = config.get_player_config("VLC Media Player", "vlc");
        assert_eq!(vlc.app_id, "1124968989538402334");

        let youtube_music = config.get_player_config_with_url(
            "Firefox",
            "firefox",
            Some("https://music.youtube.com/watch?v=x"),
        );
        assert_eq!(youtube_music.app_id, "1125082278339559505");
    }

    /// A native browser with no URL and no title match is not a website -
    /// it resolves through `[player.*]`, where the default is to hide
    /// unmatched players. `[web_player.default] ignore` no longer applies.
    #[test]
    fn unclassified_native_browser_follows_player_rules() {
        let config = parse_config_str("").expect("bundled default config is valid");
        let manager = ConfigManager::new_with_config(config);

        let resolution = manager.resolve_source("Firefox", "firefox", None, None);
        assert!(resolution.web_player_key.is_none());
        // Hidden by [player.default].ignore_unmatched, not by any web rule.
        assert!(resolution.config.ignore);
    }

    #[test]
    fn matched_native_player_with_http_url_stays_native() {
        let config = parse_config_str(
            r#"
[player.ncspot]
match_patterns = ["ncspot", "bus:ncspot"]
ignore = false
allow_streaming = true
"#,
        )
        .expect("config should load");
        let manager = ConfigManager::new_with_config(config);

        let resolution = manager.resolve_source(
            "ncspot",
            "ncspot",
            Some("https://open.spotify.com/track/abc"),
            Some("Song"),
        );

        assert_eq!(resolution.route, schema::SourceRoute::Native);
        assert_eq!(
            resolution.player_matches.last().unwrap().config_key,
            "ncspot"
        );
        assert!(resolution.web_player_key.is_none());
        assert!(!resolution.config.ignore);
        assert!(resolution.config.allow_streaming);
    }

    #[test]
    fn known_browser_with_player_rule_still_uses_web_routing() {
        let config = parse_config_str(
            r#"
[player.firefox]
match_patterns = ["firefox"]
ignore = true
"#,
        )
        .expect("config should load");
        let manager = ConfigManager::new_with_config(config);

        let resolution = manager.resolve_source(
            "Firefox",
            "firefox",
            Some("https://music.youtube.com/watch?v=abc"),
            Some("Song"),
        );

        assert_eq!(resolution.route, schema::SourceRoute::WebPlayer);
        assert_eq!(resolution.web_player_key.as_deref(), Some("youtube_music"));
        assert!(!resolution.config.ignore);
    }

    #[test]
    fn bridge_with_player_rule_still_uses_web_routing() {
        let config = parse_config_str(
            r#"
[player.bridge]
match_patterns = ["mprisence_web"]
ignore = true
"#,
        )
        .expect("config should load");
        let manager = ConfigManager::new_with_config(config);

        let resolution = manager.resolve_source(
            "YouTube Music",
            "mprisence_web.youtube_music.habc1234",
            Some("https://music.youtube.com/watch?v=abc"),
            Some("Song"),
        );

        assert_eq!(resolution.route, schema::SourceRoute::WebPlayer);
        assert_eq!(resolution.web_player_key.as_deref(), Some("youtube_music"));
        assert!(!resolution.config.ignore);
    }

    #[test]
    fn unknown_browser_without_player_rule_uses_web_routing() {
        let config = parse_config_str("").expect("bundled default config is valid");
        let manager = ConfigManager::new_with_config(config);

        let resolution = manager.resolve_source(
            "Zen Browser",
            "zen_browser",
            Some("https://soundcloud.com/artist/song"),
            Some("Song"),
        );

        assert_eq!(resolution.route, schema::SourceRoute::WebPlayer);
        assert_eq!(resolution.web_player_key.as_deref(), Some("soundcloud"));
        assert!(!resolution.config.ignore);
    }

    #[test]
    fn unmatched_browser_http_url_reports_unmatched_web_route() {
        let config = parse_config_str("").expect("bundled default config is valid");
        let manager = ConfigManager::new_with_config(config);

        let resolution = manager.resolve_source(
            "Firefox",
            "firefox",
            Some("https://example.com/media"),
            Some("Media"),
        );

        assert_eq!(resolution.route, schema::SourceRoute::UnmatchedWeb);
        assert!(resolution.web_player_key.is_none());
        assert!(resolution.config.ignore);
    }

    #[test]
    fn legacy_template_detail_overrides_bundled_details() {
        let temp_dir = temp_config_dir();
        let config_path = temp_dir.join("config.toml");

        fs::write(&config_path, "[template]\ndetail = \"legacy override\"\n")
            .expect("failed to write config");

        let config = load_config_from_file(&config_path).expect("config should load");
        assert_eq!(config.template.details.as_ref(), "legacy override");
    }

    #[test]
    fn template_details_wins_when_both_keys_exist_in_user_config() {
        let temp_dir = temp_config_dir();
        let config_path = temp_dir.join("config.toml");

        fs::write(
            &config_path,
            "[template]\ndetail = \"legacy override\"\ndetails = \"new override\"\n",
        )
        .expect("failed to write config");

        let config = load_config_from_file(&config_path).expect("config should load");
        assert_eq!(config.template.details.as_ref(), "new override");
    }

    #[test]
    fn user_web_player_overrides_bundled_at_load_time() {
        let temp_dir = temp_config_dir();
        let config_path = temp_dir.join("config.toml");

        fs::write(
            &config_path,
            r#"
[web_player.youtube_music]
match_pattern = "music.youtube.com"
app_id = "USER_APP"
icon = "user-icon"
"#,
        )
        .expect("failed to write config");

        let config = load_config_from_file(&config_path).expect("config should load");
        let resolved = config.get_player_config_with_url(
            "Firefox",
            "firefox",
            Some("https://music.youtube.com/watch?v=x"),
        );
        assert_eq!(resolved.app_id, "USER_APP");
        assert_eq!(resolved.icon, "user-icon");
        assert!(resolved.allow_streaming);
    }

    #[test]
    fn parse_config_str_accepts_valid_toml() {
        let config = parse_config_str("clear_on_pause = true\n").expect("valid toml");
        assert!(!config.template.details.is_empty(), "defaults merged in");
    }

    #[test]
    fn artwork_timeout_is_clamped_to_the_minimum() {
        let low = parse_config_str("[cover]\nartwork_timeout_ms = 0\n").expect("config parses");
        assert_eq!(low.cover.artwork_timeout_ms, schema::MIN_ARTWORK_TIMEOUT_MS);
        let below = parse_config_str("[cover]\nartwork_timeout_ms = 499\n").expect("config parses");
        assert_eq!(
            below.cover.artwork_timeout_ms,
            schema::MIN_ARTWORK_TIMEOUT_MS
        );
        let fine = parse_config_str("[cover]\nartwork_timeout_ms = 500\n").expect("config parses");
        assert_eq!(fine.cover.artwork_timeout_ms, 500);
    }

    #[test]
    fn parse_config_str_rejects_invalid_toml() {
        assert!(parse_config_str("[template\ndetails = ").is_err());
    }

    #[test]
    fn bundled_web_players_are_visible_by_default() {
        let config = parse_config_str("").expect("bundled config parses");
        for (url, expect_ignore) in [
            ("https://music.youtube.com/watch?v=x", false),
            ("https://soundcloud.com/a/b", false),
            ("https://music.apple.com/us/album/x", false),
            ("https://www.youtube.com/watch?v=x", true),
            ("https://example.com/whatever", true),
        ] {
            let resolved = config.get_player_config_with_url("firefox", "firefox", Some(url));
            assert_eq!(resolved.ignore, expect_ignore, "url {url}");
        }
    }

    fn load_user(user: &str) -> (TempDir, PathBuf, Config) {
        let dir = temp_config_dir();
        let path = dir.join("config.toml");
        fs::write(&path, user).unwrap();
        let config = load_config_from_file(&path).unwrap();
        (dir, path, config)
    }

    fn site(config: &Config, url: &str) -> Option<String> {
        config.matched_web_player_for_url(Some(url)).map(|m| m.0)
    }

    #[test]
    fn a_user_address_replaces_the_bundled_one() {
        for (key, url) in [
            ("youtube_music", "https://music.youtube.com/watch"),
            ("apple_music", "https://music.apple.com/album"),
            ("bandcamp", "https://bandcamp.com/track"),
            ("deezer", "https://deezer.com/track"),
            ("soundcloud", "https://soundcloud.com/a"),
        ] {
            for field in [
                "match_patterns = [\"own.example\"]",
                "match_pattern = \"own.example\"",
            ] {
                let (_, _, config) = load_user(&format!("[web_player.{key}]\n{field}\n"));
                assert_eq!(site(&config, "https://own.example/x").as_deref(), Some(key));
                assert_ne!(site(&config, url).as_deref(), Some(key), "{key} {field}");
                assert_eq!(
                    config.effective_web_player_configs()[key].match_patterns,
                    ["own.example"]
                );
            }
            let (_dir, path, config) =
                load_user(&format!("[web_player.{key}]\nmatch_patterns = []\n"));
            assert_ne!(site(&config, url).as_deref(), Some(key), "{key} []");
            assert!(config.effective_web_player_configs()[key]
                .match_patterns
                .is_empty());
            let settings = crate::config::settings::get_settings(&path)
                .unwrap()
                .settings;
            let entry = settings
                .iter()
                .find(|s| s.path == ["web_player", key, "match_patterns"])
                .unwrap();
            assert!(entry.modified);
            assert_eq!(entry.effective, Some(serde_json::json!([])));
        }
    }

    #[test]
    fn an_empty_player_list_matches_nothing() {
        let (_, _, config) =
            load_user("[player.vlc]\nmatch_patterns = []\n[player.mine]\nname = \"M\"\n");
        assert!(config.effective_player_patterns()["vlc"].is_empty());
        for (identity, bus) in [("vlc", "vlc"), ("VLC media player", "vlc")] {
            let matches = config.resolve_player_config(identity, bus).matches;
            assert!(
                matches.iter().all(|m| m.config_key != "vlc"),
                "{identity} {bus}"
            );
        }
        assert_eq!(config.effective_player_patterns()["mine"], ["mine"]);
        assert_eq!(
            config.resolve_player_config("mine", "mine").matches[0].config_key,
            "mine"
        );
    }

    #[test]
    fn a_singular_address_is_the_effective_list() {
        let (_dir, path, _) = load_user("[web_player.deezer]\nmatch_pattern = \"own.example\"\n");
        let settings = crate::config::settings::get_settings(&path)
            .unwrap()
            .settings;
        let entry = |field: &str| {
            settings
                .iter()
                .find(|s| s.path == ["web_player", "deezer", field])
                .unwrap()
        };
        assert_eq!(
            entry("match_patterns").effective,
            Some(serde_json::json!(["own.example"]))
        );
        assert!(entry("match_pattern").modified);
        assert!(entry("match_patterns").modified);
    }

    #[test]
    fn player_patterns_replace_too_and_add_up_within_one_layer() {
        let (_, _, config) = load_user("[player.vlc]\nmatch_pattern = \"own_vlc\"\n");
        assert_eq!(config.effective_player_patterns()["vlc"], ["own_vlc"]);

        for user in [
            "[web_player.deezer]\nmatch_pattern = \"a.example\"\nmatch_patterns = [\"b.example\"]\n",
            "[web_player.Deezer]\nmatch_pattern = \"a.example\"\n[web_player.deezer]\nmatch_patterns = [\"b.example\"]\n",
        ] {
            let (_, _, config) = load_user(user);
            for url in ["https://a.example/", "https://b.example/"] {
                assert_eq!(site(&config, url).as_deref(), Some("deezer"), "{user}");
            }
        }
    }
}
