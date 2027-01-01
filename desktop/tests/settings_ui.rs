//! The Settings page and the search, driven the way a person would.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use mprisence::appmenu::Status as AppMenuStatus;
use mprisence::web_bridge::{BridgeState, BridgeStatus, BrowserStatus};
use mprisence_desktop::app::{Tab, View};
use mprisence_desktop::model::{
    AppSnapshot, BrokenConfig, ServiceConnection, ServiceState, UiAction,
};
use mprisence_desktop::store::{key, read_file, Change, Settings};
use mprisence_desktop::uninstall::Outcome as UninstallOutcome;
use serde_json::json;

fn settings_from(text: &str) -> Settings {
    static FILES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = FILES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "mprisence-settings-ui-{}-{n}.toml",
        std::process::id()
    ));
    std::fs::write(&path, text).unwrap();
    let settings = read_file(&path);
    std::fs::remove_file(&path).unwrap();
    settings.unwrap()
}

fn snapshot(text: &str) -> AppSnapshot {
    let mut snap = AppSnapshot {
        connection: ServiceConnection::Running,
        state: Some(ServiceState {
            format: 1,
            config_writable: true,
            discord_connected: true,
            ..Default::default()
        }),
        settings: Some(settings_from(text)),
        login: Some(false),
        ..Default::default()
    };
    snap.config.path = "/home/user/.config/mprisence/config.toml".into();
    snap
}

fn browser(name: &str, state: BridgeState) -> BrowserStatus {
    BrowserStatus {
        browser: name.into(),
        state,
        manifest_path: format!("/tmp/{name}.json").into(),
        reason: None,
    }
}

fn bridge_snapshot(browsers: Vec<BrowserStatus>) -> AppSnapshot {
    let mut snap = snapshot("");
    snap.bridge = Some(BridgeStatus {
        browsers,
        error: None,
    });
    snap
}

type Actions = Rc<RefCell<Vec<UiAction>>>;

fn page(snap: AppSnapshot, tab: Tab) -> (Harness<'static, View>, Actions) {
    let mut view = View::new(snap);
    view.tab = tab;
    let actions = Actions::default();
    let recorded = actions.clone();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(700.0, 2400.0))
        .build_ui_state(
            move |ui, view: &mut View| {
                ui.ctx()
                    .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
                recorded.borrow_mut().extend(view.show(ui, Instant::now()));
            },
            view,
        );
    harness.run();
    (harness, actions)
}

fn writes(actions: &Actions) -> Vec<(u64, Vec<Change>)> {
    actions
        .borrow()
        .iter()
        .filter_map(|a| match a {
            UiAction::Write { ticket, changes } => Some((*ticket, changes.clone())),
            _ => None,
        })
        .collect()
}

fn search(harness: &mut Harness<'static, View>, words: &str) {
    harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.run();
    harness
        .get_by_label("Find a player or setting")
        .type_text(words);
    harness.run();
}

fn retype(harness: &mut Harness<'static, View>, label: &str, text: &str) {
    harness
        .get_by_role_and_label(Role::TextInput, label)
        .focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness
        .get_by_role_and_label(Role::TextInput, label)
        .type_text(text);
    harness.run();
}

fn click(harness: &mut Harness<'static, View>, role: Role, name: &str) {
    harness.get_by_role_and_label(role, name).click();
    harness.run();
}

/// Answers the write and reads `text` as the file.
fn saved(harness: &mut Harness<'static, View>, ticket: u64, text: &str) {
    let view = harness.state_mut();
    view.forms.written(ticket, Ok(None));
    view.snapshot.settings = Some(settings_from(text));
    view.forms.refreshed();
    harness.run();
}

const ALL_TIMES: &str = "interval = 1500\n";

#[test]
fn tabs_work_from_the_keyboard() {
    let (mut harness, _) = page(snapshot(""), Tab::Status);
    harness.get_by_role_and_label(Role::Tab, "Settings").focus();
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(harness.state().tab, Tab::Settings);
    harness.get_by_label("General");
    harness.get_by_role_and_label(Role::Tab, "Players").focus();
    harness.run();
    harness.key_press(Key::Space);
    harness.run();
    assert_eq!(harness.state().tab, Tab::Players);
    assert!(harness.query_by_label("General").is_none());
}

#[test]
fn the_page_has_every_setting_it_is_the_home_of() {
    let (harness, _) = page(snapshot(""), Tab::Settings);
    for name in [
        "Start mprisence at login",
        "Show a tray icon",
        "Hide new players until I turn them on",
        "Detect websites",
        "Shrink covers to fit 512 × 512 before upload",
        "Update as soon as something changes",
    ] {
        harness.get_by_role_and_label(Role::CheckBox, name);
    }
    for name in [
        "Open the settings file",
        "Restore defaults",
        "Set up",
        "Get the extension",
        "Show logs",
        "Cover sources",
        "Every player",
        "Allow only some",
        "Add to Names of cover files",
    ] {
        harness.get_by_role_and_label(Role::Button, name);
    }
    for name in [
        "Look for covers up to",
        "Space for saved covers",
        "Keep at most",
        "Check saved covers after",
        "Also check every",
    ] {
        harness.get_by_role_and_label(Role::TextInput, name);
    }
    assert!(harness.query_by_label("Check every").is_none());
}

