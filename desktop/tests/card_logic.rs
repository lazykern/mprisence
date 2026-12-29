//! The line logic, held against the engine the service renders with.

use mprisence::template::{render_preview_lines, sample_context_for_player, RenderContext};
use mprisence_desktop::app::card::lines::{self, Line, Split};
use mprisence_desktop::app::card::pieces::{self, Op, Piece, When};
use mprisence_desktop::app::card::template;

fn context(player: &str) -> RenderContext {
    let mut c = sample_context_for_player(Some(player));
    c.metadata.year = Some("2021".into());
    c.metadata.artists = vec!["YOASOBI".into(), "ไทย".into()];
    c.metadata.genres = vec!["J-Pop".into()];
    c.metadata.genre_display = Some("J-Pop".into());
    c
}

fn bare(player: &str) -> RenderContext {
    let mut c = context(player);
    c.metadata = Default::default();
    c.metadata.title = Some("track_07".into());
    c
}

fn render(text: &str, c: &RenderContext) -> String {
    let line = render_preview_lines(&[text.to_string()], c).remove(0);
    assert_eq!(line.error, None, "{text}");
    line.text.unwrap()
}

fn bundled() -> Vec<(Line, String)> {
    let file = include_str!("../../config/config.default.toml");
    let table: toml::Table = toml::from_str(file).unwrap();
    Line::ALL
        .map(|l| (l, table["template"][l.key()].as_str().unwrap().to_string()))
        .to_vec()
}

#[test]
fn every_ready_made_choice_and_example_renders() {
    for c in [context("player:vlc"), bare("player:vlc")] {
        for line in Line::ALL {
            for preset in line.presets() {
                render(preset.text, &c);
                if line.has_video() {
                    let video = line.with_video(preset.text, true);
                    render(&video, &c);
                    assert_eq!(line.split_video(&video), (true, preset.text.to_string()));
                    assert_eq!(line.with_video(&video, false), preset.text);
                }
            }
        }
        for (_, _, example) in lines::HELP {
            render(example, &c);
        }
        for (_, values) in lines::VALUES {
            for (name, _) in *values {
                render(&lines::insertion(name), &c);
            }
        }
    }
}

#[test]
fn the_lines_of_a_new_file_are_ready_made_choices() {
    for (line, text) in bundled() {
        assert!(line.presets().iter().any(|p| p.text == text), "{text}");
    }
}

#[test]
fn every_value_the_engine_fills_is_known() {
    let mut c = context("player:vlc");
    let m = &mut c.metadata;
    for field in [&mut m.url, &mut m.comment, &mut m.mood] {
        *field = Some("x".into());
    }
    let filled = serde_json::to_value(&c).unwrap();
    for name in filled.as_object().unwrap().keys() {
        assert!(lines::known_names().contains(name.as_str()), "{name}");
    }
}

#[test]
fn a_player_with_its_own_line_gets_it_and_the_others_keep_theirs() {
    let bodies = [
        "{{{title}}}",
        "",
        "อีก ✨ {{{album}}}",
        "{{#if album}}A{{else}}B{{/if}}",
        "one\ntwo",
    ];
    for base in bodies {
        for own in bodies {
            let mut split = Split {
                base: base.to_string(),
                ..Default::default()
            };
            split.set(Some("player:vlc"), own.to_string());
            split.set(Some("web:youtube_music"), "Web".to_string());
            let joined = split.join();
            assert_eq!(lines::unjoin(&joined), split, "{joined}");
            for (id, expected) in [
                ("player:vlc", own),
                ("web:youtube_music", "Web"),
                ("player:youtube_music", base),
            ] {
                let c = context(id);
                assert_eq!(render(&joined, &c), render(expected, &c), "{joined}");
            }
        }
    }
}

#[test]
fn player_tests_written_by_hand_stay_code() {
    for text in [
        "{{#if (eq player \"VLC\")}}a{{else}}b{{/if}}",
        "x{{#if (eq player_id \"player:vlc\")}}a{{/if}}",
        "{{#if (and album (contains player_bus_name \"v\"))}}a{{/if}}{{#if (ne player_id \"a\")}}b{{/if}}",
    ] {
        let split = lines::unjoin(text);
        assert!(split.by_hand && split.own.is_empty(), "{text}");
        assert_eq!(split.base, text);
    }
    assert!(!lines::unjoin("{{#if player}}{{{player}}}{{else}}MPRIS{{/if}}").by_hand);
}

fn value(name: &str) -> Piece {
    pieces::value_piece(name)
}

fn when(op: Op, name: &str, text: &str, then: Vec<Piece>) -> When {
    When {
        op,
        value: name.into(),
        text: text.into(),
        then,
        otherwise: None,
        guarded: false,
    }
}

