//! The Players page, driven the way a person would, down to config.toml.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use egui::accesskit::{Role, Toggled};
use egui::{Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use mprisence::config::edit::{remove_source_entry, SourceKind};
use mprisence_desktop::app::players::backend::{Matched, PatternTest, PictureCheck};
use mprisence_desktop::app::players::{Action, Reply};
use mprisence_desktop::app::{Tab, View};
use mprisence_desktop::model::{
    AppSnapshot, BrokenConfig, PlayerRow, ServiceConnection, ServiceState, UiAction,
};
use mprisence_desktop::store::{self, key, Change, Settings};
use serde_json::json;

const COMMENTS: [&str; 3] = ["# top of the file", "# stays", "# beside the key"];
const SEED: &str = "# top of the file\ninterval = 1234 # stays\n";

struct Page {
    harness: Harness<'static, View>,
    actions: Rc<RefCell<Vec<UiAction>>>,
    file: PathBuf,
    applied: usize,
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.file.parent().unwrap());
    }
}

fn settings_at(file: &std::path::Path) -> Settings {
    store::read_file(file).unwrap()
}

fn page_sized(text: &str, players: Vec<PlayerRow>, width: f32) -> Page {
    static FILES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = FILES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!("mprisence-players-ui-{}-{n}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.toml");
    std::fs::write(&file, text).unwrap();
    let running = !players.is_empty();
    let mut snap = AppSnapshot {
        connection: if running {
            ServiceConnection::Running
        } else {
            ServiceConnection::Stopped
        },
        state: running.then(|| ServiceState {
            format: 1,
            config_writable: true,
            discord_connected: true,
            ..Default::default()
        }),
        players,
        settings: Some(settings_at(&file)),
        login: Some(false),
        ..Default::default()
    };
    snap.config.path = "/home/user/.config/mprisence/config.toml".into();
    let mut view = View::new(snap);
    view.tab = Tab::Players;
    let actions = Rc::new(RefCell::new(Vec::new()));
    let recorded = actions.clone();
    let mut fonts = false;
    let mut harness = Harness::builder()
        .with_size(egui::vec2(width, 3200.0))
        .build_ui_state(
            move |ui, view: &mut View| {
                if !fonts {
                    mprisence_desktop::fonts::install_fonts(ui.ctx());
                    fonts = true;
                    return;
                }
                ui.ctx()
                    .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
                recorded.borrow_mut().extend(view.show(ui, Instant::now()));
            },
            view,
        );
    harness.run();
    Page {
        harness,
        actions,
        file,
        applied: 0,
    }
}

fn page(text: &str) -> Page {
    page_sized(text, Vec::new(), 700.0)
}

impl Page {
    fn click(&mut self, role: Role, label: &str) {
        self.harness.get_by_role_and_label(role, label).click();
        self.harness.run();
    }

    fn button(&mut self, label: &str) {
        self.click(Role::Button, label);
    }

    fn type_into(&mut self, label: &str, text: &str) {
        self.harness
            .get_by_role_and_label(Role::TextInput, label)
            .focus();
        self.harness.run();
        self.harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
        self.harness.key_press(Key::Backspace);
        self.harness.run();
        if !text.is_empty() {
            self.harness
                .get_by_role_and_label(Role::TextInput, label)
                .type_text(text);
            self.harness.run();
        }
    }

    fn enter(&mut self) {
        self.harness.key_press(Key::Enter);
        self.harness.run();
    }

    fn pick(&mut self, combo: &str, option: &str) {
        self.click(Role::ComboBox, combo);
        self.harness.get_by_label(option).click();
        self.harness.run();
    }

    /// Asks the window to close, and what the page sends back.
    fn ask_to_close(&mut self) -> Vec<egui::ViewportCommand> {
        let root = egui::ViewportId::ROOT;
        let events = &mut self.harness.input_mut().viewports;
        events.entry(root).or_default().events = vec![egui::ViewportEvent::Close];
        self.harness.step();
        let sent = self.harness.output().viewport_output[&root]
            .commands
            .clone();
        let events = &mut self.harness.input_mut().viewports;
        events.entry(root).or_default().events.clear();
        self.harness.run();
        sent
    }

    fn asked(&self) -> Vec<Action> {
        self.actions
            .borrow()
            .iter()
            .filter_map(|a| match a {
                UiAction::Players(action) => Some(action.clone()),
                _ => None,
            })
            .collect()
    }

    fn answer(&mut self, reply: Reply) {
        let view = self.harness.state_mut();
        view.players
            .answered(reply, &mut view.forms, &view.snapshot);
        self.harness.run();
    }

