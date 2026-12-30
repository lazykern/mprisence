//! A line as a row of pieces. A line pieces cannot write back exactly is left to
//! the code.

use super::lines::{is_list, quote, value_label};
use super::template::{self, Arg, Block, Node};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Exists,
    Missing,
    Is,
    Contains,
    IContains,
    Regex,
}

impl Op {
    pub const ALL: [Op; 6] = [
        Op::Exists,
        Op::Missing,
        Op::Is,
        Op::Contains,
        Op::IContains,
        Op::Regex,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Op::Exists => "exists",
            Op::Missing => "is missing",
            Op::Is => "is",
            Op::Contains => "contains",
            Op::IContains => "contains, any capitals",
            Op::Regex => "fits the regular expression",
        }
    }

    pub fn compares(self) -> bool {
        !matches!(self, Op::Exists | Op::Missing)
    }

    fn helper(self) -> &'static str {
        match self {
            Op::Is => "eq",
            Op::Contains => "contains",
            Op::IContains => "icontains",
            Op::Regex => "regex_is_match",
            Op::Exists | Op::Missing => "",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct When {
    pub op: Op,
    pub value: String,
    /// What the value is compared with.
    pub text: String,
    pub then: Vec<Piece>,
    pub otherwise: Option<Vec<Piece>>,
    /// Also tests that the value is there.
    pub guarded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    /// Shows only with something on both sides.
    Separator(String),
    Value {
        name: String,
        escaped: bool,
    },
    List {
        name: String,
        between: String,
    },
    When(When),
}

/// Which list, then which place in it, down the conditions: `[2, 0, 1]` is place
/// 1 of the first branch of place 2.
pub type At = Vec<usize>;

pub(super) fn list<'a>(
    pieces: &'a mut Vec<Piece>,
    at: &[usize],
) -> Option<(&'a mut Vec<Piece>, usize)> {
    match at {
        [i] => Some((pieces, *i)),
        [i, branch, rest @ ..] => match pieces.get_mut(*i)? {
            Piece::When(w) => {
                let next = if *branch == 0 {
                    &mut w.then
                } else {
                    w.otherwise.as_mut()?
                };
                list(next, rest)
            }
            _ => None,
        },
        [] => None,
    }
}

pub(super) fn get<'a>(pieces: &'a [Piece], at: &[usize]) -> Option<&'a Piece> {
    match at {
        [i] => pieces.get(*i),
        [i, branch, rest @ ..] => match pieces.get(*i)? {
            Piece::When(w) if *branch == 0 => get(&w.then, rest),
            Piece::When(w) => get(w.otherwise.as_ref()?, rest),
            _ => None,
        },
        [] => None,
    }
}

/// Adds after the chosen piece, or inside it when it is a condition. Returns
/// where the new piece went.
pub(super) fn add(pieces: &mut Vec<Piece>, chosen: Option<&[usize]>, new: Piece) -> At {
    if let Some(at) = chosen {
        if let Some((list, i)) = list(pieces, at) {
            match list.get_mut(i) {
                Some(Piece::When(w)) => {
                    w.then.push(new);
                    let mut to = at.to_vec();
                    to.extend([0, w.then.len() - 1]);
                    return to;
                }
                Some(_) => {
                    list.insert(i + 1, new);
                    let mut to = at.to_vec();
                    *to.last_mut().expect("a chosen piece has a place") += 1;
                    return to;
                }
                None => {}
            }
        }
    }
    pieces.push(new);
    vec![pieces.len() - 1]
}

pub fn value_piece(name: &str) -> Piece {
    if is_list(name) {
        Piece::List {
            name: name.to_string(),
            between: ", ".to_string(),
        }
    } else {
        Piece::Value {
            name: name.to_string(),
            escaped: false,
        }
    }
}

struct NoPieces;

fn path(a: &Arg) -> Result<&str, NoPieces> {
    match a {
        Arg::Path(p) => Ok(p),
        _ => Err(NoPieces),
    }
}

/// Text the engine shows as typed. What it would read as a tag, or what would
/// run into the tag after it, is written as a string.
fn plain(text: &str) -> String {
    if text.contains("{{") || text.ends_with(['{', '\\']) {
        format!("{{{{#with {}}}}}{{{{{{this}}}}}}{{{{/with}}}}", quote(text))
    } else {
        text.to_string()
    }
}

