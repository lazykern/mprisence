//! Taking back one write. The caller holds the token, so nothing is kept between the two.

use std::path::Path;

use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Key};

use crate::config::{
    edit::{edit_document, edit_text_atomic, remove_keeping_comments, syntax_error, Removal},
    load_default_config,
    settings::{
        apply_prepared_change, is_secret_path, keys_in, prepare_setting, remove_empty, touched,
        user_has_path, PreparedChange,
    },
};

const SECRET_KEYS: [(&str, &str); 2] = [("imgbb", "api_key"), ("catbox", "user_hash")];

#[derive(Serialize, Deserialize)]
struct Undo {
    /// Hashes of the whole file on both sides of the write.
    before: String,
    after: String,
    edits: Vec<Edit>,
    removed: Vec<Removed>,
    /// Each written path with a hash of what the write left in it.
    #[serde(default)]
    written: Vec<(Vec<String>, String)>,
}

/// `added` lines at line `at` of the new file were `old` before the write.
#[derive(Serialize, Deserialize)]
struct Edit {
    at: usize,
    added: usize,
    old: String,
}

/// A key or entry the write took out, with its own text. The lines around it are only kept as
/// hashes, since one of them may hold a secret.
#[derive(Serialize, Deserialize)]
struct Removed {
    path: Vec<String>,
    text: String,
    previous: Option<String>,
    next: Option<String>,
}

