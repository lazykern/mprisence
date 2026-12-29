//! The players and websites the page can name.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::model::AppSnapshot;
use crate::store::{key, Settings};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    AllowedList,
    WebsitesOff,
    /// A block this app has no words of its own for.
    Other,
}

#[derive(Debug, Clone)]
pub struct Source {
    /// As the service names it: `player:`, `web:`, `new-player:` or `new-web:`.
    pub id: String,
    pub label: String,
    /// The label, told apart from another with the same words.
    pub spoken: String,
    pub website: bool,
    pub running: bool,
    pub title: Option<String>,
    pub shown: bool,
    pub blocked: Option<Block>,
    pub built_in: bool,
    /// Added by the person and not run since the service started.
    pub unseen: bool,
}

impl Source {
    /// The settings key. Something the settings do not name yet has none.
    pub fn key(&self) -> Option<&str> {
        match self.id.split_once(':')? {
            ("player" | "web", key) => Some(key),
            _ => None,
        }
    }

    pub fn section(&self) -> &'static str {
        if self.website {
            "web_player"
        } else {
            "player"
        }
    }

    pub fn word(&self) -> &'static str {
        if self.website {
            "website"
        } else {
            "player"
        }
    }

    pub fn is_added(&self) -> bool {
        !self.built_in && self.key().is_some()
    }
}

fn bundled(website: bool, name: &str) -> bool {
    static KEYS: OnceLock<BTreeSet<(bool, String)>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let nowhere = std::path::Path::new("/nonexistent/config.toml");
        let settings = mprisence::config::settings::get_settings(nowhere);
        let Ok(settings) = settings else {
            return BTreeSet::new();
        };
        settings
            .settings
            .iter()
            .filter_map(|e| match e.path.as_slice() {
                [section, name, _] if section == "player" => Some((false, name.clone())),
                [section, name, _] if section == "web_player" => Some((true, name.clone())),
                _ => None,
            })
            .collect()
    })
    .contains(&(website, name.to_string()))
}

/// The service's list, or what the settings name while it is off.
pub fn sources(snapshot: &AppSnapshot) -> Vec<Source> {
    let mut out: Vec<Source> = if snapshot.players.is_empty() {
        snapshot
            .settings
            .as_ref()
            .map(from_settings)
            .unwrap_or_default()
    } else {
        snapshot
            .players
            .iter()
            .map(|row| Source {
                id: row.id.clone(),
                label: row.name.clone(),
                spoken: String::new(),
                website: row.kind == "website",
                running: row.running,
                title: row.title.clone().filter(|t| !t.trim().is_empty()),
                shown: row.shown,
                blocked: match row.blocked_option.as_deref() {
                    Some("allowed_players") => Some(Block::AllowedList),
                    Some("web_player_enabled") => Some(Block::WebsitesOff),
                    // Online music leaves the player ticked, as its own row says.
                    Some("allow_streaming") | None => None,
                    Some(_) => Some(Block::Other),
                },
                built_in: row.built_in == Some(true),
                unseen: row.seen_since_start == Some(false),
            })
            .collect()
    };
    out.sort_by_cached_key(|s| (s.label.to_lowercase(), s.id.clone()));
    let mut seen = BTreeMap::<String, usize>::new();
    for source in &out {
        *seen.entry(source.label.clone()).or_default() += 1;
    }
    for source in &mut out {
        source.spoken = if seen[&source.label] > 1 {
            format!("{} ({})", source.label, source.word())
        } else {
            source.label.clone()
        };
    }
    out
}

/// One player or website, from the settings when the service does not list it.
pub fn find(snapshot: &AppSnapshot, id: &str) -> Option<Source> {
    let listed = sources(snapshot).into_iter().find(|s| s.id == id);
    listed.or_else(|| {
        let settings = snapshot.settings.as_ref()?;
        from_settings(settings).into_iter().find(|s| s.id == id)
    })
}

/// The id of every player and website the settings name.
pub fn known(settings: &Settings) -> Vec<String> {
    from_settings(settings).into_iter().map(|s| s.id).collect()
}

fn from_settings(settings: &Settings) -> Vec<Source> {
    let names: BTreeSet<(bool, String)> = settings
        .entries()
        .filter_map(|e| match e.path.as_slice() {
            [section, name, _] if name != "default" => match section.as_str() {
                "player" => Some((false, name.clone())),
                "web_player" => Some((true, name.clone())),
                _ => None,
            },
            _ => None,
        })
        .collect();
    let websites = settings.current(&key("web_player_enabled")) != false;
    names
        .into_iter()
        .map(|(website, name)| {
            let section = if website { "web_player" } else { "player" };
            let field = |f: &str| {
                let path = vec![section.to_string(), name.clone(), f.to_string()];
                settings.current(&path)
            };
            let off = website && !websites;
            Source {
                id: format!("{}:{name}", if website { "web" } else { "player" }),
                label: field("name").as_str().unwrap_or(&name).to_string(),
                spoken: String::new(),
                website,
                running: false,
                title: None,
                shown: field("ignore") != true && !off,
                blocked: off.then_some(Block::WebsitesOff),
                built_in: bundled(website, &name),
                unseen: false,
            }
        })
        .collect()
}