    /// Does what the window does with every write asked for, and reads again.
    fn apply(&mut self) -> Vec<Vec<Change>> {
        let asked: Vec<_> = self.actions.borrow()[self.applied..].to_vec();
        self.applied += asked.len();
        let mut done = Vec::new();
        for action in asked {
            let (ticket, changes, result) = match action {
                UiAction::Write { ticket, changes } => {
                    let result = store::write(None, &self.file, &changes);
                    (ticket, changes, result)
                }
                UiAction::Undo {
                    ticket,
                    token,
                    changes,
                } => {
                    let done = store::undo(None, &self.file, &token, &changes);
                    (ticket, changes, done.map(|()| None))
                }
                _ => continue,
            };
            assert!(result.is_ok(), "{result:?} for {changes:?}");
            let view = self.harness.state_mut();
            view.forms.written(ticket, result);
            view.snapshot.settings = Some(settings_at(&self.file));
            view.forms.refreshed();
            done.push(changes);
        }
        self.harness.run();
        done
    }

    /// Runs the undo asked for, which has to fail.
    fn apply_refused(&mut self) {
        let Some(UiAction::Undo {
            ticket,
            token,
            changes,
        }) = self.actions.borrow().last().cloned()
        else {
            panic!("no undo asked for");
        };
        let refused = store::undo(None, &self.file, &token, &changes).unwrap_err();
        let view = self.harness.state_mut();
        view.forms.written(ticket, Err(refused));
        self.harness.run();
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.file).unwrap()
    }

    fn value(&self, dotted: &str) -> Option<toml::Value> {
        let mut value: toml::Value = toml::from_str(&self.text()).unwrap();
        for part in dotted.split('.') {
            value = value.get(part)?.clone();
        }
        Some(value)
    }

    /// The write the last step made, and every comment still there.
    fn wrote(&mut self, dotted: &str, expected: Option<toml::Value>) {
        let done = self.apply();
        assert!(!done.is_empty(), "nothing written for {dotted}");
        assert_eq!(self.value(dotted), expected, "{dotted}:\n{}", self.text());
        let text = self.text();
        for comment in COMMENTS {
            if text.contains("beside") || comment != "# beside the key" {
                assert!(text.contains(comment), "{dotted} lost {comment}:\n{text}");
            }
        }
    }
}

fn seeded(section: &str, name: &str) -> String {
    let web = section == "web_player";
    let mut text = format!(
        "{SEED}\n# the table\n[{section}.{name}]\n\
         name = \"Old name\" # beside the key\n\
         show_icon = false # beside the key\n\
         override_activity_type = \"playing\" # beside the key\n\
         status_display_type = \"state\" # beside the key\n\
         icon = \"https://example.com/old.png\" # beside the key\n\
         app_id = \"111\" # beside the key\n"
    );
    if web {
        text += "match_patterns = [\"old.example\"] # beside the key\n\
                 title_suffix = \" | Old\" # beside the key\n";
        if name != "default" {
            text += "ignore = false # beside the key\n";
        }
    } else {
        text += "allow_streaming = false # beside the key\nuse_app_name = false # beside the key\n";
        if name == "default" {
            text += "ignore_unmatched = true # beside the key\n";
        } else {
            text +=
                "match_patterns = [\"old\"] # beside the key\nignore = false # beside the key\n";
        }
    }
    text
}

