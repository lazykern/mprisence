//! Turning a pattern into words and back, and saying what is wrong with one.

use mprisence::config::schema::validate_pattern;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Target {
    #[default]
    Any,
    Identity,
    Bus,
    /// A saved player or website, as only the allowed players name one.
    Player,
    Website,
}

impl Target {
    pub const ALL: [Target; 3] = [Target::Any, Target::Identity, Target::Bus];

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "Player or D-Bus name",
            Self::Identity => "Player name",
            Self::Bus => "D-Bus name",
            Self::Player => "Saved player",
            Self::Website => "Saved website",
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Self::Any => "",
            Self::Identity => "identity:",
            Self::Bus => "bus:",
            Self::Player => "player:",
            Self::Website => "web_player:",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum How {
    #[default]
    Is,
    Has,
    Starts,
    Wild,
    Regex,
}

impl How {
    pub fn label(self) -> &'static str {
        match self {
            Self::Is => "is",
            Self::Has => "contains",
            Self::Starts => "starts with",
            Self::Wild => "fits * and ?",
            Self::Regex => "regex",
        }
    }

    fn said(self) -> &'static str {
        match self {
            Self::Is => "is",
            Self::Has => "contains",
            Self::Starts => "starts with",
            Self::Wild => "fits",
            Self::Regex => "fits the regular expression",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parts {
    pub target: Target,
    pub how: How,
    pub text: String,
}

fn regex_body(body: &str) -> Option<&str> {
    body.strip_prefix("re:")
        .or_else(|| body.strip_prefix('/')?.strip_suffix('/'))
        .filter(|b| !b.is_empty())
}

const SPECIAL: &str = r".*+?^${}()|[]\";

/// The literal an anchored regular expression spells out.
fn literal(regex: &str) -> Option<String> {
    let body = regex.strip_prefix('^')?.strip_suffix('$')?;
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(chars.next().filter(|n| SPECIAL.contains(*n))?),
            c if SPECIAL.contains(c) && c != '-' => return None,
            c => out.push(c),
        }
    }
    (!out.is_empty()).then_some(out)
}

/// An entry of `allowed_players`, which may also name a saved player or website.
pub fn parse_allowed(entry: &str) -> Parts {
    let saved = [Target::Player, Target::Website]
        .into_iter()
        .find_map(|t| Some((t, entry.strip_prefix(t.prefix())?)));
    match saved {
        Some((target, body)) => Parts {
            target,
            ..parse(body, false)
        },
        None => parse(entry, false),
    }
}

pub fn parse(pattern: &str, website: bool) -> Parts {
    let (target, body) = if let Some(body) = pattern.strip_prefix("identity:") {
        (Target::Identity, body)
    } else if let Some(body) = pattern.strip_prefix("bus:") {
        (Target::Bus, body)
    } else {
        (Target::Any, pattern)
    };
    let done = |how, text: &str| Parts {
        target,
        how,
        text: text.to_string(),
    };
    if let Some(regex) = regex_body(body) {
        return match literal(regex) {
            Some(plain) if website => done(How::Is, &plain),
            _ => done(How::Regex, regex),
        };
    }
    if !body.contains(['*', '?']) {
        return done(if website { How::Has } else { How::Is }, body);
    }
    let plain = |s: &str| !s.is_empty() && !s.contains(['*', '?']);
    let inner = body.strip_prefix('*').and_then(|b| b.strip_suffix('*'));
    if let Some(inner) = inner.filter(|b| plain(b)) {
        return done(How::Has, inner);
    }
    if let Some(start) = body.strip_suffix('*').filter(|b| plain(b)) {
        return done(How::Starts, start);
    }
    done(How::Wild, body)
}

