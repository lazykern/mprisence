//! Editing from the card, driven the way a person would.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use egui::accesskit::{Role, Toggled};
use egui::{Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use mprisence::template::{render_preview_lines, sample_context_for_player};
use mprisence_desktop::app::card::{preview, Part};
use mprisence_desktop::app::players::backend::{self, PictureCheck};
use mprisence_desktop::app::{Tab, View};
use mprisence_desktop::model::{
    ActivityInfo, AppSnapshot, BrokenConfig, PlayerIcon, PlayerRow, ServiceConnection,
    ServiceState, UiAction,
};
use mprisence_desktop::store::{self, read_file, Settings};

type Actions = Rc<RefCell<Vec<UiAction>>>;

fn activity(id: &str, name: &str) -> ActivityInfo {
    ActivityInfo {
        player_id: id.into(),
        player_name: name.into(),
        activity_type: "listening".into(),
        details: "夜に駆ける".into(),
        state: "YOASOBI".into(),
        large_text: "THE BOOK (2021)".into(),
        position_ms: Some(98_000),
        duration_ms: Some(261_000),
        playback_state: "playing".into(),
        ..Default::default()
    }
}

fn playing() -> AppSnapshot {
    let players = [("player:vlc", "VLC"), ("player:strawberry", "Strawberry")];
    let mut snap = AppSnapshot {
        connection: ServiceConnection::Running,
        state: Some(ServiceState {
            format: 1,
            config_writable: true,
            discord_connected: true,
            activities: players.map(|(id, name)| activity(id, name)).to_vec(),
            ..Default::default()
        }),
        state_fetched_at: Some(Instant::now()),
        players: players
            .map(|(id, name)| PlayerRow {
                id: id.into(),
                name: name.into(),
                kind: "player".into(),
                shown: true,
                running: true,
                ..Default::default()
            })
            .to_vec(),
        ..Default::default()
    };
    snap.config.writable = true;
    snap
}

fn harness(snap: AppSnapshot, width: f32) -> (Harness<'static, View>, Actions) {
    let actions = Actions::default();
    let recorded = actions.clone();
    let mut harness = Harness::builder()
        .with_size(egui::vec2(width, 3000.0))
        .with_max_steps(16)
        .build_ui_state(
            move |ui, view: &mut View| {
                ui.ctx()
                    .set_missing_glyph_policy(egui::MissingGlyphPolicy::Tofu);
                recorded.borrow_mut().extend(view.show(ui, Instant::now()));
            },
            View::new(snap),
        );
    harness.run();
    (harness, actions)
}

/// Answers what the panel asks to have rendered, with the engine itself.
fn answer(harness: &mut Harness<'static, View>, actions: &Actions) {
    for _ in 0..8 {
        harness.run();
        let asked: Vec<_> = actions
            .borrow_mut()
            .extract_if(.., |a| {
                matches!(
                    a,
                    UiAction::Card(_) | UiAction::Players(backend::Action::CheckPicture { .. })
                )
            })
            .collect();
        if asked.is_empty() {
            return;
        }
        for action in asked {
            let card = &mut harness.state_mut().card;
            match action {
                UiAction::Card(action) => card.reply(preview::run(None, action)),
                UiAction::Players(action) => match backend::run(None, action) {
                    backend::Reply::Picture { url, result } => card.picture_checked(&url, &result),
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            }
        }
    }
    panic!("previews are asked for again and again");
}

/// A config file in its own folder, which goes with it and its lock.
struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

fn settings_from(text: &str) -> (Scratch, Settings) {
    static FILES: AtomicUsize = AtomicUsize::new(0);
    let n = FILES.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("mprisence-card-ui-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = Scratch(dir.join("config.toml"));
    std::fs::write(&*path, text).unwrap();
    let settings = read_file(&path).unwrap();
    (path, settings)
}

/// The page over a real file, which every write it emits goes to.
struct Page {
    harness: Harness<'static, View>,
    actions: Actions,
    config: Scratch,
}

const FILE: &str = "# mine\n[template] # words\ndetails = \"{{{title}}}\" # first\nstate = \"{{{artist_display}}}\" # second\n";

impl Page {
    fn new(file: &str, part: Part) -> Self {
        Self::with(playing(), file, part)
    }

    fn with(mut snap: AppSnapshot, file: &str, part: Part) -> Self {
        let (config, settings) = settings_from(file);
        snap.settings = Some(settings);
        let (mut harness, actions) = harness(snap, 700.0);
        answer(&mut harness, &actions);
        harness
            .get_by_role_and_label(Role::Button, &part.change_label())
            .click();
        answer(&mut harness, &actions);
        Self {
            harness,
            actions,
            config,
        }
    }

    fn click(&mut self, role: Role, label: &str) {
        self.harness.get_by_role_and_label(role, label).click();
        self.settle();
    }

    fn button(&mut self, label: &str) {
        self.click(Role::Button, label);
    }

    /// Writes what the page asked for and reads the file again.
    fn settle(&mut self) {
        answer(&mut self.harness, &self.actions);
        let writes: Vec<_> = self
            .actions
            .borrow_mut()
            .extract_if(.., |a| {
                matches!(a, UiAction::Write { .. } | UiAction::Undo { .. })
            })
            .collect();
        for action in writes {
            let (ticket, result) = match action {
                UiAction::Write { ticket, changes } => {
                    (ticket, store::write(None, &self.config, &changes))
                }
                UiAction::Undo {
                    ticket,
                    token,
                    changes,
                } => (
                    ticket,
                    store::undo(None, &self.config, &token, &changes).map(|_| None),
                ),
                _ => unreachable!(),
            };
            let view = self.harness.state_mut();
            view.forms.written(ticket, result);
            view.snapshot.settings = Some(read_file(&self.config).unwrap());
            view.forms.refreshed();
        }
        answer(&mut self.harness, &self.actions);
    }

    fn file(&self) -> String {
        std::fs::read_to_string(&*self.config).unwrap()
    }

    fn template(&self, key: &str) -> String {
        let table: toml::Table = toml::from_str(&self.file()).unwrap();
        table["template"][key].as_str().unwrap().to_string()
    }

    fn comments_kept(&self) {
        for comment in ["# mine", "# words", "# first", "# second"] {
            assert!(self.file().contains(comment), "{}", self.file());
        }
    }

    fn field<'a>(&'a mut self, label: &'a str) -> egui_kittest::Node<'a> {
        let role = if label.ends_with("code") {
            Role::MultilineTextInput
        } else if label.ends_with("key") || label.ends_with("account") {
            Role::PasswordInput
        } else {
            Role::TextInput
        };
        self.harness.get_by_role_and_label(role, label)
    }

    fn type_into(&mut self, label: &str, text: &str) {
        self.field(label).focus();
        self.settle();
        self.harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
        if text.is_empty() {
            self.harness.key_press(Key::Backspace);
        } else {
            self.field(label).type_text(text);
        }
        self.settle();
    }
}

#[test]
fn another_track_shows_on_the_card_until_the_line_is_left() {
    for width in [1000.0, 480.0] {
        let (_, settings) = settings_from(FILE);
        let mut snap = playing();
        snap.settings = Some(settings);
        let (mut harness, actions) = harness(snap, width);
        answer(&mut harness, &actions);
        harness
            .get_by_role_and_label(Role::Button, &Part::First.change_label())
            .click();
        answer(&mut harness, &actions);
        harness
            .get_by_role_and_label(Role::Button, "Pieces")
            .click();
        answer(&mut harness, &actions);
        harness.get_by_label("With other tracks");
        harness
            .get_by_role_and_label(Role::Button, "Few details: track_07")
            .click();
        answer(&mut harness, &actions);
        harness.get_by_label("Example: Few details");
        harness
            .get_by_role_and_label(Role::Button, "Ready-made")
            .click();
        answer(&mut harness, &actions);
        assert!(harness.query_by_label("Example: Few details").is_none());
        assert!(harness.query_by_label("With other tracks").is_none());
    }
}

#[test]
fn the_third_line_is_written_from_its_code() {
    let mut page = Page::new(FILE, Part::Third);
    page.button("Code");
    page.type_into("Third line code", "{{{year}}}");
    page.button("Save");
    assert_eq!(page.template("large_text"), "{{{year}}}");
    page.comments_kept();
}

#[test]
fn a_mistake_in_a_file_that_still_reads_can_be_saved_over() {
    for (editable, expected) in [(true, "{{{title}}}"), (false, "{{#if title}}")] {
        let file = FILE.replace("{{{title}}}", "{{#if title}}");
        let mut snap = playing();
        snap.config.broken = Some(BrokenConfig {
            message: "config.toml has a mistake in details".into(),
            line: Some(3),
            editable,
        });
        let mut page = Page::with(snap, &file, Part::First);
        if editable {
            page.type_into("First line code", "{{{title}}}");
            page.button("Save");
        }
        assert_eq!(page.template("details"), expected);
    }
}

#[test]
fn a_ready_made_choice_is_written() {
    let mut page = Page::new(FILE, Part::First);
    page.click(Role::RadioButton, "Album: Sample Album");
    assert_eq!(page.template("details"), "{{{album}}}");
    page.comments_kept();
}

#[test]
fn a_separate_line_is_written_for_one_player_and_removed_again() {
    let mut page = Page::new(FILE, Part::Second);
    page.button("Only VLC");
    page.button("Write a separate line");
    page.harness.get_by_label("Use the line for every player");
    assert_eq!(
        page.template("state"),
        "{{#if (eq player_id \"player:vlc\")}}{{{artist_display}}}{{else}}{{{artist_display}}}{{/if}}"
    );
    page.click(Role::RadioButton, "Album: Sample Album");
    assert_eq!(
        page.template("state"),
        "{{#if (eq player_id \"player:vlc\")}}{{{album}}}{{else}}{{{artist_display}}}{{/if}}"
    );
    page.button("Every player");
    page.harness.get_by_label("VLC has its own line.");
    page.button("Only VLC");
    page.button("Use the line for every player");
    assert_eq!(page.template("state"), "{{{artist_display}}}");
    page.comments_kept();
}

#[test]
fn a_line_that_cannot_be_split_is_never_written() {
    for (text, said) in [
        ("{{#if title}}", "Fix it before saving"),
        ("{{nohelper title}}", "Fix it before saving"),
        ("{{uper title}}", "Fix it before saving"),
        (
            "{{#if nope}}{{#if (regex_is_match pattern='(' on=title)}}{{/if}}{{/if}}",
            "regular expression is not valid",
        ),
        ("{{{title}}} \\", "split by hand"),
    ] {
        let file = FILE.replace("{{{title}}}", &text.replace('\\', "\\\\"));
        let mut page = Page::new(&file, Part::First);
        page.button("Only VLC");
        assert!(
            page.harness
                .query_by_label("Write a separate line")
                .is_none(),
            "{text}"
        );
        page.harness.get_by_label_contains(said);
        assert_eq!(page.file(), file, "{text}");
    }
}

#[test]
fn the_video_switch_leaves_a_line_with_a_mistake_alone() {
    for text in ["{{#if title}}", "{{uper title}}", "x \\", "x {"] {
        let file = FILE.replace("{{{artist_display}}}", &text.replace('\\', "\\\\"));
        let mut page = Page::new(&file, Part::First);
        for _ in 0..3 {
            page.click(Role::CheckBox, "Use show and episode for video files");
        }
        assert_eq!(page.file(), file, "{text}");
    }
}

#[test]
fn a_players_own_line_cannot_end_in_a_way_that_runs_into_the_split() {
    for typed in ["x \\", "x {"] {
        let mut page = Page::new(FILE, Part::Second);
        page.button("Only VLC");
        page.button("Write a separate line");
        let before = page.file();
        page.button("Code");
        page.type_into("Second line code", typed);
        page.harness
            .get_by_label_contains("cannot end with a backslash or {");
        page.button("Save");
        assert_eq!(page.file(), before, "{typed}");
    }
}

#[test]
fn clicking_twice_for_a_separate_line_writes_it_once() {
    let mut page = Page::new(FILE, Part::Second);
    page.button("Only VLC");
    let button = page
        .harness
        .get_by_role_and_label(Role::Button, "Write a separate line");
    button.click();
    button.click();
    page.settle();
    assert_eq!(
        page.template("state"),
        "{{#if (eq player_id \"player:vlc\")}}{{{artist_display}}}{{else}}{{{artist_display}}}{{/if}}"
    );
}

#[test]
fn the_video_switch_covers_both_lines() {
    let mut page = Page::new(FILE, Part::First);
    let switch = "Use show and episode for video files";
    page.click(Role::CheckBox, switch);
    assert_eq!(
        page.template("details"),
        "{{#if anitomy}}{{{anitomy.title}}}{{else}}{{{title}}}{{/if}}"
    );
    assert_eq!(
        page.template("state"),
        "{{#if anitomy.episode}}Episode {{{anitomy.episode}}}{{else}}{{{artist_display}}}{{/if}}"
    );
    page.click(Role::CheckBox, switch);
    assert_eq!(page.template("details"), "{{{title}}}");
    page.comments_kept();
}

#[test]
fn code_is_saved_only_on_save_and_survives_updates() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "{{{album}}} ไทย ✨");
    assert_eq!(page.template("details"), "{{{title}}}");
    page.harness.get_by_label("Not saved");
    assert!(
        page.harness
            .query_all_by_label("Sample Album ไทย ✨")
            .count()
            >= 1
    );
    let state = page.harness.state_mut().snapshot.state.as_mut().unwrap();
    state.activities[0].details = "Next song".into();
    page.settle();
    page.button("Back");
    page.button("Change first line");
    page.button("Save");
    assert_eq!(page.template("details"), "{{{album}}} ไทย ✨");
    page.comments_kept();
}

#[test]
fn cancel_drops_the_draft() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "other");
    page.button("Cancel");
    assert!(page.harness.query_by_label("Not saved").is_none());
    assert_eq!(page.template("details"), "{{{title}}}");
}

