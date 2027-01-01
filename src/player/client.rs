use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

use dbus::{
    arg::{Arg, ArgType, Get, Variant},
    ffidisp::Connection,
    Message,
};
use mpris::{Metadata, MetadataValue, PlaybackStatus};
use thiserror::Error;

use super::{stall, PlayerDiscoveryError};

const DBUS_DESTINATION: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const DBUS_INTERFACE: &str = "org.freedesktop.DBus";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT_INTERFACE: &str = "org.mpris.MediaPlayer2";
const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";
const MPRIS_BUS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const DEFAULT_TIMEOUT_MS: i32 = 5_000;

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("D-Bus error: {0}")]
    DBus(#[from] dbus::Error),
    #[error("invalid D-Bus message: {0}")]
    Message(String),
    #[error("invalid playback status: {0}")]
    PlaybackStatus(String),
    #[error("the player is not answering")]
    Stalled,
}

impl ClientError {
    pub fn safe_reason(&self) -> String {
        match self {
            Self::DBus(error) => {
                format!("D-Bus error ({})", error.name().unwrap_or("unknown name"))
            }
            Self::Message(_) => "invalid D-Bus message".to_string(),
            Self::PlaybackStatus(_) => "invalid playback status".to_string(),
            Self::Stalled => "the player is not answering".to_string(),
        }
    }

    pub fn name(&self) -> Option<&str> {
        match self {
            Self::DBus(error) => error.name(),
            Self::Message(_) | Self::PlaybackStatus(_) | Self::Stalled => None,
        }
    }

    pub fn message(&self) -> Option<&str> {
        match self {
            Self::DBus(error) => error.message(),
            Self::Message(message) | Self::PlaybackStatus(message) => Some(message),
            Self::Stalled => None,
        }
    }
}

#[derive(Debug)]
pub struct PlayerFinder {
    connection: Rc<Connection>,
    player_timeout_ms: i32,
}

impl PlayerFinder {
    pub fn new() -> Result<Self, ClientError> {
        Ok(Self {
            connection: Rc::new(Connection::new_session()?),
            player_timeout_ms: DEFAULT_TIMEOUT_MS,
        })
    }

    pub fn set_player_timeout_ms(&mut self, timeout_ms: i32) {
        self.player_timeout_ms = timeout_ms;
    }

    pub fn iter_players(
        &self,
    ) -> Result<std::vec::IntoIter<Result<Player, PlayerDiscoveryError>>, ClientError> {
        let request = method_call(DBUS_DESTINATION, DBUS_PATH, DBUS_INTERFACE, "ListNames")?;
        let reply = self
            .connection
            .send_with_reply_and_block(request, self.player_timeout_ms)?;
        let mut names = reply
            .read1::<Vec<String>>()
            .map_err(|error| ClientError::Message(error.to_string()))?;
        stall::forget_missing(&names);
        names.retain(|name| name.starts_with(MPRIS_BUS_PREFIX));
        names.sort_unstable();

        let players = names
            .into_iter()
            .map(|bus_name| Player::new(self.connection.clone(), bus_name, self.player_timeout_ms))
            .filter(|player| {
                !matches!(player, Err(err) if matches!(err.client_error(), ClientError::Stalled))
            })
            .collect::<Vec<_>>();
        Ok(players.into_iter())
    }
}

#[derive(Debug)]
pub struct Player {
    connection: Rc<Connection>,
    bus_name: String,
    unique_name: String,
    identity: String,
    timeout_ms: i32,
    snapshot: RefCell<Option<Snapshot>>,
}

/// Properties read with one `GetAll`, held for the length of one update.
#[derive(Debug, Default)]
struct Snapshot {
    status: Option<String>,
    metadata: Option<Metadata>,
    volume: Option<f64>,
}