#[test]
fn a_checkbox_writes_and_holds_the_new_value_until_the_next_read() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    click(&mut harness, Role::CheckBox, "Detect websites");
    let sent = writes(&actions);
    assert_eq!(
        sent[0].1,
        vec![Change::set(&key("web_player_enabled"), false)]
    );
    let shown = |harness: &Harness<'static, View>| {
        harness
            .get_by_role_and_label(Role::CheckBox, "Detect websites")
            .accesskit_node()
            .toggled()
    };
    assert_eq!(shown(&harness), Some(egui::accesskit::Toggled::False));
    harness.state_mut().forms.written(sent[0].0, Ok(None));
    harness.run();
    assert_eq!(shown(&harness), Some(egui::accesskit::Toggled::False));
    harness.get_by_label("Setting changed");
    click(&mut harness, Role::Button, "Undo");
    assert_eq!(
        writes(&actions)[1].1,
        vec![Change::reset(&key("web_player_enabled"))]
    );
}

#[test]
fn a_change_from_outside_shows_but_leaves_unsaved_text_alone() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    search(&mut harness, "first line");
    let field = harness.get_by_role_and_label(Role::MultilineTextInput, "First line");
    field.focus();
    harness.run();
    harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
    harness
        .get_by_role_and_label(Role::MultilineTextInput, "First line")
        .type_text("mine");
    harness.run();

    harness.state_mut().snapshot.settings = Some(settings_from(
        "[template]\ndetails = \"theirs\"\nstate = \"also theirs\"\n",
    ));
    harness.run();
    let shown = harness
        .get_by_role_and_label(Role::MultilineTextInput, "First line")
        .accesskit_node()
        .value();
    assert_eq!(shown.as_deref(), Some("mine"));
    assert!(writes(&actions).is_empty());

    click(&mut harness, Role::Button, "Cancel First line");
    let shown = harness
        .get_by_role_and_label(Role::MultilineTextInput, "First line")
        .accesskit_node()
        .value();
    assert_eq!(shown.as_deref(), Some("theirs"));
}

#[test]
fn search_finds_the_setting_of_one_player_and_changes_it_there() {
    let (mut harness, actions) = page(snapshot(""), Tab::Status);
    search(&mut harness, "vlc icon");
    harness.get_by_label("Settings for one player");
    let toggle = "VLC Media Player: Show the player icon on covers";
    click(&mut harness, Role::CheckBox, toggle);
    assert_eq!(
        writes(&actions)[0].1,
        vec![Change::set(&key("player.vlc.show_icon"), true)]
    );
    harness.get_by_role_and_label(Role::TextInput, "VLC Media Player: Player icon");
}

#[test]
fn search_reaches_settings_whose_page_is_not_built() {
    for (words, role, name) in [
        ("cover sources", Role::CheckBox, "ImgBB"),
        ("imgbb key", Role::Button, "Add ImgBB key"),
        ("otherwise", Role::ComboBox, "Otherwise say"),
        (
            "every website page title",
            Role::TextInput,
            "Every website: Page title",
        ),
    ] {
        let (mut harness, _) = page(snapshot(""), Tab::Status);
        search(&mut harness, words);
        if words.starts_with("every website") {
            assert!(harness.query_by_role_and_label(role, name).is_none());
            continue;
        }
        harness.get_by_role_and_label(role, name);
    }
    let (mut harness, _) = page(snapshot(""), Tab::Status);
    search(&mut harness, "zzzz");
    harness.get_by_label("Nothing matches “zzzz”.");
    harness.key_press(Key::Escape);
    harness.run();
    assert!(!harness.state().search.open);
}

#[test]
fn provider_order_is_written_as_one_list() {
    let (mut harness, actions) = page(snapshot(""), Tab::Status);
    search(&mut harness, "cover sources");
    click(&mut harness, Role::Button, "Try MusicBrainz earlier");
    assert_eq!(
        writes(&actions)[0].1,
        vec![Change::set(
            &key("cover.provider.provider"),
            json!(["musicbrainz", "catbox"])
        )]
    );
}

#[test]
fn a_read_only_file_greys_the_settings_but_not_login_or_tray() {
    let mut snap = snapshot("");
    snap.config.writable = false;
    snap.state.as_mut().unwrap().config_writable = false;
    let (harness, _) = page(snap, Tab::Settings);
    let disabled = |role, name| {
        harness
            .get_by_role_and_label(role, name)
            .accesskit_node()
            .is_disabled()
    };
    assert!(disabled(Role::CheckBox, "Detect websites"));
    assert!(disabled(Role::TextInput, "Keep at most"));
    assert!(disabled(Role::Button, "Restore defaults"));
    assert!(!disabled(Role::CheckBox, "Start mprisence at login"));
    assert!(!disabled(Role::CheckBox, "Show a tray icon"));
}

#[test]
fn defaults_are_restored_only_after_the_question() {
    let (mut harness, actions) = page(snapshot(ALL_TIMES), Tab::Settings);
    click(&mut harness, Role::Button, "Restore defaults");
    assert!(!actions.borrow().contains(&UiAction::RestoreDefaults));
    click(&mut harness, Role::Button, "Yes, restore defaults");
    assert!(actions.borrow().contains(&UiAction::RestoreDefaults));
    harness
        .state_mut()
        .restored(Ok("Defaults restored.".into()), true);
    harness.run();
    click(&mut harness, Role::Button, "Undo");
    assert!(actions.borrow().contains(&UiAction::UndoRestore));
}

