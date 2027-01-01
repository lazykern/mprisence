use log::{debug, error, info, trace, warn};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use handlebars::{
    no_escape, Context, Handlebars, Helper, HelperDef, RenderContext as HbRenderContext,
    RenderError, RenderErrorReason, ScopedJson,
};
use mpris::PlaybackStatus;
use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::player::Player;
use crate::{
    anitomy::Anitomy, config::ConfigManager, error::TemplateError, metadata::MediaMetadata,
    player::canonical_player_bus_name, utils::format_playback_status_icon,
};

/// A struct containing all variables available for template rendering,
/// including player state and media metadata.
#[derive(Debug, Clone, Serialize)]
pub struct RenderContext {
    pub player_id: String,
    pub player: String,
    pub player_bus_name: String,
    pub status: Option<String>,
    pub status_icon: Option<String>,
    pub volume: Option<f64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub anitomy: Option<Anitomy>,

    #[serde(flatten)]
    pub metadata: MediaMetadata,
}

impl RenderContext {
    pub fn new(
        player_id: String,
        player: &Player,
        playback_status: PlaybackStatus,
        metadata: MediaMetadata,
        name_override: Option<&str>,
    ) -> Self {
        Self::from_parts(
            player_id,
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
        player_id: String,
        player: String,
        player_bus_name: String,
        playback_status: PlaybackStatus,
        volume: Option<f64>,
        metadata: MediaMetadata,
    ) -> Self {
        Self {
            player_id,
            player,
            player_bus_name,
            status: Some(format!("{:?}", playback_status)),
            status_icon: Some(format_playback_status_icon(playback_status).to_string()),
            volume,
            anitomy: Anitomy::from_metadata(&metadata),
            metadata,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewLine {
    pub text: Option<String>,
    pub error: Option<String>,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

pub fn sample_context() -> RenderContext {
    sample_context_for_player(None)
}

pub fn sample_context_for_player(player_id: Option<&str>) -> RenderContext {
    let pid = player_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("player:example_player");
    let bus = pid
        .split_once(':')
        .map(|(_, rest)| rest)
        .unwrap_or("example_player");
    RenderContext::from_parts(
        pid.to_string(),
        "Example Player".to_string(),
        bus.to_string(),
        PlaybackStatus::Playing,
        Some(0.75),
        MediaMetadata {
            title: Some("Sample Track".to_string()),
            artists: vec!["Sample Artist".to_string()],
            artist_display: Some("Sample Artist".to_string()),
            album: Some("Sample Album".to_string()),
            ..MediaMetadata::default()
        },
    )
}

pub fn validate_template(source: &str) -> Result<(), String> {
    let mut hb = Handlebars::new();
    hb.register_escape_fn(no_escape);
    register_template_helpers(&mut hb);
    hb.register_template_string("preview", source).map_err(|e| {
        let pos = match e.pos() {
            Some((l, c)) => format!("line {l}, column {c}"),
            None => "syntax error".to_string(),
        };
        let reason = e.reason().to_string();
        let first = reason.lines().next().unwrap_or("invalid syntax").trim();
        format!("{pos}: {first}")
    })
}

pub fn render_preview_lines(lines: &[String], context: &RenderContext) -> Vec<PreviewLine> {
    let mut hb = Handlebars::new();
    hb.register_escape_fn(no_escape);
    register_template_helpers(&mut hb);
    lines
        .iter()
        .enumerate()
        .map(|(idx, tpl)| {
            let name = format!("preview_{idx}");
            if let Err(err) = hb.register_template_string(&name, tpl) {
                let (line, column) = match err.pos() {
                    Some((l, c)) => (Some(l), Some(c)),
                    None => (None, None),
                };
                return PreviewLine {
                    text: None,
                    error: Some(err.to_string()),
                    line,
                    column,
                };
            }
            match hb.render(&name, context) {
                Ok(text) => PreviewLine {
                    text: Some(text),
                    error: None,
                    line: None,
                    column: None,
                },
                Err(err) => PreviewLine {
                    text: None,
                    line: err.line_no,
                    column: err.column_no,
                    error: Some(err.to_string()),
                },
            }
        })
        .collect()
}

pub struct TemplateManager {
    handlebars: Handlebars<'static>,
    warned_lines: [AtomicBool; 4],
}

#[derive(Debug, Clone)]
pub struct ActivityTexts {
    pub details: String,
    pub state: String,
    pub large_text: String,
    pub small_text: String,
}

fn value_to_text<'a>(
    value: Option<&'a Value>,
    helper: &'static str,
    param: &'static str,
) -> Result<Cow<'a, str>, RenderError> {
    match value {
        None | Some(Value::Null) => Ok(Cow::Borrowed("")),
        Some(Value::String(s)) => Ok(Cow::Borrowed(s.as_str())),
        Some(Value::Number(n)) => Ok(Cow::Owned(n.to_string())),
        Some(Value::Bool(b)) => Ok(Cow::Borrowed(if *b { "true" } else { "false" })),
        Some(other) => Err(RenderErrorReason::ParamTypeMismatchForName(
            helper,
            param.to_string(),
            format!("expected string, number, boolean, or null, found {other}"),
        )
        .into()),
    }
}

fn param_text<'rc>(
    h: &'rc Helper<'rc>,
    index: usize,
    helper: &'static str,
    param: &'static str,
) -> Result<Cow<'rc, str>, RenderError> {
    value_to_text(h.param(index).map(|v| v.value()), helper, param)
}

fn hash_text<'rc>(
    h: &'rc Helper<'rc>,
    name: &'static str,
    helper: &'static str,
) -> Result<Cow<'rc, str>, RenderError> {
    value_to_text(h.hash_get(name).map(|v| v.value()), helper, name)
}

