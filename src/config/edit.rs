use crate::config::undo;
use crate::utils::normalize_player_identity;
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions, TryLockError},
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use toml_edit::{Array, DocumentMut, Item, Key, Table, TableLike};
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Player,
    Website,
}

impl SourceKind {
    fn table_name(self) -> &'static str {
        match self {
            SourceKind::Player => "player",
            SourceKind::Website => "web_player",
        }
    }
}

pub fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("mprisence")
        .join("config.toml")
}

pub fn load_config_fresh(path: &Path) -> Result<super::Config, String> {
    super::load_config_from_file(path).map_err(|e| e.to_string())
}

pub fn replace_value_keeping_decor(existing: &mut Item, mut new_item: Item) {
    if let (Some(old_val), Some(new_val)) = (existing.as_value(), new_item.as_value_mut()) {
        let old_decor = old_val.decor();
        if let Some(prefix) = old_decor.prefix() {
            new_val.decor_mut().set_prefix(prefix.clone());
        }
        if let Some(suffix) = old_decor.suffix() {
            new_val.decor_mut().set_suffix(suffix.clone());
        }
    }
    *existing = new_item;
}

pub fn set_source_ignore(
    path: &Path,
    kind: SourceKind,
    key: &str,
    ignore: bool,
) -> Result<(), String> {
    let target_norm = normalize_player_identity(key);
    edit_config_atomic(path, |doc| {
        let section = ensure_table_mut(doc, kind.table_name())?;
        let existing_key = section
            .iter()
            .find(|(k, _)| normalize_player_identity(k) == target_norm)
            .map(|(k, _)| k.to_string());
        let entry_key = existing_key.as_deref().unwrap_or(key);
        let entry = ensure_table_like_mut(section, entry_key)?;
        let item = toml_edit::value(ignore);
        if let Some(existing) = entry.get_mut("ignore") {
            replace_value_keeping_decor(existing, item);
        } else {
            entry.insert("ignore", item);
        }
        Ok(())
    })
    .map(|_| ())
}