#[test]
fn login_and_tray_are_asked_for_not_written_to_the_file() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    harness
        .get_by_role_and_label(Role::CheckBox, "Start mprisence at login")
        .click();
    click(&mut harness, Role::CheckBox, "Show a tray icon");
    let asked = actions.borrow();
    assert!(asked.contains(&UiAction::SetLogin(true)));
    assert!(asked.contains(&UiAction::SetTray(true)));
    drop(asked);
    assert!(writes(&actions).is_empty());
}

#[test]
fn a_change_to_how_it_updates_offers_a_restart() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    assert!(harness.query_by_label("Restart mprisence").is_none());
    harness.state_mut().snapshot.settings = Some(settings_from("event_driven = false\n"));
    harness.run();
    harness.get_by_role_and_label(Role::TextInput, "Check every");
    click(&mut harness, Role::Button, "Restart mprisence");
    assert!(actions.borrow().contains(&UiAction::RestartService));
}

#[test]
fn an_empty_allow_list_is_said_in_words_and_asks_before_it_empties_again() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    harness.get_by_label("All players and websites");
    click(&mut harness, Role::Button, "Allow only some");
    harness
        .get_by_role_and_label(Role::TextInput, "Text to compare")
        .type_text("vlc");
    harness.run();
    click(&mut harness, Role::Button, "Add the pattern");
    let sent = writes(&actions);
    assert_eq!(
        sent[0].1,
        vec![Change::set(&key("allowed_players"), json!(["vlc"]))]
    );

    saved(&mut harness, sent[0].0, "allowed_players = [\"vlc\"]\n");
    click(
        &mut harness,
        Role::Button,
        "Remove vlc from Allowed players",
    );
    assert_eq!(writes(&actions).len(), 1);
    click(&mut harness, Role::Button, "Allow all players");
    assert_eq!(
        writes(&actions)[1].1,
        vec![Change::reset(&key("allowed_players"))]
    );
}

#[test]
fn the_allowed_players_are_written_with_the_same_help_as_recognition() {
    let (mut harness, actions) = page(
        snapshot("allowed_players = [\"player:vlc\", \"*mpv*\"]\n"),
        Tab::Settings,
    );
    harness.get_by_label("Saved player is VLC Media Player");
    harness.get_by_label("Name contains mpv");
    click(
        &mut harness,
        Role::Button,
        "Change *mpv* in Allowed players",
    );
    harness.get_by_role_and_label(Role::ComboBox, "What to look at");
    harness.get_by_role_and_label(Role::ComboBox, "How to compare");
    retype(&mut harness, "Text to compare", "cmus");
    click(&mut harness, Role::Button, "Save the pattern");
    assert_eq!(
        writes(&actions)[0].1,
        vec![Change::set(
            &key("allowed_players"),
            json!(["player:vlc", "*cmus*"])
        )]
    );
}

#[test]
fn a_typed_number_is_saved_when_the_page_is_left() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    retype(&mut harness, "Keep at most", "99");
    click(&mut harness, Role::Tab, "Status");
    assert_eq!(
        writes(&actions)[0].1,
        vec![Change::set(&key("cover.cache.max_entries"), 99)]
    );

    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    retype(&mut harness, "Keep at most", "77");
    harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.run();
    harness.run();
    assert_eq!(
        writes(&actions)[0].1,
        vec![Change::set(&key("cover.cache.max_entries"), 77)]
    );
}

#[test]
fn a_saved_key_closes_its_input() {
    let (mut harness, actions) = page(snapshot(""), Tab::Status);
    search(&mut harness, "imgbb key");
    click(&mut harness, Role::Button, "Add ImgBB key");
    let input = harness.get_by_role_and_label(Role::PasswordInput, "ImgBB key");
    assert!(input.accesskit_node().is_focused(), "ready to type into");
    input.type_text("abc123");
    harness.run();
    click(&mut harness, Role::Button, "Save ImgBB key");
    let sent = writes(&actions);
    assert_eq!(
        sent[0].1,
        vec![Change::set(&key("cover.provider.imgbb.api_key"), "abc123")]
    );
    saved(
        &mut harness,
        sent[0].0,
        "[cover.provider.imgbb]\napi_key = \"abc123\"\n",
    );
    harness.get_by_label("Saved");
    harness.get_by_role_and_label(Role::Button, "Replace ImgBB key");
}

#[test]
fn a_failed_restore_is_said_on_the_page_that_asked() {
    let (mut harness, _) = page(snapshot(""), Tab::Status);
    harness
        .state_mut()
        .restored(Err("config.toml is read-only.".into()), false);
    harness.run();
    harness.get_by_label("config.toml is read-only.");
}

