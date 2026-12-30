use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::LazyLock;

use figment::error::Kind;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("Config already initialized")]
    AlreadyInitialized,

    #[error("Invalid config: {0}")]
    Invalid(Problem),

    #[error("Failed to serialize config: {0}")]
    Serialize(#[from] toml::ser::Error),

    #[error("IO error: {0}")]
    IO(#[from] std::io::Error),

    #[error("Lock error: {0}")]
    Lock(String),
}

impl<T> From<std::sync::PoisonError<T>> for ConfigError {
    fn from(err: std::sync::PoisonError<T>) -> Self {
        ConfigError::Lock(err.to_string())
    }
}

impl From<figment::Error> for ConfigError {
    fn from(err: figment::Error) -> Self {
        Self::Invalid(Problem::figment(&err, None))
    }
}

impl From<toml::de::Error> for ConfigError {
    fn from(err: toml::de::Error) -> Self {
        Self::Invalid(Problem::toml(err.message()))
    }
}

/// What is wrong with a config file, in our own words. A config file holds keys, and a
/// mistake can put one on any line, so nothing here is copied from the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub syntax: bool,
    pub line: Option<usize>,
    reason: Cow<'static, str>,
    setting: Option<String>,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.syntax {
            "syntax error"
        } else {
            "invalid value"
        })?;
        if let Some(setting) = &self.setting {
            write!(f, " for {setting}")?;
        }
        if let Some(line) = self.line {
            write!(f, " on line {line}")?;
        }
        write!(f, ": {}", self.reason)
    }
}

impl Problem {
    /// The sentence shown to a person, for a file named config.toml.
    pub fn file_message(&self) -> String {
        let kind = if self.syntax {
            "a syntax error"
        } else {
            "a mistake"
        };
        let line = self
            .line
            .map(|l| format!(" on line {l}"))
            .unwrap_or_default();
        let setting = self
            .setting
            .as_ref()
            .map(|s| format!("{s}, "))
            .unwrap_or_default();
        format!("config.toml has {kind}{line}: {setting}{}", self.reason)
    }

    /// A parser's complaint about `text`, whichever of the TOML crates made it.
    pub fn syntax(text: &str, message: &str, span: Option<Range<usize>>) -> Self {
        let line = span.map(|span| {
            let end = span.start.min(text.len());
            text.as_bytes()[..end]
                .iter()
                .filter(|&&b| b == b'\n')
                .count()
                + 1
        });
        Self {
            syntax: true,
            line,
            reason: syntax_reason(message).into(),
            setting: None,
        }
    }

    /// From a message of the `toml` crate that may be about a value.
    fn toml(message: &str) -> Self {
        // The value comes before the last ", expected ", so only what follows it is ours.
        let expected = || {
            message
                .rsplit_once(", expected ")
                .map(|(_, tail)| format!(", expected {tail}"))
                .unwrap_or_default()
        };
        let reason = [
            "invalid type",
            "invalid value",
            "invalid length",
            "unknown variant",
            "unknown field",
            "missing field",
            "duplicate field",
        ]
        .into_iter()
        .find(|kind| message.starts_with(kind));
        match reason {
            Some(kind) => Self {
                syntax: false,
                line: None,
                reason: format!("{kind}{}", expected()).into(),
                setting: None,
            },
            None => Self::syntax("", message, None),
        }
    }

    pub(crate) fn figment(err: &figment::Error, text: Option<&str>) -> Self {
        let reason: Cow<'static, str> = match &err.kind {
            Kind::InvalidType(_, expected) => format!("invalid type, expected {expected}").into(),
            Kind::InvalidValue(_, expected) => format!("invalid value, expected {expected}").into(),
            Kind::InvalidLength(_, expected) => {
                format!("invalid length, expected {expected}").into()
            }
            Kind::UnknownVariant(_, expected) => format!(
                "unknown variant, expected one of `{}`",
                expected.join("`, `")
            )
            .into(),
            Kind::UnknownField(..) => "unknown setting".into(),
            Kind::MissingField(field) => format!("missing {field}").into(),
            Kind::DuplicateField(field) => format!("{field} is set twice").into(),
            Kind::Message(message) => {
                // figment reads with an older parser, which puts the source line in here.
                if let Some(rest) = message.strip_prefix("TOML parse error at line ") {
                    let line = rest.split(|c: char| !c.is_ascii_digit()).next();
                    return Self {
                        syntax: true,
                        line: line.and_then(|l| l.parse().ok()),
                        reason: "not valid TOML".into(),
                        setting: None,
                    };
                }
                if message.contains("must be greater than zero") {
                    "must be greater than zero".into()
                } else {
                    "not accepted".into()
                }
            }
            _ => "not accepted".into(),
        };
        let line = text.and_then(|text| super::find_line_for_figment_path(text, &err.path));
        Self {
            syntax: false,
            line,
            reason,
            setting: known_setting(&err.path),
        }
    }
}

fn syntax_reason(message: &str) -> &'static str {
    const REASONS: [(&str, &str); 22] = [
        ("missing opening quote", "missing opening quote"),
        ("string values must be quoted", "text must be in quotes"),
        ("expected `\"`", "missing closing quote"),
        ("expected `'`", "missing closing quote"),
        ("invalid basic string", "missing closing quote"),
        ("invalid literal string", "missing closing quote"),
        ("invalid multi-line", "missing closing quotes"),
        ("unexpected key or value", "unexpected text after the value"),
        ("missing assignment", "missing `=`"),
        ("key with no value", "missing `=`"),
        ("missing value", "missing value"),
        ("missing comma", "missing comma"),
        ("unclosed array table", "missing `]]`"),
        ("unclosed array", "missing `]`"),
        ("unclosed table", "missing `]`"),
        ("unclosed inline table", "missing `}`"),
        ("duplicate key", "the same name is used twice"),
        ("invalid unquoted key", "invalid name before `=`"),
        ("invalid key", "invalid name before `=`"),
        ("unquoted keys", "invalid name before `=`"),
        ("extra comma", "extra comma"),
        ("unexpected content", "unexpected text"),
    ];
    REASONS
        .iter()
        .find(|(part, _)| message.contains(part))
        .map_or("not valid TOML", |(_, reason)| reason)
}

/// Every name the files we ship give a setting or a section.
static NAMES: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    [
        include_str!("../../config/config.default.toml"),
        include_str!("../../config/config.example.toml"),
    ]
    .into_iter()
    .flat_map(str::lines)
    .flat_map(|line| {
        let line = line.trim_start_matches(['#', ' ', '\t']);
        let names = match line.strip_prefix('[') {
            Some(header) => header.split(']').next(),
            None => line.split_once('=').map(|(name, _)| name),
        };
        names
            .into_iter()
            .flat_map(|names| names.split('.'))
            .map(|name| name.trim().trim_matches(['[', '"']))
    })
    .collect()
});

/// The setting's name, with `*` for each part that only the user's file has.
fn known_setting(path: &[String]) -> Option<String> {
    let skip = usize::from(path.first().is_some_and(|p| p == "default"));
    let parts: Vec<&str> = path[skip..]
        .iter()
        .map(|part| NAMES.get(part.as_str()).copied().unwrap_or("*"))
        .collect();
    (!parts.is_empty()).then(|| parts.join("."))
}
