//! Reads a text line well enough to point at a mistake, suggest a name and build
//! pieces. What a line shows is always decided by the service's own engine.

use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arg {
    Str(String),
    Path(String),
    Call(Box<Call>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Call {
    pub name: Option<Arg>,
    pub args: Vec<Arg>,
    pub hash: Vec<(String, Arg)>,
}

impl Call {
    pub fn path(&self) -> Option<&str> {
        match &self.name {
            Some(Arg::Path(p)) => Some(p),
            _ => None,
        }
    }

    pub fn is_bare(&self) -> bool {
        self.args.is_empty() && self.hash.is_empty()
    }

    pub fn hash(&self, key: &str) -> Option<&Arg> {
        self.hash.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Text(String),
    Value { call: Call, at: usize, triple: bool },
    Block(Block),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub kind: String,
    pub subject: Arg,
    pub body: Vec<Node>,
    pub otherwise: Vec<Node>,
    pub has_else: bool,
    pub at: usize,
}

/// A mistake, and the text that would repair it when that is certain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mistake {
    pub message: String,
    pub at: usize,
    pub fix: Option<(String, String)>,
}

fn mistake(message: impl Into<String>, at: usize) -> Mistake {
    Mistake {
        message: message.into(),
        at,
        fix: None,
    }
}

const BLOCKS: [&str; 4] = ["if", "unless", "each", "with"];

pub const HELPERS: [&str; 16] = [
    "eq",
    "ne",
    "contains",
    "icontains",
    "regex_is_match",
    "regex_captures",
    "gt",
    "gte",
    "lt",
    "lte",
    "and",
    "or",
    "not",
    "len",
    "lookup",
    "log",
];

/// How long the quoted string at the start of `text` is, with its quotes.
pub fn string_end(text: &str) -> Option<usize> {
    let mut chars = text.char_indices();
    let (_, quote) = chars.next().filter(|(_, c)| matches!(c, '"' | '\''))?;
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if c == quote {
            return Some(i + 1);
        }
    }
    None
}

/// What the engine reads in a quoted string.
pub fn unquote(quoted: &str) -> String {
    let body = &quoted[1..quoted.len() - 1];
    let json = if quoted.starts_with('\'') {
        body.replace("\\'", "'").replace('"', "\\\"")
    } else {
        body.to_string()
    };
    serde_json::from_str(&format!("\"{json}\"")).unwrap_or_else(|_| body.to_string())
}

/// The text from `from` up to the next tag as the engine shows it, and where
/// that tag starts. A backslash before `{{` makes it text.
pub fn raw(source: &str, from: usize) -> (String, Option<usize>) {
    let mut out = String::new();
    let mut i = from;
    while let Some(found) = source[i..].find("{{") {
        let at = i + found;
        let before = &source[i..at];
        match before.len() - before.trim_end_matches('\\').len() {
            0 => {
                out.push_str(before);
                return (out, Some(at));
            }
            1 => {
                let braces = if source[at + 2..].starts_with("{{") {
                    4
                } else {
                    2
                };
                out.push_str(&before[..before.len() - 1]);
                out.push_str(&source[at..at + braces]);
                i = at + braces;
            }
            _ => {
                out.push_str(&before[..before.len() - 1]);
                return (out, Some(at));
            }
        }
    }
    out.push_str(&source[i..]);
    (out, None)
}

/// Where the tag whose inside starts at `from` closes. Braces in a quoted
/// string do not count.
pub fn tag_end(source: &str, from: usize, closing: &str) -> Option<usize> {
    let comment = source[from..]
        .trim_start_matches('~')
        .trim_start()
        .starts_with('!');
    let mut i = from;
    while !comment && i < source.len() {
        let rest = &source[i..];
        if rest.starts_with(closing) {
            return Some(i);
        }
        if rest.starts_with("{{") {
            return None;
        }
        i += match rest.chars().next()? {
            '"' | '\'' => match string_end(rest) {
                Some(end) => end,
                None => break,
            },
            c => c.len_utf8(),
        };
    }
    // A quote that is never closed is reported by what reads the tag.
    let end = from + source[from..].find(closing)?;
    (comment || !source[from..end].contains("{{")).then_some(end)
}

/// The line with every quoted string inside its tags written the way `quote` does.
pub fn requote(source: &str, quote: impl Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut done = 0;
    let mut from = 0;
    while let (_, Some(at)) = raw(source, from) {
        let triple = source[at + 2..].starts_with('{');
        let closing = if triple { "}}}" } else { "}}" };
        let inner = at + 2 + usize::from(triple);
        let Some(end) = tag_end(source, inner, closing) else {
            break;
        };
        let mut i = inner;
        while i < end {
            let rest = &source[i..end];
            if let Some(len) = string_end(rest) {
                out.push_str(&source[done..i]);
                out.push_str(&quote(&unquote(&rest[..len])));
                i += len;
                done = i;
            } else {
                i += rest.chars().next().map_or(1, char::len_utf8);
            }
        }
        from = end + closing.len();
    }
    out.push_str(&source[done..]);
    out
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Str(String),
    Open,
    Close,
    Key(String),
    Word(String),
}

fn lex(text: &str, at: usize) -> Result<Vec<Token>, Mistake> {
    let word = |c: char| c.is_alphanumeric() || "_@./-".contains(c);
    let mut out = Vec::new();
    let mut rest = text.trim();
    while let Some(first) = rest.chars().next() {
        let used = match first {
            '"' | '\'' => {
                let end = string_end(rest).ok_or_else(|| mistake("A quote is never closed", at))?;
                out.push(Token::Str(unquote(&rest[..end])));
                end
            }
            '(' => {
                out.push(Token::Open);
                1
            }
            ')' => {
                out.push(Token::Close);
                1
            }
            _ => {
                let end = rest
                    .find(|c: char| c.is_whitespace() || "()=".contains(c))
                    .unwrap_or(rest.len());
                if end == 0 {
                    return Err(mistake("This part cannot be read", at));
                }
                if rest[end..].starts_with('=') && rest[..end].chars().all(word) {
                    out.push(Token::Key(rest[..end].to_string()));
                    end + 1
                } else {
                    out.push(Token::Word(rest[..end].to_string()));
                    end
                }
            }
        };
        rest = rest[used..].trim_start();
    }
    Ok(out)
}

fn expression(tokens: &[Token], next: &mut usize, at: usize) -> Result<Call, Mistake> {
    let mut call = Call::default();
    while let Some(token) = tokens.get(*next).filter(|t| **t != Token::Close) {
        *next += 1;
        let mut key = None;
        let mut token = token.clone();
        if let Token::Key(k) = token {
            token = tokens
                .get(*next)
                .cloned()
                .ok_or_else(|| mistake(format!("{k}= needs a value"), at))?;
            *next += 1;
            key = Some(k);
        }
        let value = match token {
            Token::Str(s) => Arg::Str(s),
            Token::Word(w) => Arg::Path(w),
            Token::Open => {
                let inner = expression(tokens, next, at)?;
                if tokens.get(*next) != Some(&Token::Close) {
                    return Err(mistake("A bracket is never closed", at));
                }
                *next += 1;
                Arg::Call(Box::new(inner))
            }
            Token::Close | Token::Key(_) => return Err(mistake("This part cannot be read", at)),
        };
        match key {
            Some(k) => call.hash.push((k, value)),
            None if call.name.is_none() => call.name = Some(value),
            None => call.args.push(value),
        }
    }
    Ok(call)
}

fn read_expression(text: &str, at: usize) -> Result<Call, Mistake> {
    let tokens = lex(text, at)?;
    let mut next = 0;
    let call = expression(&tokens, &mut next, at)?;
    if next < tokens.len() {
        return Err(mistake("A bracket closes nothing", at));
    }
    Ok(call)
}

struct Frame {
    block: Block,
    in_else: bool,
    /// Opened by `{{else if}}`, so it closes with the block around it.
    chained: bool,
}

fn push(stack: &mut [Frame], root: &mut Vec<Node>, node: Node) {
    match stack.last_mut() {
        Some(f) if f.in_else => f.block.otherwise.push(node),
        Some(f) => f.block.body.push(node),
        None => root.push(node),
    }
}

fn close(stack: &mut Vec<Frame>, root: &mut Vec<Node>) {
    while let Some(frame) = stack.pop() {
        let chained = frame.chained;
        push(stack, root, Node::Block(frame.block));
        if !chained {
            break;
        }
    }
}

pub fn parse(source: &str) -> Result<Vec<Node>, Mistake> {
    let mut root = Vec::new();
    let mut stack: Vec<Frame> = Vec::new();
    let mut i = 0;
    while i < source.len() {
        let (text, tag) = raw(source, i);
        if !text.is_empty() {
            push(&mut stack, &mut root, Node::Text(text));
        }
        let Some(j) = tag else {
            break;
        };
        let triple = source[j + 2..].starts_with('{');
        let closing = if triple { "}}}" } else { "}}" };
        let open = if triple { "{{{" } else { "{{" };
        let inner_from = j + open.len();
        let Some(end) = tag_end(source, inner_from, closing) else {
            return Err(unclosed(source, j, open, closing));
        };
        let after = end + closing.len();
        let without = format!("{}{}", &source[..j], &source[after..]);
        let remove = |label: &str| Some((label.to_string(), without.clone()));
        let inner = source[inner_from..end].trim_matches('~').trim();
        i = after;
        if inner.starts_with('!') {
            continue;
        }
        if inner.is_empty() {
            return Err(Mistake {
                message: "These brackets need a value name".into(),
                at: j,
                fix: remove("Remove them"),
            });
        }
        if let Some(opening) = inner.strip_prefix('#') {
            let call = read_expression(opening, j)?;
            let kind = call.path().unwrap_or_default().to_string();
            if !BLOCKS.contains(&kind.as_str()) {
                let named = if kind.is_empty() { "that" } else { &kind };
                let fix = closest(&kind, &BLOCKS).map(|good| {
                    let raw = source[j..after].replacen(&kind, good, 1);
                    let rest = source[after..]
                        .replace(&format!("{{{{/{kind}}}}}"), &format!("{{{{/{good}}}}}"));
                    let text = format!("{}{raw}{rest}", &source[..j]);
                    (format!("Use #{good}"), text)
                });
                return Err(Mistake {
                    message: format!("There is no block called {named}"),
                    at: j,
                    fix,
                });
            }
            let Some(subject) = call.args.first().cloned() else {
                return Err(mistake(format!("#{kind} needs a value name after it"), j));
            };
            stack.push(Frame {
                block: Block {
                    kind,
                    subject,
                    body: Vec::new(),
                    otherwise: Vec::new(),
                    has_else: false,
                    at: j,
                },
                in_else: false,
                chained: false,
            });
        } else if let Some(name) = inner.strip_prefix('/') {
            let Some(top) = stack.last() else {
                return Err(Mistake {
                    message: format!("{{{{{inner}}}}} closes nothing"),
                    at: j,
                    fix: remove("Remove it"),
                });
            };
            let mut outer = stack.iter().rev();
            let kind = outer
                .find(|f| !f.chained)
                .map_or(top.block.kind.clone(), |f| f.block.kind.clone());
            if kind != name.trim() {
                let good = format!("{{{{/{kind}}}}}");
                return Err(Mistake {
                    message: format!("{{{{#{kind}}}}} is closed by {{{{{inner}}}}}"),
                    at: j,
                    fix: Some((
                        format!("Use {good}"),
                        format!("{}{good}{}", &source[..j], &source[after..]),
                    )),
                });
            }
            close(&mut stack, &mut root);
        } else if inner == "else" || inner.starts_with("else ") {
            let Some(top) = stack.last_mut() else {
                return Err(Mistake {
                    message: "{{else}} is outside a condition".into(),
                    at: j,
                    fix: remove("Remove it"),
                });
            };
            top.in_else = true;
            top.block.has_else = true;
            if let Some(chain) = inner.strip_prefix("else ") {
                let call = read_expression(chain, j)?;
                let (Some(kind), Some(subject)) = (call.path(), call.args.first()) else {
                    return Err(mistake("{{else}} needs a condition after it", j));
                };
                stack.push(Frame {
                    block: Block {
                        kind: kind.to_string(),
                        subject: subject.clone(),
                        body: Vec::new(),
                        otherwise: Vec::new(),
                        has_else: false,
                        at: j,
                    },
                    in_else: false,
                    chained: true,
                });
            }
        } else {
            let call = read_expression(inner, j)?;
            push(
                &mut stack,
                &mut root,
                Node::Value {
                    call,
                    at: j,
                    triple,
                },
            );
        }
    }
    if let Some(top) = stack.iter().rev().find(|f| !f.chained) {
        let end = format!("{{{{/{}}}}}", top.block.kind);
        return Err(Mistake {
            message: format!("{{{{#{}}}}} is never closed", top.block.kind),
            at: top.block.at,
            fix: Some((format!("Add {end} at the end"), format!("{source}{end}"))),
        });
    }
    Ok(root)
}

fn unclosed(source: &str, at: usize, open: &str, closing: &str) -> Mistake {
    let rest = &source[at..];
    let braces = rest.len() - rest.trim_start_matches('{').len();
    let mut q = at + braces;
    q += source[q..].len() - source[q..].trim_start_matches(['#', '/']).len();
    q += source[q..].len() - source[q..].trim_start().len();
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
    q += source[q..].len() - source[q..].trim_start_matches(word).len();
    let left = source[q..].len() - source[q..].trim_start_matches('}').len();
    Mistake {
        message: format!("{open} is never closed"),
        at,
        fix: Some((
            format!("Close it with {closing}"),
            format!("{}{closing}{}", &source[..q], &source[q + left..]),
        )),
    }
}

/// A helper the engine does not have, also in branches this track does not take.
pub fn unknown_helper(source: &str, nodes: &[Node]) -> Option<Mistake> {
    fn call(source: &str, c: &Call, at: usize) -> Option<Mistake> {
        let name = c.path().unwrap_or_default();
        if !HELPERS.contains(&name) && !BLOCKS.contains(&name) {
            let close = closest(name, &HELPERS);
            return Some(Mistake {
                message: format!("There is no helper called {name}"),
                at,
                fix: close.map(|good| {
                    let text = source.replacen(&format!("({name}"), &format!("({good}"), 1);
                    (format!("Use {good}"), text)
                }),
            });
        }
        if name.starts_with("regex") && c.hash("pattern").is_none() {
            return Some(mistake(format!("{name} needs pattern="), at));
        }
        c.args
            .iter()
            .chain(c.hash.iter().map(|(_, v)| v))
            .find_map(|a| arg(source, a, at))
    }
    fn arg(source: &str, a: &Arg, at: usize) -> Option<Mistake> {
        match a {
            Arg::Call(c) => call(source, c, at),
            _ => None,
        }
    }
    nodes.iter().find_map(|node| match node {
        Node::Text(_) => None,
        Node::Value { call: c, at, .. } if !c.is_bare() => call(source, c, *at),
        Node::Value { .. } => None,
        Node::Block(b) => arg(source, &b.subject, b.at)
            .or_else(|| unknown_helper(source, &b.body))
            .or_else(|| unknown_helper(source, &b.otherwise)),
    })
}

/// Every regular expression written out in the line.
pub fn patterns(nodes: &[Node]) -> Vec<(String, usize)> {
    fn call(c: &Call, at: usize, out: &mut Vec<(String, usize)>) {
        if let Some(Arg::Str(p)) = c.hash("pattern") {
            out.push((p.clone(), at));
        }
        for a in c.args.iter().chain(c.hash.iter().map(|(_, v)| v)) {
            if let Arg::Call(c) = a {
                call(c, at, out);
            }
        }
    }
    fn walk(nodes: &[Node], out: &mut Vec<(String, usize)>) {
        for node in nodes {
            match node {
                Node::Text(_) => {}
                Node::Value { call: c, at, .. } => call(c, *at, out),
                Node::Block(b) => {
                    if let Arg::Call(c) = &b.subject {
                        call(c, b.at, out);
                    }
                    walk(&b.body, out);
                    walk(&b.otherwise, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, &mut out);
    out
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut previous = i;
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let t = row[j + 1];
            row[j + 1] = (row[j + 1] + 1)
                .min(row[j] + 1)
                .min(previous + usize::from(x != *y));
            previous = t;
        }
    }
    row[b.len()]
}

fn closest<'a>(word: &str, list: &[&'a str]) -> Option<&'a str> {
    let best = list.iter().min_by_key(|x| distance(word, x))?;
    let off = distance(word, best);
    (!word.is_empty() && off <= 2 && off * 2 <= word.len().max(best.len())).then_some(*best)
}