#[test]
fn undo_of_a_restore_goes_away_with_the_service_that_holds_it() {
    let (mut harness, _) = page(snapshot(""), Tab::Settings);
    harness
        .state_mut()
        .restored(Ok("Defaults restored.".into()), true);
    harness.run();
    harness.get_by_role_and_label(Role::Button, "Undo");
    harness.state_mut().snapshot.connection = ServiceConnection::Stopped;
    harness.run();
    assert!(harness.query_by_label("Undo").is_none());
}

#[test]
fn a_result_scrolls_to_its_row_on_the_settings_page() {
    for (words, result, row, role) in [
        (
            "tray",
            "Show Show a tray icon in Settings",
            "Show a tray icon",
            Role::CheckBox,
        ),
        (
            "as soon as",
            "Show Update as soon as something changes in Settings",
            "Update as soon as something changes",
            Role::CheckBox,
        ),
    ] {
        let (mut harness, _) = page(snapshot(""), Tab::Status);
        harness.set_size(egui::vec2(700.0, 420.0));
        search(&mut harness, words);
        click(&mut harness, Role::Button, result);
        assert_eq!(harness.state().tab, Tab::Settings);
        assert!(!harness.state().search.open);
        let at = harness.get_by_role_and_label(role, row).rect();
        assert!(at.top() > 0.0 && at.bottom() < 420.0, "{row} at {at:?}");
    }
}

const EVERY: &str = "Also check every";

fn shows(harness: &Harness<'static, View>, label: &str) -> String {
    let field = harness.get_by_role_and_label(Role::TextInput, label);
    field.accesskit_node().value().unwrap_or_default()
}

fn file_breaks(harness: &mut Harness<'static, View>) {
    harness.state_mut().snapshot.config.broken = Some(BrokenConfig {
        message: "config.toml has a syntax error on line 3".into(),
        line: Some(3),
        editable: false,
    });
    harness.run();
}

fn file_is_mended(harness: &mut Harness<'static, View>) {
    harness.state_mut().snapshot.config.broken = None;
    harness.state_mut().snapshot.config.writable = true;
    harness.run();
}

/// Goes to another page and back, which is when a typed number is saved.
fn leave_and_return(harness: &mut Harness<'static, View>) {
    for tab in ["Status", "Settings"] {
        click(harness, Role::Tab, tab);
    }
}

fn refuse(harness: &mut Harness<'static, View>, actions: &Actions, reason: &str) {
    let ticket = writes(actions).last().unwrap().0;
    let forms = &mut harness.state_mut().forms;
    forms.written(ticket, Err(reason.into()));
    harness.run();
}

#[test]
fn a_value_refused_by_a_broken_file_is_never_written_later() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    retype(&mut harness, EVERY, "13");
    harness.key_press(Key::Enter);
    harness.run();
    refuse(&mut harness, &actions, "config.toml has a syntax error");
    harness.get_by_label("config.toml has a syntax error");
    file_breaks(&mut harness);
    file_is_mended(&mut harness);
    assert_eq!(shows(&harness, EVERY), "13");
    assert!(harness
        .query_by_label("config.toml has a syntax error")
        .is_none());
    leave_and_return(&mut harness);
    assert_eq!(writes(&actions).len(), 1);
}

#[test]
fn a_refusal_stays_only_while_the_file_on_disk_is_untouched() {
    let file = std::env::temp_dir().join(format!("mprisence-mended-{}.toml", std::process::id()));
    std::fs::write(&file, "interval = 2000\n").unwrap();
    let mut snap = snapshot("");
    snap.config.path = file.display().to_string();
    let (mut harness, actions) = page(snap, Tab::Settings);
    let before = shows(&harness, EVERY);
    retype(&mut harness, EVERY, "13");
    harness.key_press(Key::Enter);
    harness.run();
    refuse(&mut harness, &actions, "That value is not allowed");
    leave_and_return(&mut harness);
    assert_eq!(shows(&harness, EVERY), "13");
    harness.get_by_label("That value is not allowed");

    std::fs::write(&file, "interval = 2000\n# mended\n").unwrap();
    harness.run();
    assert_ne!(before, "13");
    assert_eq!(shows(&harness, EVERY), "13");
    harness.get_by_label("Not saved yet. Press Enter to save.");
    assert!(harness
        .query_by_label("That value is not allowed")
        .is_none());
    leave_and_return(&mut harness);
    assert_eq!(writes(&actions).len(), 1);
    std::fs::remove_file(file).unwrap();
}

#[test]
fn a_value_typed_before_the_file_broke_stays_and_waits_to_be_saved() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    retype(&mut harness, EVERY, "13");
    file_breaks(&mut harness);
    leave_and_return(&mut harness);
    file_is_mended(&mut harness);
    assert_eq!(shows(&harness, EVERY), "13");
    harness.get_by_label("Not saved yet. Press Enter to save.");
    harness
        .get_by_role_and_label(Role::TextInput, EVERY)
        .focus();
    harness.run();
    leave_and_return(&mut harness);
    assert!(writes(&actions).is_empty());
    harness
        .get_by_role_and_label(Role::TextInput, EVERY)
        .focus();
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(writes(&actions).len(), 1);
}