#[test]
fn pieces_write_back_byte_for_byte() {
    for (_, text) in bundled() {
        let found = pieces::pieces(&text).unwrap_or_else(|| panic!("{text}"));
        assert_eq!(pieces::write(&found), text);
    }
    for line in Line::ALL {
        for preset in line.presets() {
            if let Some(found) = pieces::pieces(preset.text) {
                assert_eq!(pieces::write(&found), preset.text);
            }
        }
    }
    for text in [
        "{{#with anitomy}}{{{title}}}{{/with}}",
        "{{~title}}",
        "{{! note }}",
        "{{len artists}}",
        "{{#if album}}a{{else if year}}b{{/if}}",
    ] {
        assert_eq!(pieces::pieces(text), None, "{text}");
    }
}

#[test]
fn what_pieces_write_renders_and_reads_back() {
    let mut otherwise = when(Op::Missing, "album", "", vec![Piece::Text("Single".into())]);
    otherwise.otherwise = Some(vec![value("album")]);
    let mut guarded = when(Op::Contains, "album", "Sample", vec![value("album")]);
    guarded.guarded = true;
    let mut lists = vec![value("artists"), Piece::Separator(" - ".into())];
    lists.push(Piece::When(otherwise));
    lists.push(Piece::Separator(", ".into()));
    lists.push(Piece::When(guarded));
    for op in [Op::Is, Op::IContains, Op::Regex] {
        lists.push(Piece::When(when(op, "title", "a\"b", vec![value("year")])));
    }
    let text = pieces::write(&lists);
    assert_eq!(pieces::pieces(&text), Some(lists), "{text}");
    render(&text, &context("player:vlc"));
    render(&text, &bare("player:vlc"));
}

#[test]
fn a_separator_shows_only_between_two_things() {
    let line = [
        value("artist_display"),
        Piece::Separator(" - ".into()),
        value("album"),
    ];
    let text = pieces::write(&line);
    let mut c = context("player:vlc");
    assert_eq!(render(&text, &c), "Sample Artist - Sample Album");
    c.metadata.album = None;
    assert_eq!(render(&text, &c), "Sample Artist");
    c.metadata.artist_display = None;
    c.metadata.album = Some("Only".into());
    assert_eq!(render(&text, &c), "Only");
}

#[test]
fn mistakes_are_named_and_a_fix_renders() {
    for (text, message) in [
        ("{{{title}}", "{{{ is never closed"),
        ("{{title", "{{ is never closed"),
        ("{{#iff album}}a{{/iff}}", "There is no block called iff"),
        ("{{#if album}}a", "{{#if}} is never closed"),
        (
            "{{#if album}}a{{/unless}}",
            "{{#if}} is closed by {{/unless}}",
        ),
        ("a{{/if}}", "{{/if}} closes nothing"),
        ("a{{else}}", "{{else}} is outside a condition"),
        ("a {{}}", "These brackets need a value name"),
    ] {
        let found = template::parse(text).unwrap_err();
        assert_eq!(found.message, message, "{text}");
        let engine = render_preview_lines(&[text.to_string()], &context("player:vlc")).remove(0);
        assert!(engine.error.is_some(), "the engine takes {text}");
        if let Some((_, fixed)) = found.fix {
            render(&fixed, &context("player:vlc"));
        }
    }
    let text = "{{#if (eqq album \"a\")}}x{{/if}}";
    let nodes = template::parse(text).unwrap();
    let found = template::unknown_helper(text, &nodes).unwrap();
    assert_eq!(found.message, "There is no helper called eqq");
    render(&found.fix.unwrap().1, &context("player:vlc"));
}

#[test]
fn helpers_the_app_knows_are_helpers_the_engine_has() {
    for name in template::HELPERS {
        let text = format!("{{{{#if ({name} album \"a\" pattern=\"a\" on=album)}}}}x{{{{/if}}}}");
        let line = render_preview_lines(&[text], &context("player:vlc")).remove(0);
        let error = line.error.unwrap_or_default();
        assert!(!error.contains("not found"), "{name}: {error}");
    }
}

#[test]
fn an_unknown_name_is_found_and_only_a_close_one_suggested() {
    let unknown = |text: &str| {
        let nodes = template::parse(text).unwrap();
        template::unknown_names(&nodes, lines::known_names(), lines::video_names())
    };
    let near = |word: &str| template::near(word, lines::names_in_order());
    assert_eq!(unknown("{{{titel}}}")[0].0, "titel");
    assert_eq!(near("titel").as_deref(), Some("title"));
    assert_eq!(near("artist").as_deref(), Some("artists"));
    assert_eq!(near("zzzzzz"), None);
    assert!(unknown("{{#each artists}}{{this}}{{@index}}{{/each}}").is_empty());
    assert!(unknown("{{#with anitomy}}{{{episode}}}{{/with}}").is_empty());
    assert_eq!(
        template::swap_name(
            "titel {{titel}} {{#if (eq titel \"titel\")}}",
            "titel",
            "title"
        ),
        "titel {{title}} {{#if (eq title \"titel\")}}"
    );
}