pub fn add_source_entry(
    path: &Path,
    kind: SourceKind,
    name: &str,
    match_pattern: &str,
    ignore: bool,
    allow_streaming: bool,
    bundled_keys: &HashSet<String>,
) -> Result<String, String> {
    add_source_entry_with_details(
        path,
        kind,
        name,
        match_pattern,
        ignore,
        allow_streaming,
        None,
        None,
        bundled_keys,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn add_source_entry_with_details(
    path: &Path,
    kind: SourceKind,
    name: &str,
    match_pattern: &str,
    ignore: bool,
    allow_streaming: bool,
    icon: Option<&str>,
    app_id: Option<&str>,
    bundled_keys: &HashSet<String>,
) -> Result<String, String> {
    let mut chosen = String::new();
    edit_config_atomic(path, |doc| {
        chosen = insert_source_entry(
            doc,
            kind,
            name,
            match_pattern,
            ignore,
            allow_streaming,
            icon,
            app_id,
            bundled_keys,
        )?;
        Ok(())
    })
    .map(|_| ())?;
    Ok(chosen)
}

#[allow(clippy::too_many_arguments)]
pub fn insert_source_entry(
    doc: &mut DocumentMut,
    kind: SourceKind,
    name: &str,
    match_pattern: &str,
    ignore: bool,
    allow_streaming: bool,
    icon: Option<&str>,
    app_id: Option<&str>,
    bundled_keys: &HashSet<String>,
) -> Result<String, String> {
    let mut taken: HashSet<String> = bundled_keys.iter().cloned().collect();
    if let Some(table) = doc
        .get(kind.table_name())
        .and_then(|item| item.as_table_like())
    {
        for (k, _) in table.iter() {
            taken.insert(normalize_player_identity(k));
        }
    }
    let slug = slugify_key(name, &taken, kind);
    let section = ensure_table_mut(doc, kind.table_name())?;
    let entry = ensure_table_like_mut(section, &slug)?;
    let mut patterns = Array::new();
    patterns.push(match_pattern);
    entry.insert("match_patterns", Item::Value(patterns.into()));
    entry.insert("name", toml_edit::value(name));
    entry.insert("ignore", toml_edit::value(ignore));
    if kind == SourceKind::Player && allow_streaming {
        entry.insert("allow_streaming", toml_edit::value(true));
    }
    if let Some(icon) = icon.map(str::trim).filter(|s| !s.is_empty()) {
        entry.insert("icon", toml_edit::value(icon));
    }
    if let Some(app_id) = app_id.map(str::trim).filter(|s| !s.is_empty()) {
        entry.insert("app_id", toml_edit::value(app_id));
    }
    Ok(slug)
}

pub fn allow_and_show_entry(
    doc: &mut DocumentMut,
    kind: SourceKind,
    entry_key: &str,
    allowed_rule: Option<&str>,
) -> Result<(), String> {
    if let Some(rule) = allowed_rule {
        let mut arr = match doc.get("allowed_players").and_then(Item::as_array) {
            Some(existing) => existing.clone(),
            None => Array::new(),
        };
        let already = arr.iter().any(|v| v.as_str() == Some(rule));
        if !already {
            arr.push(rule);
            let new_item = Item::Value(arr.into());
            if let Some(existing) = doc.get_mut("allowed_players") {
                replace_value_keeping_decor(existing, new_item);
            } else {
                doc.insert("allowed_players", new_item);
            }
        }
    }
    let section = ensure_table_mut(doc, kind.table_name())?;
    let existing_key = section
        .iter()
        .find(|(k, _)| normalize_player_identity(k) == normalize_player_identity(entry_key))
        .map(|(k, _)| k.to_string());
    let key = existing_key.as_deref().unwrap_or(entry_key);
    let entry = ensure_table_like_mut(section, key)?;
    let item = toml_edit::value(false);
    if let Some(existing) = entry.get_mut("ignore") {
        replace_value_keeping_decor(existing, item);
    } else {
        entry.insert("ignore", item);
    }
    Ok(())
}

pub fn slugify_key(name: &str, existing: &HashSet<String>, kind: SourceKind) -> String {
    let mut base = String::new();
    let mut prev_underscore = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
            prev_underscore = false;
        } else if !prev_underscore {
            base.push('_');
            prev_underscore = true;
        }
    }
    let base = base.trim_matches('_');
    let fallback = match kind {
        SourceKind::Player => "player",
        SourceKind::Website => "site",
    };
    let stem = if base.is_empty() || base == "default" {
        fallback
    } else {
        base
    };
    if !existing.contains(stem) && stem != "default" {
        return stem.to_string();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{stem}_{n}");
        if !existing.contains(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

pub fn parse_website_host(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Enter a website address.".to_string());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("Website address cannot contain spaces.".to_string());
    }
    let parsed = if trimmed.contains("://") {
        let url = Url::parse(trimmed).map_err(|_| "Enter a valid website address.".to_string())?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("Only http:// and https:// website addresses are supported.".to_string());
        }
        url
    } else {
        Url::parse(&format!("https://{trimmed}"))
            .map_err(|_| "Enter a valid website address.".to_string())?
    };
    let Some(host) = parsed.host_str() else {
        return Err("Enter a valid website address.".to_string());
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let valid_chars = host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
    if host.is_empty()
        || !valid_chars
        || !(host.contains('.') || host == "localhost" || host.starts_with('['))
    {
        return Err("Enter a valid website address.".to_string());
    }
    Ok(host)
}

fn ensure_table_mut<'a>(doc: &'a mut DocumentMut, name: &str) -> Result<&'a mut Table, String> {
    if !doc.contains_key(name) {
        let mut table = Table::new();
        table.set_implicit(true);
        doc[name] = Item::Table(table);
    }
    doc[name]
        .as_table_mut()
        .ok_or_else(|| format!("[{name}] in config.toml is not a table."))
}

