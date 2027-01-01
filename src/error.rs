use crate::config;
use crate::cover;
use crate::player::ClientError;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum Error {
    #[error("Mprisence error: {0}")]
    Mprisence(#[from] MprisenceError),

    #[error("Config error: {0}")]
    Config(#[from] config::ConfigError),

    #[error("IO error: {0}")]
    IO(#[from] std::io::Error),

    #[error("MPRIS client error: {0}")]
    MprisClient(#[from] ClientError),

    #[error("Autostart error: {0}")]
    Autostart(String),

    #[error("Settings error: {0}")]
    Settings(String),
}

#[derive(Error, Debug)]
pub enum MprisenceError {
    #[error("Failed to initialize template: {0}")]
    Template(#[from] TemplateError),

    #[error("Failed to access config: {0}")]
    Config(#[from] config::ConfigError),

    #[error("Failed to initialize cover art: {0}")]
    CoverArt(#[from] cover::error::CoverArtError),

    #[error("MPRIS client error: {0}")]
    MprisClient(#[from] ClientError),

    #[error("Player discovery error: {0}")]
    Discovery(String),

    #[error("Discord error: {0}")]
    Discord(#[from] DiscordError),
}

#[derive(Error, Debug)]
pub enum DiscordError {
    #[error("Failed to connect to Discord: {0}")]
    ConnectionError(String),

    #[error("Failed to close Discord: {0}")]
    CloseError(String),

    #[error("Failed to set activity: {0}")]
    ActivityError(String),

    /// A blocking task panicked. Separate from `ActivityError` so a panic in
    /// metadata parsing or a cache lookup does not trigger a reconnect.
    #[error("Background task failed: {0}")]
    TaskJoin(String),

    #[error("Failed to reconnect: {0}")]
    ReconnectionError(String),

    #[error("Invalid player: {0}")]
    InvalidPlayer(String),

    #[error("Template error: {0}")]
    Template(#[from] TemplateError),
}

impl MprisenceError {
    pub fn safe_reason(&self) -> String {
        match self {
            Self::Template(_) => "template initialization failed".to_string(),
            Self::Config(_) => "configuration error".to_string(),
            Self::CoverArt(error) => error.safe_reason(),
            Self::MprisClient(error) => error.safe_reason(),
            Self::Discovery(_) => "player discovery failed".to_string(),
            Self::Discord(error) => error.safe_reason().to_string(),
        }
    }
}

impl DiscordError {
    pub fn safe_reason(&self) -> &'static str {
        match self {
            Self::ConnectionError(_) => "could not connect to Discord",
            Self::CloseError(_) => "could not close Discord",
            Self::ActivityError(_) => "Discord rejected the activity",
            Self::TaskJoin(_) => "background task failed",
            Self::ReconnectionError(_) => "could not reconnect to Discord",
            Self::InvalidPlayer(_) => "invalid player",
            Self::Template(_) => "template rendering failed",
        }
    }
}

#[derive(Error, Debug)]
pub enum TemplateError {
    #[error("Template render error: {0}")]
    HandlebarsRender(#[from] handlebars::RenderError),

    #[error("Template error: {0}")]
    HandlebarsTemplate(TemplatePosition),
}

/// Where a template is wrong. handlebars prints the template itself, which is file text.
#[derive(Debug)]
pub struct TemplatePosition(pub Option<(usize, usize)>);

impl std::fmt::Display for TemplatePosition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some((line, column)) => write!(f, "line {line}, column {column}"),
            None => f.write_str("syntax error"),
        }
    }
}

impl From<handlebars::TemplateError> for TemplateError {
    fn from(err: handlebars::TemplateError) -> Self {
        Self::HandlebarsTemplate(TemplatePosition(err.pos()))
    }
}
