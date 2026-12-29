//! The four text lines: ready-made choices, separate lines per player, the video
//! switch and what can be put in a line.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use super::template;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Line {
    First,
    Second,
    Third,
    Icon,
}

pub struct Preset {
    pub label: &'static str,
    pub text: &'static str,
    pub needs: &'static [&'static str],
}

const fn preset(label: &'static str, text: &'static str, needs: &'static [&'static str]) -> Preset {
    Preset { label, text, needs }
}

const DETAILS: &[Preset] = &[
    preset("Title", "{{{title}}}", &["title"]),
    preset("Artist", "{{{artist_display}}}", &["artist_display"]),
    preset(
        "Title and artist",
        "{{{title}}}{{#if artist_display}} by {{{artist_display}}}{{/if}}",
        &["title", "artist_display"],
    ),
    preset("Album", "{{{album}}}", &["album"]),
];

const STATE: &[Preset] = &[
    preset("Artist", "{{{artist_display}}}", &["artist_display"]),
    preset(
        "Artist and album",
        "{{{artist_display}}}{{#if album}}{{#if artist_display}}, {{/if}}{{{album}}}{{/if}}",
        &["artist_display", "album"],
    ),
    preset("Album", "{{{album}}}", &["album"]),
    preset("Leave empty", "", &[]),
];

const LARGE: &[Preset] = &[
    preset(
        "Album and year",
        "{{#if album}}{{{album}}}{{#if year}} ({{{year}}}){{/if}}{{/if}}",
        &["album", "year"],
    ),
    preset("Album", "{{{album}}}", &["album"]),
    preset("Genre", "{{{genre_display}}}", &["genre_display"]),
    preset("Leave empty", "", &[]),
];

const SMALL: &[Preset] = &[
    preset(
        "Player name",
        "{{#if player}}{{{player}}}{{else}}MPRIS{{/if}}",
        &[],
    ),
    preset("Leave empty", "", &[]),
];

impl Line {
    pub const ALL: [Line; 4] = [Line::First, Line::Second, Line::Third, Line::Icon];

    pub fn key(self) -> &'static str {
        match self {
            Line::First => "details",
            Line::Second => "state",
            Line::Third => "large_text",
            Line::Icon => "small_text",
        }
    }

    pub fn path(self) -> Vec<String> {
        vec!["template".to_string(), self.key().to_string()]
    }

    pub fn label(self) -> &'static str {
        match self {
            Line::First => "First line",
            Line::Second => "Second line",
            Line::Third => "Third line",
            Line::Icon => "Player icon text",
        }
    }

    pub fn presets(self) -> &'static [Preset] {
        match self {
            Line::First => DETAILS,
            Line::Second => STATE,
            Line::Third => LARGE,
            Line::Icon => SMALL,
        }
    }

    fn video_head(self) -> Option<&'static str> {
        match self {
            Line::First => Some("{{#if anitomy}}{{{anitomy.title}}}"),
            Line::Second => Some("{{#if anitomy.episode}}Episode {{{anitomy.episode}}}"),
            _ => None,
        }
    }

    pub fn has_video(self) -> bool {
        self.video_head().is_some()
    }

    /// Whether the line shows the video file's parts, and what it shows otherwise.
    pub fn split_video(self, text: &str) -> (bool, String) {
        let plain = (false, text.to_string());
        let Some(rest) = self
            .video_head()
            .and_then(|head| text.strip_prefix(head))
            .and_then(|rest| rest.strip_suffix("{{/if}}"))
        else {
            return plain;
        };
        let rest = match rest.strip_prefix("{{else}}") {
            Some(rest) => rest,
            None if rest.is_empty() => rest,
            None => return plain,
        };
        match template::parse(rest) {
            Ok(_) => (true, rest.to_string()),
            Err(_) => plain,
        }
    }

    pub fn with_video(self, text: &str, on: bool) -> String {
        let (was, rest) = self.split_video(text);
        match self.video_head() {
            Some(head) if on && !was => {
                let otherwise = if rest.is_empty() {
                    String::new()
                } else {
                    format!("{{{{else}}}}{rest}")
                };
                format!("{head}{otherwise}{{{{/if}}}}")
            }
            Some(_) if !on && was => rest,
            _ => text.to_string(),
        }
    }
}

/// One line as the file holds it, taken apart into the players that have their own.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Split {
    /// Player id and the line for that player.
    pub own: Vec<(String, String)>,
    pub base: String,
    /// It tests the player in a way only the code shows.
    pub by_hand: bool,
}