fn hash(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

/// A hash of what the user's table holds at `path`, under either of its names.
fn held(table: &toml::Value, path: &[String]) -> String {
    let value = touched(path).into_iter().find_map(|keys| {
        keys.iter()
            .try_fold(table, |table, key| table.get(key))
            .map(toml::Value::to_string)
    });
    hash(&value.unwrap_or_default())
}

fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

fn anchor(line: &&str) -> String {
    hash(line.trim_end())
}

fn filled(line: &&str) -> bool {
    !line.trim().is_empty()
}

/// The token for a write of `paths`, unless it would carry a secret.
pub(crate) fn record(before: &str, after: &str, paths: &[Vec<String>]) -> Option<String> {
    if before == after || paths.iter().any(|path| is_secret_path(path)) {
        return None;
    }
    let removed: Vec<Removed> = paths
        .iter()
        .filter_map(|path| removed_by_write(before, after, path))
        .collect();
    let edits = diff(before, after);
    let kept = edits
        .iter()
        .map(|edit| &edit.old)
        .chain(removed.iter().map(|removed| &removed.text));
    let secrets: Vec<String> = [before, after].into_iter().flat_map(secrets).collect();
    for text in kept {
        if SECRET_KEYS.iter().any(|(_, key)| text.contains(key))
            || secrets.iter().any(|secret| text.contains(secret))
        {
            return None;
        }
    }
    let table = parse(after)?;
    let written = paths
        .iter()
        .map(|path| (path.clone(), held(&table, path)))
        .collect();
    serde_json::to_string(&Undo {
        before: hash(before),
        after: hash(after),
        edits,
        removed,
        written,
    })
    .ok()
}

fn parse(text: &str) -> Option<toml::Value> {
    toml::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn secrets(text: &str) -> Vec<String> {
    let Some(value) = parse(text) else {
        return Vec::new();
    };
    SECRET_KEYS
        .iter()
        .filter_map(|(provider, key)| {
            let secret = value
                .get("cover")?
                .get("provider")?
                .get(provider)?
                .get(key)?;
            secret
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .collect()
}

fn removed_by_write(before: &str, after: &str, path: &[String]) -> Option<Removed> {
    if !user_has_path(&parse(before)?, path) || user_has_path(&parse(after)?, path) {
        return None;
    }
    let mut doc: DocumentMut = before.parse().ok()?;
    let normalized = doc.to_string();
    let removal = if path.len() == 2 {
        Removal::Entry
    } else {
        Removal::Setting
    };
    let keys = keys_in(&doc, path);
    let text = remove_keeping_comments(&mut doc, &keys, removal).ok()?;
    let rest = doc.to_string();
    let (old, rest) = (lines(&normalized), lines(&rest));
    let at = old.iter().zip(&rest).take_while(|(a, b)| a == b).count();
    Some(Removed {
        path: path.to_vec(),
        text,
        previous: rest[..at].iter().rev().find(|l| filled(l)).map(anchor),
        next: rest[at..].iter().find(|l| filled(l)).map(anchor),
    })
}

/// The line edits from `before` to `after`, along their longest common subsequence.
fn diff(before: &str, after: &str) -> Vec<Edit> {
    let (old, new) = (lines(before), lines(after));
    let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let a = &old[head..old.len() - tail];
    let b = &new[head..new.len() - tail];
    let width = b.len() + 1;
    let mut common = vec![0u32; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            common[i * width + j] = if a[i] == b[j] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }
    let mut edits: Vec<Edit> = Vec::new();
    let (mut i, mut j) = (0, 0);
    let mut open = false;
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            (i, j, open) = (i + 1, j + 1, false);
            continue;
        }
        if !open {
            edits.push(Edit {
                at: head + j,
                added: 0,
                old: String::new(),
            });
            open = true;
        }
        let edit = edits.last_mut().expect("just pushed");
        if j == b.len() || i < a.len() && common[(i + 1) * width + j] >= common[i * width + j + 1] {
            edit.old.push_str(a[i]);
            i += 1;
        } else {
            edit.added += 1;
            j += 1;
        }
    }
    edits
}

fn rebuild(current: &str, edits: &[Edit]) -> String {
    let new = lines(current);
    let mut text = String::new();
    let mut taken = 0;
    for edit in edits {
        let at = edit.at.clamp(taken, new.len());
        text.extend(new[taken..at].iter().copied());
        text.push_str(&edit.old);
        taken = (at + edit.added).min(new.len());
    }
    text.extend(new[taken..].iter().copied());
    text
}

/// Takes back the write `token` came from. An unchanged file gets its earlier bytes. A changed one
/// keeps its changes: what was removed goes back with its own text, and `changes` set the old values.
/// Nothing is written when a key or entry the write touched was changed since.
pub fn undo(cfg_path: &Path, token: &str, changes: &[(Vec<String>, String)]) -> Result<(), String> {
    let undo: Undo =
        serde_json::from_str(token).map_err(|_| "This could not be undone.".to_string())?;
    let defaults = load_default_config().map_err(|e| e.to_string())?;
    let mut prepared = Vec::with_capacity(changes.len());
    for (path, value) in changes {
        let change = if value == "null" {
            PreparedChange::Reset(path.clone())
        } else {
            prepare_setting(path, value, &defaults)?
        };
        prepared.push((path, change));
    }
    edit_text_atomic(cfg_path, |current| {
        if hash(current) == undo.after {
            let text = rebuild(current, &undo.edits);
            if hash(&text) == undo.before {
                return Ok(text);
            }
        }
        // What was changed again since the write is newer than what undo holds.
        if let Some(table) = parse(current) {
            let newer = undo
                .written
                .iter()
                .find(|(path, was)| held(&table, path) != *was);
            if let Some((path, _)) = newer {
                return Err(format!(
                    "This could not be undone, because {} changed in config.toml since.",
                    path.join(".")
                ));
            }
        }
        edit_document(current, |doc| {
            // A key the user's table already has, under either name, takes the old value instead.
            let held = parse(&doc.to_string()).ok_or("This could not be undone.")?;
            let taken = |removed: &Removed| {
                changes.iter().any(|(path, _)| {
                    let keys = touched(path);
                    keys.contains(&removed.path) && keys.iter().any(|k| user_has_path(&held, k))
                })
            };
            let mut restored = Vec::new();
            for removed in undo.removed.iter().filter(|removed| !taken(removed)) {
                let text = doc.to_string();
                let there = parse(&text).is_some_and(|v| user_has_path(&v, &removed.path));
                let placed = (!there).then(|| place(&text, removed)).flatten();
                match placed {
                    Some(placed) => {
                        *doc = placed
                            .parse()
                            .map_err(|e: toml_edit::TomlError| syntax_error(&placed, e))?;
                        restored.push(&removed.path);
                    }
                    None if !changes.is_empty() => {}
                    None if there => {
                        return Err(format!(
                            "This could not be undone, because {} is in the settings again.",
                            removed.path.join(".")
                        ))
                    }
                    None => {
                        return Err(
                            "This could not be undone without changing other settings.".to_string()
                        )
                    }
                }
            }
            if changes.is_empty() && restored.is_empty() {
                return Err("This could not be undone.".to_string());
            }
            for (path, change) in prepared {
                if !touched(path).iter().any(|p| restored.contains(&p)) {
                    apply_prepared_change(doc, change)?;
                }
            }
            Ok(())
        })
    })
    .map(|_| ())
}

fn without(mut value: toml::Value, path: &[String]) -> toml::Value {
    remove_empty(&mut value, path);
    value
}

/// Puts the removed text back where its neighbours still are, or else wherever it means the same.
fn place(current: &str, removed: &Removed) -> Option<String> {
    let all = lines(current);
    let only = |wanted: &Option<String>| {
        let wanted = wanted.as_ref()?;
        let mut found = (0..all.len()).filter(|&i| anchor(&all[i]) == *wanted);
        found.next().filter(|_| found.next().is_none())
    };
    let headers = (0..all.len()).filter(|&i| all[i].trim_start().starts_with('['));
    let above = |mut at: usize| {
        while at > 0 && !filled(&all[at - 1]) {
            at -= 1;
        }
        at
    };
    let positions = only(&removed.previous)
        .map(|i| i + 1)
        .into_iter()
        .chain(only(&removed.next).map(above))
        .chain([all.len()])
        .chain(headers.clone().map(|i| i + 1))
        .chain(headers.map(above).take(1));

    let parent = &removed.path[..removed.path.len() - 1];
    let header: Vec<String> = parent.iter().map(|k| Key::new(k).to_string()).collect();
    let under_header = format!("[{}]\n{}", header.join("."), removed.text);

    let wanted = without(parse(current)?, &removed.path);
    let holds = |text: &String| {
        parse(text).is_some_and(|v| {
            user_has_path(&v, &removed.path) && without(v, &removed.path) == wanted
        })
    };
    let insert = |at: usize, block: &str| {
        let mut text: String = all[..at].concat();
        let apart = at == all.len() && block.starts_with('[') && !text.is_empty();
        if apart && !text.ends_with("\n\n") {
            text.push('\n');
        }
        text.push_str(block);
        if !block.ends_with('\n') {
            text.push('\n');
        }
        text.extend(all[at..].iter().copied());
        text
    };
    positions
        .map(|at| insert(at, &removed.text))
        .chain((!parent.is_empty()).then(|| insert(all.len(), &under_header)))
        .find(holds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        edit::{remove_source_entry, SourceKind},
        settings::{reset_setting, set_setting, set_settings},
    };
    use std::{
        os::unix::fs::{symlink, PermissionsExt},
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    struct Dir(PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn config(text: &str) -> (Dir, PathBuf) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mprisence-undo-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, text).unwrap();
        (Dir(dir), path)
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    fn key(dotted: &str) -> Vec<String> {
        dotted.split('.').map(str::to_string).collect()
    }

    const PLAYER: &str = "# top\ninterval = 2000 # ms\n\n# my player\n[player.mine] # header\n# inside\nname = \"Mine\" # beside\nmatch_patterns = [\n  \"mine\", # one\n]\n# trailing\n\n# next one\n[player.other]\nname = \"Other\"\n";
    const WEBSITE: &str = "[web_player.mine]\nmatch_patterns = [\"mine.example\"]\nname = \"Mine\"\n\n[web_player.mine.cover]\n\n[web_player.other]\nmatch_patterns = [\"other.example\"]\n";
    const DOTTED: &str = "[player]\n# my player\nmine.name = \"Mine\" # beside\nmine.match_patterns = [\"mine\"]\nother.name = \"Other\"\n\n[cover]\n";
    const INLINE: &str =
        "[player]\nmine = { name = \"Mine\" } # beside\nother = { name = \"Other\" }\n\n[cover]\n";
    const ROOT: &str = "player.mine.name = \"Mine\" # beside\ninterval = 2000\n\n[cover]\n";
    const ALONE: &str = "[player]\nmine = { name = \"Mine\" }\n";

    fn kind_of(text: &str) -> SourceKind {
        if text.contains("web_player") {
            SourceKind::Website
        } else {
            SourceKind::Player
        }
    }

    fn shapes() -> Vec<String> {
        let mut shapes: Vec<String> = [PLAYER, WEBSITE, DOTTED, INLINE, ROOT, ALONE]
            .map(str::to_string)
            .to_vec();
        shapes.push(PLAYER.replace('\n', "\r\n"));
        shapes.push(PLAYER.trim_end().to_string());
        shapes.push(format!("\u{feff}{DOTTED}"));
        shapes.push("[player.mine]\nname = \"Mine\"\n".to_string());
        shapes
    }

    fn remove(path: &Path, text: &str) -> String {
        remove_source_entry(path, kind_of(text), "mine")
            .unwrap()
            .expect("a token")
    }

    fn parsed(text: &str) -> toml::Value {
        toml::from_str(text.trim_start_matches('\u{feff}')).unwrap()
    }

    #[test]
    fn an_unchanged_file_comes_back_byte_for_byte() {
        for text in shapes() {
            let (_dir, path) = config(&text);
            let token = remove(&path, &text);
            assert_ne!(read(&path), text);
            undo(&path, &token, &[]).unwrap();
            assert_eq!(read(&path), text, "{text:?}");
        }
    }

    #[test]
    fn a_link_and_the_file_mode_stay() {
        let (dir, path) = config("");
        let real = dir.0.join("real.toml");
        std::fs::write(&real, PLAYER).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::fs::remove_file(&path).unwrap();
        symlink(&real, &path).unwrap();
        let token = remove(&path, PLAYER);
        undo(&path, &token, &[]).unwrap();
        assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
        assert_eq!(
            std::fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(read(&real), PLAYER);
    }

    #[test]
    fn a_changed_file_keeps_its_changes_and_gets_the_entry_back() {
        let (before, after) = (
            "allowed_players = [\"vlc\"]\n",
            "\n[time]\nas_elapsed = true\n",
        );
        for text in shapes() {
            for (head, tail) in [(before, ""), ("", after), (before, after)] {
                let (_dir, path) = config(&text);
                let token = remove(&path, &text);
                let bom = read(&path).starts_with('\u{feff}');
                let rest = read(&path).trim_start_matches('\u{feff}').to_string();
                let changed = format!("{}{head}{rest}{tail}", if bom { "\u{feff}" } else { "" });
                if toml::from_str::<toml::Value>(changed.trim_start_matches('\u{feff}')).is_err() {
                    continue;
                }
                std::fs::write(&path, &changed).unwrap();
                undo(&path, &token, &[]).unwrap_or_else(|e| panic!("{e}: {changed:?}"));
                let now = read(&path);
                let mine = |t: &str| {
                    let v = parsed(t);
                    let section = if v.get("player").is_some() {
                        "player"
                    } else {
                        "web_player"
                    };
                    v[section].get("mine").cloned()
                };
                assert_eq!(mine(&now), mine(&text), "{now:?}");
                let mut others = parsed(&now);
                let mut kept = parsed(&changed);
                for v in [&mut others, &mut kept] {
                    for section in ["player", "web_player"] {
                        if let Some(t) = v.get_mut(section).and_then(|s| s.as_table_mut()) {
                            t.remove("mine");
                            if t.is_empty() {
                                v.as_table_mut().unwrap().remove(section);
                            }
                        }
                    }
                }
                assert_eq!(others, kept, "{now:?}");
                for comment in text
                    .lines()
                    .filter_map(|l| l.find('#').map(|i| l[i..].trim_end()))
                {
                    assert!(now.contains(comment), "{comment}: {now:?}");
                }
            }
        }
    }

    #[test]
    fn the_entry_goes_back_under_its_comment() {
        let (_dir, path) = config(PLAYER);
        let token = remove(&path, PLAYER);
        let changed = read(&path)
            .replace("2000", "3000")
            .replace("\"Other\"", "\"O\"");
        std::fs::write(&path, changed).unwrap();
        undo(&path, &token, &[]).unwrap();
        assert_eq!(
            read(&path),
            PLAYER.replace("2000", "3000").replace("\"Other\"", "\"O\"")
        );
    }

    #[test]
    fn an_entry_that_is_there_again_is_left_alone() {
        for again in ["[player.MINE]\nname = \"New\"\n", "[player]\nmine = {}\n"] {
            let (_dir, path) = config(PLAYER);
            let token = remove(&path, PLAYER);
            let text = format!(
                "{}\n{again}",
                read(&path).replace("[player.other]", "[player.another]")
            );
            std::fs::write(&path, &text).unwrap();
            let err = undo(&path, &token, &[]).unwrap_err();
            assert!(err.contains("could not be undone"), "{err}");
            assert_eq!(read(&path), text);
        }
    }

    const SECRETS: &str = "[cover.provider.imgbb]\napi_key = \"IMGBBSECRET\"\n[player.mine]\nname = \"Mine\"\n[cover.provider.catbox]\nuser_hash = \"CATBOXSECRET\"\n[player.mine.sub]\n";

    #[test]
    fn a_token_never_holds_a_secret() {
        let (_dir, path) = config(SECRETS);
        let token = remove(&path, SECRETS);
        assert!(!token.contains("SECRET"), "{token}");
        undo(&path, &token, &[]).unwrap();
        assert_eq!(read(&path), SECRETS);

        let inline = "[cover.provider]\nimgbb = { api_key = \"IMGBBSECRET\", expiration = 100 }\n";
        let (_dir, path) = config(inline);
        let token = set_setting(&path, &key("cover.provider.imgbb.expiration"), "200").unwrap();
        assert_eq!(token, None);
        let secret = key("cover.provider.imgbb.api_key");
        assert_eq!(set_setting(&path, &secret, "\"other\"").unwrap(), None);
    }

    fn back(path: &[String], value: &str) -> Vec<(Vec<String>, String)> {
        vec![(path.to_vec(), value.to_string())]
    }

    #[test]
    fn a_reset_is_undone_with_its_comment_and_place() {
        let text = "interval = 3000 # slow\n\n[player.mine] # header\nname = \"Mine\" # beside\nignore = true\n";
        for (dotted, value) in [
            ("interval", "3000"),
            ("player.mine.name", "\"Mine\""),
            ("player.mine.ignore", "true"),
        ] {
            let path = key(dotted);
            let (_dir, file) = config(text);
            let token = reset_setting(&file, &path).unwrap().expect("a token");
            undo(&file, &token, &back(&path, value)).unwrap();
            assert_eq!(read(&file), text, "{dotted}");

            let token = reset_setting(&file, &path).unwrap().expect("a token");
            let changed = format!("{}\n[time]\nas_elapsed = true\n", read(&file));
            std::fs::write(&file, &changed).unwrap();
            undo(&file, &token, &back(&path, value)).unwrap();
            assert_eq!(
                read(&file),
                format!("{text}\n[time]\nas_elapsed = true\n"),
                "{dotted}"
            );
        }
    }

    #[test]
    fn the_only_key_of_a_table_comes_back_with_its_comment() {
        let text = "[player.mine]\nname = \"Mine\" # beside\n";
        let path = key("player.mine.name");
        let (_dir, file) = config(text);
        let token = reset_setting(&file, &path).unwrap().expect("a token");
        std::fs::write(&file, "interval = 1000\n").unwrap();
        undo(&file, &token, &back(&path, "\"Mine\"")).unwrap();
        assert_eq!(read(&file), format!("interval = 1000\n\n{text}"));
    }

    #[test]
    fn a_change_is_undone_to_the_same_file() {
        for (text, dotted, new, old) in [
            (
                "allowed_players = [\n  \"vlc\", # mine\n]\n",
                "allowed_players",
                "[\"mpv\"]",
                "[\"vlc\"]",
            ),
            (
                "[player.mine]\nmatch_pattern = \"a\" # mine\n",
                "player.mine.match_patterns",
                "[\"b\"]",
                "[\"a\"]",
            ),
            ("# only\n", "player.mine.name", "\"B\"", "null"),
        ] {
            let path = key(dotted);
            let (_dir, file) = config(text);
            let token = set_setting(&file, &path, new).unwrap().expect("a token");
            undo(&file, &token, &back(&path, old)).unwrap();
            assert_eq!(read(&file), text, "{dotted}");

            let token = set_setting(&file, &path, new).unwrap().expect("a token");
            let changed = format!("{}\n[time]\nas_elapsed = true\n", read(&file));
            std::fs::write(&file, &changed).unwrap();
            undo(&file, &token, &back(&path, old)).unwrap();
            let now = read(&file);
            assert!(now.contains("as_elapsed = true"), "{now}");
            let value = serde_json::to_value(parsed(&now)).unwrap();
            let held = path.iter().try_fold(&value, |v, k| v.get(k));
            let expected: Option<serde_json::Value> = serde_json::from_str(old).unwrap();
            assert_eq!(held, expected.as_ref().filter(|v| !v.is_null()), "{now}");
            if dotted != "allowed_players" {
                assert_eq!(
                    now.matches("# mine").count(),
                    text.matches("# mine").count(),
                    "{now}"
                );
            }
        }
    }

    #[test]
    fn a_reset_of_both_keys_brings_both_back_to_a_changed_file() {
        let text = "[player.mine]\nmatch_pattern = \"a\" # one\nmatch_patterns = [\"b\"] # two\nignore = true\n";
        let path = key("player.mine.match_patterns");
        let (_dir, file) = config(text);
        let token = reset_setting(&file, &path).unwrap().expect("a token");
        let tail = "\n[time]\nas_elapsed = true\n";
        std::fs::write(&file, format!("{}{tail}", read(&file))).unwrap();
        undo(&file, &token, &back(&path, "[\"a\",\"b\"]")).unwrap();
        assert_eq!(read(&file), format!("{text}{tail}"));
    }

    #[test]
    fn a_batch_is_undone_to_the_same_file() {
        let text = "interval = 3000 # slow\n# kept\n";
        let changes = vec![
            (key("interval"), "1000".to_string()),
            (key("time.as_elapsed"), "true".to_string()),
        ];
        let (_dir, file) = config(text);
        let token = set_settings(&file, &changes).unwrap().expect("a token");
        undo(&file, &token, &back(&key("interval"), "3000")).unwrap();
        assert_eq!(read(&file), text);
    }
}
