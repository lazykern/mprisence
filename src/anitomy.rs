use anitomy_ng::{Element, ElementKind};
use serde::Serialize;

use crate::metadata::{MediaMetadata, MetadataSource};

const VIDEO_EXTENSIONS: &[&str] = &[
    "3gp", "asf", "avi", "divx", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "mts",
    "ogm", "ogv", "rm", "rmvb", "ts", "vob", "webm", "wmv",
];

/// File names are at most 255 bytes on Linux, so anything much longer is not one.
const MAX_NAME_BYTES: usize = 1024;

/// What a video's file name says about it.
#[derive(Debug, Clone, Serialize)]
pub struct Anitomy {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_resolution: Option<String>,
}

impl Anitomy {
    /// Reads the local file name, or the title when there is no local file.
    /// Anything with an artist is music.
    pub fn from_metadata(metadata: &MediaMetadata) -> Option<Self> {
        if metadata
            .artists
            .iter()
            .any(|artist| !artist.trim().is_empty())
        {
            return None;
        }

        let path = metadata
            .url
            .as_deref()
            .and_then(|url| MetadataSource::local_path_from_url(url).ok());
        match path {
            Some(path) => Self::from_name(&path.file_name()?.to_string_lossy()),
            None => Self::from_name(metadata.title.as_deref()?),
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        if name.len() > MAX_NAME_BYTES {
            return None;
        }
        let (stem, extension) = name.trim().rsplit_once('.')?;
        if !VIDEO_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()) {
            return None;
        }

        let elements = anitomy_ng::parse(stem, anitomy_ng::Options::default());
        let first = |kind| {
            elements
                .iter()
                .find(|element| element.kind == kind)
                .map(|element| element.value.clone())
        };

        Some(Self {
            title: first(ElementKind::Title).filter(|title| !title.is_empty())?,
            season: join_numbers(stem, &elements, ElementKind::Season),
            episode: join_numbers(stem, &elements, ElementKind::Episode),
            episode_title: first(ElementKind::EpisodeTitle),
            year: first(ElementKind::Year),
            release_group: first(ElementKind::ReleaseGroup),
            video_resolution: first(ElementKind::VideoResolution),
        })
    }

    pub fn display(&self) -> String {
        let title = &self.title;
        match (&self.season, &self.episode) {
            (Some(season), Some(episode)) => format!("{title} - S{season}E{episode}"),
            (None, Some(episode)) => format!("{title} - Episode {episode}"),
            _ => title.clone(),
        }
    }
}

/// The first number of `kind`, or `first-last` when later ones are written as a
/// range or list after it. Unrelated repeats such as `01 (13)` are dropped.
fn join_numbers(stem: &str, elements: &[Element], kind: ElementKind) -> Option<String> {
    let mut found = elements.iter().filter(|element| element.kind == kind);
    let first = found.next()?;
    let mut last = first;
    for next in found {
        if !is_listed_after(stem, last, next) {
            break;
        }
        last = next;
    }

    Some(if last.value == first.value {
        first.value.clone()
    } else {
        format!("{}-{}", first.value, last.value)
    })
}

/// Positions are counted in characters.
fn is_listed_after(stem: &str, previous: &Element, next: &Element) -> bool {
    let end = previous.position + previous.value.chars().count();
    let Some(length) = next.position.checked_sub(end) else {
        return false;
    };
    let gap: String = stem.chars().skip(end).take(length).collect();
    let after_version = match gap.strip_prefix(['v', 'V']) {
        Some(rest) => rest.trim_start_matches(|c: char| c.is_ascii_digit()),
        None => &gap,
    };
    let connector = after_version
        .trim_end_matches(['E', 'e', 'P', 'p', 'S', 's'])
        .trim_matches([' ', '_', '.']);
    matches!(connector, "-" | "~" | "&" | "+")
}