impl Player {
    fn new(
        connection: Rc<Connection>,
        bus_name: String,
        timeout_ms: i32,
    ) -> Result<Self, PlayerDiscoveryError> {
        let unique_name = call_string_method(
            &connection,
            DBUS_DESTINATION,
            DBUS_PATH,
            DBUS_INTERFACE,
            "GetNameOwner",
            &bus_name,
            timeout_ms,
        )
        .map_err(|source| {
            PlayerDiscoveryError::new(bus_name.clone(), "resolving its D-Bus owner", source)
        })?;
        let mut player = Self {
            connection,
            bus_name,
            unique_name,
            identity: String::new(),
            timeout_ms,
            snapshot: RefCell::new(None),
        };
        player.identity = player
            .property(ROOT_INTERFACE, "Identity")
            .map_err(|source| {
                PlayerDiscoveryError::new(
                    player.bus_name.clone(),
                    "reading org.mpris.MediaPlayer2.Identity",
                    source,
                )
            })?;
        stall::remember_identity(&player.bus_name, &player.unique_name, &player.identity);
        Ok(player)
    }

    /// Every call to the player goes through here, so a stalled one costs one
    /// timeout and then nothing.
    fn send(&self, request: Message) -> Result<Message, ClientError> {
        let default = Duration::from_millis(self.timeout_ms.max(0) as u64);
        let timeout = stall::allowance(&self.bus_name, &self.unique_name, default)
            .ok_or(ClientError::Stalled)?;
        let asked = Instant::now();
        self.connection
            .send_with_reply_and_block(request, timeout.as_millis() as i32)
            .map_err(|error| {
                // A player that exits mid-call gets the same error name at once.
                if stall::is_timeout(&error) && asked.elapsed() >= timeout / 2 {
                    stall::timed_out(&self.bus_name, &self.unique_name);
                }
                ClientError::DBus(error)
            })
    }

    fn property<T>(&self, interface: &str, property: &str) -> Result<T, ClientError>
    where
        T: Arg + for<'a> Get<'a> + 'static,
    {
        let request = method_call(&self.bus_name, MPRIS_PATH, PROPERTIES_INTERFACE, "Get")?
            .append2(interface.to_string(), property.to_string());
        self.send(request)?
            .read1::<Variant<T>>()
            .map(|value| value.0)
            .map_err(|error| ClientError::Message(error.to_string()))
    }

    pub fn bus_name(&self) -> &str {
        &self.bus_name
    }

    pub fn unique_name(&self) -> &str {
        &self.unique_name
    }

    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Reads status, metadata and volume in one round trip and answers from
    /// them until `clear_snapshot`. Anything missing is still read on demand.
    pub(crate) fn take_snapshot(&self) {
        let snapshot = self.read_snapshot().ok();
        if let Some(status) = snapshot.as_ref().and_then(|s| s.status.as_deref()) {
            stall::remember_status(&self.bus_name, &self.unique_name, status);
        }
        *self.snapshot.borrow_mut() = snapshot;
    }

    pub(crate) fn clear_snapshot(&self) {
        *self.snapshot.borrow_mut() = None;
    }

    fn read_snapshot(&self) -> Result<Snapshot, ClientError> {
        let request = method_call(&self.bus_name, MPRIS_PATH, PROPERTIES_INTERFACE, "GetAll")?
            .append1(PLAYER_INTERFACE.to_string());
        Ok(parse_snapshot(&self.send(request)?))
    }

    pub fn get_playback_status(&self) -> Result<PlaybackStatus, ClientError> {
        let cached = self
            .snapshot
            .borrow()
            .as_ref()
            .and_then(|s| s.status.clone());
        let value = match cached {
            Some(value) => value,
            None => self.property(PLAYER_INTERFACE, "PlaybackStatus")?,
        };
        value
            .parse()
            .map_err(|_| ClientError::PlaybackStatus(value))
    }

    pub fn get_metadata(&self) -> Result<Metadata, ClientError> {
        if let Some(metadata) = self
            .snapshot
            .borrow()
            .as_ref()
            .and_then(|s| s.metadata.clone())
        {
            return Ok(metadata);
        }
        let values: HashMap<String, MetadataValue> = self.property(PLAYER_INTERFACE, "Metadata")?;
        Ok(Metadata::from(values))
    }