#[test]
fn a_refused_value_is_tried_again_only_when_asked() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    retype(&mut harness, EVERY, "13");
    leave_and_return(&mut harness);
    refuse(&mut harness, &actions, "Permission denied");
    assert_eq!(shows(&harness, EVERY), "13");
    harness
        .get_by_role_and_label(Role::TextInput, EVERY)
        .focus();
    harness.run();
    leave_and_return(&mut harness);
    assert_eq!(writes(&actions).len(), 1);
    harness
        .get_by_role_and_label(Role::TextInput, EVERY)
        .focus();
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(writes(&actions).len(), 2);
}

#[test]
fn a_read_only_spell_and_a_stopped_service_clear_what_was_refused() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    let before = shows(&harness, EVERY);
    retype(&mut harness, EVERY, "13");
    leave_and_return(&mut harness);
    refuse(&mut harness, &actions, "Permission denied");
    harness.state_mut().snapshot.config.writable = false;
    harness.run();
    file_is_mended(&mut harness);
    assert_eq!(shows(&harness, EVERY), "13");
    leave_and_return(&mut harness);
    assert_eq!(writes(&actions).len(), 1);

    retype(&mut harness, EVERY, "14");
    leave_and_return(&mut harness);
    refuse(&mut harness, &actions, "mprisence did not answer");
    harness.state_mut().snapshot.connection = ServiceConnection::Stopped;
    harness.run();
    assert_eq!(shows(&harness, EVERY), before);
    assert!(harness.query_by_label("mprisence did not answer").is_none());
    assert_eq!(writes(&actions).len(), 2);
}

#[test]
fn a_typed_value_outlives_the_service_and_is_saved_on_leaving() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    retype(&mut harness, EVERY, "13");
    harness.state_mut().snapshot.connection = ServiceConnection::Stopped;
    harness.run();
    harness.state_mut().snapshot.connection = ServiceConnection::Running;
    harness.run();
    harness.state_mut().snapshot.settings = Some(settings_from("interval = 1500\n"));
    harness.run();
    assert_eq!(shows(&harness, EVERY), "13");
    leave_and_return(&mut harness);
    assert_eq!(writes(&actions).len(), 1);
}

#[test]
fn a_change_on_disk_wins_over_a_value_still_being_typed() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    retype(&mut harness, EVERY, "13");
    harness.state_mut().snapshot.settings = Some(settings_from("fallback_poll_interval = 7000\n"));
    harness.run();
    assert_eq!(shows(&harness, EVERY), "7");
    leave_and_return(&mut harness);
    assert!(writes(&actions).is_empty());
}

const BOX: &str = "Find a player or setting";

fn press(harness: &mut Harness<'static, View>, key: Key) {
    harness.key_press(key);
    harness.run();
}

fn box_has_the_keyboard(harness: &Harness<'static, View>) -> bool {
    harness
        .get_by_role_and_label(Role::TextInput, BOX)
        .is_focused()
}

/// Tabs from the first item of the header into the box.
fn tab_to_the_box(harness: &mut Harness<'static, View>) {
    harness.get_by_role_and_label(Role::Tab, "Status").focus();
    harness.run();
    for _ in 0..6 {
        if box_has_the_keyboard(harness) {
            return;
        }
        press(harness, Key::Tab);
    }
    panic!("the box was not reached");
}

#[test]
fn tabbing_through_the_header_reaches_the_page() {
    for (tab, role, first) in [
        (Tab::Settings, Role::CheckBox, "Start mprisence at login"),
        (Tab::Players, Role::Button, "Show all players"),
    ] {
        let (mut harness, _) = page(snapshot(""), tab);
        tab_to_the_box(&mut harness);
        assert!(!harness.state().search.open);
        press(&mut harness, Key::Tab);
        assert!(!harness.state().search.open);
        let reached = harness.get_by_role_and_label(role, first);
        assert!(reached.is_focused(), "{first}");
    }
}

#[test]
fn search_opens_on_typing_and_escape_gives_the_box_back() {
    let (mut harness, _) = page(snapshot(""), Tab::Settings);
    tab_to_the_box(&mut harness);
    harness
        .get_by_role_and_label(Role::TextInput, BOX)
        .type_text("tray");
    harness.run();
    assert!(harness.state().search.open);
    assert!(box_has_the_keyboard(&harness));
    press(&mut harness, Key::ArrowDown);
    let result = harness.get_by_role_and_label(Role::CheckBox, "Show a tray icon");
    assert!(result.is_focused());
    press(&mut harness, Key::Escape);
    assert!(!harness.state().search.open);
    assert!(box_has_the_keyboard(&harness));
    press(&mut harness, Key::Tab);
    assert!(harness
        .get_by_role_and_label(Role::CheckBox, "Start mprisence at login")
        .is_focused());
}

#[test]
fn a_click_down_or_the_shortcut_opens_the_search() {
    let (mut harness, _) = page(snapshot(""), Tab::Status);
    harness.get_by_role_and_label(Role::TextInput, BOX).click();
    harness.run();
    assert!(harness.state().search.open);
    press(&mut harness, Key::Escape);
    assert!(!harness.state().search.open && box_has_the_keyboard(&harness));

    press(&mut harness, Key::ArrowDown);
    assert!(harness.state().search.open);
    assert!(!box_has_the_keyboard(&harness));
    press(&mut harness, Key::Escape);

    harness.key_press_modifiers(Modifiers::COMMAND, Key::F);
    harness.run();
    assert!(harness.state().search.open && box_has_the_keyboard(&harness));
}