fn ensure_table_like_mut<'a>(
    parent: &'a mut Table,
    key: &str,
) -> Result<&'a mut dyn TableLike, String> {
    if !parent.contains_key(key) {
        parent.insert(key, Item::Table(Table::new()));
    }
    parent
        .get_mut(key)
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| format!("Entry '{key}' in config.toml is not a table."))
}

/// Returns what `undo::undo` needs to put the entry back.
pub fn remove_source_entry(
    path: &Path,
    kind: SourceKind,
    key: &str,
) -> Result<Option<String>, String> {
    let target_norm = normalize_player_identity(key);
    let mut removed = vec![kind.table_name().to_string(), target_norm.clone()];
    let (before, after) = edit_config_atomic(path, |doc| {
        if let Some(section) = doc.get(kind.table_name()).and_then(Item::as_table_like) {
            let existing_key = section
                .iter()
                .find(|(k, _)| normalize_player_identity(k) == target_norm)
                .map(|(k, _)| k.to_string());
            if let Some(existing_key) = existing_key {
                removed[1] = existing_key;
                let target = removed.clone();
                remove_keeping_comments(doc, &target, Removal::Entry)?;
            }
        }
        Ok(())
    })?;
    Ok(undo::record(&before, &after, &[removed]))
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Removal {
    /// A reset takes the lines of the keys and table headers, and nothing else.
    Setting,
    /// A removed entry also takes the comments inside it.
    Entry,
    /// An emptied table loses its header line only.
    Header,
}

/// Removes `path` and any table it leaves empty by cutting their lines out of the text, so
/// every other line stays as the user wrote it.
pub(crate) fn remove_keeping_comments(
    doc: &mut DocumentMut,
    path: &[String],
    removal: Removal,
) -> Result<String, String> {
    let taken = cut(doc, path, removal)?;
    if taken.is_empty() {
        return Ok(taken);
    }
    for depth in (1..path.len()).rev() {
        let parent = &path[..depth];
        let Some(item) = lookup(doc.as_item(), parent) else {
            continue;
        };
        let Some(table) = item.as_table_like() else {
            break;
        };
        // A header over nothing but subtables is what setting a key in an implicit table adds.
        let bare = removal == Removal::Setting
            && depth + 1 == path.len()
            && item
                .as_table()
                .is_some_and(|t| !t.is_dotted() && !has_comment(t))
            && table
                .iter()
                .all(|(_, child)| child.as_table().is_some_and(|t| !t.is_dotted()));
        if !table.is_empty() && !bare {
            break;
        }
        cut(doc, parent, Removal::Header)?;
    }
    Ok(taken)
}

fn has_comment(table: &Table) -> bool {
    table
        .decor()
        .suffix()
        .and_then(|suffix| suffix.as_str())
        .is_some_and(|suffix| suffix.contains('#'))
}

fn lookup<'a>(root: &'a Item, path: &[String]) -> Option<&'a Item> {
    path.iter()
        .try_fold(root, |item, key| item.as_table_like()?.get(key))
}

/// Takes `match_pattern` out of a table whose `match_patterns` is about to be written: the key
/// is renamed when it is alone, and otherwise dropped. Its comments stay either way.
pub(crate) fn fold_single_pattern(doc: &mut DocumentMut, path: &[String]) -> Result<(), String> {
    let text = doc.to_string();
    let parsed = toml_edit::Document::parse(text.as_str()).map_err(|e| e.to_string())?;
    let (name, parents) = path.split_last().ok_or("Empty setting path.")?;
    let mut table: &dyn TableLike = parsed.as_table();
    let mut inline = false;
    for key in parents {
        let Some(item) = table.get(key) else {
            return Ok(());
        };
        inline |= item.is_inline_table();
        let Some(child) = item.as_table_like() else {
            return Ok(());
        };
        table = child;
    }
    let Some((key, item)) = table.get_key_value(name) else {
        return Ok(());
    };
    let (Some(key), Some(value)) = (key.span(), item.span()) else {
        return Ok(());
    };
    let mut rest = text.clone();
    if !table.contains_key("match_patterns") {
        rest.replace_range(key, "match_patterns");
    } else {
        let after = &text[value.end..line_end(&text, value.end)];
        if inline || !after.trim_start().starts_with('#') {
            return remove_keeping_comments(doc, path, Removal::Setting).map(|_| ());
        }
        let line = line_start(&text, key.start);
        let indent = text[line..].len() - text[line..].trim_start().len();
        let comment = value.end + after.len() - after.trim_start().len();
        rest.replace_range(line + indent..comment, "");
    }
    *doc = rest
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    Ok(())
}