struct EqHelper;

impl HelperDef for EqHelper {
    fn call_inner<'reg: 'rc, 'rc>(
        &self,
        h: &Helper<'rc>,
        _: &'reg Handlebars,
        _: &'rc Context,
        _: &mut HbRenderContext<'reg, 'rc>,
    ) -> Result<ScopedJson<'reg>, RenderError> {
        let x = param_text(h, 0, "eq", "x")?;
        let y = param_text(h, 1, "eq", "y")?;
        Ok(ScopedJson::Derived(Value::Bool(x == y)))
    }
}

struct ContainsHelper;

impl HelperDef for ContainsHelper {
    fn call_inner<'reg: 'rc, 'rc>(
        &self,
        h: &Helper<'rc>,
        _: &'reg Handlebars,
        _: &'rc Context,
        _: &mut HbRenderContext<'reg, 'rc>,
    ) -> Result<ScopedJson<'reg>, RenderError> {
        let haystack = param_text(h, 0, "contains", "haystack")?;
        let needle = param_text(h, 1, "contains", "needle")?;
        Ok(ScopedJson::Derived(Value::Bool(
            haystack.contains(&*needle),
        )))
    }
}

struct IContainsHelper;

impl HelperDef for IContainsHelper {
    fn call_inner<'reg: 'rc, 'rc>(
        &self,
        h: &Helper<'rc>,
        _: &'reg Handlebars,
        _: &'rc Context,
        _: &mut HbRenderContext<'reg, 'rc>,
    ) -> Result<ScopedJson<'reg>, RenderError> {
        let haystack = param_text(h, 0, "icontains", "haystack")?;
        let needle = param_text(h, 1, "icontains", "needle")?;
        Ok(ScopedJson::Derived(Value::Bool(
            haystack.to_lowercase().contains(&needle.to_lowercase()),
        )))
    }
}

struct RegexIsMatchHelper;

impl HelperDef for RegexIsMatchHelper {
    fn call_inner<'reg: 'rc, 'rc>(
        &self,
        h: &Helper<'rc>,
        _: &'reg Handlebars,
        _: &'rc Context,
        _: &mut HbRenderContext<'reg, 'rc>,
    ) -> Result<ScopedJson<'reg>, RenderError> {
        let on = hash_text(h, "on", "regex_is_match")?;
        let pattern = hash_text(h, "pattern", "regex_is_match")?;
        let re = Regex::new(&pattern).map_err(|err| RenderErrorReason::Other(err.to_string()))?;
        Ok(ScopedJson::Derived(Value::Bool(re.is_match(&on))))
    }
}

struct RegexCapturesHelper;