/// Changes each option of one player, website or default through its page.
fn change_every_option(section: &str, name: &str) {
    let web = section == "web_player";
    let every = name == "default";
    let mut page = page(&seeded(section, name));
    if every {
        let view = page.harness.state_mut();
        view.players.open_every(web);
        page.harness.run();
    } else {
        page.button("Old name settings");
    }
    let at = |field: &str| format!("{section}.{name}.{field}");

    if every && !web {
        page.click(Role::CheckBox, "Hide new players until I turn them on");
        page.wrote(&at("ignore_unmatched"), Some(false.into()));
    }
    if !every {
        let show = if web {
            "Show this website"
        } else {
            "Show this player"
        };
        page.click(Role::CheckBox, show);
        page.wrote(&at("ignore"), Some(true.into()));
    }

    page.type_into("Name", "เพลง 音楽 🎧");
    page.enter();
    page.wrote(&at("name"), Some("เพลง 音楽 🎧".into()));

    page.pick("Activity", "Watching");
    page.wrote(&at("override_activity_type"), Some("watching".into()));
    page.pick("Activity", "Automatic");
    page.wrote(&at("override_activity_type"), None);

    page.pick("Friends list shows", "First line");
    page.wrote(&at("status_display_type"), Some("details".into()));

    page.click(Role::CheckBox, "Show the player icon on covers");
    page.wrote(&at("show_icon"), Some(true.into()));

    page.button("Change the player icon");
    page.type_into("Picture link", "https://example.com/new.png");
    page.enter();
    assert!(page.apply().is_empty(), "written before the check");
    let url = "https://example.com/new.png".to_string();
    assert!(page
        .asked()
        .contains(&Action::CheckPicture { url: url.clone() }));
    page.answer(Reply::Picture {
        url: url.clone(),
        result: Ok(PictureCheck {
            ok: true,
            error: None,
        }),
    });
    page.wrote(&at("icon"), Some(url.into()));
    page.button("Remove the player icon");
    page.wrote(&at("icon"), None);

    if !web {
        page.click(Role::CheckBox, "Show online streams too");
        page.wrote(&at("allow_streaming"), Some(true.into()));
    }

    page.type_into("Application ID", "123456789012345678");
    page.enter();
    page.wrote(&at("app_id"), Some("123456789012345678".into()));
    page.type_into("Application ID", "");
    page.enter();
    page.wrote(&at("app_id"), None);

    if !web {
        let label = "Show the Discord app’s name instead of the player’s";
        page.click(Role::CheckBox, label);
        page.wrote(&at("use_app_name"), Some(true.into()));
        page.click(Role::CheckBox, label);
        page.wrote(&at("use_app_name"), Some(false.into()));
    }

    // Clearing a name removes the key, never saves an empty string.
    let added = !every && name != "vlc" && name != "youtube_music";
    page.type_into("Name", "");
    page.enter();
    if added {
        assert!(page.apply().is_empty());
        let word = if web { "website" } else { "player" };
        page.harness
            .get_by_label(&format!("An added {word} needs a name."));
    } else {
        page.wrote(&at("name"), None);
    }

    if every {
        return;
    }
    let (add, old) = if web {
        ("Add an address", "Change the address old.example")
    } else {
        ("Add a name", "Change the name old")
    };
    page.button(add);
    page.type_into("Text to compare", "tauon");
    page.button("Add the pattern");
    let first = if web { "old.example" } else { "old" };
    let both: toml::Value = vec![first, "tauon"].into();
    page.wrote(&at("match_patterns"), Some(both));
    page.button(old);
    page.pick("How to compare", "starts with");
    page.button("Save the pattern");
    let changed = format!("{first}*");
    let both: toml::Value = vec![changed.as_str(), "tauon"].into();
    page.wrote(&at("match_patterns"), Some(both));
    let remove = if web { "the address" } else { "the name" };
    page.button(&format!("Remove {remove} tauon"));
    let one: toml::Value = vec![changed.as_str()].into();
    page.wrote(&at("match_patterns"), Some(one));

    if web {
        page.button("Change the page title");
        page.type_into("End of the page title", " - New ");
        page.enter();
        page.wrote(&at("title_suffix"), Some(" - New ".into()));
        page.button("Remove the page title");
        page.wrote(&at("title_suffix"), Some("".into()));
        page.button("Reset Page title");
        page.wrote(&at("title_suffix"), None);
    }
}

#[test]
fn closing_asks_about_text_in_an_open_row() {
    let text = "[web_player.old]\nname = \"Old name\"\nmatch_patterns = [\"old.example\"]\n";
    let mut page = page(text);
    page.button("Old name settings");
    page.button("Change the page title");
    assert!(!page
        .ask_to_close()
        .contains(&egui::ViewportCommand::CancelClose));
    page.type_into("End of the page title", "Typed");
    let shown = |page: &Page, label| page.harness.query_all_by_label(label).count();
    let rows = shown(&page, "Page title");
    assert!(page
        .ask_to_close()
        .contains(&egui::ViewportCommand::CancelClose));
    assert_eq!(shown(&page, "Page title"), rows + 1);
    page.button("Keep the window open");

    page.button("Cancel End of the page title");
    page.button("Add an address");
    page.type_into("Text to compare", "other.example");
    let rows = shown(&page, "Web addresses");
    assert!(page
        .ask_to_close()
        .contains(&egui::ViewportCommand::CancelClose));
    assert_eq!(shown(&page, "Web addresses"), rows + 1);
    page.button("Discard and close");
    assert_eq!(std::fs::read_to_string(&page.file).unwrap(), text);
}

#[test]
fn every_option_of_one_player() {
    change_every_option("player", "vlc");
}

#[test]
fn every_option_of_an_added_player() {
    change_every_option("player", "tauon_box");
}

#[test]
fn every_option_of_one_website() {
    change_every_option("web_player", "youtube_music");
}

#[test]
fn every_option_of_an_added_website() {
    change_every_option("web_player", "nts");
}

#[test]
fn every_option_of_every_player() {
    change_every_option("player", "default");
}