impl Split {
    pub fn own_line(&self, player: &str) -> Option<&str> {
        self.own
            .iter()
            .find(|(id, _)| id == player)
            .map(|(_, text)| text.as_str())
    }

    /// Changes the line for one player, or for every player when `player` is none.
    pub fn set(&mut self, player: Option<&str>, text: String) {
        match player {
            None => self.base = text,
            Some(player) => match self.own.iter_mut().find(|(id, _)| id == player) {
                Some(slot) => slot.1 = text,
                None => self.own.push((player.to_string(), text)),
            },
        }
    }

    pub fn remove(&mut self, player: &str) {
        self.own.retain(|(id, _)| id != player);
    }

    pub fn join(&self) -> String {
        self.own
            .iter()
            .rev()
            .fold(self.base.clone(), |rest, (id, text)| {
                format!(
                    "{{{{#if (eq player_id {})}}}}{text}{{{{else}}}}{rest}{{{{/if}}}}",
                    quote(id)
                )
            })
    }
}

pub fn quote(text: &str) -> String {
    if text.contains('"') {
        format!("'{text}'")
    } else {
        format!("\"{text}\"")
    }
}

/// Where the next block tag starts and ends, with what kind it is.
fn tags(text: &str, from: usize) -> impl Iterator<Item = (usize, usize, &str)> {
    let mut at = from;
    std::iter::from_fn(move || {
        let start = at + text.get(at..)?.find("{{")?;
        let triple = text[start + 2..].starts_with('{');
        let closing = if triple { "}}}" } else { "}}" };
        let inner = start + 2 + usize::from(triple);
        let end = inner + text[inner..].find(closing)? + closing.len();
        at = end;
        let body = text[inner..end - closing.len()].trim_matches('~').trim();
        Some((start, end, body))
    })
}

struct End {
    otherwise: Option<(usize, usize)>,
    at: usize,
    end: usize,
}

fn end_of_block(text: &str, from: usize) -> Option<End> {
    let mut depth = 1;
    let mut otherwise = None;
    for (start, end, body) in tags(text, from) {
        if body.starts_with('#') {
            depth += 1;
        } else if body.starts_with('/') {
            depth -= 1;
            if depth == 0 {
                return Some(End {
                    otherwise,
                    at: start,
                    end,
                });
            }
        } else if (body == "else" || body.starts_with("else ")) && depth == 1 {
            otherwise.get_or_insert((start, end));
        }
    }
    None
}

fn rule(text: &str) -> Option<(&str, usize)> {
    let rest = text.strip_prefix("{{#if (eq player_id ")?;
    let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let name = &rest[1..1 + rest[1..].find(quote)?];
    rest[2 + name.len()..].strip_prefix(")}}")?;
    Some((name, text.len() - rest.len() + 2 + name.len() + ")}}".len()))
}

/// Whether the text tests which player is playing.
fn tests_player(text: &str) -> bool {
    let Ok(nodes) = template::parse(text) else {
        return false;
    };
    fn player(a: &template::Arg) -> bool {
        matches!(a, template::Arg::Path(p) if p == "player" || p == "player_id")
    }
    fn call(c: &template::Call) -> bool {
        let compares = c.path().is_some_and(|n| {
            matches!(n, "eq" | "ne" | "contains" | "icontains") || n.starts_with("regex_")
        });
        let args = c.args.iter().chain(c.hash.iter().map(|(_, v)| v));
        args.clone().any(|a| compares && player(a)) || args.filter_map(nested).any(call)
    }
    fn nested(a: &template::Arg) -> Option<&template::Call> {
        match a {
            template::Arg::Call(c) => Some(c),
            _ => None,
        }
    }
    fn walk(nodes: &[template::Node]) -> bool {
        nodes.iter().any(|node| match node {
            template::Node::Text(_) => false,
            template::Node::Value { call: c, .. } => call(c),
            template::Node::Block(b) => {
                nested(&b.subject).is_some_and(call) || walk(&b.body) || walk(&b.otherwise)
            }
        })
    }
    walk(&nodes)
}