#[test]
fn a_mistake_says_where_and_cannot_be_saved() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "ab {{{title}}");
    page.harness
        .get_by_label("Line 1, character 4: {{{ is never closed. Fix it before saving.");
    let save = page.harness.get_by_role_and_label(Role::Button, "Save");
    assert!(save.accesskit_node().is_disabled());
    page.button("Close it with }}}");
    page.button("Save");
    assert_eq!(page.template("details"), "ab {{{title}}}");
}

#[test]
fn an_unknown_helper_in_a_branch_not_taken_cannot_be_saved() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into(
        "First line code",
        "{{#if nothing}}{{#if (eqq title \"a\")}}x{{/if}}{{/if}}",
    );
    let save = page.harness.get_by_role_and_label(Role::Button, "Save");
    assert!(save.accesskit_node().is_disabled());
}

#[test]
fn an_unknown_name_offers_the_close_one() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "{{{titel}}}");
    page.harness
        .get_by_label("There is no value called titel, so it stays empty.");
    page.button("Use title");
    page.harness.get_by_label("First line code");
    assert!(page.harness.query_by_label("Not saved").is_none());
}

#[test]
fn a_value_goes_where_the_cursor_is() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "ก✨|");
    page.harness.key_press(Key::ArrowLeft);
    page.settle();
    page.button("Insert Album");
    page.button("Save");
    assert_eq!(page.template("details"), "ก✨{{{album}}}|");
}

#[test]
fn undo_leaves_a_later_hand_edit_of_the_same_line() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "SAVED");
    page.button("Save");
    page.edit_by_hand("\"SAVED\"", "\"HAND\"");
    page.button("Undo");
    assert_eq!(page.template("details"), "HAND");
    page.harness.get_by_label(
        "This could not be undone, because template.details changed in config.toml since.",
    );
}

#[test]
fn a_helper_without_its_value_is_said_plainly() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "{{len}}");
    page.harness
        .get_by_label_contains("len needs a value. Fix it before saving.");
}

#[test]
fn a_trailing_line_break_is_not_shown_in_your_own_line() {
    let file = FILE.replace("\"{{{title}}}\"", "\"\"\"{{{album}}} x\\n\"\"\"");
    let page = Page::new(&file, Part::First);
    page.harness
        .get_by_role_and_label(Role::RadioButton, "Your own line: Sample Album x");
}