/// The text of a node `plain` wrote.
fn as_text(node: &Node) -> Option<&str> {
    match node {
        Node::Text(s) => Some(s),
        Node::Block(Block {
            kind,
            subject: Arg::Str(s),
            body,
            has_else: false,
            ..
        }) if kind == "with" => match body.as_slice() {
            [Node::Value {
                call, triple: true, ..
            }] if call.path() == Some("this") && call.is_bare() => Some(s),
            _ => None,
        },
        _ => None,
    }
}

fn each(block: &Block) -> Result<Piece, NoPieces> {
    let this = |node: &Node| matches!(node, Node::Value { call, .. } if call.path() == Some("this") && call.is_bare());
    let between = match block.body.as_slice() {
        [first] if this(first) => String::new(),
        [first, Node::Block(u)]
            if this(first) && u.kind == "unless" && u.subject == Arg::Path("@last".into()) =>
        {
            match u.body.as_slice() {
                [node] => as_text(node).ok_or(NoPieces)?.to_string(),
                _ => return Err(NoPieces),
            }
        }
        _ => return Err(NoPieces),
    };
    Ok(Piece::List {
        name: path(&block.subject)?.to_string(),
        between,
    })
}

fn condition(block: &Block) -> Result<Piece, NoPieces> {
    let mut when = When {
        op: if block.kind == "if" {
            Op::Exists
        } else {
            Op::Missing
        },
        value: String::new(),
        text: String::new(),
        then: Vec::new(),
        otherwise: None,
        guarded: false,
    };
    match &block.subject {
        Arg::Path(p) => when.value = p.clone(),
        Arg::Call(call) => {
            let helper = call.path().unwrap_or_default();
            if block.kind == "if" && helper == "and" && !block.has_else {
                if let Some(text) = block.body.iter().map(as_text).collect() {
                    return Ok(Piece::Separator(text));
                }
            }
            when.op = Op::ALL
                .into_iter()
                .find(|op| op.compares() && op.helper() == helper)
                .filter(|_| block.kind == "if")
                .ok_or(NoPieces)?;
            let (value, text) = if when.op == Op::Regex {
                (call.hash("on"), call.hash("pattern"))
            } else {
                (call.args.first(), call.args.get(1))
            };
            when.value = path(value.ok_or(NoPieces)?)?.to_string();
            when.text = match text {
                Some(Arg::Str(s)) => s.clone(),
                _ => return Err(NoPieces),
            };
        }
        Arg::Str(_) => return Err(NoPieces),
    }
    if value_label(&when.value).is_none() {
        return Err(NoPieces);
    }
    when.then = convert(&block.body)?;
    if block.has_else {
        when.otherwise = Some(convert(&block.otherwise)?);
    }
    if when.op == Op::Exists {
        if let [Piece::When(inner)] = when.then.as_slice() {
            if inner.value == when.value
                && inner.op.compares()
                && !inner.guarded
                && inner.otherwise == when.otherwise
            {
                let mut inner = inner.clone();
                inner.guarded = true;
                return Ok(Piece::When(inner));
            }
        }
    }
    Ok(Piece::When(when))
}

fn convert(nodes: &[Node]) -> Result<Vec<Piece>, NoPieces> {
    nodes
        .iter()
        .map(|node| match node {
            Node::Text(s) => Ok(Piece::Text(s.clone())),
            Node::Value { call, triple, .. } => {
                let name = call.path().ok_or(NoPieces)?;
                if !call.is_bare() || value_label(name).is_none() {
                    return Err(NoPieces);
                }
                Ok(Piece::Value {
                    name: name.to_string(),
                    escaped: !triple,
                })
            }
            Node::Block(b) => match (as_text(node), b.kind.as_str()) {
                (Some(text), _) => Ok(Piece::Text(text.to_string())),
                (None, "each") => each(b),
                (None, "if" | "unless") => condition(b),
                _ => Err(NoPieces),
            },
        })
        .collect()
}

pub fn pieces(source: &str) -> Option<Vec<Piece>> {
    let nodes = template::parse(source).ok()?;
    let pieces = convert(&nodes).ok()?;
    (write(&pieces) == template::requote(source, quote)).then_some(pieces)
}

fn or2(mut tests: Vec<String>) -> String {
    let mut seen = Vec::new();
    tests.retain(|t| {
        let new = t != "false" && !seen.contains(t);
        seen.push(t.clone());
        new
    });
    if tests.iter().any(|t| t == "true") {
        return "true".to_string();
    }
    tests
        .into_iter()
        .reduce(|a, b| format!("(or {a} {b})"))
        .unwrap_or_else(|| "false".to_string())
}