#[test]
fn every_option_of_every_website() {
    change_every_option("web_player", "default");
}

fn row(id: &str, name: &str) -> PlayerRow {
    PlayerRow {
        id: id.into(),
        name: name.into(),
        kind: if id.starts_with("web:") || id.starts_with("new-web:") {
            "website".into()
        } else {
            "player".into()
        },
        shown: true,
        built_in: Some(true),
        ..Default::default()
    }
}

const LONG: &str =
    "An extraordinarily long player name that goes on and on past every column there is 長い長い";

fn many() -> Vec<PlayerRow> {
    let open = |mut r: PlayerRow| {
        r.running = true;
        r.title = Some("夜の船 เรือกลางคืน".into());
        r
    };
    let mut hidden = row("player:elisa", "Elisa");
    hidden.shown = false;
    let mut blocked = row("player:cmus", "cmus");
    blocked.blocked_option = Some("allowed_players".into());
    blocked.shown = false;
    let mut added = row("web:nts", "NTS Radio เพลง 🎧");
    added.built_in = Some(false);
    added.seen_since_start = Some(false);
    let mut fresh = open(row("new-player:bus:tauon", "Tauon"));
    fresh.shown = false;
    fresh.built_in = Some(false);
    vec![
        open(row("player:vlc", "VLC media player")),
        fresh,
        added,
        row("web:youtube_music", "YouTube Music"),
        row("player:long", LONG),
        hidden,
        blocked,
    ]
}

const OWN: &str =
    "[web_player.nts]\nname = \"NTS Radio เพลง 🎧\"\nmatch_patterns = [\"nts.live\"]\n";

#[test]
fn the_list_has_its_groups_and_filters() {
    let mut page = page_sized(OWN, many(), 700.0);
    for heading in ["Open now", "Added by you", "Websites", "Players"] {
        page.harness.get_by_role_and_label(Role::Label, heading);
    }
    page.harness
        .get_by_label("Greyed players are not on your allowed list.");
    let shown = |page: &Page, name: &str| {
        let label = format!("Show {name} on Discord");
        page.harness
            .query_by_role_and_label(Role::CheckBox, &label)
            .map(|n| n.accesskit_node().toggled())
    };
    assert_eq!(shown(&page, "VLC media player"), Some(Some(Toggled::True)));
    assert_eq!(shown(&page, "cmus"), Some(Some(Toggled::False)));
    let blocked = page
        .harness
        .get_by_role_and_label(Role::CheckBox, "Show cmus on Discord");
    assert!(blocked.accesskit_node().is_disabled());

    page.button("Only hidden players");
    assert!(shown(&page, "VLC media player").is_none());
    assert!(shown(&page, "Elisa").is_some());
    assert!(shown(&page, "cmus").is_some());
    page.button("Only shown players");
    assert!(shown(&page, "Elisa").is_none());
    assert!(shown(&page, "cmus").is_none());
    assert!(shown(&page, "VLC media player").is_some());
    page.button("Show all players");
    page.click(Role::CheckBox, "Show Elisa on Discord");
    page.click(Role::CheckBox, "Show VLC media player on Discord");
    let toggled: Vec<_> = page
        .actions
        .borrow()
        .iter()
        .filter_map(|a| match a {
            UiAction::TogglePlayer { id, shown } => Some((id.clone(), *shown)),
            _ => None,
        })
        .collect();
    assert_eq!(
        toggled,
        vec![("player:elisa".into(), true), ("player:vlc".into(), false)]
    );
    page.button("Allowed players");
    assert_eq!(page.harness.state().tab, Tab::Settings);
}

#[test]
fn the_keyboard_opens_a_player_and_comes_back() {
    let mut page = page_sized(OWN, many(), 700.0);
    page.harness
        .get_by_role_and_label(Role::Button, "VLC media player settings")
        .focus();
    page.harness.run();
    page.enter();
    page.harness.get_by_label("Player settings");
    assert_eq!(page.harness.state().players.previewed(), Some("player:vlc"));
    page.harness
        .get_by_role_and_label(Role::Button, "Every player")
        .focus();
    page.harness.run();
    page.harness.key_press(Key::Space);
    page.harness.run();
    page.harness
        .get_by_label("A player with its own setting keeps it.");
    assert!(page.harness.query_by_label("Show this player").is_none());
    page.harness
        .get_by_role_and_label(Role::Button, "Back to Players")
        .focus();
    page.harness.run();
    page.enter();
    page.harness.get_by_label("Open now");
    page.harness
        .get_by_role_and_label(Role::CheckBox, "Show Elisa on Discord")
        .focus();
    page.harness.run();
    page.harness.key_press(Key::Space);
    page.harness.run();
    assert!(page
        .actions
        .borrow()
        .iter()
        .any(|a| matches!(a, UiAction::TogglePlayer { id, shown: true } if id == "player:elisa")));
}