#[test]
fn a_typed_poll_time_is_at_least_a_tenth_of_a_second() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    retype(&mut harness, EVERY, "0.001");
    press(&mut harness, Key::Enter);
    harness.get_by_label("Not saved. Use a number of at least 0.1.");
    assert!(writes(&actions).is_empty());
    retype(&mut harness, EVERY, "0.1");
    press(&mut harness, Key::Enter);
    assert_eq!(
        writes(&actions)[0].1,
        vec![Change::set(&key("fallback_poll_interval"), 100)]
    );
}

#[test]
fn a_smaller_poll_time_written_by_hand_is_left_alone() {
    let (mut harness, actions) = page(snapshot("fallback_poll_interval = 1\n"), Tab::Settings);
    assert_eq!(shows(&harness, EVERY), "0.001");
    retype(&mut harness, EVERY, "0.001");
    press(&mut harness, Key::Enter);
    leave_and_return(&mut harness);
    assert!(harness
        .query_by_label("Not saved. Use a number of at least 0.1.")
        .is_none());
    assert!(writes(&actions).is_empty());
}

#[test]
fn a_checkbox_reset_sits_beside_its_words() {
    let (harness, _) = page(snapshot("web_player_enabled = false\n"), Tab::Settings);
    let words = harness
        .get_by_role_and_label(Role::Label, "Detect websites")
        .rect();
    let reset = harness
        .get_by_role_and_label(Role::Button, "Reset Detect websites")
        .rect();
    assert!(reset.left() - words.right() < 24.0, "{words:?} {reset:?}");
    assert!((reset.center().y - words.center().y).abs() < 6.0);
}

#[test]
fn a_typed_name_in_an_adder_stays_over_a_mended_file_until_added() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    retype(&mut harness, "Names of cover files", "poster");
    file_breaks(&mut harness);
    file_is_mended(&mut harness);
    leave_and_return(&mut harness);
    assert!(writes(&actions).is_empty());
    assert_eq!(shows(&harness, "Names of cover files"), "poster");
    click(&mut harness, Role::Button, "Add to Names of cover files");
    assert_eq!(writes(&actions).len(), 1);
}

#[test]
fn a_typed_hidden_value_stays_over_a_mended_file_until_saved() {
    for (words, input, setting) in [
        ("imgbb key", "ImgBB key", "cover.provider.imgbb.api_key"),
        (
            "catbox account",
            "Catbox account",
            "cover.provider.catbox.user_hash",
        ),
    ] {
        let (mut harness, actions) = page(snapshot(""), Tab::Status);
        search(&mut harness, words);
        harness
            .get_by_role_and_label(Role::Button, &format!("Add {input}"))
            .click();
        harness.run();
        harness
            .get_by_role_and_label(Role::PasswordInput, input)
            .type_text("fake123");
        harness.run();
        file_breaks(&mut harness);
        file_is_mended(&mut harness);
        assert!(writes(&actions).is_empty());
        harness
            .get_by_role_and_label(Role::Button, &format!("Save {input}"))
            .click();
        harness.run();
        assert_eq!(
            writes(&actions)[0].1,
            vec![Change::set(&key(setting), "fake123")]
        );
    }
}

#[test]
fn browser_setup_and_extension_help_are_separate_actions() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    harness.get_by_label("Helps when a website is missing or shows the wrong title.");
    click(&mut harness, Role::Button, "Set up");
    click(&mut harness, Role::Button, "Get the extension");
    assert!(actions.borrow().contains(&UiAction::SetUpBrowser));
    assert!(actions.borrow().contains(&UiAction::OpenBrowserHelp));
}

#[test]
fn a_ready_browser_has_the_ready_text_and_setup_again_button() {
    let snap = bridge_snapshot(vec![browser("Firefox", BridgeState::Ready)]);
    let (harness, _) = page(snap, Tab::Settings);
    harness.get_by_label(
        "Set up for Firefox, Chromium and Chrome. Restart your browser, then add the extension if you do not have it.",
    );
    harness.get_by_role_and_label(Role::Button, "Set up again");
}

#[test]
fn stale_then_unreadable_then_ready_is_the_status_priority() {
    let snap = bridge_snapshot(vec![
        browser("Firefox", BridgeState::Ready),
        browser("Chromium", BridgeState::Unreadable),
        browser("Google Chrome", BridgeState::Stale),
    ]);
    let (harness, _) = page(snap, Tab::Settings);
    harness.get_by_label("The browser connection points to a missing file. Set it up again.");
    harness.get_by_role_and_label(Role::Button, "Set up again");

    let snap = bridge_snapshot(vec![
        browser("Firefox", BridgeState::Ready),
        browser("Chromium", BridgeState::Unreadable),
        browser("Google Chrome", BridgeState::Unreadable),
    ]);
    let (harness, _) = page(snap, Tab::Settings);
    harness.get_by_label("Could not read the browser connection for Chromium. Set it up again.");
    assert!(harness
        .query_by_label("Could not read the browser connection for Google Chrome. Set it up again.")
        .is_none());
}