fn and2(a: &str, b: &str) -> String {
    match (a, b) {
        ("false", _) | (_, "false") => "false".to_string(),
        ("true", other) | (other, "true") => other.to_string(),
        _ => format!("(and {a} {b})"),
    }
}

fn test(w: &When) -> String {
    let text = quote(&w.text);
    if w.op == Op::Regex {
        format!("(regex_is_match pattern={text} on={})", w.value)
    } else {
        format!("({} {} {text})", w.op.helper(), w.value)
    }
}

/// The test for "something shows here", up to the next separator, and whether
/// one ended it.
fn seen(pieces: &[Piece], all: bool, known: &str) -> (String, bool) {
    let mut tests = Vec::new();
    for piece in pieces {
        match piece {
            Piece::Separator(_) if all => {}
            Piece::Separator(_) => return (or2(tests), true),
            Piece::Text(s) => {
                if !s.trim().is_empty() {
                    tests.push("true".to_string());
                }
            }
            Piece::Value { name, .. } | Piece::List { name, .. } => {
                tests.push(if name == known {
                    "true".to_string()
                } else {
                    name.clone()
                });
            }
            Piece::When(w) => {
                let inside = if w.op == Op::Missing { "" } else { &w.value };
                let (a, stop_a) = seen(&w.then, all, inside);
                let (b, stop_b) = match &w.otherwise {
                    Some(o) => seen(o, all, ""),
                    None => ("false".to_string(), false),
                };
                let condition = match w.op {
                    Op::Exists => w.value.clone(),
                    Op::Missing => format!("(not {})", w.value),
                    _ if w.guarded => and2(&w.value, &test(w)),
                    _ => test(w),
                };
                let not = if w.op == Op::Missing {
                    w.value.clone()
                } else {
                    format!("(not {condition})")
                };
                tests.push(if a == "true" && b == "true" {
                    "true".to_string()
                } else {
                    or2(vec![and2(&condition, &a), and2(&not, &b)])
                });
                if stop_a || stop_b {
                    return (or2(tests), true);
                }
            }
        }
    }
    (or2(tests), false)
}

/// The tests for "something shows" on each side of the piece at `i`.
fn around(pieces: &[Piece], i: usize, left: &str, right: &str) -> (String, String) {
    let before = or2(vec![left.to_string(), seen(&pieces[..i], true, "").0]);
    let (next, stop) = seen(&pieces[i + 1..], false, "");
    let after = if stop {
        next
    } else {
        or2(vec![next, right.to_string()])
    };
    (before, after)
}

fn write_between(pieces: &[Piece], left: &str, right: &str) -> String {
    pieces
        .iter()
        .enumerate()
        .map(|(i, piece)| match piece {
            Piece::Text(s) => plain(s),
            Piece::Value { name, escaped } => {
                if *escaped {
                    format!("{{{{{name}}}}}")
                } else {
                    format!("{{{{{{{name}}}}}}}")
                }
            }
            Piece::List { name, between } => {
                let joined = if between.is_empty() {
                    String::new()
                } else {
                    let between = plain(between);
                    format!("{{{{#unless @last}}}}{between}{{{{/unless}}}}")
                };
                format!("{{{{#each {name}}}}}{{{{this}}}}{joined}{{{{/each}}}}")
            }
            Piece::Separator(s) => {
                let (before, after) = around(pieces, i, left, right);
                let s = plain(s);
                format!("{{{{#if (and {before} {after})}}}}{s}{{{{/if}}}}")
            }
            Piece::When(w) => {
                let (before, after) = around(pieces, i, left, right);
                write_when(w, &before, &after)
            }
        })
        .collect()
}

fn write_when(w: &When, left: &str, right: &str) -> String {
    let otherwise = w
        .otherwise
        .as_ref()
        .map(|o| format!("{{{{else}}}}{}", write_between(o, left, right)))
        .unwrap_or_default();
    let body = write_between(&w.then, left, right) + &otherwise;
    let value = &w.value;
    match w.op {
        Op::Exists => format!("{{{{#if {value}}}}}{body}{{{{/if}}}}"),
        Op::Missing => format!("{{{{#unless {value}}}}}{body}{{{{/unless}}}}"),
        _ => {
            let inner = format!("{{{{#if {}}}}}{body}{{{{/if}}}}", test(w));
            if w.guarded {
                format!("{{{{#if {value}}}}}{inner}{otherwise}{{{{/if}}}}")
            } else {
                inner
            }
        }
    }
}

pub fn write(pieces: &[Piece]) -> String {
    write_between(pieces, "false", "false")
}
