//! Config files with a key in them and one mistake each.

pub const MARK: &str = "MARKSECRET9f2c";

pub struct Mistake {
    pub name: &'static str,
    pub text: String,
    /// The line the mistake is on, or for an unclosed string the one that ends the hunt.
    pub line: usize,
}

pub fn mistakes() -> Vec<Mistake> {
    let imgbb = |line: &str| format!("[cover.provider.imgbb]\n{line}\n");
    let catbox = |line: &str| format!("[cover.provider.catbox]\n{line}\n");
    let cases: Vec<(&'static str, String, usize)> = vec![
        ("no closing quote", imgbb("api_key = \"MARK"), 2),
        ("no closing single quote", imgbb("api_key = 'MARK"), 2),
        ("no opening quote", imgbb("api_key = MARK\""), 2),
        ("junk after the value", imgbb("api_key = \"MARK\" MARK"), 2),
        ("unquoted", catbox("user_hash = MARK"), 2),
        (
            "unclosed multi-line string",
            imgbb("api_key = \"\"\"MARK\nexpiration = 0"),
            4,
        ),
        (
            "unclosed quote before the next line",
            imgbb("expiration = \"\napi_key = \"MARK\""),
            2,
        ),
        ("bare word", imgbb("MARK"), 2),
        ("used twice", imgbb("MARK = 1\nMARK = 2"), 3),
        ("unclosed section", "[MARK\n".into(), 1),
        ("section used twice", "[MARK]\n[MARK]\n".into(), 2),
        (
            "multi-line inline table",
            "[cover.provider]\nimgbb = {\n  api_key = \"MARK\" }\n".into(),
            2,
        ),
        ("number key", imgbb("api_key = 918273645"), 2),
        ("list key", imgbb("api_key = [\"MARK\"]"), 2),
        (
            "table key",
            "[cover.provider.imgbb.api_key]\nMARK = 1\n".into(),
            0,
        ),
        ("number hash", catbox("user_hash = 918273645"), 2),
        ("list hash", catbox("user_hash = [\"MARK\"]"), 2),
        ("table hash", catbox("user_hash = { MARK = \"MARK\" }"), 2),
        ("text for a number", "interval = \"MARK\"\n".into(), 1),
        (
            "text for a switch",
            "[player.default]\nshow_icon = \"MARK\"\n".into(),
            2,
        ),
        (
            "unknown choice",
            "[activity_type]\ndefault = \"MARK\"\n".into(),
            2,
        ),
        (
            "bad value under a named player",
            "[player.MARK]\nshow_icon = \"MARK\"\n".into(),
            0,
        ),
        (
            "bad value under a named website",
            "[web_player.MARK]\nignore = \"MARK\"\n".into(),
            0,
        ),
        ("section for a number", "[interval]\nMARK = 1\n".into(), 0),
    ];
    cases
        .into_iter()
        .map(|(name, text, line)| Mistake {
            name,
            text: text.replace("MARK", MARK),
            line,
        })
        .collect()
}

pub fn assert_clean(name: &str, place: &str, said: &str) {
    for secret in [MARK, "918273645"] {
        assert!(
            !said.to_lowercase().contains(&secret.to_lowercase()),
            "{name}: {place} holds the key: {said}"
        );
    }
}