#[test]
fn typing_while_a_close_save_waits_is_not_lost() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "SAVED");
    page.ask_and_hang();
    page.harness
        .get_by_role_and_label(Role::Button, "Save and close")
        .click();
    for _ in 0..4 {
        page.harness.step();
    }
    page.field("First line code").focus();
    page.harness.step();
    page.field("First line code").type_text(" LATER");
    page.harness.step();
    page.settle();
    assert!(page.asks());
    assert_eq!(page.template("details"), "SAVED");
    page.button("Keep the window open");
    assert!(page.code_shows().contains("LATER"));
}

#[test]
fn a_panel_follows_its_player_to_the_new_id() {
    let mut snap = playing();
    for act in &mut snap.state.as_mut().unwrap().activities {
        if act.player_id == "player:vlc" {
            act.player_id = "new-player:bus:vlc".into();
        }
    }
    let file = format!("{FILE}[player.vlc]\nignore = false\n");
    let mut page = Page::with(snap, &file, Part::Name);
    page.harness
        .get_by_role_and_label(Role::Button, "Turn on VLC");
    let view = page.harness.state_mut();
    view.player_renamed("new-player:bus:vlc", "player:vlc");
    view.snapshot.state = playing().state;
    page.settle();
    assert!(page.harness.query_by_label("Turn on VLC").is_none());
    page.field("Name");
}

#[test]
fn a_closed_players_line_is_removed_from_the_card() {
    let own = "{{#if (eq player_id \\\"player:mpv\\\")}}x{{else}}{{{title}}}{{/if}}";
    let file = FILE.replace("{{{title}}}", own);
    let mut page = Page::new(&file, Part::First);
    page.button("Every player");
    page.harness.get_by_label("mpv has its own line.");
    page.button("Remove the line for mpv");
    assert_eq!(page.template("details"), "{{{title}}}");
    page.button("Undo");
    assert!(page.template("details").contains("player:mpv"));
    page.comments_kept();
}

#[test]
fn the_close_question_says_why_it_cannot_save() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "{{len}}");
    page.ask_to_close();
    page.harness.get_by_label("len needs a value");
    page.button("Keep the window open");

    page.type_into("First line code", "mine");
    page.edit_by_hand("\"{{{title}}}\"", "\"theirs\"");
    page.ask_to_close();
    page.harness.get_by_label("Changed in config.toml");
    page.button("Keep the window open");

    page.harness.state_mut().snapshot.config.writable = false;
    page.settle();
    page.ask_to_close();
    page.harness.get_by_label("config.toml cannot be written.");
    assert!(page.harness.query_by_label("Save and close").is_none());
}

#[test]
fn a_conflict_keeps_the_letters_of_the_player_name() {
    let mut page = Page::new(FILE, Part::Second);
    page.button("Only VLC");
    page.button("Write a separate line");
    page.button("Code");
    page.type_into("Second line code", "mine");
    page.edit_by_hand("{{{artist_display}}}{{else}}", "theirs{{else}}");
    page.harness
        .get_by_label("The second line for VLC changed in config.toml.");
}

#[test]
fn undo_does_not_read_as_a_change_on_disk() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "SAVED");
    page.button("Save");
    page.type_into("First line code", "NEWER");
    page.button("Undo");
    assert_eq!(page.template("details"), "{{{title}}}");
    assert_eq!(page.code_shows(), "NEWER");
    assert!(page
        .harness
        .query_by_label_contains("changed in config.toml")
        .is_none());
    page.button("Save");
    assert_eq!(page.template("details"), "NEWER");
}

#[test]
fn pieces_add_move_and_remove() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Value: Title");
    page.button("Add separator");
    assert_eq!(
        page.template("details"),
        "{{{title}}}{{#if (and title false)}}, {{/if}}"
    );
    page.button("Add value");
    page.button("Insert Album");
    assert_eq!(
        page.template("details"),
        "{{{title}}}{{#if (and title album)}}, {{/if}}{{{album}}}"
    );
    page.button("Move earlier");
    page.button("Remove this piece");
    assert_eq!(
        page.template("details"),
        "{{{title}}}{{#if (and title false)}}, {{/if}}"
    );
    page.comments_kept();
}

#[test]
fn text_typed_in_a_piece_is_saved_when_the_field_is_left() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Add text");
    page.type_into("Text", " live");
    assert_eq!(page.template("details"), "{{{title}}}text");
    page.harness.key_press(Key::Tab);
    page.settle();
    assert_eq!(page.template("details"), "{{{title}}} live");
}

#[test]
fn a_line_pieces_cannot_show_leads_to_code() {
    let mut page = Page::new("[template]\ndetails = \"{{len artists}}\"\n", Part::First);
    page.button("Pieces");
    page.harness.get_by_label("Pieces cannot show this line.");
    page.button("Open in Code");
    page.harness.get_by_label("First line code");
}

fn part(harness: &Harness<'static, View>) -> Option<Part> {
    harness.state().card.open.as_ref().map(|o| o.part)
}

#[test]
fn each_part_opens_its_panel_and_back_returns() {
    for width in [480.0, 700.0, 1000.0] {
        let (mut harness, _) = harness(playing(), width);
        for wanted in [
            Part::Name,
            Part::First,
            Part::Second,
            Part::Third,
            Part::Cover,
            Part::Time,
            Part::Friends,
        ] {
            harness
                .get_by_role_and_label(Role::Button, &wanted.change_label())
                .click();
            harness.run();
            assert_eq!(part(&harness), Some(wanted), "{width}");
            harness.get_by_role_and_label(Role::Button, "Back").click();
            harness.run();
            assert_eq!(part(&harness), None);
            harness.get_by_label("Open now");
        }
    }
}

#[test]
fn a_part_that_is_not_on_the_card_still_opens() {
    let (mut harness, _) = harness(playing(), 700.0);
    harness
        .get_by_role_and_label(Role::Button, "Change player icon")
        .click();
    harness.run();
    assert_eq!(part(&harness), Some(Part::Icon));
}

#[test]
fn parts_open_from_the_keyboard_and_back_takes_the_focus() {
    let (mut harness, _) = harness(playing(), 700.0);
    harness
        .get_by_role_and_label(Role::Button, "Change second line")
        .focus();
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(part(&harness), Some(Part::Second));
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(part(&harness), None);
}

#[test]
fn the_panel_stays_with_its_player_when_it_stops() {
    let (mut harness, _) = harness(playing(), 700.0);
    harness
        .get_by_role_and_label(Role::Button, "Change first line")
        .click();
    harness.run();
    let state = harness.state_mut().snapshot.state.as_mut().unwrap();
    state.activities.remove(0);
    harness.run();
    let open = harness.state().card.open.clone().unwrap();
    assert_eq!(open.player_id, "player:vlc");
    assert_eq!(
        harness.state().selected_player.as_deref(),
        Some("player:vlc")
    );
}

