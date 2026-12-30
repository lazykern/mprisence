//! Every option the app knows about, with the words shown for it.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    /// An `ignore` key, shown the other way round.
    Shown,
    /// Pairs of JSON text and label. Empty JSON removes the key.
    Choice(&'static [(&'static str, &'static str)]),
    /// The file holds the typed number times `scale`.
    Number {
        unit: &'static str,
        scale: u64,
        min: u64,
        max: Option<u64>,
    },
    /// Seconds in the file, minutes on screen, 0 keeps the uploads.
    Expiry,
    Text,
    Template,
    Secret,
    Names,
    Patterns,
    Providers,
    Login,
    Tray,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Home {
    General,
    PlayersAndWebsites,
    CoverFiles,
    Updates,
    Card(&'static str),
    /// A setting of one player or website, or of all of them.
    Source,
}

/// The setting only matters while another one holds this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    Nothing,
    Is(&'static str, &'static str),
    IsNot(&'static str, &'static str),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Setting {
    /// Dotted path. `player.*.name` stands for that field of every player.
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    /// Extra words the search finds it by.
    pub alias: &'static str,
    pub kind: Kind,
    pub home: Home,
    pub needs: Needs,
}

const fn s(
    key: &'static str,
    label: &'static str,
    kind: Kind,
    home: Home,
    alias: &'static str,
) -> Setting {
    Setting {
        key,
        label,
        help: "",
        alias,
        kind,
        home,
        needs: Needs::Nothing,
    }
}

const fn help(mut setting: Setting, help: &'static str) -> Setting {
    setting.help = help;
    setting
}

const fn needs(mut setting: Setting, needs: Needs) -> Setting {
    setting.needs = needs;
    setting
}

const fn number(unit: &'static str, scale: u64, min: u64, max: Option<u64>) -> Kind {
    Kind::Number {
        unit,
        scale,
        min,
        max,
    }
}

const ACTIVITIES: Kind = Kind::Choice(&[
    ("\"listening\"", "Listening to"),
    ("\"watching\"", "Watching"),
    ("\"playing\"", "Playing"),
    ("\"competing\"", "Competing in"),
]);
const OVERRIDE: Kind = Kind::Choice(&[
    ("", "Automatic"),
    ("\"listening\"", "Listening to"),
    ("\"watching\"", "Watching"),
    ("\"playing\"", "Playing"),
    ("\"competing\"", "Competing in"),
]);

use Home::{CoverFiles, General, PlayersAndWebsites, Source, Updates};

pub static SETTINGS: &[Setting] = &[
    s(
        "app.login",
        "Start mprisence at login",
        Kind::Login,
        General,
        "autostart boot",
    ),
    s(
        "app.tray",
        "Show a tray icon",
        Kind::Tray,
        General,
        "panel menu",
    ),
    s(
        "app.restore",
        "Restore defaults",
        Kind::Restore,
        General,
        "reset all",
    ),
    s(
        "player.default.ignore_unmatched",
        "Hide new players until I turn them on",
        Kind::Bool,
        PlayersAndWebsites,
        "unknown new automatic",
    ),
    help(
        s(
            "web_player_enabled",
            "Detect websites",
            Kind::Bool,
            PlayersAndWebsites,
            "browser web",
        ),
        "When off, websites follow the settings of their browser.",
    ),
    s(
        "allowed_players",
        "Allowed players",
        Kind::Patterns,
        PlayersAndWebsites,
        "whitelist only",
    ),
    help(
        s(
            "cover.file_names",
            "Names of cover files",
            Kind::Names,
            CoverFiles,
            "artwork local image folder jpg",
        ),
        "Without the ending, such as .jpg.",
    ),
    s(
        "cover.local_search_depth",
        "Look for covers up to",
        number("folders above the song", 1, 0, None),
        CoverFiles,
        "artwork local parent directory",
    ),
    s(
        "cover.normalize_uploads",
        "Shrink covers to fit 512 × 512 before upload",
        Kind::Bool,
        CoverFiles,
        "artwork resize quality compress full resolution",
    ),
    s(
        "cover.cache.max_size_mb",
        "Space for saved covers",
        number("MB", 1, 1, None),
        CoverFiles,
        "cache storage",
    ),
    s(
        "cover.cache.max_entries",
        "Keep at most",
        number("covers", 1, 1, None),
        CoverFiles,
        "cache limit",
    ),
    s(
        "cover.cache.ttl_hours",
        "Check saved covers after",
        number("hours", 1, 1, None),
        CoverFiles,
        "cache expire",
    ),
    s(
        "event_driven",
        "Update as soon as something changes",
        Kind::Bool,
        Updates,
        "polling events",
    ),
    needs(
        s(
            "fallback_poll_interval",
            "Also check every",
            number("seconds", 1000, 100, None),
            Updates,
            "polling interval",
        ),
        Needs::Is("event_driven", "true"),
    ),
    needs(
        s(
            "interval",
            "Check every",
            number("seconds", 1000, 100, None),
            Updates,
            "polling interval",
        ),
        Needs::Is("event_driven", "false"),
    ),
    s(
        "template.details",
        "First line",
        Kind::Template,
        Home::Card("first"),
        "title text template details top",
    ),
    s(
        "template.state",
        "Second line",
        Kind::Template,
        Home::Card("second"),
        "artist text template state",
    ),
    s(
        "template.large_text",
        "Third line",
        Kind::Template,
        Home::Card("third"),
        "album cover text template large hover",
    ),
    s(
        "template.small_text",
        "Player icon text",
        Kind::Template,
        Home::Card("icon"),
        "text template small hover",
    ),
    s(
        "activity_type.use_content_type",
        "Say “Listening to” for songs and “Watching” for videos",
        Kind::Bool,
        Home::Card("name"),
        "listening watching type activity",
    ),
    s(
        "activity_type.default",
        "Otherwise say",
        ACTIVITIES,
        Home::Card("name"),
        "listening watching playing competing type activity",
    ),
    s(
        "time.show",
        "Show the time",
        Kind::Bool,
        Home::Card("time"),
        "progress bar timestamp hide",
    ),
    needs(
        s(
            "time.as_elapsed",
            "Count",
            Kind::Choice(&[("false", "Time left"), ("true", "Time played")]),
            Home::Card("time"),
            "elapsed remaining progress time",
        ),
        Needs::Is("time.show", "true"),
    ),
    s(
        "cover.provider.provider",
        "Cover sources",
        Kind::Providers,
        Home::Card("cover"),
        "catbox musicbrainz imgbb upload host",
    ),
    s(
        "cover.while_artwork_loads",
        "While a cover loads, show",
        Kind::Choice(&[
            ("\"icon\"", "The player icon"),
            ("\"previous\"", "The last track"),
            ("\"hidden\"", "Nothing"),
        ]),
        Home::Card("cover"),
        "artwork image picture delay",
    ),
    needs(
        s(
            "cover.artwork_timeout_ms",
            "Wait for a cover up to",
            number("seconds", 1000, 500, None),
            Home::Card("cover"),
            "artwork timeout delay",
        ),
        Needs::IsNot("cover.while_artwork_loads", "\"icon\""),
    ),
    s(
        "cover.provider.catbox.use_litter",
        "Delete uploads after a while",
        Kind::Bool,
        Home::Card("cover"),
        "catbox litterbox temporary expire",
    ),
    needs(
        s(
            "cover.provider.catbox.litter_hours",
            "Delete them after",
            Kind::Choice(&[
                ("1", "1 hour"),
                ("12", "12 hours"),
                ("24", "24 hours"),
                ("72", "3 days"),
            ]),
            Home::Card("cover"),
            "catbox litterbox expire",
        ),
        Needs::Is("cover.provider.catbox.use_litter", "true"),
    ),
    help(
        s(
            "cover.provider.catbox.user_hash",
            "Catbox account",
            Kind::Secret,
            Home::Card("cover"),
            "user hash key",
        ),
        "Optional. The user hash from your account page keeps the uploads in your account.",
    ),
    help(
        s(
            "cover.provider.musicbrainz.min_score",
            "Minimum match score",
            number("from 0 to 100", 1, 0, Some(100)),
            Home::Card("cover"),
            "musicbrainz accuracy",
        ),
        "A lower number finds more covers and more wrong ones.",
    ),
    help(
        s(
            "cover.provider.imgbb.api_key",
            "ImgBB key",
            Kind::Secret,
            Home::Card("cover"),
            "api secret",
        ),
        "From api.imgbb.com.",
    ),
    s(
        "cover.provider.imgbb.expiration",
        "Delete ImgBB uploads after a while",
        Kind::Expiry,
        Home::Card("cover"),
        "imgbb expiration expire",
    ),
    s(
        "player.*.ignore",
        "Show this player",
        Kind::Shown,
        Source,
        "hide disable block enable discord",
    ),
    needs(
        s("player.*.name", "Name", Kind::Text, Source, "title rename"),
        Needs::IsNot("player.*.use_app_name", "true"),
    ),
    s(
        "player.*.override_activity_type",
        "Activity",
        OVERRIDE,
        Source,
        "listening watching playing type",
    ),
    s(
        "player.*.status_display_type",
        "Friends list shows",
        Kind::Choice(&[
            ("\"name\"", "Player name"),
            ("\"details\"", "First line"),
            ("\"state\"", "Second line"),
        ]),
        Source,
        "song title artist status member",
    ),
    s(
        "player.*.show_icon",
        "Show the player icon on covers",
        Kind::Bool,
        Source,
        "logo small image",
    ),
    s(
        "player.*.icon",
        "Player icon",
        Kind::Text,
        Source,
        "logo image picture url link",
    ),
    s(
        "player.*.allow_streaming",
        "Show online streams too",
        Kind::Bool,
        Source,
        "radio internet online",
    ),
    help(
        s(
            "player.*.app_id",
            "Application ID",
            Kind::Text,
            Source,
            "client developer",
        ),
        "Optional. The number of a Discord app you made on Discord’s developer page.",
    ),
    s(
        "player.*.use_app_name",
        "Show the Discord app’s name instead of the player’s",
        Kind::Bool,
        Source,
        "application",
    ),
    s(
        "player.*.match_patterns",
        "Recognise it by",
        Kind::Patterns,
        Source,
        "pattern regex wildcard match",
    ),
    s(
        "web_player.*.ignore",
        "Show this website",
        Kind::Shown,
        Source,
        "hide disable block enable discord",
    ),
    s(
        "web_player.*.name",
        "Name",
        Kind::Text,
        Source,
        "title rename",
    ),
    s(
        "web_player.*.override_activity_type",
        "Activity",
        OVERRIDE,
        Source,
        "listening watching playing type",
    ),
    s(
        "web_player.*.status_display_type",
        "Friends list shows",
        Kind::Choice(&[
            ("\"name\"", "Player name"),
            ("\"details\"", "First line"),
            ("\"state\"", "Second line"),
        ]),
        Source,
        "song title artist status member",
    ),
    s(
        "web_player.*.show_icon",
        "Show the player icon on covers",
        Kind::Bool,
        Source,
        "logo small image",
    ),
    s(
        "web_player.*.icon",
        "Player icon",
        Kind::Text,
        Source,
        "logo image picture url link",
    ),
    s(
        "web_player.*.match_patterns",
        "Web addresses",
        Kind::Patterns,
        Source,
        "pattern regex wildcard match",
    ),
    help(
        s(
            "web_player.*.title_suffix",
            "Page title",
            Kind::Text,
            Source,
            "tab browser ending suffix",
        ),
        "Used when the browser hides the address.",
    ),
    help(
        s(
            "web_player.*.app_id",
            "Application ID",
            Kind::Text,
            Source,
            "client developer",
        ),
        "Optional. The number of a Discord app you made on Discord’s developer page.",
    ),
];

/// Keys the service lists that have no control of their own.
pub fn has_no_control(path: &[String]) -> bool {
    let [section, key, field] = path else {
        return false;
    };
    let default = key == "default";
    match (section.as_str(), field.as_str()) {
        // Edited through `match_patterns`.
        ("player" | "web_player", "match_pattern") => true,
        // The shared defaults cannot hide or recognise anything.
        ("player" | "web_player", "ignore" | "match_patterns") if default => true,
        ("web_player", "title_suffix") if default => true,
        // Only the shared player defaults read it.
        ("player", "ignore_unmatched") => !default,
        _ => false,
    }
}

pub fn lookup(path: &[String]) -> Option<&'static Setting> {
    if has_no_control(path) {
        return None;
    }
    let dotted = path.join(".");
    if let Some(found) = SETTINGS.iter().find(|s| s.key == dotted) {
        return Some(found);
    }
    let [section, _, field] = path else {
        return None;
    };
    let wild = format!("{section}.*.{field}");
    SETTINGS.iter().find(|s| s.key == wild)
}

impl Setting {
    pub fn is_app(&self) -> bool {
        matches!(self.kind, Kind::Login | Kind::Tray | Kind::Restore)
    }

    /// Whether the Settings page has a row for this, for a search result to lead to.
    pub fn has_page(&self) -> bool {
        matches!(
            self.home,
            General | PlayersAndWebsites | CoverFiles | Updates
        )
    }
}