#[test]
fn a_new_player_is_turned_on_and_an_unseen_website_says_so() {
    let mut page = page_sized(OWN, many(), 700.0);
    page.button("Tauon settings");
    page.harness
        .get_by_label("Turn on Tauon to change its settings.");
    page.button("Turn on Tauon");
    let id = "new-player:bus:tauon".to_string();
    assert!(matches!(
        page.asked().as_slice(),
        [Action::TurnOn { id: asked, label, known }]
            if *asked == id && label == "Tauon" && known.contains(&"player:vlc".to_string())
    ));
    page.button("Back to Players");
    page.button("NTS Radio เพลง 🎧 settings");
    page.harness.get_by_label_contains("Not seen yet.");
    page.button("Set up the browser extension");
    assert!(page.actions.borrow().contains(&UiAction::OpenBrowserHelp));
}

#[test]
fn a_blocked_player_is_allowed_and_shown() {
    let mut page = page_sized("allowed_players = [\"vlc\"]\n", many(), 700.0);
    page.button("cmus settings");
    page.harness.get_by_label("Not on your allowed list");
    let own = page
        .harness
        .get_by_role_and_label(Role::CheckBox, "Show this player");
    assert_eq!(own.accesskit_node().toggled(), Some(Toggled::False));
    page.button("Allow cmus");
    let Some(Action::AllowAndShow { id, undo, .. }) = page.asked().pop() else {
        panic!("{:?}", page.asked());
    };
    assert_eq!(id, "player:cmus");
    assert!(undo.contains(&Change::set(&key("allowed_players"), json!(["vlc"]))));
}

#[test]
fn adding_says_what_is_missing_and_finds_what_is_there() {
    let mut page = page_sized(OWN, many(), 700.0);
    page.button("Add a player or website");
    page.harness
        .get_by_role_and_label(Role::Button, "Add Tauon");
    page.button("Add");
    page.harness.get_by_label("Type the name of the player.");
    page.button("Add a website");
    page.button("Add");
    page.harness.get_by_label("Paste a link to the site.");
    page.type_into("Web address", "radio");
    page.button("Add");
    page.harness
        .get_by_label("That is not a web address. Try something like nts.live.");
    page.type_into("Web address", "https://www.Example.org/live?x=1");
    page.button("Add");
    assert_eq!(
        page.asked().pop(),
        Some(Action::Add {
            name: "example.org".into(),
            website: true,
            target: "example.org".into(),
        })
    );
    page.answer(Reply::Added(Ok(store::Added {
        id: "web:nts".into(),
        already_exists: true,
    })));
    page.harness
        .get_by_label("NTS Radio เพลง 🎧 is already added");
    page.harness.get_by_label("Website settings");
    assert_eq!(page.harness.state().players.previewed(), Some("web:nts"));
}

#[test]
fn a_typed_pattern_is_tried_on_what_is_open() {
    let mut page = page_sized("", many(), 700.0);
    page.button("Add a player or website");
    page.button("Use tauon");
    page.harness.step();
    page.harness.step();
    let asked = Action::TestPattern {
        kind: "player",
        pattern: "tauon".into(),
    };
    assert!(page.asked().contains(&asked), "{:?}", page.asked());
    page.answer(Reply::Pattern {
        kind: "player",
        pattern: "tauon".into(),
        result: Ok(PatternTest {
            valid: true,
            matches: Vec::new(),
        }),
    });
    page.harness.get_by_label("No open player matches.");
    page.pick("How to compare", "regex");
    page.type_into("Text to compare", "(tauon");
    page.harness
        .get_by_label("The ( at character 1 is never closed.");
    page.button("Add )");
    assert!(page
        .harness
        .query_by_label_contains("never closed")
        .is_none());
}

#[test]
fn a_bad_picture_link_is_never_saved() {
    let mut page = page(&seeded("player", "vlc"));
    page.button("Old name settings");
    page.button("Change the player icon");
    for (link, said) in [
        (
            "/home/me/a.png",
            "This is a file on this computer, and Discord cannot use it.",
        ),
        (
            "https://example.com/a.svg",
            "This is an SVG picture. Discord takes PNG, JPEG, WebP, GIF and AVIF.",
        ),
        (
            "not a link",
            "This is not a web address. It starts with https://.",
        ),
    ] {
        page.type_into("Picture link", link);
        page.enter();
        page.harness.get_by_label(said);
        page.harness
            .get_by_role_and_label(Role::TextInput, "Picture link")
            .focus();
        page.harness.run();
    }
    assert!(page.asked().is_empty());
    let url = "https://example.invalid/a.png";
    page.type_into("Picture link", url);
    page.enter();
    page.answer(Reply::Picture {
        url: url.into(),
        result: Ok(PictureCheck {
            ok: false,
            error: Some("Could not resolve the picture link address.".into()),
        }),
    });
    assert!(page.apply().is_empty());
    page.button("Use anyway");
    page.wrote("player.vlc.icon", Some(url.into()));
}