/// Sections and keys with a comment each, so a lost one shows.
const PANELS: &str = "# mine
[activity_type] # words
use_content_type = true # first
default = \"listening\" # second
[time]
show = true # t1
as_elapsed = false # t2
[cover]
while_artwork_loads = \"icon\" # c1
artwork_timeout_ms = 2000 # c2
[cover.provider]
provider = [\"catbox\", \"musicbrainz\"] # c3
[cover.provider.catbox]
use_litter = false # c4
[cover.provider.musicbrainz]
min_score = 90 # c5
[player.vlc]
name = \"VLC\" # p1
show_icon = false # p2
status_display_type = \"name\" # p3
override_activity_type = \"listening\" # p4
";

impl Page {
    fn value(&self, dotted: &str) -> toml::Value {
        let mut at: toml::Value = toml::from_str(&self.file()).unwrap();
        for part in dotted.split('.') {
            at = at[part].clone();
        }
        at
    }

    fn holds(&self, dotted: &str, wanted: impl Into<toml::Value>) {
        assert_eq!(self.value(dotted), wanted.into(), "{}", self.file());
    }

    fn all_comments(&self, but: &[&str]) {
        for comment in ["# mine", "# words", "# first", "# second"] {
            assert!(self.file().contains(comment), "{}", self.file());
        }
        for line in PANELS.lines() {
            let Some((_, comment)) = line.split_once(" # ") else {
                continue;
            };
            let comment = format!("# {comment}");
            if !but.contains(&comment.as_str()) {
                assert!(self.file().contains(&comment), "{comment}: {}", self.file());
            }
        }
    }

    fn choose(&mut self, name: &str, option: &str) {
        self.click(Role::ComboBox, name);
        self.button(option);
    }
}

#[test]
fn the_name_panel_writes_the_name_and_activity() {
    let mut page = Page::new(PANELS, Part::Name);
    page.type_into("Name", "Big player");
    page.button("Save Name");
    page.holds("player.vlc.name", "Big player");
    page.choose("Activity", "Watching");
    page.holds("player.vlc.override_activity_type", "watching");
    page.click(
        Role::CheckBox,
        "Say “Listening to” for songs and “Watching” for videos",
    );
    page.holds("activity_type.use_content_type", false);
    page.choose("Otherwise say", "Playing");
    page.holds("activity_type.default", "playing");
    page.all_comments(&[]);
    page.type_into("Name", "");
    page.button("Save Name");
    assert!(!page.file().contains("name ="), "{}", page.file());
}

#[test]
fn the_time_panel_writes_both_options() {
    let mut page = Page::new(PANELS, Part::Time);
    page.choose("Count", "Time played");
    page.holds("time.as_elapsed", true);
    page.click(Role::CheckBox, "Show the time");
    page.holds("time.show", false);
    page.all_comments(&[]);
}

#[test]
fn the_friends_panel_writes_for_one_player_or_every_player() {
    let mut page = Page::new(PANELS, Part::Friends);
    page.click(Role::RadioButton, "Second line: YOASOBI");
    page.holds("player.vlc.status_display_type", "state");
    page.button("Change it for every player");
    page.click(Role::RadioButton, "First line: 夜に駆ける");
    page.holds("player.default.status_display_type", "details");
    page.holds("player.vlc.status_display_type", "state");
    page.all_comments(&[]);
}

#[test]
fn the_cover_panel_writes_sources_and_their_options() {
    let mut page = Page::new(PANELS, Part::Cover);
    page.harness
        .get_by_label("Uploaded covers are public. Anyone with the link can open them.");
    page.button("Try MusicBrainz earlier");
    page.holds(
        "cover.provider.provider",
        toml::Value::from(vec!["musicbrainz", "catbox"]),
    );
    page.click(Role::CheckBox, "Delete uploads after a while");
    page.holds("cover.provider.catbox.use_litter", true);
    page.harness
        .get_by_label("Litterbox can be unstable. Covers are missing while it is down.");
    page.choose("Delete them after", "3 days");
    page.holds("cover.provider.catbox.litter_hours", 72);
    page.type_into("Minimum match score", "50");
    page.harness.key_press(Key::Tab);
    page.settle();
    page.holds("cover.provider.musicbrainz.min_score", 50);
    page.choose("While a cover loads, show", "Nothing");
    page.holds("cover.while_artwork_loads", "hidden");
    page.type_into("Wait for a cover up to", "3");
    page.harness.key_press(Key::Tab);
    page.settle();
    page.holds("cover.artwork_timeout_ms", 3000);
    page.click(Role::CheckBox, "ImgBB");
    page.harness
        .get_by_label("ImgBB is skipped until you add a key.");
    page.button("Add ImgBB key");
    page.type_into("ImgBB key", "not-a-real-key");
    page.button("Save ImgBB key");
    page.holds("cover.provider.imgbb.api_key", "not-a-real-key");
    assert!(page.harness.query_by_label("not-a-real-key").is_none());
    page.button("Add Catbox account");
    page.type_into("Catbox account", "not-a-real-hash");
    page.button("Save Catbox account");
    page.holds("cover.provider.catbox.user_hash", "not-a-real-hash");
    page.click(Role::CheckBox, "Catbox");
    page.holds(
        "cover.provider.provider",
        toml::Value::from(vec!["musicbrainz", "imgbb"]),
    );
    page.all_comments(&[]);
    page.button("Music folders and saved covers");
    assert_eq!(page.harness.state().tab, Tab::Settings);
}

#[test]
fn the_icon_panel_writes_the_switch_the_link_and_the_hover_text() {
    let own = PANELS.replace(
        "[player.vlc]\n",
        "[player.vlc]\napp_id = \"12345678901234567\"\n",
    );
    let mut page = Page::new(&own, Part::Icon);
    page.click(Role::CheckBox, "Show the player icon on covers");
    page.holds("player.vlc.show_icon", true);
    page.button("Add a picture link");
    page.type_into("Picture link", "/home/me/icon.png");
    page.button("Save picture link");
    page.harness
        .get_by_label("This is a file on this computer, and Discord cannot use it.");
    page.type_into("Picture link", "my_asset");
    page.button("Save picture link");
    page.holds("player.vlc.icon", "my_asset");
    page.button("Change player icon link");
    page.type_into("Picture link", "https://example.invalid/a.png");
    page.button("Save picture link");
    page.holds("player.vlc.icon", "my_asset");
    page.button("Use anyway");
    page.holds("player.vlc.icon", "https://example.invalid/a.png");
    page.button("Remove player icon link");
    assert!(!page.file().contains("\nicon ="), "{}", page.file());
    page.click(Role::RadioButton, "Leave empty: Empty");
    assert_eq!(page.template("small_text"), "");
    page.all_comments(&[]);
}

#[test]
fn a_checked_link_is_written_after_its_panel_is_left() {
    let mut page = Page::new(PANELS, Part::Icon);
    page.button("Add a picture link");
    page.type_into("Picture link", "https://example.invalid/a.png");
    page.harness
        .get_by_role_and_label(Role::Button, "Save picture link")
        .click();
    page.harness.run();
    page.actions.borrow_mut().clear();
    page.button("Back");
    page.harness.state_mut().card.picture_checked(
        "https://example.invalid/a.png",
        &Ok(PictureCheck {
            ok: true,
            error: None,
        }),
    );
    page.settle();
    page.holds("player.vlc.icon", "https://example.invalid/a.png");
}

#[test]
fn a_line_with_a_mistake_is_named_on_the_card_and_opens_on_its_code() {
    for bad in [
        "{{#if",
        "{{#if (eq player_id \\\"player:strawberry\\\")}}{{#if (foo title)}}a{{/if}}{{/if}}",
    ] {
        let file = format!("[template]\nstate = \"{bad}\"\n");
        let (_, settings) = settings_from(&file);
        let mut snap = playing();
        snap.settings = Some(settings);
        let (mut harness, actions) = harness(snap, 700.0);
        answer(&mut harness, &actions);
        harness.get_by_label("The second line in config.toml has a mistake.");
        harness
            .get_by_role_and_label(Role::Button, "Open the second line")
            .click();
        answer(&mut harness, &actions);
        assert_eq!(part(&harness), Some(Part::Second));
        let code = harness.get_by_role_and_label(Role::MultilineTextInput, "Second line code");
        assert_eq!(code.accesskit_node().value(), Some(bad.replace('\\', "")));
    }
}

#[test]
fn a_mistake_is_said_without_a_card_too() {
    let (_, settings) = settings_from("[template]\nstate = \"{{#if\"\n");
    let mut snap = playing();
    snap.settings = Some(settings);
    snap.connection = ServiceConnection::Stopped;
    snap.state = None;
    let (mut harness, actions) = harness(snap, 700.0);
    answer(&mut harness, &actions);
    harness.get_by_label("The second line in config.toml has a mistake.");
    harness
        .get_by_role_and_label(Role::Button, "Open the second line")
        .click();
    answer(&mut harness, &actions);
    assert_eq!(part(&harness), Some(Part::Second));
    harness.get_by_role_and_label(Role::MultilineTextInput, "Second line code");
}

const LONG_NAME: &str =
    "เครื่องเล่นเพลง ของฉัน 夜に駆ける 🎧✨ with a very long name that never ends anywhere at all";

fn long_names() -> AppSnapshot {
    let mut snap = playing();
    let state = snap.state.as_mut().unwrap();
    for act in &mut state.activities {
        act.player_name = LONG_NAME.into();
        act.details = LONG_NAME.repeat(2);
    }
    for row in &mut snap.players {
        row.name = LONG_NAME.into();
    }
    snap
}

/// Every control of the open panel stays inside the window.
fn assert_inside(harness: &Harness<'static, View>, width: f32, what: &str) {
    let roles = [
        Role::Button,
        Role::CheckBox,
        Role::RadioButton,
        Role::ComboBox,
        Role::TextInput,
        Role::MultilineTextInput,
    ];
    let left = harness.state().layout["card_back"].left();
    for role in roles {
        for node in harness.query_all_by_role(role) {
            let rect = node.rect();
            let name = node.accesskit_node().label();
            assert!(
                rect.right() <= width + 0.5,
                "{what} {width} {name:?} {rect:?}"
            );
            if rect.top() > harness.state().layout["card_back"].bottom() && width <= 700.0 {
                assert!(
                    rect.left() >= left - 8.5,
                    "{what} {width} {name:?} {rect:?}"
                );
            }
        }
    }
}

#[test]
fn every_panel_fits_each_width_with_long_names() {
    let file = "[template]\ndetails = \"{{#if (eq player_id \\\"player:vlc\\\")}}{{{title}}}{{else}}{{{album}}}{{/if}}\"\n";
    let (_, settings) = settings_from(file);
    for width in [480.0, 700.0, 1000.0] {
        for wanted in Part::ALL {
            let mut snap = long_names();
            snap.settings = Some(settings.clone());
            let (mut harness, actions) = harness(snap, width);
            harness
                .state_mut()
                .card
                .open(wanted, "player:vlc", LONG_NAME);
            answer(&mut harness, &actions);
            assert_inside(&harness, width, wanted.title());
            if matches!(wanted, Part::Second | Part::Third) {
                for step in ["Pieces", "Code"] {
                    harness.get_by_role_and_label(Role::Button, step).click();
                    answer(&mut harness, &actions);
                    assert_inside(&harness, width, step);
                }
            }
        }
    }
}

#[test]
fn a_ready_made_choice_and_a_piece_work_from_the_keyboard() {
    let mut page = Page::new(FILE, Part::First);
    page.harness
        .get_by_role_and_label(Role::RadioButton, "Album: Sample Album")
        .focus();
    page.settle();
    page.harness.key_press(Key::Space);
    page.settle();
    assert_eq!(page.template("details"), "{{{album}}}");
    for (role, name, key) in [
        (Role::Button, "Pieces", Key::Enter),
        (Role::Button, "Value: Album", Key::Space),
        (Role::Button, "Remove this piece", Key::Enter),
    ] {
        page.harness.get_by_role_and_label(role, name).focus();
        page.settle();
        page.harness.key_press(key);
        page.settle();
    }
    assert_eq!(page.template("details"), "");
}

const WEBSITE: &str = "web:youtube_music";
const WEBSITE_FILE: &str = "# mine
[web_player.youtube_music] # words
show_icon = false # first
[template]
state = \"{{{artist_display}}}\" # second
";

fn website() -> AppSnapshot {
    let mut snap = playing();
    snap.state.as_mut().unwrap().activities = vec![activity(WEBSITE, "YouTube Music")];
    snap.players = vec![PlayerRow {
        id: WEBSITE.into(),
        name: "YouTube Music".into(),
        kind: "web".into(),
        shown: true,
        running: true,
        ..Default::default()
    }];
    snap
}

#[test]
fn a_website_has_its_own_settings_written() {
    let mut page = Page::with(website(), WEBSITE_FILE, Part::Friends);
    page.click(Role::RadioButton, "Second line: YOASOBI");
    page.holds("web_player.youtube_music.status_display_type", "state");
    page.button("Change it for every website");
    page.click(Role::RadioButton, "First line: 夜に駆ける");
    page.holds("web_player.default.status_display_type", "details");
    page.comments_kept();

    let mut page = Page::with(website(), WEBSITE_FILE, Part::Name);
    page.type_into("Name", "Music");
    page.button("Save Name");
    page.holds("web_player.youtube_music.name", "Music");
    page.comments_kept();
}

#[test]
fn a_separate_line_for_a_website_is_what_the_engine_shows_for_it() {
    let mut page = Page::with(website(), WEBSITE_FILE, Part::Second);
    page.button("Only YouTube Music");
    page.button("Write a separate line");
    page.click(Role::RadioButton, "Album: Sample Album");
    let written = page.template("state");
    let shown = |player: &str| {
        render_preview_lines(
            std::slice::from_ref(&written),
            &sample_context_for_player(Some(player)),
        )
        .remove(0)
        .text
        .unwrap()
    };
    assert_eq!(shown(WEBSITE), "Sample Album");
    assert_eq!(shown("player:youtube_music"), "Sample Artist");
    page.comments_kept();
}

#[test]
fn the_panel_starts_at_one_left_edge() {
    let (_, settings) = settings_from(PANELS);
    for width in [480.0, 700.0, 1000.0] {
        for (part, names) in [
            (Part::First, &["Only VLC", "Ready-made"][..]),
            (Part::Time, &["Show the time"][..]),
            (
                Part::Cover,
                &["Catbox", "Music folders and saved covers"][..],
            ),
            (Part::Friends, &["Change it for every player"][..]),
            (
                Part::Icon,
                &["Show the player icon on covers", "Player icon"][..],
            ),
        ] {
            let mut snap = playing();
            snap.settings = Some(settings.clone());
            let (mut harness, actions) = harness(snap, width);
            harness.state_mut().card.open(part, "player:vlc", "VLC");
            answer(&mut harness, &actions);
            let edge = harness.state().layout["card_back"].left();
            for name in names {
                let below = harness.state().layout["card_back"].bottom();
                let found = harness
                    .query_all_by_label(name)
                    .find(|n| n.rect().top() > below);
                let left = found.unwrap_or_else(|| panic!("{name}")).rect().left();
                assert!((left - edge).abs() <= 1.0, "{width} {name}: {left} {edge}");
            }
        }
    }
}

#[test]
fn a_panel_opened_with_the_mouse_shows_no_focus_on_back() {
    for keyboard in [false, true] {
        let mut snap = playing();
        snap.settings = Some(settings_from(FILE).1);
        let (mut harness, actions) = harness(snap, 700.0);
        answer(&mut harness, &actions);
        let label = Part::Time.change_label();
        let part = harness.get_by_role_and_label(Role::Button, &label);
        if keyboard {
            part.focus();
            harness.run();
            harness.key_press(Key::Enter);
        } else {
            part.click();
        }
        answer(&mut harness, &actions);
        let back = harness.get_by_role_and_label(Role::Button, "Back");
        assert_eq!(back.is_focused(), keyboard);
    }
}

#[test]
fn the_title_row_says_who_the_panel_is_for_where_it_fits() {
    for (width, name) in [(1000.0, "VLC"), (480.0, LONG_NAME)] {
        let mut snap = playing();
        snap.settings = Some(settings_from(FILE).1);
        let (mut harness, actions) = harness(snap, width);
        harness
            .state_mut()
            .card
            .open(Part::Friends, "player:vlc", name);
        answer(&mut harness, &actions);
        let layout = &harness.state().layout;
        let (title, scope) = (layout["card_panel_title"], layout["card_scope"]);
        if name == LONG_NAME {
            assert!(scope.top() >= title.bottom(), "{scope:?} {title:?}");
        } else {
            assert!(
                scope.left() > title.right() && scope.right() > width - 25.0,
                "{scope:?} {title:?}"
            );
        }
    }
}

#[test]
fn the_button_beside_the_picker_opens_that_players_settings() {
    for width in [1000.0, 700.0, 480.0] {
        let mut snap = playing();
        snap.settings = Some(settings_from(FILE).1);
        let (mut harness, _actions) = harness(snap, width);
        let button = harness.state().layout["player_settings"];
        let picker = harness.state().layout["picker"];
        assert!(picker.right() < button.left(), "{picker:?} {button:?}");
        harness
            .get_by_role_and_label(Role::Button, "Player settings")
            .click();
        harness.run();
        assert!(harness.state().tab == Tab::Players);
        assert_eq!(harness.state().players.previewed(), Some("player:vlc"));
        assert!(harness
            .query_by_role_and_label(Role::Button, "Player settings")
            .is_none());
    }
}

#[test]
fn the_settings_page_opens_the_card_panel_for_every_player() {
    for (button, title) in [
        ("Text: First line", "First line"),
        ("Text: Second line", "Second line"),
        ("Text: Third line", "Third line"),
        ("Cover sources", "Cover"),
    ] {
        let mut snap = playing();
        snap.settings = Some(settings_from(FILE).1);
        let (mut harness, actions) = harness(snap, 1000.0);
        harness.state_mut().tab = Tab::Settings;
        harness.run();
        harness.get_by_role_and_label(Role::Button, button).click();
        answer(&mut harness, &actions);
        assert!(harness.state().tab == Tab::Status);
        harness.get_by_label(title);
        assert!(!harness
            .get_by_role_and_label(Role::Button, "Back")
            .is_focused());
        if title != "Cover" {
            let every = harness.get_by_role_and_label(Role::Button, "Every player");
            assert_eq!(every.accesskit_node().toggled(), Some(Toggled::True));
        }
    }
}

#[test]
fn a_panel_opens_from_settings_with_no_player_open() {
    let mut snap = playing();
    snap.players.clear();
    snap.state.as_mut().unwrap().activities.clear();
    snap.settings = Some(settings_from(FILE).1);
    let (mut harness, actions) = harness(snap, 1000.0);
    harness.state_mut().tab = Tab::Settings;
    harness.run();
    harness
        .get_by_role_and_label(Role::Button, "Text: First line")
        .click();
    answer(&mut harness, &actions);
    harness.get_by_label_contains("Title: ");
    assert!(harness.query_by_label_contains("Only ").is_none());
}

#[test]
fn a_picture_name_needs_your_own_discord_app() {
    let mut page = Page::new(PANELS, Part::Icon);
    page.button("Add a picture link");
    page.type_into("Picture link", "my_asset");
    page.button("Save picture link");
    page.harness.get_by_label(
        "This is not a web address. The name of a picture works only with your own Discord app.",
    );
}

#[test]
fn a_part_clicked_on_the_players_page_preview_opens_on_status() {
    let mut snap = playing();
    snap.settings = Some(settings_from(FILE).1);
    let (mut harness, actions) = harness(snap, 1000.0);
    harness.state_mut().tab = Tab::Players;
    harness.state_mut().players.open_settings("player:vlc");
    harness.run();
    harness
        .get_by_role_and_label(Role::Button, &Part::Time.change_label())
        .click();
    answer(&mut harness, &actions);
    assert!(harness.state().tab == Tab::Status);
    harness.get_by_role_and_label(Role::CheckBox, "Show the time");
}

impl Page {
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
        self.settle();
        sent
    }

    /// Changes the file by hand and lets the page read it.
    fn edit_by_hand(&mut self, from: &str, to: &str) {
        let text = self.file().replace(from, to);
        std::fs::write(&*self.config, text).unwrap();
        let view = self.harness.state_mut();
        view.snapshot.settings = Some(read_file(&self.config).unwrap());
        self.settle();
    }

    /// The file is unreadable for a while, then `from` comes back as `to`.
    fn break_and_mend(&mut self, from: &str, to: &str) {
        let good = self.file();
        std::fs::write(&*self.config, "[template").unwrap();
        let view = self.harness.state_mut();
        view.snapshot.settings = Some(read_file(&self.config).unwrap());
        view.snapshot.config.broken = Some(BrokenConfig {
            message: "config.toml has a mistake".into(),
            line: Some(1),
            editable: false,
        });
        self.settle();
        assert!(self
            .harness
            .query_by_label_contains("changed in config.toml")
            .is_none());
        std::fs::write(&*self.config, good).unwrap();
        self.harness.state_mut().snapshot.config.broken = None;
        self.edit_by_hand(from, to);
    }

    fn code_shows(&mut self) -> String {
        let label = "First line code";
        self.field(label)
            .accesskit_node()
            .value()
            .unwrap_or_default()
    }
}