impl HelperDef for RegexCapturesHelper {
    fn call_inner<'reg: 'rc, 'rc>(
        &self,
        h: &Helper<'rc>,
        _: &'reg Handlebars,
        _: &'rc Context,
        _: &mut HbRenderContext<'reg, 'rc>,
    ) -> Result<ScopedJson<'reg>, RenderError> {
        let on = hash_text(h, "on", "regex_captures")?;
        let pattern = hash_text(h, "pattern", "regex_captures")?;
        let re = Regex::new(&pattern).map_err(|err| RenderErrorReason::Other(err.to_string()))?;
        if let Some(caps) = re.captures(&on) {
            let collected = re
                .capture_names()
                .filter_map(|v| {
                    v.and_then(|name| {
                        caps.name(name)
                            .map(|m| (name.to_string(), Value::String(m.as_str().to_string())))
                    })
                })
                .chain(caps.iter().enumerate().filter_map(|(i, mm)| {
                    mm.map(|m| (format!("_{i}"), Value::String(m.as_str().to_string())))
                }))
                .collect::<Map<_, _>>();
            Ok(ScopedJson::Derived(Value::Object(collected)))
        } else {
            Ok(ScopedJson::Derived(Value::Null))
        }
    }
}

fn register_template_helpers(handlebars: &mut Handlebars<'static>) {
    handlebars.register_helper("eq", Box::new(EqHelper));
    handlebars.register_helper("contains", Box::new(ContainsHelper));
    handlebars.register_helper("icontains", Box::new(IContainsHelper));
    handlebars.register_helper("regex_is_match", Box::new(RegexIsMatchHelper));
    handlebars.register_helper("regex_captures", Box::new(RegexCapturesHelper));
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
                error!("Failed to register 'details' template");
                debug!("Failed to register 'details' template: {e}");
                e
            })?;
        handlebars
            .register_template_string("state", &template_config.state)
            .map_err(|e| {
                error!("Failed to register 'state' template");
                debug!("Failed to register 'state' template: {e}");
                e
            })?;
        handlebars
            .register_template_string("large_text", &template_config.large_text)
            .map_err(|e| {
                error!("Failed to register 'large_text' template");
                debug!("Failed to register 'large_text' template: {e}");
                e
            })?;
        handlebars
            .register_template_string("small_text", &template_config.small_text)
            .map_err(|e| {
                error!("Failed to register 'small_text' template");
                debug!("Failed to register 'small_text' template: {e}");
                e
            })?;

        debug!("Template manager initialization completed successfully");
        Ok(Self {
            handlebars,
            warned_lines: std::array::from_fn(|_| AtomicBool::new(false)),
        })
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

        Ok(Self {
            handlebars,
            warned_lines: std::array::from_fn(|_| AtomicBool::new(false)),
        })
    }

    pub fn render(
        &self,
        template_name: &str,
        context: &RenderContext,
    ) -> Result<String, TemplateError> {
        trace!("Rendering template: {}", template_name);
        self.handlebars.render(template_name, context).map_err(|e| {
            error!("Failed to render template '{template_name}'");
            debug!("Failed to render template '{template_name}': {e}");
            e.into()
        })
    }

    fn render_line(&self, index: usize, template_name: &str, context: &RenderContext) -> String {
        trace!("Rendering template: {}", template_name);
        match self.handlebars.render(template_name, context) {
            Ok(rendered) => rendered,
            Err(err) => {
                if !self.warned_lines[index].swap(true, Ordering::Relaxed) {
                    warn!("Failed to render template '{template_name}'");
                    debug!("Failed to render template '{template_name}': {err}");
                }
                String::new()
            }
        }
    }

    pub(crate) fn render_context_texts(&self, render_context: &RenderContext) -> ActivityTexts {
        trace!("Rendering all activity text templates");
        let details = self.render_line(0, "details", render_context);
        let state = self.render_line(1, "state", render_context);
        let large_text = self.render_line(2, "large_text", render_context);
        let small_text = self.render_line(3, "small_text", render_context);

        trace!("Activity text rendering completed successfully");
        ActivityTexts {
            details,
            state,
            large_text,
            small_text,
        }
    }

    pub fn render_activity_texts(
        &self,
        player_id: &str,
        player: &Player,
        playback_status: PlaybackStatus,
        metadata: MediaMetadata,
        name_override: Option<&str>,
    ) -> Result<ActivityTexts, TemplateError> {
        trace!("Creating activity texts for player: {}", player.identity());

        debug!("Creating render context with player and metadata information");
        let render_context = RenderContext::new(
            player_id.to_string(),
            player,
            playback_status,
            metadata,
            name_override,
        );

        Ok(self.render_context_texts(&render_context))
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
            player_id: "player:spotify".into(),
            player: "Spotify Desktop".into(),
            player_bus_name: "spotify".into(),
            status: Some("Playing".into()),
            status_icon: Some(">".into()),
            volume: Some(0.5),
            anitomy: None,
            metadata: MediaMetadata {
                title: Some("Song Title".into()),
                artist_display: Some("Artist Name".into()),
                ..MediaMetadata::default()
            },
        }
    }

    #[test]
    fn player_id_distinguishes_youtube_music_app_and_website() {
        let tpl = "{{#if (eq player_id \"player:youtube_music\")}}app{{else if (eq player_id \"web:youtube_music\")}}web{{else}}other{{/if}}";
        let app_ctx = super::sample_context_for_player(Some("player:youtube_music"));
        let web_ctx = super::sample_context_for_player(Some("web:youtube_music"));
        assert_eq!(render(tpl, &app_ctx), "app");
        assert_eq!(render(tpl, &web_ctx), "web");
    }

    #[test]
    fn preview_reports_line_and_column_and_isolates_errors() {
        let ctx = super::sample_context();
        let lines = vec![
            "{{{title}}}".to_string(),
            "ok\n{{#if title}}unclosed".to_string(),
            "{{regex_is_match pattern=\"(\" on=title}}".to_string(),
            "{{{album}}}".to_string(),
        ];
        let out = super::render_preview_lines(&lines, &ctx);
        assert_eq!(out[0].text.as_deref(), Some("Sample Track"));
        assert!(out[0].error.is_none() && out[0].line.is_none() && out[0].column.is_none());
        assert!(out[1].text.is_none() && out[1].error.is_some());
        assert!(out[1].line.is_some() && out[1].column.is_some());
        assert!(out[2].text.is_none() && out[2].error.is_some());
        assert_eq!(out[3].text.as_deref(), Some("Sample Album"));
        assert!(out[3].error.is_none());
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
            "player:mpv".into(),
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

    const TITLE_EPISODE: &str = "{{anitomy.title}}|{{anitomy.episode}}";

    #[track_caller]
    fn assert_fields(name: &str, fields: &str) {
        assert_eq!(render(FIELDS, &title_context(name)), fields, "{name}");
    }

    #[track_caller]
    fn assert_no_video(entries: &[(&str, &str)]) {
        let context = mpris_context(entries);
        assert_eq!(render(FIELDS, &context), "no video", "{entries:?}");
    }

    #[test]
    fn anitomy_reads_release_file_names() {
        let toradora =
            "[TaigaSubs]_Toradora!_(2008)_-_01v2_-_Tiger_and_Dragon_[1280x720_H.264_FLAC][1234ABCD]";
        let cases = [
            (
                toradora,
                "Toradora!||01|Tiger and Dragon|2008|TaigaSubs|1280x720",
            ),
            ("Show Name S02E05 1080p", "Show Name|02|05||||1080p"),
            (
                "Kimi no Na wa (2016) [1080p]",
                "Kimi no Na wa||||2016||1080p",
            ),
            (
                "[Group] Show Name - 01-02 [720p]",
                "Show Name||01-02|||Group|720p",
            ),
            (
                "[サブ] 進撃の巨人 - 05 [720p]",
                "進撃の巨人||05|||サブ|720p",
            ),
            ("進撃の巨人 第05話", "進撃の巨人||05||||"),
        ];
        for (stem, fields) in cases {
            assert_fields(&format!("{stem}.mkv"), fields);
            assert_no_video(&[("xesam:title", stem)]);
        }
        assert_fields("Show - 05.ogv", "Show||05||||");
        assert_fields("Show - 05.MKV", "Show||05||||");
    }

    #[test]
    fn anitomy_joins_several_episodes() {
        let cases = [
            ("Show - 01-03.mkv", "01-03"),
            ("Show - 01~12.mkv", "01-12"),
            ("Show - 01 & 03.mkv", "01-03"),
            ("Show - 01+02.mkv", "01-02"),
            ("Show - 01v2-04.mkv", "01-04"),
            ("Show S01E01-E03.mkv", "01-03"),
            ("Show - 01 (13).mkv", "01"),
        ];
        for (name, episode) in cases {
            let rendered = render("{{anitomy.episode}}", &title_context(name));
            assert_eq!(rendered, episode, "{name}");
        }
    }

    #[test]
    fn anitomy_prefers_the_local_file_name() {
        let vlc = mpris_context(&[("xesam:url", "file:///videos/Show%20Name%20-%2005.mkv")]);
        assert_eq!(render(TITLE_EPISODE, &vlc), "Show Name|05");

        let japanese = mpris_context(&[(
            "xesam:url",
            "file:///videos/%E9%80%B2%E6%92%83%E3%81%AE%E5%B7%A8%E4%BA%BA%20-%2005.mkv",
        )]);
        assert_eq!(render(TITLE_EPISODE, &japanese), "進撃の巨人|05");

        let tagged = mpris_context(&[
            ("xesam:title", "Tiger and Dragon"),
            ("xesam:url", "file:///videos/Toradora!%20-%2001.mkv"),
        ]);
        assert_eq!(render(TITLE_EPISODE, &tagged), "Toradora!|01");
        assert_eq!(render("{{title}}", &tagged), "Tiger and Dragon");

        let stream = mpris_context(&[
            ("xesam:title", "Show - 05.mkv"),
            ("xesam:url", "http://example.test/stream?id=1"),
        ]);
        assert_eq!(render(TITLE_EPISODE, &stream), "Show|05");
    }

    #[test]
    fn anitomy_is_absent_for_everything_else() {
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
            assert_no_video(&[("xesam:title", title)]);
        }
        assert_no_video(&[
            ("xesam:title", "Blink - 182"),
            ("xesam:url", "file:///music/01%20-%20Song.flac"),
        ]);
        assert_no_video(&[
            ("xesam:title", "Blue Monday 88"),
            ("xesam:url", "https://example.test/Show%20-%2005.mkv"),
        ]);
        assert_no_video(&[
            ("xesam:title", "Song - 05.mp4"),
            ("xesam:artist", "Band"),
            ("xesam:url", "file:///videos/Song%20-%2005.mp4"),
        ]);
        assert_no_video(&[]);
    }

    #[test]
    fn anitomy_survives_odd_input() {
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

        let manager = TemplateManager::new_raw(FIELDS, "", "", "")
            .expect("template manager should initialize");
        let started = std::time::Instant::now();
        for name in &names {
            let url = format!("file:///videos/{name}.mkv");
            for context in [
                title_context(&format!("{name}.mkv")),
                mpris_context(&[("xesam:url", &url)]),
            ] {
                manager
                    .render("details", &context)
                    .expect("odd input should render");
            }
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
    }

    #[test]
    fn documented_anitomy_example_renders() {
        let example: String = include_str!("../config/config.example.toml")
            .lines()
            .filter_map(|line| line.strip_prefix("# "))
            .filter(|line| line.starts_with("details = ") || line.starts_with("state = "))
            .filter(|line| line.contains("anitomy"))
            .map(|line| format!("{line}\n"))
            .collect();
        let example: toml::Table = example.parse().expect("example should be valid TOML");
        let template = |key: &str| example[key].as_str().expect("template string");
        let manager = TemplateManager::new_raw(template("details"), template("state"), "", "")
            .expect("template manager should initialize");

        let cases = [
            (
                title_context("[Group] Show Name - 05 [720p].mkv"),
                "Show Name",
                "Episode 05",
            ),
            (
                title_context("Kimi no Na wa (2016).mkv"),
                "Kimi no Na wa",
                "",
            ),
            (
                mpris_context(&[("xesam:title", "Song 2"), ("xesam:artist", "Blur")]),
                "Song 2",
                "Blur",
            ),
            (
                title_context("S01E01 - Pilot.mkv"),
                "S01E01 - Pilot.mkv",
                "",
            ),
        ];
        for (context, details, state) in cases {
            let render = |name| manager.render(name, &context).expect("should render");
            assert_eq!(render("details"), details);
            assert_eq!(render("state"), state, "{details}");
        }
    }

    #[test]
    fn invalid_regex_returns_template_error() {
        for template in [
            "{{regex_is_match pattern=\"(\" on=player}}",
            "{{regex_captures pattern=\"(\" on=player}}",
        ] {
            let manager =
                TemplateManager::new_raw(template, "", "", "").expect("template manager init");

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

    #[test]
    fn helpers_treat_missing_and_null_as_empty_text() {
        let context = test_context(); // album is None
        let cases = [
            ("{{#if (contains album \"Live\")}}Live{{else}}no{{/if}}", "no"),
            (
                "{{#if (icontains album \"live\")}}Live{{else}}no{{/if}}",
                "no",
            ),
            (
                "{{#if (eq album \"\")}}empty{{else}}non-empty{{/if}}",
                "empty",
            ),
            (
                "{{#if (eq missing_var \"\")}}empty{{else}}no{{/if}}",
                "empty",
            ),
            ("{{#if (eq album)}}empty{{else}}no{{/if}}", "empty"),
            (
                "{{#if (eq album null)}}empty{{else}}no{{/if}}",
                "empty",
            ),
            (
                "{{#if (regex_is_match pattern=\"Live\" on=album)}}Live{{else}}no{{/if}}",
                "no",
            ),
            (
                "{{#if (regex_is_match pattern=\"^$\" on=album)}}empty{{else}}no{{/if}}",
                "empty",
            ),
            (
                "{{#with (regex_captures pattern=\"^(?<name>.+)$\" on=album)}}{{name}}{{else}}none{{/with}}",
                "none",
            ),
            (
                "{{#if (regex_is_match pattern=missing_var on=player)}}match{{else}}no{{/if}}",
                "match",
            ),
        ];

        for (template, expected) in cases {
            assert_eq!(render(template, &context), expected, "{template}");
        }
    }

    #[test]
    fn helpers_format_numbers_and_booleans_as_text() {
        let mut context = test_context();
        context.metadata.track_number = Some(8);
        context.metadata.track_total = Some(18);
        context.volume = Some(0.5);

        let cases = [
            ("{{#if (eq track_number 8)}}yes{{else}}no{{/if}}", "yes"),
            ("{{#if (eq track_number \"8\")}}yes{{else}}no{{/if}}", "yes"),
            ("{{#if (eq track_number 9)}}yes{{else}}no{{/if}}", "no"),
            ("{{#if (eq volume \"0.5\")}}yes{{else}}no{{/if}}", "yes"),
            ("{{#if (eq true \"true\")}}yes{{else}}no{{/if}}", "yes"),
            ("{{#if (eq false \"false\")}}yes{{else}}no{{/if}}", "yes"),
            (
                "{{#if (contains track_total \"8\")}}yes{{else}}no{{/if}}",
                "yes",
            ),
            (
                "{{#if (icontains track_total 1)}}yes{{else}}no{{/if}}",
                "yes",
            ),
            ("{{#if (contains true \"ru\")}}yes{{else}}no{{/if}}", "yes"),
            ("{{#if (icontains false \"AL\")}}yes{{else}}no{{/if}}", "yes"),
            (
                "{{#if (regex_is_match pattern=\"^8$\" on=track_number)}}yes{{else}}no{{/if}}",
                "yes",
            ),
            (
                "{{#if (regex_is_match pattern=\"^true$\" on=true)}}yes{{else}}no{{/if}}",
                "yes",
            ),
            (
                "{{#with (regex_captures pattern=\"^(?<n>\\\\d+)$\" on=track_number)}}{{n}}{{/with}}",
                "8",
            ),
            (
                "{{#with (regex_captures pattern=\"^(?<b>true)$\" on=true)}}{{b}}{{/with}}",
                "true",
            ),
        ];

        for (template, expected) in cases {
            assert_eq!(render(template, &context), expected, "{template}");
        }
    }

    #[test]
    fn documented_eq_status_example_renders() {
        let example = include_str!("../config/config.example.toml")
            .lines()
            .find_map(|line| {
                line.strip_prefix("#   Example: ")
                    .filter(|rest| rest.contains("(eq status "))
            })
            .expect("config.example.toml should document an eq status example");

        let playing = test_context();
        let mut paused = test_context();
        paused.status = Some("Paused".into());

        assert_eq!(render(example, &playing), "Playing", "{example}");
        assert_eq!(render(example, &paused), "", "{example}");
    }

    #[test]
    fn render_context_texts_isolates_failing_line_and_marks_warned_once() {
        let manager = TemplateManager::new_raw(
            "{{{title}}}",
            "{{{artist_display}}}",
            "{{regex_is_match pattern=\"(\" on=player}}",
            "{{{player}}}",
        )
        .expect("template manager init");
        let context = test_context();

        let first = manager.render_context_texts(&context);
        assert_eq!(first.details, "Song Title");
        assert_eq!(first.state, "Artist Name");
        assert_eq!(first.large_text, "");
        assert_eq!(first.small_text, "Spotify Desktop");
        assert!(manager.warned_lines[2].load(std::sync::atomic::Ordering::Relaxed));
        assert!(!manager.warned_lines[0].load(std::sync::atomic::Ordering::Relaxed));

        let second = manager.render_context_texts(&context);
        assert_eq!(second.details, "Song Title");
        assert_eq!(second.large_text, "");

        // Direct render() still returns the error for preview/inspection callers.
        assert!(manager.render("large_text", &context).is_err());
    }
}