/// Cuts one item, without looking at its parents, and returns the cut text. A table that still
/// has subtables keeps them when only its own header is meant.
fn cut(doc: &mut DocumentMut, path: &[String], removal: Removal) -> Result<String, String> {
    let text = doc.to_string();
    let parsed = toml_edit::Document::parse(text.as_str()).map_err(|e| e.to_string())?;
    let (name, parents) = path.split_last().ok_or("Empty setting path.")?;
    let mut table: &dyn TableLike = parsed.as_table();
    let mut inline = false;
    for key in parents {
        let Some(item) = table.get(key) else {
            return Ok(String::new());
        };
        inline |= item.is_inline_table();
        let Some(child) = item.as_table_like() else {
            return Ok(String::new());
        };
        table = child;
    }
    let Some((key, item)) = table.get_key_value(name) else {
        return Ok(String::new());
    };
    let mut lines = Vec::new();
    if inline {
        lines.extend(inline_span(table, name));
    } else if let Some(table) = item.as_table().filter(|_| removal == Removal::Header) {
        header_lines(&text, table, &mut lines);
    } else {
        item_lines(&text, key, item, removal, &mut lines);
    }
    if lines.is_empty() {
        return Ok(String::new());
    }
    lines.sort_by_key(|range| range.start);
    let taken = lines.iter().map(|range| &text[range.clone()]).collect();
    let mut rest = text.clone();
    for range in lines.into_iter().rev() {
        rest.replace_range(range, "");
    }
    *doc = rest
        .parse()
        .map_err(|e: toml_edit::TomlError| e.to_string())?;
    Ok(taken)
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i + 1)
}

/// The end of the comments that close an entry. Comments that run into the next header
/// belong to that one.
fn past_comments(text: &str, from: usize) -> usize {
    let mut end = from;
    for line in text[from..].split_inclusive('\n') {
        match line.trim_start().chars().next() {
            Some('#') => end += line.len(),
            Some('[') => return from,
            _ => break,
        }
    }
    end
}

/// The header line of a table, with the blank line that set it apart.
fn header_lines(text: &str, table: &Table, lines: &mut Vec<Range<usize>>) {
    if table.is_implicit() || table.is_dotted() {
        return;
    }
    let Some(span) = table.span() else {
        return;
    };
    let mut start = line_start(text, span.start);
    if start > 0 {
        let previous = line_start(text, start - 1);
        if text[previous..start].trim().is_empty() {
            start = previous;
        }
    }
    lines.push(start..line_end(text, span.start));
}

fn item_lines(text: &str, key: &Key, item: &Item, removal: Removal, lines: &mut Vec<Range<usize>>) {
    if let Some(table) = item.as_table() {
        let first = lines.len();
        header_lines(text, table, lines);
        let mut own_end = None;
        for (name, child) in table.iter() {
            let Some((key, _)) = table.get_key_value(name) else {
                continue;
            };
            let before = lines.len();
            item_lines(text, key, child, removal, lines);
            if child.is_value() || child.as_table().is_some_and(Table::is_dotted) {
                own_end = own_end.max(lines[before..].iter().map(|range| range.end).max());
            }
        }
        // One range from the header to its last own key takes the comments between them.
        if removal == Removal::Entry && !table.is_dotted() && !table.is_implicit() {
            if let Some(header) = lines.get(first).cloned() {
                let end = past_comments(text, own_end.unwrap_or(header.end));
                lines[first] = header.start..end;
                let mut index = 0;
                lines.retain(|range| {
                    index += 1;
                    index <= first + 1 || range.start < header.end || range.end > end
                });
            }
        }
    } else if let (Some(key), Some(value)) = (key.span(), item.span()) {
        lines.push(line_start(text, key.start)..line_end(text, value.end));
    }
}