#[test]
fn escape_in_a_text_piece_does_not_save() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Add text");
    let before = page.file();
    page.field("Text").focus();
    page.settle();
    page.field("Text").type_text(" ESC ");
    page.settle();
    page.harness.key_press(Key::Escape);
    page.settle();
    assert_eq!(page.file(), before);
}

#[test]
fn a_line_changed_on_disk_is_not_overwritten_silently() {
    for keep in [true, false] {
        let mut page = Page::new(FILE, Part::First);
        page.button("Code");
        page.type_into("First line code", "mine");
        page.edit_by_hand("\"{{{artist_display}}}\"", "\"other line\"");
        assert!(page
            .harness
            .query_by_label_contains("changed in config.toml")
            .is_none());
        page.edit_by_hand("\"{{{title}}}\"", "\"theirs\"");
        page.harness
            .get_by_label("The first line changed in config.toml.");
        page.button("Save");
        assert_eq!(page.template("details"), "theirs");
        page.button(if keep { "Keep mine" } else { "Use the file's" });
        let expected = if keep { "mine" } else { "theirs" };
        assert_eq!(page.template("details"), expected);
        assert_eq!(page.code_shows(), expected);
        assert!(page
            .harness
            .query_by_label_contains("changed in config.toml")
            .is_none());
    }
}