#[test]
fn a_setup_failure_wins_over_every_browser_state() {
    let mut snap = bridge_snapshot(vec![browser("Firefox", BridgeState::Ready)]);
    snap.bridge_setup_error = Some("permission denied".into());
    let (harness, _) = page(snap, Tab::Settings);
    harness.get_by_label("Could not set up the browser connection: permission denied");
    harness.get_by_role_and_label(Role::Button, "Set up again");
}

#[test]
fn a_problem_report_can_be_copied_opened_and_closed() {
    let (mut harness, actions) = page(snapshot(""), Tab::Settings);
    harness.get_by_label("Help");
    harness.get_by_role_and_label(Role::Label, "Logs");
    click(&mut harness, Role::Button, "Show logs");
    assert!(actions.borrow().contains(&UiAction::MakeProblemReport));

    harness.state_mut().open_problem_report();
    harness
        .state_mut()
        .problem_report_ready("mprisence 1.12.2, /usr/bin/mprisence-desktop\n".into());
    harness.run();
    assert_eq!(harness.query_all_by_label("Logs").count(), 2);
    harness.get_by_label(
        "Summary and recent warnings or errors. Read before sharing. It can contain file names and links.",
    );
    harness.get_by_label("mprisence 1.12.2, /usr/bin/mprisence-desktop\n");
    click(&mut harness, Role::Button, "Copy");
    harness.get_by_label("Copied. Paste it into your GitHub issue.");
    click(&mut harness, Role::Button, "Open folder");
    assert!(actions.borrow().contains(&UiAction::OpenLogsFolder));
    click(&mut harness, Role::Button, "Open GitHub");
    assert!(actions.borrow().contains(&UiAction::OpenGitHubIssue));
    click(&mut harness, Role::Button, "Close");
    assert!(harness.state().problem_report.is_none());

    harness.state_mut().open_problem_report();
    harness.run();
    harness.key_press(Key::Escape);
    harness.run();
    assert!(harness.state().problem_report.is_none());

    let mut view = View::new(snapshot(""));
    view.tab = Tab::Settings;
    view.open_problem_report();
    view.snapshot.status_message =
        Some("Could not open /tmp/state/mprisence: No such file or directory".into());
    let mut narrow = Harness::builder()
        .with_size(egui::vec2(480.0, 640.0))
        .build_ui_state(
            |ui, view: &mut View| {
                ui.ctx()
                    .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
                let _ = view.show(ui, Instant::now());
            },
            view,
        );
    narrow.run();
    let note = narrow.get_by_label(
        "Summary and recent warnings or errors. Read before sharing. It can contain file names and links.",
    );
    let bounds = note.rect();
    assert!(
        bounds.max.x <= 480.0 && bounds.height() > 20.0,
        "Logs note should wrap inside 480px window: {bounds:?}"
    );
    let labels = ["Copy", "Open folder", "Open GitHub", "Close"];
    let rects: Vec<_> = labels
        .iter()
        .map(|label| {
            (
                *label,
                narrow.get_by_role_and_label(Role::Button, label).rect(),
            )
        })
        .collect();
    for (label, rect) in &rects {
        assert!(
            rect.min.x >= 0.0 && rect.max.x <= 480.0 && rect.min.y >= 0.0 && rect.max.y <= 640.0,
            "{label} should fit inside 480x640 window: {rect:?}"
        );
    }
    for (i, (label_a, a)) in rects.iter().enumerate() {
        for (label_b, b) in &rects[i + 1..] {
            assert!(
                !a.shrink(0.5).intersects(b.shrink(0.5)),
                "{label_a} ({a:?}) overlaps {label_b} ({b:?})"
            );
        }
    }
    for pair in rects.windows(2) {
        let (label_a, a) = pair[0];
        let (label_b, b) = pair[1];
        let same_row = a.min.y < b.max.y && b.min.y < a.max.y;
        let ordered = if same_row {
            a.min.x < b.min.x
        } else {
            a.max.y <= b.min.y
        };
        assert!(
            ordered,
            "{label_a} ({a:?}) should come before {label_b} ({b:?})"
        );
    }
    narrow.get_by_label("Could not open /tmp/state/mprisence: No such file or directory");
}

#[test]
fn settings_search_finds_the_logs_button() {
    for query in ["logs", "report", "problem", "bug"] {
        let (mut harness, actions) = page(snapshot(""), Tab::Settings);
        search(&mut harness, query);
        click(&mut harness, Role::Button, "Show logs");
        assert!(
            actions.borrow().contains(&UiAction::MakeProblemReport),
            "{query}"
        );
    }
}

#[test]
fn the_app_menu_row_is_absent_outside_an_appimage() {
    let (harness, _) = page(snapshot(""), Tab::Settings);
    assert!(harness.query_by_label("App menu").is_none());
    assert!(harness
        .query_by_role_and_label(Role::Button, "Add mprisence")
        .is_none());
}

#[test]
fn the_app_menu_row_adds_and_removes_the_entry() {
    let mut snap = snapshot("");
    snap.app_menu = Some(AppMenuStatus::default());
    let (mut harness, actions) = page(snap, Tab::Settings);
    harness.get_by_label("App menu");
    harness.get_by_label("Lets you open mprisence from your app menu.");
    click(&mut harness, Role::Button, "Add mprisence");
    assert!(actions.borrow().contains(&UiAction::SetAppMenu(true)));

    let mut snap = snapshot("");
    snap.app_menu = Some(AppMenuStatus {
        installed: true,
        ..AppMenuStatus::default()
    });
    let (mut harness, actions) = page(snap, Tab::Settings);
    harness.get_by_label("mprisence is in your app menu.");
    click(&mut harness, Role::Button, "Remove from app menu");
    assert!(actions.borrow().contains(&UiAction::SetAppMenu(false)));
}