/// Value names the line asks for that no track has.
pub fn unknown_names(
    nodes: &[Node],
    known: &BTreeSet<&str>,
    video: &BTreeSet<&str>,
) -> Vec<(String, bool)> {
    type Scope<'a> = Vec<Option<&'a BTreeSet<&'a str>>>;
    fn special(p: &str) -> bool {
        matches!(p, "this" | "." | "true" | "false" | "null")
            || p.starts_with('@')
            || p.trim_start_matches('-')
                .starts_with(|c: char| c.is_ascii_digit())
    }
    fn arg<'a>(a: &Arg, scope: &Scope<'a>, out: &mut Vec<(String, bool)>) {
        match a {
            Arg::Str(_) => {}
            Arg::Call(c) => call(c, scope, out),
            Arg::Path(path) => {
                let mut p = path.as_str();
                let mut depth = scope.len() - 1;
                while let Some(rest) = p.strip_prefix("../") {
                    p = rest;
                    depth = depth.saturating_sub(1);
                }
                let p = p.strip_prefix("this.").unwrap_or(p);
                let Some(known) = scope[depth] else {
                    return;
                };
                let listed = ["artists.", "album_artists.", "genres."]
                    .iter()
                    .any(|l| p.starts_with(l));
                if !special(p) && !known.contains(p) && !listed {
                    out.push((p.to_string(), known.contains("season")));
                }
            }
        }
    }
    fn call<'a>(c: &Call, scope: &Scope<'a>, out: &mut Vec<(String, bool)>) {
        for a in c.args.iter().chain(c.hash.iter().map(|(_, v)| v)) {
            arg(a, scope, out);
        }
    }
    fn walk<'a>(
        nodes: &[Node],
        scope: &mut Scope<'a>,
        video: &'a BTreeSet<&'a str>,
        out: &mut Vec<(String, bool)>,
    ) {
        for node in nodes {
            match node {
                Node::Text(_) => {}
                Node::Value { call: c, .. } if !c.is_bare() => call(c, scope, out),
                Node::Value { call: c, .. } => {
                    if let Some(name) = &c.name {
                        arg(name, scope, out);
                    }
                }
                Node::Block(b) => {
                    arg(&b.subject, scope, out);
                    let inner = match b.kind.as_str() {
                        "with" if b.subject == Arg::Path("anitomy".into()) => Some(Some(video)),
                        "with" | "each" => Some(None),
                        _ => None,
                    };
                    let pushed = inner.is_some();
                    if let Some(inner) = inner {
                        scope.push(inner);
                    }
                    walk(&b.body, scope, video, out);
                    if pushed {
                        scope.pop();
                    }
                    walk(&b.otherwise, scope, video, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, &mut vec![Some(known)], video, &mut out);
    out
}

/// The known name that was most likely meant, only when it is close.
pub fn near<'a>(word: &str, known: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let parts = |s: &str| -> Vec<String> {
        s.to_lowercase()
            .split(['_', '.'])
            .map(str::to_string)
            .collect()
    };
    let wanted = parts(word);
    let tail = |x: &str| x.strip_prefix("anitomy.").unwrap_or(x).to_string();
    let score = |x: &str| {
        let y = tail(x);
        if y == word {
            return 0.0;
        }
        let have = parts(&y);
        let shared = wanted.iter().filter(|t| have.contains(t)).count();
        distance(word, &y) as f32 / word.len().max(y.len()) as f32
            - 0.3 * shared as f32 / wanted.len().max(have.len()) as f32
    };
    let best = known
        .into_iter()
        .min_by(|a, b| score(a).total_cmp(&score(b)))?;
    let y = tail(best);
    (distance(word, &y) as f32 <= 0.4 * word.len().max(y.len()) as f32).then(|| best.to_string())
}

/// Replaces a value name inside brackets only, leaving quoted text alone.
pub fn swap_name(source: &str, from: &str, to: &str) -> String {
    let mut out = String::new();
    let mut done = 0;
    while let (_, Some(at)) = raw(source, done) {
        out.push_str(&source[done..at]);
        done = at;
        let Some(end) = tag_end(source, at + 2, "}}") else {
            break;
        };
        swap_in_tag(&source[at..end + 2], from, to, &mut out);
        done = end + 2;
    }
    out.push_str(&source[done..]);
    out
}

fn swap_in_tag(tag: &str, from: &str, to: &str, out: &mut String) {
    let word = |c: char| c.is_alphanumeric() || "_@./-".contains(c);
    let mut rest = tag;
    while let Some(first) = rest.chars().next() {
        let used = if first == '"' || first == '\'' {
            let end = string_end(rest).unwrap_or(rest.len());
            out.push_str(&rest[..end]);
            end
        } else if word(first) {
            let end = rest.find(|c| !word(c)).unwrap_or(rest.len());
            let x = &rest[..end];
            let this = x.strip_prefix("this.") == Some(from);
            out.push_str(if x == from || this { to } else { x });
            end
        } else {
            out.push(first);
            first.len_utf8()
        };
        rest = &rest[used..];
    }
}