pub fn unjoin(source: &str) -> Split {
    // A line with a mistake is left whole, so the code shows where it is.
    let sound = template::parse(source)
        .is_ok_and(|nodes| template::unknown_helper(source, &nodes).is_none());
    if !sound {
        return Split {
            base: source.to_string(),
            ..Default::default()
        };
    }
    let mut own: Vec<(String, String)> = Vec::new();
    let mut rest = source.to_string();
    while let Some((id, after)) = rule(&rest) {
        let Some(end) = end_of_block(&rest, after).filter(|e| e.end == rest.len()) else {
            break;
        };
        let body_end = end.otherwise.map_or(end.at, |(at, _)| at);
        let body = rest[after..body_end].to_string();
        let next = match end.otherwise {
            None => String::new(),
            Some((at, to)) => {
                let tag = &rest[at..to];
                match tag.strip_prefix("{{else ") {
                    Some(chain) => format!("{{{{#{chain}{}", &rest[to..]),
                    None => rest[to..end.at].to_string(),
                }
            }
        };
        let id = id.to_string();
        if !own.iter().any(|(have, _)| *have == id) {
            own.push((id, body));
        }
        rest = next;
    }
    if tests_player(&rest) || own.iter().any(|(_, text)| tests_player(text)) {
        return Split {
            own: Vec::new(),
            base: source.to_string(),
            by_hand: true,
        };
    }
    Split {
        own,
        base: rest,
        by_hand: false,
    }
}

pub const VALUES: &[(&str, &[(&str, &str)])] = &[
    (
        "Track",
        &[
            ("title", "Title"),
            ("artist_display", "Artists"),
            ("album", "Album"),
            ("album_artist_display", "Album artists"),
            ("year", "Year"),
            ("genre_display", "Genres"),
            ("track_number", "Track number"),
            ("track_total", "Tracks on the album"),
            ("track_display", "Track, as 8/9"),
            ("disc_number", "Disc number"),
            ("disc_total", "Discs"),
            ("disc_display", "Disc, as 1/2"),
            ("duration_display", "Length"),
            ("duration_secs", "Length in seconds"),
        ],
    ),
    (
        "Video files",
        &[
            ("anitomy.title", "Show or film title"),
            ("anitomy.season", "Season"),
            ("anitomy.episode", "Episode"),
            ("anitomy.episode_title", "Episode title"),
            ("anitomy.year", "Video year"),
            ("anitomy.release_group", "Release group"),
            ("anitomy.video_resolution", "Resolution"),
        ],
    ),
    (
        "Player",
        &[
            ("player", "Player name"),
            ("player_bus_name", "D-Bus name"),
            ("status", "Playing or Paused"),
            ("status_icon", "Status symbol"),
            ("volume", "Volume"),
            ("url", "Address or file"),
            ("use_count", "Play count"),
            ("last_used", "Last played"),
        ],
    ),
    (
        "Sound",
        &[
            ("bitrate_display", "Bitrate"),
            ("sample_rate_display", "Sample rate"),
            ("bit_depth_display", "Bit depth"),
            ("channels_display", "Channels"),
            ("bpm", "Tempo"),
            ("initial_key", "Musical key"),
            ("mood", "Mood"),
        ],
    ),
    (
        "Credits",
        &[
            ("composer", "Composer"),
            ("lyricist", "Lyricist"),
            ("conductor", "Conductor"),
            ("remixer", "Remixer"),
            ("label", "Record label"),
            ("publisher", "Publisher"),
            ("copyright", "Copyright"),
            ("language", "Language"),
            ("comment", "Comment"),
            ("content_created", "Date created"),
            ("encoded_by", "Encoded by"),
            ("encoder_settings", "Encoder settings"),
            ("movement", "Movement"),
            ("movement_number", "Movement number"),
            ("movement_total", "Movements"),
            ("movement_display", "Movement, as 1/3"),
        ],
    ),
    (
        "Lists",
        &[
            ("artists", "Artists"),
            ("album_artists", "Album artists"),
            ("genres", "Genres"),
        ],
    ),
    (
        "Identifiers",
        &[
            ("isrc", "ISRC"),
            ("barcode", "Barcode"),
            ("catalog_number", "Catalogue number"),
            ("musicbrainz_track_id", "MusicBrainz track"),
            ("musicbrainz_album_id", "MusicBrainz album"),
            ("musicbrainz_artist_id", "MusicBrainz artist"),
            ("musicbrainz_album_artist_id", "MusicBrainz album artist"),
            ("musicbrainz_release_group_id", "MusicBrainz release group"),
        ],
    ),
];

