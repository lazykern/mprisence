//! The app's structs against the service's own, so a renamed field fails here.

use base64::Engine;
use mprisence::config::settings::{SettingEntry, SettingsOutput};
use mprisence::dbus_api::{ActivitySnapshot, StateOutput};
use mprisence::discord::DiscordUser;
use mprisence::image_check::ImageCheckOutput;
use mprisence::players::{PlayerItem, PlayersOutput};
use mprisence_desktop::cover::decode_reply;
use mprisence_desktop::model::{
    DiscordAnswer, ImageReply, PlayerIcons, PlayersReply, ServiceState, SettingsReply,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

fn assert_read(ours: &Value, theirs: &Value, at: &str) {
    match (ours, theirs) {
        (Value::Object(ours), Value::Object(theirs)) => {
            for (key, value) in ours {
                let sent = theirs
                    .get(key)
                    .unwrap_or_else(|| panic!("the service does not send {at}.{key}"));
                assert_read(value, sent, &format!("{at}.{key}"));
            }
        }
        (Value::Array(ours), Value::Array(theirs)) => {
            assert_eq!(ours.len(), theirs.len(), "{at}");
            for (a, b) in ours.iter().zip(theirs) {
                assert_read(a, b, at);
            }
        }
        _ => assert_eq!(ours, theirs, "{at}"),
    }
}

fn read<T: DeserializeOwned + Serialize>(reply: &impl Serialize) -> T {
    let sent = serde_json::to_value(reply).unwrap();
    let ours: T = serde_json::from_value(sent.clone()).unwrap();
    assert_read(&serde_json::to_value(&ours).unwrap(), &sent, "reply");
    ours
}

#[test]
fn state() {
    let state: ServiceState = read(&StateOutput {
        format: 1,
        version: "1.11.1",
        config_path: "/c/config.toml".into(),
        config_error: Some("broken".into()),
        config_error_line: Some(3),
        config_writable: true,
        last_backup_path: None,
        restore_undo_available: false,
        discord_connected: true,
        discord_user: Some(DiscordUser {
            name: "Alice".into(),
            avatar_url: Some("https://cdn.discordapp.com/avatars/1/a.png?size=64".into()),
        }),
        activities: vec![ActivitySnapshot {
            player_id: "player:vlc".into(),
            player_name: "VLC".into(),
            activity_type: "listening".into(),
            details: "d".into(),
            state: "s".into(),
            large_text: "l".into(),
            small_text: "m".into(),
            cover_url: Some("https://example.com/a.png".into()),
            position_ms: Some(1),
            duration_ms: Some(2),
            playback_state: "playing".into(),
            discord_status: Some("refused".into()),
            discord_error: Some("Unknown app".into()),
        }],
    });
    assert_eq!(state.config_error_line, Some(3));
    let activity = &state.activities[0];
    assert_eq!(activity.discord_status, Some(DiscordAnswer::Refused));
    assert_eq!(activity.discord_error.as_deref(), Some("Unknown app"));
    assert_eq!(
        state
            .discord_user
            .as_ref()
            .map(|u| (u.name.as_str(), u.avatar_url.as_deref())),
        Some((
            "Alice",
            Some("https://cdn.discordapp.com/avatars/1/a.png?size=64")
        ))
    );
}

#[test]
fn players() {
    let reply: PlayersReply = read(&PlayersOutput {
        format: 1,
        players: vec![PlayerItem {
            id: "player:vlc".into(),
            name: "VLC".into(),
            kind: "player",
            title: Some("t".into()),
            state: Some("playing"),
            shown: true,
            running: true,
            no_details: false,
            seen_since_start: None,
            blocked_reason: Some("not allowed"),
            blocked_option: Some("allowed_players"),
            not_shown_reason: Some("stalled"),
            built_in: Some(true),
        }],
        config_error: None,
        config_error_line: None,
    });
    assert_eq!(
        reply.players[0].blocked_option.as_deref(),
        Some("allowed_players")
    );
    assert_eq!(
        reply.players[0].not_shown_reason.as_deref(),
        Some("stalled")
    );
}

#[test]
fn settings_give_each_player_its_icon() {
    let entry = |key: &str, field: &str, value: Value| SettingEntry {
        path: vec!["player".into(), key.into(), field.into()],
        value: Value::Null,
        default: Value::Null,
        modified: false,
        effective: Some(value),
        secret: false,
        is_set: None,
    };
    let reply: SettingsReply = read(&SettingsOutput {
        format: 1,
        settings: vec![
            entry("default", "icon", "https://example.com/default.png".into()),
            entry("vlc", "icon", "https://example.com/vlc.png".into()),
            entry("vlc", "show_icon", true.into()),
        ],
        config_error: None,
        config_error_line: None,
    });
    let icons = PlayerIcons::from_entries(&reply.settings);
    let vlc = icons.for_player("player:vlc").unwrap();
    assert_eq!(vlc.icon, "https://example.com/vlc.png");
    assert!(vlc.show_icon);
    assert_eq!(
        icons.for_player("new-web:example.com").unwrap().icon,
        "https://example.com/default.png"
    );
}

#[test]
fn checked_pictures() {
    let mut bytes = Vec::new();
    image::RgbaImage::new(3, 2)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    let png = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    );
    let result = ImageCheckOutput {
        format: 1,
        ok: true,
        mime: Some("image/png".into()),
        width: Some(1),
        height: Some(1),
        byte_size: Some(70),
        preview_data_url: Some(png),
        error: None,
    };
    let reply: ImageReply = read(&result);
    assert!(reply.ok);
    let image = decode_reply(&serde_json::to_string(&result).unwrap()).unwrap();
    assert_eq!((image.width(), image.height()), (2, 2));
}

#[test]
fn the_real_settings_keys_give_a_player_its_icon() {
    let path = std::env::temp_dir().join(format!("mprisence-icons-{}.toml", std::process::id()));
    std::fs::write(
        &path,
        "[player.my_player]\nicon = \"https://example.com/mine.png\"\n",
    )
    .unwrap();
    let settings = mprisence::config::settings::get_settings(&path);
    std::fs::remove_file(&path).unwrap();
    let sent = serde_json::to_value(settings.unwrap()).unwrap();
    let icons = PlayerIcons::from_entries(
        &serde_json::from_value::<SettingsReply>(sent)
            .unwrap()
            .settings,
    );
    assert_eq!(
        icons.for_player("player:my_player").unwrap().icon,
        "https://example.com/mine.png"
    );
    let vlc = &icons.for_player("player:vlc").unwrap().icon;
    assert!(vlc.starts_with("http"), "{vlc}");
    let web = &icons.for_player("web:youtube_music").unwrap().icon;
    assert!(web.starts_with("http"), "{web}");
    assert_ne!(web, &icons.for_player("player:default").unwrap().icon);
}