#[test]
fn the_app_menu_row_shows_the_failure_reason() {
    let mut snap = snapshot("");
    snap.app_menu = Some(AppMenuStatus {
        error: Some("another menu entry with this name already exists".into()),
        ..AppMenuStatus::default()
    });
    let (harness, _) = page(snap, Tab::Settings);
    harness.get_by_label(
        "Could not change the app menu: another menu entry with this name already exists",
    );
}

#[test]
fn a_foreign_app_menu_entry_shows_a_hint_and_no_button() {
    let mut snap = snapshot("");
    snap.app_menu = Some(AppMenuStatus {
        foreign: true,
        ..AppMenuStatus::default()
    });
    let (harness, _) = page(snap, Tab::Settings);
    harness.get_by_label("Your app menu already has another mprisence entry.");
    assert!(harness
        .query_by_role_and_label(Role::Button, "Add mprisence")
        .is_none());
    assert!(harness
        .query_by_role_and_label(Role::Button, "Remove from app menu")
        .is_none());
}

fn appimage_snapshot() -> AppSnapshot {
    let mut snap = snapshot("");
    snap.appimage = Some(
        std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "/tmp".into())
            .join("Apps/mprisence.AppImage"),
    );
    snap
}

#[test]
fn the_uninstall_row_is_only_present_for_an_appimage() {
    let (harness, _) = page(snapshot(""), Tab::Settings);
    assert!(harness.query_by_label("Uninstall mprisence").is_none());
    let (mut harness, actions) = page(appimage_snapshot(), Tab::Settings);
    harness.get_by_role_and_label(Role::Label, "Uninstall mprisence");
    click(&mut harness, Role::Button, "Uninstall mprisence");
    assert!(actions.borrow().contains(&UiAction::OpenUninstall));
}

#[test]
fn uninstall_cancel_and_escape_change_nothing() {
    let (mut harness, actions) = page(appimage_snapshot(), Tab::Settings);
    harness.state_mut().open_uninstall();
    harness.run();
    harness.get_by_label("Uninstall mprisence?");
    harness.get_by_label("Your settings are kept.");
    harness.get_by_label("~/Apps/mprisence.AppImage");
    assert!(harness
        .get_by_role_and_label(Role::Button, "Cancel")
        .is_focused());
    click(&mut harness, Role::Button, "Cancel");
    assert!(harness.state().uninstall.is_none());
    assert!(!actions.borrow().contains(&UiAction::Uninstall));

    harness.state_mut().open_uninstall();
    harness.run();
    harness.key_press(Key::Escape);
    harness.run();
    assert!(harness.state().uninstall.is_none());
    assert!(!actions.borrow().contains(&UiAction::Uninstall));
}

#[test]
fn uninstall_enter_requires_the_uninstall_button_focus() {
    let (mut harness, actions) = page(appimage_snapshot(), Tab::Settings);
    harness.state_mut().open_uninstall();
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert!(!actions.borrow().contains(&UiAction::Uninstall));

    harness.state_mut().open_uninstall();
    harness.run();
    harness
        .get_by_role_and_label(Role::Button, "Uninstall")
        .focus();
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert!(actions.borrow().contains(&UiAction::Uninstall));
}

#[test]
fn uninstall_failures_are_visible_and_can_be_retried() {
    let (mut harness, _) = page(appimage_snapshot(), Tab::Settings);
    harness.state_mut().open_uninstall();
    harness
        .state_mut()
        .uninstall_finished(UninstallOutcome::Failed {
            reasons: vec!["first failed".into(), "second failed".into()],
        });
    harness.run();
    harness.get_by_label("Could not finish: first failed");
    harness.get_by_label("second failed");
    harness.get_by_label("The AppImage was not deleted.");
    assert!(harness.state_mut().begin_uninstall());

    harness
        .state_mut()
        .uninstall_finished(UninstallOutcome::TrashFailed {
            reason: "gio refused".into(),
            path: std::path::PathBuf::from("/tmp/mprisence.AppImage"),
        });
    harness.run();
    harness.get_by_label(
        "mprisence is turned off, but the file could not be moved to the trash. Delete it yourself:",
    );
    harness.get_by_label("/tmp/mprisence.AppImage");
    assert!(harness.query_by_label("gio refused").is_none());
    harness.get_by_role_and_label(Role::Button, "Close");
    assert!(harness
        .query_by_role_and_label(Role::Button, "Uninstall")
        .is_none());
}

#[test]
fn a_successful_uninstall_closes_the_dialog() {
    let (mut harness, _) = page(appimage_snapshot(), Tab::Settings);
    harness.state_mut().open_uninstall();
    harness
        .state_mut()
        .uninstall_finished(UninstallOutcome::Closed);
    harness.run();
    assert!(harness.state().uninstall.is_none());
}