#[test]
fn a_line_that_gains_rules_on_disk_is_not_overwritten_silently() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "mine");
    let rules = "{{#if (eq player 'x')}}a{{/if}}";
    page.edit_by_hand("{{{title}}}", rules);
    page.harness
        .get_by_label("The first line changed in config.toml.");
    page.button("Save");
    assert_eq!(page.template("details"), rules);
}

#[test]
fn undo_after_a_ready_made_choice_gives_back_the_typed_code() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "MINE {{{title}}}");
    page.button("Ready-made");
    page.click(Role::RadioButton, "Album: Sample Album");
    assert_eq!(page.template("details"), "{{{album}}}");
    page.button("Code");
    assert_eq!(page.code_shows(), "{{{album}}}");
    page.button("Undo");
    assert_eq!(page.template("details"), "{{{title}}}");
    assert_eq!(page.code_shows(), "MINE {{{title}}}");
}

#[test]
fn closing_asks_only_with_unsaved_text() {
    use egui::ViewportCommand::CancelClose;
    let mut page = Page::new(FILE, Part::First);
    assert!(!page.ask_to_close().contains(&CancelClose));
    page.button("Code");
    page.type_into("First line code", "mine");
    assert!(page.ask_to_close().contains(&CancelClose));
    page.button("Keep the window open");
    assert_eq!(page.template("details"), "{{{title}}}");
    assert!(page.ask_to_close().contains(&CancelClose));
    page.harness
        .get_by_role_and_label(Role::Button, "Save and close")
        .click();
    page.settle();
    assert_eq!(page.template("details"), "mine");
    assert!(!page.ask_to_close().contains(&CancelClose));
}

#[test]
fn closing_with_a_mistake_does_not_offer_to_save() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "{{#if title}}");
    page.ask_to_close();
    assert!(page.harness.query_by_label("Save and close").is_none());
    page.button("Discard and close");
    assert_eq!(page.template("details"), "{{{title}}}");
}

#[test]
fn the_card_shows_the_time_discord_gets() {
    let video = |mut snap: AppSnapshot| {
        for act in &mut snap.state.as_mut().unwrap().activities {
            act.activity_type = "watching".into();
        }
        snap
    };
    for (time, listening, watching) in [
        ("show = false", None, None),
        (
            "as_elapsed = true",
            Some("1:38 played"),
            Some("1:38 played"),
        ),
        (
            "as_elapsed = false",
            Some("1:38 of 4:21"),
            Some("2:43 left"),
        ),
    ] {
        let file = format!("{FILE}[time]\n{time}\n");
        let still = || {
            let mut snap = playing();
            snap.state_fetched_at = None;
            snap
        };
        for (snap, shown) in [(still(), listening), (video(still()), watching)] {
            let page = Page::with(snap, &file, Part::Name);
            for said in ["played", "left", " of "] {
                let there = shown.is_some_and(|s| s.contains(said));
                let found = page.harness.query_all_by_label_contains(said).count();
                assert_eq!(found > 0, there, "{time} {said}");
            }
            if let Some(shown) = shown {
                page.harness.get_by_label(shown);
            }
            let listed = page.harness.query_by_label("Not on the card now");
            assert!(listed.is_some());
        }
    }
}

#[test]
fn the_player_icon_stays_when_its_picture_does_not_load() {
    let mut snap = playing();
    for act in &mut snap.state.as_mut().unwrap().activities {
        act.cover_url = Some("https://example.invalid/cover.png".into());
    }
    let icon = PlayerIcon {
        icon: "https://example.invalid/icon.png".into(),
        show_icon: true,
        own: true,
    };
    snap.icons.0.insert(("player".into(), "vlc".into()), icon);
    let (harness, _) = harness(snap, 700.0);
    harness.get_by_role_and_label(Role::Button, "Change player icon");
}

