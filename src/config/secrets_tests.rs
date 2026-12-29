//! No path from a broken file to text may carry what the file holds.

#[path = "../../tests/support/config_mistakes.rs"]
mod cases;

use std::error::Error as _;
use std::fs;
use std::path::PathBuf;

use super::*;
use cases::{assert_clean, mistakes};

fn file(name: &str, text: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mprisence-secrets-{}-{}",
        std::process::id(),
        name.replace(' ', "-")
    ));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    fs::write(&path, text).unwrap();
    path
}

#[test]
fn no_error_about_a_broken_file_quotes_it() {
    for case in mistakes() {
        let name = case.name;
        let path = file(name, "interval = 500\n");
        let manager = ConfigManager::new(path.clone()).unwrap();
        fs::write(&path, &case.text).unwrap();

        let err = load_config_from_file(&path).expect_err(name);
        assert_clean(name, "Display", &err.to_string());
        assert_clean(name, "Debug", &format!("{err:?} {err:#?}"));
        let mut source = err.source();
        while let Some(inner) = source {
            assert_clean(name, "source", &format!("{inner} {inner:?}"));
            source = inner.source();
        }

        let (message, line) = config_error_with_line(&path, &err);
        assert_clean(name, "config_error_with_line", &message);
        if case.line > 0 {
            assert_eq!(line, Some(case.line), "{name}: {message}");
            assert!(
                message.contains(&format!("on line {}: ", case.line)),
                "{name}: {message}"
            );
        }

        let reload = manager.reload().expect_err(name);
        assert_clean(name, "reload", &format!("{reload} {reload:?}"));
        assert_clean(name, "last_error", &format!("{:?}", manager.last_error()));
        assert_clean(
            name,
            "apply_error",
            &format!("{:?}", manager.apply_error(&reload.to_string())),
        );

        let read = settings::get_settings(&path);
        let read = match read {
            Ok(out) => serde_json::to_string(&out).unwrap(),
            Err(err) => err,
        };
        assert_clean(name, "GetSettings", &read);

        let key = |dotted: &str| -> Vec<String> { dotted.split('.').map(Into::into).collect() };
        let interval = key("interval");
        for (place, result) in [
            ("set", settings::set_setting(&path, &interval, "600")),
            (
                "set several",
                settings::set_settings(
                    &path,
                    &[
                        (interval.clone(), "600".into()),
                        (key("event_driven"), "true".into()),
                    ],
                ),
            ),
            ("reset", settings::reset_setting(&path, &interval)),
        ] {
            if let Err(said) = result {
                assert_clean(name, place, &said);
            }
        }
        assert_clean(
            name,
            "load_config_fresh",
            &edit::load_config_fresh(&path).err().unwrap_or_default(),
        );
        // A token from before the file broke.
        let token = r#"{"before":"","after":"","edits":[],"removed":[]}"#;
        let undone = undo::undo(&path, token, &[(interval.clone(), "600".into())]);
        assert_clean(name, "undo", &undone.expect_err(name));
        let text = fs::read_to_string(&path).unwrap();
        let said = edit::edit_document(&text, |_| Ok(()))
            .err()
            .unwrap_or_default();
        assert_clean(name, "syntax_error", &said);
        if let Err(err) = text.parse::<toml_edit::DocumentMut>() {
            let placeless = Problem::syntax(&text, err.message(), None);
            assert_clean(name, "no line", &placeless.file_message());
        }
        if let Err(said) = backup::restore_defaults(&path) {
            assert_clean(name, "restore", &said);
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}

#[test]
fn a_template_that_does_not_compile_is_named_by_position_only() {
    let mark = cases::MARK;
    let text = format!("[template]\ndetails = \"\"\"{{{{#if {mark}}}}}\n{mark}\"\"\"\n");
    let path = file("template", &text);
    let manager = Arc::new(ConfigManager::new(path.clone()).unwrap());

    let err = crate::template::TemplateManager::new(&manager)
        .err()
        .expect("the template is never closed");
    assert_clean("template", "TemplateError", &format!("{err} {err:?}"));
    let (message, _) = manager.apply_error(&err.to_string());
    assert_clean("template", "apply_error", &message);
    assert!(message.contains("details, line "), "{message}");
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn a_value_that_would_be_refused_is_not_repeated() {
    let path = file("set", "interval = 500\n");
    let key = |dotted: &str| -> Vec<String> { dotted.split('.').map(Into::into).collect() };
    for dotted in [
        "cover.provider.imgbb.api_key",
        "cover.provider.catbox.user_hash",
    ] {
        for value in [
            "918273645".to_string(),
            format!("[\"{}\"]", cases::MARK),
            format!("{{\"a\":\"{}\"}}", cases::MARK),
            cases::MARK.to_string(),
        ] {
            let said = settings::set_setting(&path, &key(dotted), &value).expect_err(dotted);
            assert_clean(dotted, "set", &said);
        }
    }
    fs::remove_dir_all(path.parent().unwrap()).unwrap();
}