/// A key of an inline table with the comma that joins it to its neighbour.
fn inline_span(table: &dyn TableLike, name: &str) -> Option<Range<usize>> {
    let spans: Vec<(&str, Range<usize>)> = table
        .iter()
        .filter_map(|(key, value)| {
            let start = table.key(key)?.span()?.start;
            Some((key, start..value.span()?.end))
        })
        .collect();
    let at = spans.iter().position(|(key, _)| *key == name)?;
    let own = &spans[at].1;
    Some(match (at.checked_sub(1), spans.get(at + 1)) {
        (Some(previous), _) => spans[previous].1.end..own.end,
        (None, Some((_, next))) => own.start..next.start,
        (None, None) => own.clone(),
    })
}

/// Returns the file as it was and as it is now.
pub fn edit_config_atomic(
    path: &Path,
    mutate: impl FnOnce(&mut DocumentMut) -> Result<(), String>,
) -> Result<(String, String), String> {
    edit_config_atomic_inner(path, |content| edit_document(content, mutate), |_| {})
}

/// Like `edit_config_atomic`, for an edit that writes the text itself.
pub(crate) fn edit_text_atomic(
    path: &Path,
    mutate: impl FnOnce(&str) -> Result<String, String>,
) -> Result<(String, String), String> {
    edit_config_atomic_inner(path, mutate, |_| {})
}

/// `toml_edit` writes plain `\n` and no byte order mark, so both are put back.
pub(crate) fn edit_document(
    content: &str,
    mutate: impl FnOnce(&mut DocumentMut) -> Result<(), String>,
) -> Result<String, String> {
    let mut doc = content
        .parse::<DocumentMut>()
        .map_err(|e| syntax_error(content, e))?;
    mutate(&mut doc)?;
    let mut text = doc.to_string();
    if content.contains("\r\n") {
        text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    }
    if content.starts_with('\u{feff}') {
        text.insert(0, '\u{feff}');
    }
    Ok(text)
}

fn syntax_error(content: &str, e: toml_edit::TomlError) -> String {
    let line = e.span().map(|s| {
        content[..s.start.min(content.len())]
            .bytes()
            .filter(|&b| b == b'\n')
            .count()
            + 1
    });
    match line {
        Some(l) => format!(
            "config.toml has a syntax error on line {l}: {}",
            e.message()
        ),
        None => format!("config.toml has a syntax error: {e}"),
    }
}

pub(crate) fn acquire_config_lock(target: &Path) -> Result<Option<File>, String> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        let _ = fs::create_dir_all(parent);
    }
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let lock_path = parent.join(format!(".{name}.lock"));
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let Ok(file) = opts.open(&lock_path) else {
        return Ok(None);
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err("Timed out waiting for config.toml lock.".to_string());
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(TryLockError::Error(_)) => return Ok(None),
        }
    }
}