#[test]
fn a_last_line_break_is_not_a_cut_and_a_blank_line_is_not_drawn() {
    let mut snap = playing();
    for act in &mut snap.state.as_mut().unwrap().activities {
        act.state = "Test Album\n".into();
        act.large_text = " \n".into();
    }
    let (harness, _) = harness(snap, 700.0);
    harness.get_by_label("Test Album");
    assert!(harness.query_by_label_contains("\n").is_none());
    harness.get_by_label("Not on the card now");
    // Only the button that brings it back, with no part on the card.
    let third = harness.get_by_role_and_label(Role::Button, "Change third line");
    assert!(third.rect().height() < 24.0);
}

#[test]
fn back_returns_the_keyboard_to_the_part() {
    for part_name in ["Change second line", "Change player icon"] {
        let (mut harness, _) = harness(playing(), 700.0);
        harness
            .get_by_role_and_label(Role::Button, part_name)
            .focus();
        harness.run();
        harness.key_press(Key::Enter);
        harness.run();
        harness.get_by_role_and_label(Role::Button, "Back");
        harness.key_press(Key::Enter);
        harness.run();
        assert!(harness
            .get_by_role_and_label(Role::Button, part_name)
            .is_focused());
    }
}

#[test]
fn tab_meets_the_cover_arrows_as_they_are_drawn() {
    let mut page = Page::new(
        "[cover.provider]\nprovider = [\"musicbrainz\", \"catbox\"]\n",
        Part::Cover,
    );
    let arrow = |page: &Page, way: &str| {
        let label = format!("Try Catbox {way}");
        page.harness
            .get_by_role_and_label(Role::Button, &label)
            .rect()
    };
    assert!(arrow(&page, "earlier").left() < arrow(&page, "later").left());
    page.harness
        .get_by_role_and_label(Role::Button, "Try MusicBrainz later")
        .focus();
    page.settle();
    page.harness.key_press(Key::Tab);
    page.settle();
    let mut met = Vec::new();
    for _ in 0..12 {
        for way in ["earlier", "later"] {
            let label = format!("Try Catbox {way}");
            let node = page.harness.get_by_role_and_label(Role::Button, &label);
            if node.is_focused() {
                met.push(way);
            }
        }
        page.harness.key_press(Key::Tab);
        page.settle();
    }
    // The last source has no later place, so only the arrow that works is met.
    assert_eq!(met.first(), Some(&"earlier"));
}

#[test]
fn turn_on_in_a_panel_asks_for_the_players_section() {
    let mut snap = playing();
    snap.state.as_mut().unwrap().activities = vec![activity("player:newapp", "New App")];
    let mut page = Page::with(snap, FILE, Part::Name);
    page.button("Turn on New App");
    assert!(page.actions.borrow().iter().any(|a| matches!(
        a,
        UiAction::TogglePlayer { id, shown: true } if id == "player:newapp"
    )));
}

#[test]
fn the_website_settings_button_opens_that_website() {
    let mut snap = website();
    snap.settings = Some(settings_from(FILE).1);
    let (mut harness, _actions) = harness(snap, 480.0);
    harness
        .get_by_role_and_label(Role::Button, "Website settings")
        .click();
    harness.run();
    assert!(harness.state().tab == Tab::Players);
    assert_eq!(harness.state().players.previewed(), Some(WEBSITE));
}

#[test]
fn text_typed_in_a_piece_does_not_overwrite_a_change_on_disk() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Add text");
    page.type_into("Text", " live");
    let changed = page.file().replace("{{{title}}}text", "{{{title}}}disk");
    std::fs::write(&*page.config, &changed).unwrap();
    page.harness.state_mut().snapshot.settings = Some(read_file(&page.config).unwrap());
    page.settle();
    page.harness.key_press(Key::Tab);
    page.settle();
    assert_eq!(page.file(), changed);
}

#[test]
fn typing_after_save_before_the_write_answers_is_not_a_change_on_disk() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "mine");
    page.harness
        .get_by_role_and_label(Role::Button, "Save")
        .click();
    page.harness.run();
    page.field("First line code").focus();
    page.harness.run();
    page.field("First line code").type_text(" more");
    page.harness.run();
    assert!(page.code_shows().contains("more"), "{}", page.code_shows());
    assert!(page
        .harness
        .query_by_label_contains("changed in config.toml")
        .is_none());
    page.settle();
    assert!(page
        .harness
        .query_by_label_contains("changed in config.toml")
        .is_none());
    assert_eq!(page.template("details"), "mine");
    page.button("Save");
    assert!(page.template("details").contains("more"));
}

#[test]
fn undo_keeps_what_was_typed_after_the_choice() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "first");
    page.button("Ready-made");
    page.click(Role::RadioButton, "Album: Sample Album");
    page.button("Code");
    page.type_into("First line code", "second");
    page.button("Undo");
    assert_eq!(page.template("details"), "{{{title}}}");
    assert_eq!(page.code_shows(), "second");
    assert!(page
        .harness
        .query_by_label_contains("changed in config.toml")
        .is_none());
}

#[test]
fn a_draft_outlives_a_broken_file_whose_line_did_not_change() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "mine");
    page.break_and_mend("artist_display", "album");
    assert_eq!(page.code_shows(), "mine");
    assert!(page
        .harness
        .query_by_label_contains("changed in config.toml")
        .is_none());
    assert_eq!(page.template("details"), "{{{title}}}");
    page.button("Save");
    assert_eq!(page.template("details"), "mine");
}

#[test]
fn a_draft_outlives_a_broken_file_whose_line_changed() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Code");
    page.type_into("First line code", "mine");
    page.break_and_mend("{{{title}}}", "theirs");
    assert_eq!(page.code_shows(), "mine");
    page.harness
        .get_by_label("The first line changed in config.toml.");
    assert_eq!(page.template("details"), "theirs");
    page.button("Keep mine");
    assert_eq!(page.template("details"), "mine");
}

#[test]
fn leaving_a_piece_after_a_broken_file_writes_nothing() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Add text");
    let before = page.file();
    page.field("Text").focus();
    page.settle();
    page.field("Text").type_text(" mine");
    page.settle();
    page.break_and_mend("artist_display", "album");
    let mended = before.replace("artist_display", "album");
    page.field("Text").focus();
    page.settle();
    page.harness.key_press(Key::Tab);
    page.settle();
    assert_eq!(page.file(), mended);
}

impl Page {
    /// Closes the window and answers writes until it goes quiet. Says whether
    /// that close went through or the window asked to close itself.
    fn close_window(&mut self, refuse: bool) -> bool {
        let root = egui::ViewportId::ROOT;
        let events = &mut self.harness.input_mut().viewports;
        events.entry(root).or_default().events = vec![egui::ViewportEvent::Close];
        let mut cancelled = false;
        let mut closed = false;
        for frame in 0..8 {
            self.harness.step();
            let sent = &self.harness.output().viewport_output[&root].commands;
            cancelled |= frame == 0 && sent.contains(&egui::ViewportCommand::CancelClose);
            closed |= sent.contains(&egui::ViewportCommand::Close);
            let events = &mut self.harness.input_mut().viewports;
            events.entry(root).or_default().events.clear();
            let asked: Vec<_> = self.actions.borrow_mut().drain(..).collect();
            for action in asked {
                match action {
                    UiAction::Write { ticket, changes } => {
                        let result = if refuse {
                            Err("disk full".to_string())
                        } else {
                            store::write(None, &self.config, &changes)
                        };
                        let view = self.harness.state_mut();
                        view.forms.written(ticket, result);
                        view.snapshot.settings = Some(read_file(&self.config).unwrap());
                        view.forms.refreshed();
                    }
                    UiAction::Card(action) => {
                        let reply = preview::run(None, action);
                        self.harness.state_mut().card.reply(reply);
                    }
                    _ => {}
                }
            }
        }
        !cancelled || closed
    }

    fn asks(&self) -> bool {
        self.harness
            .query_by_label("Keep the window open")
            .is_some()
    }

    fn type_and_stay(&mut self, label: &str, text: &str) {
        self.field(label).focus();
        self.settle();
        self.harness.key_press_modifiers(Modifiers::COMMAND, Key::A);
        self.field(label).type_text(text);
        self.settle();
    }

    fn number_setting(&mut self) {
        self.harness.state_mut().tab = Tab::Settings;
        self.settle();
    }