    pub fn get_position(&self) -> Result<Duration, ClientError> {
        let position: i64 = self.property(PLAYER_INTERFACE, "Position")?;
        Ok(Duration::from_micros(position.max(0) as u64))
    }

    pub fn get_volume(&self) -> Result<f64, ClientError> {
        if let Some(volume) = self.snapshot.borrow().as_ref().and_then(|s| s.volume) {
            return Ok(volume);
        }
        self.property(PLAYER_INTERFACE, "Volume")
    }
}

fn parse_snapshot(reply: &Message) -> Snapshot {
    let mut snapshot = Snapshot::default();
    let mut args = reply.iter_init();
    let Some(mut entries) = args.recurse(ArgType::Array) else {
        return snapshot;
    };
    while let Some(mut entry) = entries.recurse(ArgType::DictEntry) {
        let name = entry.get::<&str>();
        entry.next();
        if let (Some(name), Some(mut value)) = (name, entry.recurse(ArgType::Variant)) {
            match name {
                "PlaybackStatus" => snapshot.status = value.get::<String>(),
                "Volume" => snapshot.volume = value.get::<f64>(),
                "Metadata" => {
                    snapshot.metadata = value
                        .get::<HashMap<String, MetadataValue>>()
                        .map(Metadata::from)
                }
                _ => {}
            }
        }
        entries.next();
    }
    snapshot
}

fn method_call(
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
) -> Result<Message, ClientError> {
    Message::new_method_call(destination, path, interface, member).map_err(ClientError::Message)
}

fn call_string_method(
    connection: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
    argument: &str,
    timeout_ms: i32,
) -> Result<String, ClientError> {
    let request = method_call(destination, path, interface, member)?.append1(argument.to_string());
    let reply = connection.send_with_reply_and_block(request, timeout_ms)?;
    reply
        .read1::<String>()
        .map_err(|error| ClientError::Message(error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use dbus::{
        arg::{RefArg, Variant},
        Message,
    };

    use super::{parse_snapshot, ClientError};
    use crate::player::{is_playerctld_no_active_error, PlayerDiscoveryError};

    #[test]
    fn get_all_reply_fills_the_snapshot() {
        let mut metadata: HashMap<String, Variant<Box<dyn RefArg>>> = HashMap::new();
        metadata.insert(
            "xesam:title".to_string(),
            Variant(Box::new("Song".to_string())),
        );
        let mut properties: HashMap<&str, Variant<Box<dyn RefArg>>> = HashMap::new();
        properties.insert("PlaybackStatus", Variant(Box::new("Paused".to_string())));
        properties.insert("Volume", Variant(Box::new(0.5f64)));
        properties.insert("Rate", Variant(Box::new(1.0f64)));
        properties.insert("Metadata", Variant(Box::new(metadata)));
        let reply = Message::new_signal("/a", "a.b", "c")
            .unwrap()
            .append1(properties);

        let snapshot = parse_snapshot(&reply);

        assert_eq!(snapshot.status.as_deref(), Some("Paused"));
        assert_eq!(snapshot.volume, Some(0.5));
        assert_eq!(snapshot.metadata.unwrap().title(), Some("Song"));
    }

    #[test]
    fn discovery_error_reports_player_and_operation() {
        let error = PlayerDiscoveryError::new(
            "org.mpris.MediaPlayer2.showtime",
            "reading org.mpris.MediaPlayer2.Identity",
            ClientError::Message("timed out".to_string()),
        );

        assert_eq!(
            error.to_string(),
            "failed to initialize MPRIS player 'org.mpris.MediaPlayer2.showtime' while reading org.mpris.MediaPlayer2.Identity: invalid D-Bus message: timed out"
        );
    }

    #[test]
    fn discovery_error_exposes_underlying_client_error() {
        let error = PlayerDiscoveryError::new(
            "org.mpris.MediaPlayer2.playerctld",
            "reading org.mpris.MediaPlayer2.Identity",
            ClientError::DBus(dbus::Error::new_custom(
                "com.github.altdesktop.playerctld.NoActivePlayer",
                "No player is being controlled by playerctld",
            )),
        );

        assert!(is_playerctld_no_active_error(error.client_error()));
    }
}