fn edit_config_atomic_inner(
    path: &Path,
    mutate: impl FnOnce(&str) -> Result<String, String>,
    on_open: impl FnOnce(&Path),
) -> Result<(String, String), String> {
    let target = if fs::symlink_metadata(path).is_ok() {
        fs::canonicalize(path).map_err(|e| format!("Could not resolve config.toml link: {e}"))?
    } else {
        path.to_path_buf()
    };

    let _lock = acquire_config_lock(&target)?;

    let (content, perms) = if target.exists() {
        let meta = fs::metadata(&target).map_err(|e| format!("Could not read config.toml: {e}"))?;
        if meta.permissions().readonly() {
            return Err("config.toml is read-only and cannot be changed.".to_string());
        }
        let content =
            fs::read_to_string(&target).map_err(|e| format!("Could not read config.toml: {e}"))?;
        content
            .parse::<DocumentMut>()
            .map_err(|e| syntax_error(&content, e))?;
        super::load_config_from_file(&target)
            .map_err(|e| format!("config.toml is broken and cannot be changed: {e}"))?;
        (content, Some(meta.permissions()))
    } else {
        (String::new(), None)
    };

    let written = mutate(&content)?;

    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create config directory: {e}"))?;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let tmp = parent.join(format!(".{name}.{}.{nanos}.tmp", std::process::id()));

    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        perms.as_ref().map(|p| p.mode() & 0o777).unwrap_or(0o600)
    };

    let write_res = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|e| format!("Could not write config.toml (is the folder read-only?): {e}"))?;
        on_open(&tmp);
        file.write_all(written.as_bytes())
            .map_err(|e| format!("Could not write config.toml: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Could not flush config.toml: {e}"))?;
        drop(file);

        super::load_config_from_file(&tmp)
            .map_err(|e| format!("Updated config.toml failed validation: {e}"))?;
        if let Some(perms) = perms {
            fs::set_permissions(&tmp, perms)
                .map_err(|e| format!("Could not keep config.toml permissions: {e}"))?;
        }
        fs::rename(&tmp, &target).map_err(|e| format!("Could not replace config.toml: {e}"))
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res.map(|()| (content, written))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_inline_comment_when_replacing_value() {
        let mut doc: DocumentMut =
            "interval = 2000 # keep this note\n[player.vlc]\nignore = false # vlc note\n"
                .parse()
                .unwrap();
        if let Some(existing) = doc.get_mut("interval") {
            replace_value_keeping_decor(existing, toml_edit::value(3500));
        }
        let vlc = doc["player"]["vlc"].as_table_mut().unwrap();
        if let Some(existing) = vlc.get_mut("ignore") {
            replace_value_keeping_decor(existing, toml_edit::value(true));
        }
        let out = doc.to_string();
        assert!(out.contains("interval = 3500 # keep this note"), "{out}");
        assert!(out.contains("ignore = true # vlc note"), "{out}");
    }

    #[test]
    fn parses_website_hosts() {
        assert_eq!(
            parse_website_host("https://Music.Example.com/watch?v=1").unwrap(),
            "music.example.com"
        );
        assert_eq!(
            parse_website_host("https://www.mixcloud.com/live").unwrap(),
            "mixcloud.com"
        );
        assert_eq!(parse_website_host("example.com").unwrap(), "example.com");
        assert!(parse_website_host("").is_err());
        assert!(parse_website_host("ftp://example.com").is_err());
        assert!(parse_website_host("not a url").is_err());
    }

    #[test]
    fn slugifies_without_collisions() {
        let mut taken = HashSet::new();
        taken.insert("vlc".to_string());
        assert_eq!(slugify_key("VLC", &taken, SourceKind::Player), "vlc_2");
        assert_eq!(slugify_key("My App!", &taken, SourceKind::Player), "my_app");
        assert_eq!(slugify_key("default", &taken, SourceKind::Website), "site");
    }

    #[test]
    fn preserves_comments_symlink_permissions_and_rejects_bad_configs() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mprisence-edit-test-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.toml");
        let link = dir.join("config.toml");
        let original = "# top comment\nunknown_key = \"keep\"\ninterval = 2500\n\n# vlc note\n[player.vlc]\nshow_icon = true\n";
        fs::write(&real, original).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&real, &link).unwrap();

        set_source_ignore(&link, SourceKind::Player, "vlc", true).unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        let updated = fs::read_to_string(&real).unwrap();
        assert!(updated.contains("# top comment"));
        assert!(updated.contains("unknown_key = \"keep\""));
        assert!(updated.contains("# vlc note"));
        assert!(updated.contains("ignore = true"));
        assert!(updated.find("unknown_key").unwrap() < updated.find("interval").unwrap());
        assert_eq!(
            fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o640
        );

        let bundled = HashSet::new();
        let slug = add_source_entry(
            &link,
            SourceKind::Player,
            "My Player",
            "bus:my_player",
            false,
            true,
            &bundled,
        )
        .unwrap();
        assert_eq!(slug, "my_player");
        let after_add = fs::read_to_string(&real).unwrap();
        assert!(after_add.contains("allow_streaming = true"));

        fs::set_permissions(&real, fs::Permissions::from_mode(0o444)).unwrap();
        let before_ro = fs::read(&real).unwrap();
        let err = set_source_ignore(&link, SourceKind::Player, "vlc", false).unwrap_err();
        assert!(err.to_lowercase().contains("read-only"), "{err}");
        assert_eq!(fs::read(&real).unwrap(), before_ro);

        fs::set_permissions(&real, fs::Permissions::from_mode(0o644)).unwrap();
        let bad = b"not = [valid toml\n";
        fs::write(&real, bad).unwrap();
        assert!(set_source_ignore(&link, SourceKind::Player, "vlc", false).is_err());
        assert_eq!(fs::read(&real).unwrap(), bad);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_file_uses_original_or_0600_mode_while_writing() {
        use std::os::unix::fs::PermissionsExt;
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mprisence-mode-test-{unique}"));
        fs::create_dir_all(&dir).unwrap();

        let new_cfg = dir.join("new.toml");
        let mut seen_new = None;
        edit_config_atomic_inner(
            &new_cfg,
            |text| {
                edit_document(text, |doc| {
                    doc["interval"] = toml_edit::value(2000);
                    Ok(())
                })
            },
            |tmp| seen_new = Some(fs::metadata(tmp).unwrap().permissions().mode() & 0o777),
        )
        .unwrap();
        assert_eq!(seen_new, Some(0o600));
        assert_eq!(
            fs::metadata(&new_cfg).unwrap().permissions().mode() & 0o777,
            0o600
        );

        fs::set_permissions(&new_cfg, fs::Permissions::from_mode(0o640)).unwrap();
        let mut seen_existing = None;
        edit_config_atomic_inner(
            &new_cfg,
            |text| {
                edit_document(text, |doc| {
                    doc["interval"] = toml_edit::value(3000);
                    Ok(())
                })
            },
            |tmp| seen_existing = Some(fs::metadata(tmp).unwrap().permissions().mode() & 0o777),
        )
        .unwrap();
        assert_eq!(seen_existing, Some(0o640));
        assert_eq!(
            fs::metadata(&new_cfg).unwrap().permissions().mode() & 0o777,
            0o640
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn works_when_lock_file_cannot_be_created_and_serializes_threads() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mprisence-lock-test-{unique}"));
        fs::create_dir_all(&dir).unwrap();

        // When the lock file path cannot be opened (directory in its place), edits still succeed.
        let cfg_nolock = dir.join("nolock.toml");
        fs::create_dir(dir.join(".nolock.toml.lock")).unwrap();
        set_source_ignore(&cfg_nolock, SourceKind::Player, "vlc", true).unwrap();
        assert!(fs::read_to_string(&cfg_nolock)
            .unwrap()
            .contains("[player.vlc]"));

        // Concurrent edits across threads all land without losing updates.
        let cfg = dir.join("config.toml");
        let names = ["vlc", "strawberry", "oddone", "mpv", "haruna", "kew"];
        let handles: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let p = cfg.clone();
                let n = name.to_string();
                std::thread::spawn(move || {
                    set_source_ignore(&p, SourceKind::Player, &n, i % 2 == 0).unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let text = fs::read_to_string(&cfg).unwrap();
        for name in names {
            assert!(
                text.contains(&format!("[player.{name}]")),
                "missing {name}: {text}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