#[test]
fn removing_an_added_entry_asks_first_and_can_be_undone() {
    let mut page = page(&seeded("web_player", "nts"));
    page.button("Old name settings");
    page.button("Remove Old name");
    assert!(page.asked().is_empty());
    page.button("Yes, remove Old name");
    let Some(Action::Remove { id, undoable, .. }) = page.asked().pop() else {
        panic!("{:?}", page.asked());
    };
    assert_eq!(id, "web:nts");
    assert!(undoable);
}

#[test]
fn undoing_a_removal_gives_back_the_file() {
    let seed = format!(
        "{SEED}\n# mine\n[web_player.nts] # header\nname = \"Old name\" # beside the key\n\
         # inside\nmatch_patterns = [\"nts.live\"]\n\n[web_player.after]\n\
         match_patterns = [\"after.example\"]\n"
    );
    let mut page = page(&seed);
    page.button("Old name settings");
    page.button("Remove Old name");
    page.button("Yes, remove Old name");
    let Some(Action::Remove {
        id,
        label,
        undoable,
    }) = page.asked().pop()
    else {
        panic!("{:?}", page.asked());
    };
    let result = remove_source_entry(&page.file, SourceKind::Website, "nts");
    page.answer(Reply::Removed {
        id,
        label,
        undoable,
        result,
    });
    assert_ne!(page.text(), seed);
    page.harness.get_by_label("Old name removed");
    page.button("Undo");
    page.apply();
    assert_eq!(page.text(), seed);
    page.harness.get_by_label("Undone");
}

#[test]
fn an_undo_that_cannot_be_done_says_so_and_changes_nothing() {
    let seed =
        format!("{SEED}[web_player.nts]\nname = \"Old name\"\nmatch_patterns = [\"nts.live\"]\n");
    let mut page = page(&seed);
    page.button("Old name settings");
    page.button("Remove Old name");
    page.button("Yes, remove Old name");
    let Some(Action::Remove {
        id,
        label,
        undoable,
    }) = page.asked().pop()
    else {
        panic!("{:?}", page.asked());
    };
    let result = remove_source_entry(&page.file, SourceKind::Website, "nts");
    page.answer(Reply::Removed {
        id,
        label,
        undoable,
        result,
    });
    std::fs::write(&page.file, &seed).unwrap();
    page.button("Undo");
    page.apply_refused();
    assert_eq!(page.text(), seed);
    page.harness.get_by_label_contains("could not be undone");
    assert!(page.harness.query_by_label("Undo").is_none());
}

#[test]
fn every_player_and_website_open_from_settings() {
    for (button, title) in [
        ("Every player", "Every player"),
        ("Every website", "Every website"),
    ] {
        let mut page = page("");
        page.click(Role::Tab, "Settings");
        page.button(button);
        assert_eq!(page.harness.state().tab, Tab::Players);
        page.harness.get_by_label(title);
    }
}

#[test]
fn nothing_leaves_a_narrow_or_wide_window() {
    for width in [480.0, 700.0, 1000.0] {
        let text = format!("{OWN}\n[player.long]\nname = \"{LONG}\"\nmatch_patterns = [\"{}\"]\nicon = \"https://example.com/{}.png\"\n", "x".repeat(200), "p".repeat(200));
        let mut page = page_sized(&text, many(), width);
        let inside = |page: &Page, what: &str| {
            let mut seen = 0;
            for node in page
                .harness
                .query_all(egui_kittest::kittest::by().predicate(|_| true))
            {
                let role = node.accesskit_node().role();
                if !matches!(
                    role,
                    Role::Button | Role::CheckBox | Role::TextInput | Role::ComboBox
                ) {
                    continue;
                }
                let rect = node.rect();
                let name = node.accesskit_node().label().unwrap_or_default();
                assert!(
                    rect.right() <= width + 0.5 && rect.left() >= -0.5,
                    "{what} at {width}: `{name}` spans {rect:?}"
                );
                seen += 1;
            }
            assert!(seen > 3, "{what}");
        };
        inside(&page, "list");
        page.button(&format!("{LONG} settings"));
        inside(&page, "settings");
        page.button("Back to Players");
        page.button("Add a player or website");
        inside(&page, "add");
        page.button("Add a website");
        inside(&page, "add website");
    }
}