    fn depth(&self) -> Option<i64> {
        let table: toml::Table = toml::from_str(&self.file()).unwrap();
        table.get("cover")?.get("local_search_depth")?.as_integer()
    }
}

const DEPTH: &str = "Look for covers up to";

#[test]
fn closing_saves_a_text_piece_and_then_closes() {
    for connection in [ServiceConnection::Running, ServiceConnection::Stopped] {
        let mut page = Page::new(FILE, Part::First);
        page.harness.state_mut().snapshot.connection = connection;
        page.settle();
        page.button("Pieces");
        page.button("Add text");
        page.type_and_stay("Text", " live");
        assert!(page.close_window(false), "{connection:?}");
        assert!(!page.asks());
        assert_eq!(page.template("details"), "{{{title}}} live");
    }
}

#[test]
fn closing_saves_a_compare_value() {
    let file = FILE.replace("{{{title}}}", "{{#if (eq album \\\"a\\\")}}x{{/if}}");
    let mut page = Page::new(&file, Part::First);
    page.button("Pieces");
    page.button("If album is \u{201c}a\u{201d}");
    page.type_and_stay("Text to compare", "b");
    assert!(page.close_window(false));
    assert_eq!(page.template("details"), "{{#if (eq album \"b\")}}x{{/if}}");
}

#[test]
fn closing_saves_a_valid_number_and_asks_about_an_invalid_one() {
    for (typed, saved) in [("3", Some(3)), ("many", None)] {
        let mut page = Page::new(FILE, Part::First);
        page.number_setting();
        page.type_and_stay(DEPTH, typed);
        assert_eq!(page.close_window(false), saved.is_some(), "{typed}");
        assert_eq!(page.asks(), saved.is_none());
        assert_eq!(page.depth(), saved);
    }
}

#[test]
fn closing_writes_what_leaving_saves_and_asks_about_the_rest() {
    let mut page = Page::new(FILE, Part::Second);
    page.button("Code");
    page.type_into("Second line code", "mine");
    page.number_setting();
    page.type_and_stay(DEPTH, "3");
    assert!(!page.close_window(false));
    assert!(page.asks());
    assert_eq!(page.depth(), Some(3));
    assert_eq!(page.template("state"), "{{{artist_display}}}");
    page.harness.get_by_label("Second line");
    // Save is only offered when nothing typed outside the card is left.
    page.harness
        .get_by_role_and_label(Role::Button, "Save and close");
}

#[test]
fn closing_asks_when_the_write_fails() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Add text");
    page.type_and_stay("Text", " live");
    assert!(!page.close_window(true));
    assert!(page.asks());
    assert_eq!(page.template("details"), "{{{title}}}text");
}

#[test]
fn escape_then_closing_does_not_save_the_field() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Add text");
    page.type_and_stay("Text", " live");
    page.harness.key_press(Key::Escape);
    page.settle();
    assert!(!page.close_window(false));
    assert!(page.asks());
    assert_eq!(page.template("details"), "{{{title}}}text");
}

#[test]
fn a_second_close_gets_past_a_write_that_hangs() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Add text");
    page.type_and_stay("Text", " live");
    let first = page.ask_and_hang();
    assert!(first.contains(&egui::ViewportCommand::CancelClose));
    let second = page.ask_and_hang();
    assert!(!second.contains(&egui::ViewportCommand::CancelClose));
}

impl Page {
    /// One close that nothing answers.
    fn ask_and_hang(&mut self) -> Vec<egui::ViewportCommand> {
        let root = egui::ViewportId::ROOT;
        let events = &mut self.harness.input_mut().viewports;
        events.entry(root).or_default().events = vec![egui::ViewportEvent::Close];
        self.harness.step();
        let sent = self.harness.output().viewport_output[&root]
            .commands
            .clone();
        let events = &mut self.harness.input_mut().viewports;
        events.entry(root).or_default().events.clear();
        self.harness.step();
        sent
    }
}

#[test]
fn closing_saves_like_leaving_when_the_preview_fails() {
    let mut page = Page::new(FILE, Part::First);
    page.button("Pieces");
    page.button("Add text");
    page.field("Text").focus();
    page.settle();
    page.field("Text").type_text(" live");
    for _ in 0..4 {
        page.harness.step();
        let asked: Vec<_> = page.actions.borrow_mut().drain(..).collect();
        for action in asked {
            if let UiAction::Card(preview::Action::Preview { ticket, .. }) = action {
                let result = Err("no answer".to_string());
                let reply = preview::Reply::Preview { ticket, result };
                page.harness.state_mut().card.reply(reply);
            }
        }
    }
    assert!(page.close_window(false));
    assert!(!page.asks());
    assert_eq!(page.template("details"), "{{{title}}}text live");
}

#[test]
fn a_piece_saved_by_closing_can_be_undone_after_cancel() {
    let mut page = Page::new(FILE, Part::Second);
    page.button("Code");
    page.type_into("Second line code", "mine");
    page.button("Back");
    page.click(Role::Button, &Part::First.change_label());
    page.button("Pieces");
    page.button("Add text");
    page.type_and_stay("Text", " live");
    assert!(!page.close_window(false));
    assert_eq!(page.template("details"), "{{{title}}} live");
    page.button("Keep the window open");
    page.button("Undo");
    assert_eq!(page.template("details"), "{{{title}}}text");
    assert_eq!(page.template("state"), "{{{artist_display}}}");
}

#[test]
fn closing_names_a_typed_field_and_never_its_text() {
    let mut page = Page::new(FILE, Part::Name);
    page.field("Name").focus();
    page.settle();
    page.field("Name").type_text("SECRETTEXT");
    page.settle();
    let sent = page.ask_to_close();
    assert!(sent.contains(&egui::ViewportCommand::CancelClose));
    page.harness
        .get_by_role_and_label(Role::Button, "Discard and close");
    assert!(page.harness.query_by_label("Save and close").is_none());
    assert!(page.harness.query_all_by_label("Name").count() > 1);
}

#[test]
fn a_typed_picture_link_stays_over_a_mended_file() {
    let own = PANELS.replace(
        "[player.vlc]\n",
        "[player.vlc]\napp_id = \"12345678901234567\"\n",
    );
    let mut page = Page::new(&own, Part::Icon);
    page.button("Add a picture link");
    page.type_into("Picture link", "my_asset");
    page.break_and_mend("# t1", "# hand");
    assert!(!page.file().contains("my_asset"));
    assert_eq!(
        page.field("Picture link")
            .accesskit_node()
            .value()
            .as_deref(),
        Some("my_asset")
    );
    page.button("Save picture link");
    page.holds("player.vlc.icon", "my_asset");
}

#[test]
fn a_link_checked_while_the_file_is_broken_is_not_saved_by_itself() {
    let mut page = Page::new(PANELS, Part::Icon);
    page.button("Add a picture link");
    page.type_into("Picture link", "https://example.invalid/a.png");
    page.harness
        .get_by_role_and_label(Role::Button, "Save picture link")
        .click();
    page.harness.run();
    page.actions.borrow_mut().clear();
    page.harness.state_mut().snapshot.config.writable = false;
    page.harness.state_mut().card.picture_checked(
        "https://example.invalid/a.png",
        &Ok(PictureCheck {
            ok: true,
            error: None,
        }),
    );
    page.settle();
    page.harness.state_mut().snapshot.config.writable = true;
    page.settle();
    assert!(!page.file().contains("example.invalid"));
    page.field("Picture link");
}

#[test]
fn a_left_link_checked_over_a_read_only_file_is_said_to_be_unsaved() {
    let mut page = Page::new(PANELS, Part::Icon);
    page.button("Add a picture link");
    page.type_into("Picture link", "https://example.invalid/a.png");
    page.harness
        .get_by_role_and_label(Role::Button, "Save picture link")
        .click();
    page.harness.run();
    page.actions.borrow_mut().clear();
    page.button("Back");
    page.harness.state_mut().snapshot.config.writable = false;
    page.harness.state_mut().card.picture_checked(
        "https://example.invalid/a.png",
        &Ok(PictureCheck {
            ok: true,
            error: None,
        }),
    );
    page.settle();
    assert!(!page.file().contains("example.invalid"));
    page.harness
        .get_by_label("Picture link not saved. config.toml cannot be written.");
}
