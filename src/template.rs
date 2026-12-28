use log::{debug, error, info, trace};
use std::sync::Arc;

use handlebars::{handlebars_helper, no_escape, Handlebars};
use handlebars_misc_helpers::regex_helpers;
use mpris::PlaybackStatus;
use serde::Serialize;

use crate::player::Player;
use crate::{
    anitomy::Anitomy, config::ConfigManager, error::TemplateError, metadata::MediaMetadata,
    player::canonical_player_bus_name, utils::format_playback_status_icon,
};

/// A struct containing all variables available for template rendering,
/// including player state and media metadata.
#[derive(Debug, Clone, Serialize)]
pub struct RenderContext {
    pub player: String,
    pub player_bus_name: String,
    pub status: Option<String>,
    pub status_icon: Option<String>,
    pub volume: Option<f64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub anitomy: Option<Anitomy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anitomy_display: Option<String>,

    #[serde(flatten)]
    pub metadata: MediaMetadata,
}

impl RenderContext {
    pub fn new(
        player: &Player,
        playback_status: PlaybackStatus,
        metadata: MediaMetadata,
        name_override: Option<&str>,
    ) -> Self {
        Self::from_parts(
            name_override
                .unwrap_or_else(|| player.identity())
                .to_string(),
            canonical_player_bus_name(player.bus_name()),
            playback_status,
            player.get_volume().ok(),
            metadata,
        )
    }

    fn from_parts(
        player: String,
        player_bus_name: String,
        playback_status: PlaybackStatus,
        volume: Option<f64>,
        metadata: MediaMetadata,
    ) -> Self {
        let anitomy = Anitomy::from_metadata(&metadata);
        let anitomy_display = anitomy
            .as_ref()
            .map(Anitomy::display)
            .or_else(|| metadata.title.clone());

        Self {
            player,
            player_bus_name,
            status: Some(format!("{:?}", playback_status)),
            status_icon: Some(format_playback_status_icon(playback_status).to_string()),
            volume,
            anitomy,
            anitomy_display,
            metadata,
        }
    }
}

pub struct TemplateManager {
    handlebars: Handlebars<'static>,
}

#[derive(Debug, Clone)]
pub struct ActivityTexts {
    pub details: String,
    pub state: String,
    pub large_text: String,
    pub small_text: String,
}

handlebars_helper!(eq: |x: str, y: str| x == y);
handlebars_helper!(contains: |haystack: str, needle: str| haystack.contains(needle));
handlebars_helper!(icontains: |haystack: str, needle: str| haystack.to_lowercase().contains(&needle.to_lowercase()));

fn register_template_helpers(handlebars: &mut Handlebars<'static>) {
    handlebars.register_helper("eq", Box::new(eq));
    handlebars.register_helper("contains", Box::new(contains));
    handlebars.register_helper("icontains", Box::new(icontains));
    regex_helpers::register(handlebars);
}

impl TemplateManager {
    pub fn new(config: &Arc<ConfigManager>) -> Result<Self, TemplateError> {
        info!("Initializing template manager");
        let mut handlebars = Handlebars::new();
        handlebars.register_escape_fn(no_escape);
        let template_config = config.template_config();

        trace!("Registering custom template helpers");
        register_template_helpers(&mut handlebars);

        handlebars
            .register_template_string("details", &template_config.details)
            .map_err(|e| {
                error!("Failed to register 'details' template: {}", e);
                e
            })?;
        handlebars
            .register_template_string("state", &template_config.state)
            .map_err(|e| {
                error!("Failed to register 'state' template: {}", e);
                e
            })?;
        handlebars
            .register_template_string("large_text", &template_config.large_text)
            .map_err(|e| {
                error!("Failed to register 'large_text' template: {}", e);
                e
            })?;
        handlebars
            .register_template_string("small_text", &template_config.small_text)
            .map_err(|e| {
                error!("Failed to register 'small_text' template: {}", e);
                e
            })?;

        debug!("Template manager initialization completed successfully");
        Ok(Self { handlebars })
    }

    /// Create a TemplateManager from raw template strings (tests, config UI preview).
    #[cfg(test)]
    pub fn new_raw(
        details: &str,
        state: &str,
        large_text: &str,
        small_text: &str,
    ) -> Result<Self, TemplateError> {
        let mut handlebars = Handlebars::new();
        handlebars.register_escape_fn(no_escape);

        register_template_helpers(&mut handlebars);

        handlebars.register_template_string("details", details)?;
        handlebars.register_template_string("state", state)?;
        handlebars.register_template_string("large_text", large_text)?;
        handlebars.register_template_string("small_text", small_text)?;

        Ok(Self { handlebars })
    }