#[test]
fn a_player_and_a_website_of_one_name_are_told_apart() {
    let players = vec![
        row("player:youtube_music", "YouTube Music"),
        row("web:youtube_music", "YouTube Music"),
    ];
    let mut page = page_sized("", players, 700.0);
    page.harness
        .get_by_role_and_label(Role::CheckBox, "Show YouTube Music (player) on Discord");
    page.button("YouTube Music (website) settings");
    page.harness.get_by_label("Website settings");
}

fn turned_on(label: &str, id: &str) -> Reply {
    Reply::TurnedOn {
        asked: format!("new-player:bus:{id}"),
        label: label.into(),
        known: vec!["player:vlc".into()],
        result: Ok(format!("player:{id}")),
    }
}

#[test]
fn what_was_just_added_can_be_undone() {
    let mut page = page_sized(OWN, many(), 700.0);
    page.button("Add a player or website");
    page.answer(turned_on("Tauon", "tauon"));
    page.answer(turned_on("Quod Libet", "quodlibet"));
    page.harness.get_by_label("Quod Libet added");
    page.button("Undo");
    assert_eq!(
        page.asked().pop(),
        Some(Action::Remove {
            id: "player:quodlibet".into(),
            label: "Quod Libet".into(),
            undoable: false,
        })
    );
}

#[test]
fn turning_on_an_entry_that_was_there_offers_no_undo() {
    let mut page = page_sized(OWN, many(), 700.0);
    page.button("Add a player or website");
    page.answer(turned_on("VLC media player", "vlc"));
    assert!(page.harness.query_by_label_contains("added").is_none());
    assert!(page.harness.query_by_label("Undo").is_none());
}

#[test]
fn a_block_the_app_does_not_know_is_still_said() {
    let mut rows = many();
    let mut odd = row("player:odd", "Odd one");
    odd.blocked_option = Some("something_new".into());
    rows.push(odd);
    let mut page = page_sized(OWN, rows, 700.0);
    page.harness
        .get_by_label("Your settings keep some greyed players off Discord.");
    let check = page
        .harness
        .get_by_role_and_label(Role::CheckBox, "Show Odd one on Discord");
    assert!(check.accesskit_node().is_disabled());
    page.button("Odd one settings");
    page.harness
        .get_by_label("Your settings keep this off Discord.");
}

#[test]
fn a_search_result_leads_to_the_settings_of_that_player() {
    for (typed, result, opened) in [
        ("vlc", "VLC media player settings", "Show this player"),
        ("nts", "NTS Radio เพลง 🎧 settings", "Show this website"),
    ] {
        let mut page = page_sized(OWN, many(), 700.0);
        page.harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
        page.harness.run();
        page.harness
            .get_by_label("Find a player or setting")
            .type_text(typed);
        page.harness.run();
        page.button(result);
        page.harness.get_by_role_and_label(Role::CheckBox, opened);
        assert!(!page.harness.state().search.open);
    }
}

#[test]
fn the_page_head_stays_while_the_settings_scroll() {
    let mut page = page_sized(OWN, many(), 700.0);
    page.harness.set_size(egui::vec2(700.0, 600.0));
    page.harness.run();
    page.button("VLC media player settings");
    let at = |page: &Page, role: Role, name: &str| {
        let node = page.harness.get_by_role_and_label(role, name);
        node.rect().top()
    };
    let (head, first) = (
        at(&page, Role::Button, "Back to Players"),
        at(&page, Role::CheckBox, "Show this player"),
    );
    page.harness.hover_at(egui::pos2(350.0, 500.0));
    page.harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -200.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Wheel,
        modifiers: Modifiers::default(),
    });
    page.harness.run();
    assert_eq!(at(&page, Role::Button, "Back to Players"), head);
    assert!(at(&page, Role::CheckBox, "Show this player") < first);
}

#[test]
fn the_filters_keep_their_words_at_every_width() {
    for width in [440.0, 480.0, 700.0, 1000.0] {
        let page = page_sized(OWN, many(), width);
        let mut whole = Vec::new();
        for shape in &page.harness.output().shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                if !text.galley.elided {
                    whole.push(text.galley.text().to_string());
                }
            }
        }
        for word in ["All", "Shown", "Hidden", "Add a player or website"] {
            assert!(whole.iter().any(|t| t == word), "{word} at {width}");
        }
        let rect = |name| {
            page.harness
                .get_by_role_and_label(Role::Button, name)
                .rect()
        };
        let add = rect("Add a player or website");
        assert!(!add.intersects(rect("Only hidden players")), "at {width}");
        assert!(add.right() <= width, "at {width}");
    }
}