/// Every short string over the characters a template treats specially.
fn awkward() -> Vec<String> {
    let chars = ['{', '}', '\\', '"', '\'', '~', 'a'];
    let mut all = vec![String::new()];
    let mut from = 0;
    for _ in 0..4 {
        let to = all.len();
        for i in from..to {
            for c in chars {
                let mut longer = all[i].clone();
                longer.push(c);
                all.push(longer);
            }
        }
        from = to;
    }
    all.extend(
        [
            "{{title}}",
            "q{{title}}",
            "\\{{x",
            "{{{{raw}}}}",
            "a{{!}}b",
            "{{else}}",
        ]
        .map(String::from),
    );
    all.remove(0);
    all
}

#[test]
fn typed_text_is_shown_as_typed_wherever_it_stands() {
    let c = context("player:vlc");
    let title = render("{{{title}}}", &c);
    let album = render("{{{album}}}", &c);
    let artists = c.metadata.artists.clone();
    for typed in awkward() {
        let text = || Piece::Text(typed.clone());
        let when = Piece::When(When {
            op: Op::Is,
            value: "title".into(),
            text: typed.clone(),
            then: vec![text()],
            otherwise: Some(vec![text(), value("album")]),
            guarded: false,
        });
        let list = Piece::List {
            name: "artists".into(),
            between: typed.clone(),
        };
        let separator = Piece::Separator(typed.clone());
        for (pieces, shown) in [
            (vec![text()], typed.clone()),
            (vec![text(), value("title")], format!("{typed}{title}")),
            (vec![value("title"), text()], format!("{title}{typed}")),
            (vec![when], format!("{typed}{album}")),
            (
                vec![value("title"), separator, value("album")],
                format!("{title}{typed}{album}"),
            ),
            (vec![list], artists.join(&typed)),
        ] {
            let written = pieces::write(&pieces);
            assert_eq!(render(&written, &c), shown, "{typed:?} {written}");
            assert_eq!(
                pieces::pieces(&written),
                Some(pieces),
                "{typed:?} {written}"
            );

            let mut split = Split {
                base: written.clone(),
                ..Default::default()
            };
            split.set(Some("player:vlc"), written.clone());
            let whole = split.join();
            assert_eq!(render(&whole, &c), shown, "{typed:?} {whole}");
            assert_eq!(lines::unjoin(&whole), split, "{typed:?} {whole}");
        }
    }
}

#[test]
fn a_condition_takes_any_text() {
    let mut c = context("player:vlc");
    let mut texts = awkward();
    texts.extend(
        [
            r"\d+",
            r"\(Live\)",
            r"back\slash",
            r#"a"b'c"#,
            "a}}b",
            "line\nbreak",
        ]
        .map(String::from),
    );
    for typed in texts {
        c.metadata.title = Some(typed.clone());
        let when = Piece::When(When {
            op: Op::Is,
            value: "title".into(),
            text: typed.clone(),
            then: vec![Piece::Text("yes".into())],
            otherwise: Some(vec![Piece::Text("no".into())]),
            guarded: false,
        });
        let written = pieces::write(std::slice::from_ref(&when));
        assert_eq!(render(&written, &c), "yes", "{typed:?} {written}");
        assert_eq!(
            pieces::pieces(&written),
            Some(vec![when]),
            "{typed:?} {written}"
        );
    }
    for (pattern, title) in [(r"\d+", "track 12"), (r"\(Live\)", "Song (Live)")] {
        c.metadata.title = Some(title.into());
        let written = pieces::write(&[Piece::When(When {
            op: Op::Regex,
            value: "title".into(),
            text: pattern.into(),
            then: vec![Piece::Text("yes".into())],
            otherwise: None,
            guarded: false,
        })]);
        assert_eq!(render(&written, &c), "yes", "{written}");
    }
    let hand = r#"{{#if (eq title 'say "x"')}}yes{{/if}}"#;
    assert!(pieces::pieces(hand).is_some());
}

#[test]
fn every_value_has_its_own_name() {
    let mut names = std::collections::BTreeSet::new();
    for (name, label) in lines::VALUES.iter().flat_map(|(_, values)| values.iter()) {
        assert!(names.insert(label), "{name} is also called {label}");
    }
}