    pub fn render(
        &self,
        template_name: &str,
        context: &RenderContext,
    ) -> Result<String, TemplateError> {
        trace!("Rendering template: {}", template_name);
        self.handlebars.render(template_name, context).map_err(|e| {
            error!("Failed to render template '{}': {}", template_name, e);
            e.into()
        })
    }

    pub fn render_activity_texts(
        &self,
        player: &Player,
        playback_status: PlaybackStatus,
        metadata: MediaMetadata,
        name_override: Option<&str>,
    ) -> Result<ActivityTexts, TemplateError> {
        trace!("Creating activity texts for player: {}", player.identity());

        debug!("Creating render context with player and metadata information");
        let render_context = RenderContext::new(player, playback_status, metadata, name_override);

        trace!("Rendering all activity text templates");
        let details = self.render("details", &render_context)?;
        let state_text = self.render("state", &render_context)?;
        let large_text = self.render("large_text", &render_context)?;
        let small_text = self.render("small_text", &render_context)?;

        trace!("Activity text rendering completed successfully");
        Ok(ActivityTexts {
            details,
            state: state_text,
            large_text,
            small_text,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use mpris::{Metadata, MetadataValue, PlaybackStatus};

    use super::{RenderContext, TemplateManager};
    use crate::{
        error::TemplateError,
        metadata::{MediaMetadata, MetadataSource},
    };

    fn test_context() -> RenderContext {
        RenderContext {
            player: "Spotify Desktop".into(),
            player_bus_name: "spotify".into(),
            status: Some("Playing".into()),
            status_icon: Some(">".into()),
            volume: Some(0.5),
            anitomy: None,
            anitomy_display: None,
            metadata: MediaMetadata {
                title: Some("Song Title".into()),
                artist_display: Some("Artist Name".into()),
                ..MediaMetadata::default()
            },
        }
    }

    #[test]
    fn renders_contains_helper() {
        let manager = TemplateManager::new_raw(
            "{{#if (contains player \"Spotify\")}}match{{else}}no{{/if}}",
            "",
            "",
            "",
        )
        .expect("template manager should initialize");

        let rendered = manager
            .render("details", &test_context())
            .expect("contains helper should render");

        assert_eq!(rendered, "match");
    }

    #[test]
    fn renders_icontains_helper() {
        let manager = TemplateManager::new_raw(
            "{{#if (icontains player \"spotify\")}}match{{else}}no{{/if}}",
            "",
            "",
            "",
        )
        .expect("template manager should initialize");

        let rendered = manager
            .render("details", &test_context())
            .expect("icontains helper should render");

        assert_eq!(rendered, "match");
    }

    #[test]
    fn renders_regex_is_match_helper() {
        let manager = TemplateManager::new_raw(
            "{{#if (regex_is_match pattern=\"^Spot.*\" on=player)}}match{{else}}no{{/if}}",
            "",
            "",
            "",
        )
        .expect("template manager should initialize");

        let rendered = manager
            .render("details", &test_context())
            .expect("regex helper should render");

        assert_eq!(rendered, "match");
    }

    #[test]
    fn renders_regex_captures_helper() {
        let manager = TemplateManager::new_raw(
            "{{#with (regex_captures pattern=\"^(?<name>.+) Desktop$\" on=player)}}{{name}}{{/with}}",
            "",
            "",
            "",
        )
        .expect("template manager should initialize");

        let rendered = manager
            .render("details", &test_context())
            .expect("regex captures helper should render");

        assert_eq!(rendered, "Spotify");
    }

    const DISPLAY: &str = "{{anitomy_display}}";
    const FIELDS: &str = "{{#with anitomy}}{{title}}|{{season}}|{{episode}}|{{episode_title}}|\
        {{year}}|{{release_group}}|{{video_resolution}}{{else}}no video{{/with}}";

    fn mpris_context(entries: &[(&str, &str)]) -> RenderContext {
        let data: HashMap<String, MetadataValue> = entries
            .iter()
            .map(|&(key, value)| {
                let value = if key == "xesam:artist" {
                    MetadataValue::Array(vec![MetadataValue::String(value.into())])
                } else {
                    MetadataValue::String(value.into())
                };
                (key.to_string(), value)
            })
            .collect();
        let metadata = MetadataSource::from_mpris_with_override(Metadata::from(data), None)
            .to_media_metadata();
        RenderContext::from_parts(
            "mpv".into(),
            "mpv".into(),
            PlaybackStatus::Playing,
            None,
            metadata,
        )
    }

    #[track_caller]
    fn render(template: &str, context: &RenderContext) -> String {
        TemplateManager::new_raw(template, "", "", "")
            .expect("template manager should initialize")
            .render("details", context)
            .expect("template should render")
    }

    fn title_context(title: &str) -> RenderContext {
        mpris_context(&[("xesam:title", title)])
    }

    #[track_caller]
    fn assert_video(name: &str, display: &str, fields: &str) {
        let context = title_context(name);
        assert_eq!(render(DISPLAY, &context), display, "{name}");
        assert_eq!(render(FIELDS, &context), fields, "{name}");
    }

    #[track_caller]
    fn assert_unchanged(entries: &[(&str, &str)]) {
        let context = mpris_context(entries);
        let title = context.metadata.title.clone().unwrap_or_default();
        assert_eq!(render(DISPLAY, &context), title, "{entries:?}");
        assert_eq!(render(FIELDS, &context), "no video", "{entries:?}");
    }

    #[test]
    fn anitomy_display_reads_release_file_names() {
        let toradora =
            "[TaigaSubs]_Toradora!_(2008)_-_01v2_-_Tiger_and_Dragon_[1280x720_H.264_FLAC][1234ABCD]";
        let cases = [
            (
                toradora,
                "Toradora! - Episode 01",
                "Toradora!||01|Tiger and Dragon|2008|TaigaSubs|1280x720",
            ),
            (
                "Show Name S02E05 1080p",
                "Show Name - S02E05",
                "Show Name|02|05||||1080p",
            ),
            (
                "Kimi no Na wa (2016) [1080p]",
                "Kimi no Na wa",
                "Kimi no Na wa||||2016||1080p",
            ),
            (
                "[Group] Show Name - 01-02 [720p]",
                "Show Name - Episode 01-02",
                "Show Name||01-02|||Group|720p",
            ),
            (
                "[サブ] 進撃の巨人 - 05 [720p]",
                "進撃の巨人 - Episode 05",
                "進撃の巨人||05|||サブ|720p",
            ),
            (
                "進撃の巨人 第05話",
                "進撃の巨人 - Episode 05",
                "進撃の巨人||05||||",
            ),
        ];
        for (stem, display, fields) in cases {
            assert_video(&format!("{stem}.mkv"), display, fields);
            assert_unchanged(&[("xesam:title", stem)]);
        }
        assert_video("Show - 05.ogv", "Show - Episode 05", "Show||05||||");
        assert_video("Show - 05.MKV", "Show - Episode 05", "Show||05||||");
    }

    #[test]
    fn anitomy_display_joins_several_episodes() {
        let cases = [
            ("Show - 01-03.mkv", "Show - Episode 01-03"),
            ("Show - 01~12.mkv", "Show - Episode 01-12"),
            ("Show - 01 & 03.mkv", "Show - Episode 01-03"),
            ("Show - 01+02.mkv", "Show - Episode 01-02"),
            ("Show - 01v2-04.mkv", "Show - Episode 01-04"),
            ("Show S01E01-E03.mkv", "Show - S01E01-03"),
            ("Show - 01 (13).mkv", "Show - Episode 01"),
        ];
        for (name, display) in cases {
            assert_eq!(render(DISPLAY, &title_context(name)), display, "{name}");
        }
    }

    #[test]
    fn anitomy_display_prefers_the_local_file_name() {
        let vlc = mpris_context(&[("xesam:url", "file:///videos/Show%20Name%20-%2005.mkv")]);
        assert_eq!(render(DISPLAY, &vlc), "Show Name - Episode 05");

        let japanese = mpris_context(&[(
            "xesam:url",
            "file:///videos/%E9%80%B2%E6%92%83%E3%81%AE%E5%B7%A8%E4%BA%BA%20-%2005.mkv",
        )]);
        assert_eq!(render(DISPLAY, &japanese), "進撃の巨人 - Episode 05");

        let tagged = mpris_context(&[
            ("xesam:title", "Tiger and Dragon"),
            ("xesam:url", "file:///videos/Toradora!%20-%2001.mkv"),
        ]);
        assert_eq!(render(DISPLAY, &tagged), "Toradora! - Episode 01");
        assert_eq!(render("{{title}}", &tagged), "Tiger and Dragon");

        let stream = mpris_context(&[
            ("xesam:title", "Show - 05.mkv"),
            ("xesam:url", "http://example.test/stream?id=1"),
        ]);
        assert_eq!(render(DISPLAY, &stream), "Show - Episode 05");
    }

    #[test]
    fn anitomy_display_keeps_the_title_for_everything_else() {
        for title in [
            "Bohemian Rhapsody",
            "Song 2",
            "Blink - 182",
            "Blue Monday 88",
            "01 - Song.flac",
            "01 - Song.mkv",
            "S01E01 - Pilot.mkv",
            ".mkv",
            "",
        ] {
            assert_unchanged(&[("xesam:title", title)]);
        }
        assert_unchanged(&[
            ("xesam:title", "Blink - 182"),
            ("xesam:url", "file:///music/01%20-%20Song.flac"),
        ]);
        assert_unchanged(&[
            ("xesam:title", "Blue Monday 88"),
            ("xesam:url", "https://example.test/Show%20-%2005.mkv"),
        ]);
        assert_unchanged(&[
            ("xesam:title", "Song - 05.mp4"),
            ("xesam:artist", "Band"),
            ("xesam:url", "file:///videos/Song%20-%2005.mp4"),
        ]);
        assert_unchanged(&[]);
        assert_eq!(
            render(
                "{{#if anitomy_display}}set{{else}}absent{{/if}}",
                &mpris_context(&[])
            ),
            "absent"
        );
    }

    #[test]
    fn anitomy_display_survives_odd_input() {
        let units = [
            "a", "a ", "- ", "01 - ", "S01E01 ", "[", "]", "(1)", ". ", "漢", "第1話", "😀 ",
            "e\u{301}", "\u{202e}", "\0", "_", "~&+", "%", "%FF", "/",
        ];
        let mut names: Vec<String> = units
            .iter()
            .flat_map(|unit| [1, 3, 40, 200, 2_000, 200_000].map(|count| unit.repeat(count)))
            .collect();

        let alphabet: Vec<char> = "ab SEPv0123456789 []()._-~&+#'!%/第話期漢字é😀.mkv\0\n"
            .chars()
            .collect();
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        for _ in 0..3_000 {
            let mut next = || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as usize
            };
            let length = next() % 200;
            names.push(
                (0..length)
                    .map(|_| alphabet[next() % alphabet.len()])
                    .collect(),
            );
        }

        let manager = TemplateManager::new_raw(FIELDS, DISPLAY, "", "")
            .expect("template manager should initialize");
        let started = std::time::Instant::now();
        for name in &names {
            let url = format!("file:///videos/{name}.mkv");
            for context in [
                title_context(&format!("{name}.mkv")),
                mpris_context(&[("xesam:url", &url)]),
            ] {
                for template in ["details", "state"] {
                    manager
                        .render(template, &context)
                        .expect("odd input should render");
                }
            }
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
    }

    #[test]
    fn documented_anitomy_examples_render() {
        let examples: Vec<toml::Table> = include_str!("../config/config.example.toml")
            .lines()
            .filter_map(|line| line.strip_prefix("# "))
            .filter(|line| line.starts_with("details = ") || line.starts_with("state = "))
            .filter(|line| line.contains("anitomy"))
            .map(|line| line.parse().expect("example should be valid TOML"))
            .collect();
        let episode = title_context("[Group] Show Name - 05 [720p].mkv");
        let film = title_context("Kimi no Na wa (2016).mkv");
        let song = mpris_context(&[("xesam:title", "Song 2"), ("xesam:artist", "Blur")]);
        let cases = [
            (
                0,
                "details",
                ["Show Name - Episode 05", "Kimi no Na wa", "Song 2"],
            ),
            (1, "details", ["Show Name", "Kimi no Na wa", "Song 2"]),
            (2, "state", ["Episode 05", "", "Blur"]),
        ];

        assert_eq!(examples.len(), cases.len());
        for (index, key, expected) in cases {
            let template = examples[index][key].as_str().expect("template string");
            for (context, expected) in [&episode, &film, &song].into_iter().zip(expected) {
                assert_eq!(render(template, context), expected, "{template}");
            }
        }
    }

    #[test]
    fn invalid_regex_returns_template_error() {
        let manager =
            TemplateManager::new_raw("{{regex_is_match pattern=\"(\" on=player}}", "", "", "")
                .expect("template manager should initialize");

        let err = manager
            .render("details", &test_context())
            .expect_err("invalid regex should fail");

        match err {
            TemplateError::HandlebarsRender(render_err) => {
                assert!(render_err.to_string().contains("regex parse error"));
            }
            other => panic!("unexpected template error: {other:?}"),
        }
    }
}