#[test]
fn adding_what_is_there_drops_the_earlier_added_message() {
    let mut page = page_sized(OWN, many(), 700.0);
    for (id, already_exists) in [("web:radio", false), ("web:nts", true)] {
        page.button("Add a player or website");
        page.button("Add a website");
        page.type_into("Web address", "example.org");
        page.button("Add");
        page.answer(Reply::Added(Ok(store::Added {
            id: id.into(),
            already_exists,
        })));
        if !already_exists {
            page.harness.get_by_label("example.org added");
        }
    }
    assert!(page.harness.query_by_label("example.org added").is_none());
    page.harness
        .get_by_label("NTS Radio เพลง 🎧 is already added");
    assert!(page.harness.query_by_label("Undo").is_none());
}

#[test]
fn a_player_that_is_already_saved_opens_instead_of_being_added() {
    let mut page = page_sized(OWN, many(), 700.0);
    page.button("Add a player or website");
    page.button("Add a website");
    page.type_into("Web address", "example.org");
    page.button("Add");
    page.answer(Reply::Added(Ok(store::Added {
        id: "web:radio".into(),
        already_exists: false,
    })));
    page.harness.get_by_label("example.org added");
    page.button("Add a player or website");
    page.type_into("Text to compare", "vlc");
    page.harness.step();
    page.harness.step();
    page.answer(Reply::Pattern {
        kind: "player",
        pattern: "vlc".into(),
        result: Ok(PatternTest {
            valid: true,
            matches: vec![Matched {
                id: "player:vlc".into(),
                name: "VLC media player".into(),
            }],
        }),
    });
    let before = page.asked().len();
    page.button("Add");
    assert!(page.asked()[before..]
        .iter()
        .all(|a| !matches!(a, Action::Add { .. })));
    page.harness
        .get_by_label("VLC media player is already added");
    assert!(page.harness.query_by_label("example.org added").is_none());
    assert_eq!(page.harness.state().players.previewed(), Some("player:vlc"));
}

#[test]
fn a_pattern_for_every_player_says_so_and_is_still_added() {
    let mut page = page_sized(OWN, many(), 700.0);
    page.button("Add a player or website");
    page.type_into("Name on Discord", "Star");
    page.type_into("Text to compare", "*");
    page.harness.step();
    page.harness.step();
    page.answer(Reply::Pattern {
        kind: "player",
        pattern: "*".into(),
        result: Ok(PatternTest {
            valid: true,
            matches: vec![Matched {
                id: "player:vlc".into(),
                name: "VLC media player".into(),
            }],
        }),
    });
    page.harness.get_by_label("This matches every player.");
    page.button("Add");
    assert!(page.asked().contains(&Action::Add {
        name: "Star".into(),
        website: false,
        target: "*".into(),
    }));
}

fn break_and_mend(page: &mut Page) {
    let view = page.harness.state_mut();
    view.snapshot.config.broken = Some(BrokenConfig {
        message: "config.toml has a mistake".into(),
        line: Some(1),
        editable: false,
    });
    page.harness.run();
    page.harness.state_mut().snapshot.config.broken = None;
    page.harness.run();
}

#[test]
fn a_typed_name_and_picture_link_stay_over_a_mended_file() {
    let mut page = page(&seeded("player", "vlc"));
    page.button("Old name settings");
    page.type_into("Name", "Typed");
    page.button("Change the player icon");
    page.type_into("Picture link", "https://example.com/typed.png");
    page.enter();
    break_and_mend(&mut page);
    page.answer(Reply::Picture {
        url: "https://example.com/typed.png".into(),
        result: Ok(PictureCheck {
            ok: true,
            error: None,
        }),
    });
    assert!(page.apply().is_empty(), "nothing is saved by itself");
    let field = page
        .harness
        .get_by_role_and_label(Role::TextInput, "Picture link");
    assert_eq!(
        field.accesskit_node().value().as_deref(),
        Some("https://example.com/typed.png")
    );
    page.button("Save Name");
    assert_eq!(page.apply().len(), 1);
}

#[test]
fn a_mended_file_keeps_a_new_pattern_and_closes_the_edit_of_a_saved_one() {
    let mut page = page(&seeded("web_player", "nts"));
    page.button("Old name settings");
    page.button("Add an address");
    page.type_into("Text to compare", "typed.example");
    break_and_mend(&mut page);
    page.button("Add the pattern");
    assert_eq!(page.apply().len(), 1);

    page.button("Change the address old.example");
    page.type_into("Text to compare", "typed.example");
    break_and_mend(&mut page);
    assert!(page.harness.query_by_label("Save the pattern").is_none());
}