impl Parts {
    pub fn make(&self, website: bool) -> String {
        let x = self.text.trim();
        let body = match self.how {
            How::Is if website => {
                let mut out = String::from("re:^");
                for c in x.to_lowercase().chars() {
                    if SPECIAL.contains(c) {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out.push('$');
                out
            }
            How::Has if !website => format!("*{x}*"),
            How::Starts => format!("{x}*"),
            How::Regex => format!("re:{x}"),
            _ => x.to_string(),
        };
        format!("{}{body}", self.target.prefix())
    }

    /// Plain words for a regular expression that cannot work, with a way to mend it.
    pub fn error(&self) -> Option<(String, Option<(&'static str, String)>)> {
        if self.how != How::Regex || self.text.trim().is_empty() {
            return None;
        }
        let x = self.text.trim();
        if let Some(found) = broken(x) {
            return Some(found);
        }
        validate_pattern(&format!("re:{x}"))
            .err()
            .map(|_| ("This is not a valid regular expression.".to_string(), None))
    }

    /// Whether the written pattern leaves no name or address out.
    pub fn matches_everything(&self, website: bool) -> bool {
        if self.text.trim().is_empty() {
            return false;
        }
        let made = self.make(website);
        let body = &made[self.target.prefix().len()..];
        match regex_body(body) {
            Some(regex) => matches!(
                regex.trim_start_matches('^').trim_end_matches('$'),
                ".*" | ".+"
            ),
            None => body.contains('*') && body.chars().all(|c| matches!(c, '*' | '?')),
        }
    }

    pub fn warning(&self, website: bool) -> Option<(&'static str, Option<(&'static str, String)>)> {
        let x = self.text.trim();
        if self.matches_everything(website) {
            let message = if website {
                "This matches every website."
            } else {
                "This matches every player."
            };
            return Some((message, None));
        }
        (!website && self.how == How::Regex && x.contains(' ')).then(|| {
            (
                "mprisence replaces spaces in names with _, so a pattern with a space never matches.",
                Some(("Use _", x.replace(' ', "_"))),
            )
        })
    }
}

/// Whether a repeat at `i` follows nothing. `(?` opens a group and is fine.
fn nothing_before(c: &[char], i: usize) -> bool {
    let Some(before) = i.checked_sub(1).map(|b| c[b]) else {
        return true;
    };
    let escaped = i > 1 && c[i - 2] == '\\';
    "(|".contains(before) && !escaped && !(c[i] == '?' && before == '(')
}

fn broken(x: &str) -> Option<(String, Option<(&'static str, String)>)> {
    let c: Vec<char> = x.chars().collect();
    let without = |i: usize| -> String {
        c.iter()
            .enumerate()
            .filter(|(at, _)| *at != i)
            .map(|(_, c)| c)
            .collect()
    };
    let at = |i: usize| format!("at character {}", i + 1);
    let mut open = Vec::new();
    let mut class = None;
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch == '\\' {
            if i + 1 == c.len() {
                let message = format!("The \\ {} has nothing after it.", at(i));
                return Some((message, Some(("Remove it", without(i)))));
            }
            if class.is_none() && c[i + 1].is_ascii_digit() && c[i + 1] != '0' {
                let message = format!(
                    "mprisence cannot repeat an earlier group, {}. Write the text out instead of \\{}.",
                    at(i),
                    c[i + 1]
                );
                return Some((message, None));
            }
            i += 2;
            continue;
        }
        if class.is_some() {
            if ch == ']' {
                class = None;
            }
        } else if ch == '[' {
            class = Some(i);
        } else if ch == '(' {
            let rest: String = c[i..].iter().take(4).collect();
            if let Some(look) = ["(?=", "(?!", "(?<=", "(?<!"]
                .iter()
                .find(|l| rest.starts_with(**l))
            {
                let message = format!(
                    "mprisence cannot look ahead or behind, {}. Remove the {look}…) part.",
                    at(i)
                );
                return Some((message, None));
            }
            open.push(i);
        } else if ch == ')' {
            if open.pop().is_none() {
                let message = format!("The ) {} closes nothing.", at(i));
                return Some((message, Some(("Remove it", without(i)))));
            }
        } else if "*+?".contains(ch) && nothing_before(&c, i) {
            let message = format!("The {ch} {} has nothing to repeat.", at(i));
            let fix = if ch == '*' {
                let mut text = c.clone();
                text.insert(i, '.');
                ("Use .* for any text", text.into_iter().collect())
            } else {
                ("Remove it", without(i))
            };
            return Some((message, Some(fix)));
        }
        i += 1;
    }
    if let Some(i) = class {
        let message = format!("The [ {} is never closed.", at(i));
        return Some((message, Some(("Add ]", format!("{x}]")))));
    }
    let i = *open.last()?;
    let message = format!("The ( {} is never closed.", at(i));
    Some((message, Some(("Add )", format!("{x})")))))
}

/// The pattern in words: what it looks at and how, then the text itself.
pub fn words(parts: &Parts, website: bool) -> (String, String) {
    let subject = match parts.target {
        _ if website => "Address",
        Target::Any => "Name",
        target => target.label(),
    };
    let lead = format!("{subject} {} ", parts.how.said());
    (lead, parts.text.clone())
}

/// A pattern whose matches are worth naming.
pub fn is_broad(pattern: &str) -> bool {
    pattern.contains(['*', '?'])
        || regex_body(pattern.rsplit("identity:").next().unwrap_or("")).is_some()
        || pattern.contains("re:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_survives_being_read_and_written() {
        for (pattern, website) in [
            ("vlc", false),
            ("identity:*vlc*", false),
            ("bus:vlc*", false),
            ("bus:a?c", false),
            ("re:^music_.*$", false),
            ("nts.live", true),
            (r"re:^music\.youtube\.com$", true),
            ("*youtube*", true),
        ] {
            let parts = parse(pattern, website);
            let again = parts.make(website);
            assert_eq!(parse(&again, website), parts, "{pattern} became {again}");
        }
        assert_eq!(parse(r"re:^a\.b$", true).text, "a.b");
        let said = |pattern: &str, website: bool| {
            let (lead, value) = words(&parse(pattern, website), website);
            lead + &value
        };
        assert_eq!(said("bus:vlc", false), "D-Bus name is vlc");
        assert_eq!(said("nts.live", true), "Address contains nts.live");
        for entry in ["player:vlc", "web_player:you*", "identity:vlc", "vlc"] {
            assert_eq!(parse_allowed(entry).make(false), entry);
        }
    }

    #[test]
    fn a_bad_regular_expression_is_said_plainly() {
        let said = |text: &str| {
            Parts {
                how: How::Regex,
                text: text.into(),
                ..Default::default()
            }
            .error()
        };
        let (message, fix) = said("(vlc").unwrap();
        assert_eq!(message, "The ( at character 1 is never closed.");
        assert_eq!(fix, Some(("Add )", "(vlc)".into())));
        assert_eq!(said("*vlc").unwrap().1.unwrap().1, ".*vlc");
        assert!(said("a(?=b)").unwrap().0.contains("look ahead"));
        assert!(said("[a").unwrap().0.contains("never closed"));
        assert!(said(r"(a)\1").unwrap().0.contains("earlier group"));
        assert!(said("(?i)vlc.*").is_none());
        assert!(said("a{2,1}").is_some());
    }

    #[test]
    fn a_bare_wildcard_is_said_to_match_everything() {
        let warned = |how, text: &str, website| {
            Parts {
                how,
                text: text.into(),
                ..Default::default()
            }
            .warning(website)
            .is_some()
        };
        for how in [How::Is, How::Has, How::Starts, How::Wild] {
            assert!(warned(how, "*", false), "{how:?}");
        }
        assert!(!warned(How::Is, "?", false));
        assert!(!warned(How::Is, "vlc*", false));
        assert!(!warned(How::Is, "*", true));
    }
}