pub fn value_label(name: &str) -> Option<&'static str> {
    if name == "anitomy" {
        return Some("Video file details");
    }
    if name == "player_id" {
        return Some("Player");
    }
    VALUES
        .iter()
        .flat_map(|(_, values)| values.iter())
        .find(|(v, _)| *v == name)
        .map(|(_, label)| *label)
}

pub fn is_list(name: &str) -> bool {
    matches!(name, "artists" | "album_artists" | "genres")
}

pub fn is_text(name: &str) -> bool {
    name != "anitomy"
        && !is_list(name)
        && !matches!(
            name,
            "track_number"
                | "track_total"
                | "disc_number"
                | "disc_total"
                | "duration_secs"
                | "volume"
                | "use_count"
                | "movement_number"
                | "movement_total"
        )
}

pub fn always_there(name: &str) -> bool {
    matches!(
        name,
        "player" | "player_bus_name" | "status" | "status_icon"
    )
}

/// Every name the engine fills in.
pub fn known_names() -> &'static BTreeSet<&'static str> {
    static KNOWN: OnceLock<BTreeSet<&str>> = OnceLock::new();
    KNOWN.get_or_init(|| {
        VALUES
            .iter()
            .flat_map(|(_, values)| values.iter().map(|(v, _)| *v))
            .chain(["anitomy", "this", "player_id"])
            .collect()
    })
}

/// The names a suggestion is picked from, the common ones first.
pub fn names_in_order() -> impl Iterator<Item = &'static str> {
    VALUES
        .iter()
        .flat_map(|(_, values)| values.iter().map(|(v, _)| *v))
        .chain(["player_id"])
}

pub fn video_names() -> &'static BTreeSet<&'static str> {
    static VIDEO: OnceLock<BTreeSet<&str>> = OnceLock::new();
    VIDEO.get_or_init(|| {
        known_names()
            .iter()
            .filter_map(|name| name.strip_prefix("anitomy."))
            .collect()
    })
}

/// Name, what it is for, and an example that can be put in a line.
pub const HELP: &[(&str, &str, &str)] = &[
    (
        "if",
        "Only when a value exists",
        "{{#if album}}{{{album}}}{{/if}}",
    ),
    (
        "unless",
        "Only when a value is missing",
        "{{#unless album}}Single{{/unless}}",
    ),
    (
        "else",
        "One text or another",
        "{{#if album}}{{{album}}}{{else}}Single{{/if}}",
    ),
    (
        "each",
        "Repeat for a list",
        "{{#each artists}}{{this}}{{#unless @last}}, {{/unless}}{{/each}}",
    ),
    (
        "with",
        "Work inside a value",
        "{{#with anitomy}}{{{title}}} {{{episode}}}{{/with}}",
    ),
    (
        "eq",
        "A value is this text",
        "{{#if (eq status \"Paused\")}}Paused{{/if}}",
    ),
    (
        "ne",
        "A value is anything else",
        "{{#if (ne album title)}}{{{album}}}{{/if}}",
    ),
    (
        "contains",
        "A value contains this text",
        "{{#if (contains album \"Live\")}}Live{{/if}}",
    ),
    (
        "icontains",
        "The same with any capitals",
        "{{#if (icontains album \"live\")}}Live{{/if}}",
    ),
    (
        "gt lt gte lte",
        "Compare numbers",
        "{{#if (gt disc_total 1)}}Disc {{disc_number}}{{/if}}",
    ),
    (
        "and or not",
        "Combine conditions",
        "{{#if (and album year)}}{{{album}}} {{{year}}}{{/if}}",
    ),
    (
        "len",
        "Count a list",
        "{{#if (gt (len artists) 1)}}{{len artists}} artists{{/if}}",
    ),
    ("lookup", "One item of a list", "{{lookup artists 0}}"),
    (
        "regex_is_match",
        "A value fits a regular expression",
        "{{#if (regex_is_match pattern=\"^The \" on=album)}}The{{/if}}",
    ),
    (
        "regex_captures",
        "Take part of a value",
        "{{#with (regex_captures pattern=\"^(?<short>[^(]+)\" on=title)}}{{short}}{{/with}}",
    ),
];

/// What a value button puts into the code.
pub fn insertion(name: &str) -> String {
    if is_list(name) {
        format!(
            "{{{{#each {name}}}}}{{{{this}}}}{{{{#unless @last}}}}, {{{{/unless}}}}{{{{/each}}}}"
        )
    } else {
        format!("{{{{{{{name}}}}}}}")
    }
}
