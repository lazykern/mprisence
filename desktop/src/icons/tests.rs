use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};

use egui::{Color32, ColorImage};

use super::*;
use crate::model::PlayerIcon;

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const WHITE: [u8; 3] = [255, 255, 255];

fn png(side: u32, [r, g, b]: [u8; 3]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(side, side, image::Rgba([r, g, b, 255]))
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    bytes
}

fn svg([r, g, b]: [u8; 3]) -> Vec<u8> {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#{r:02x}{g:02x}{b:02x}"/></svg>"##
    )
    .into_bytes()
}

/// A home with menu entries and icon themes, removed afterwards.
struct Desktop(PathBuf);

impl Desktop {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("mprisence-icon-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        Self(root)
    }

    fn write(&self, path: &str, bytes: impl AsRef<[u8]>) -> &Self {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        self
    }

    fn entry(&self, stem: &str, name: &str, icon: &str) -> &Self {
        let text = format!("[Desktop Entry]\nType=Application\nName={name}\nIcon={icon}\n");
        self.write(&format!("applications/{stem}.desktop"), text)
    }

    fn theme(&self, name: &str, inherits: &str) -> &Self {
        self.write(
            &format!("icons/{name}/index.theme"),
            format!(
                "[Icon Theme]\nInherits={inherits}\nDirectories=apps/48,apps/scalable\n\n\
                 [apps/48]\nSize=48\nType=Fixed\n\n\
                 [apps/scalable]\nSize=48\nMinSize=8\nMaxSize=512\nType=Scalable\n"
            ),
        )
    }

    fn sources(&self, theme: &str) -> Sources {
        Sources {
            app_dirs: vec![self.0.join("applications")],
            icon_dirs: vec![self.0.join("icons")],
            pixmap_dirs: vec![self.0.join("pixmaps")],
            theme: Some(theme.into()),
            cache_dir: Some(self.0.join("cache")),
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Serves pictures by path and counts the requests.
struct Web {
    base: String,
    requests: Arc<AtomicUsize>,
}

impl Web {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                counted.fetch_add(1, Ordering::SeqCst);
                let mut head = [0; 1024];
                let read = stream.read(&mut head).unwrap_or(0);
                let request = String::from_utf8_lossy(&head[..read]);
                let body = match request.split(' ').nth(1) {
                    Some("/blue.png") => Some(png(32, BLUE)),
                    Some("/white.png") => Some(png(32, WHITE)),
                    Some("/huge.png") => Some(png(5000, BLUE)),
                    _ => None,
                };
                let status = if body.is_some() {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let body = body.unwrap_or_default();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        Self { base, requests }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.base)
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }
}

fn http_get() -> Fetch {
    Arc::new(|url| {
        let (host, path) = url.strip_prefix("http://")?.split_once('/')?;
        let mut stream = TcpStream::connect(host).ok()?;
        let request = format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        stream.write_all(request.as_bytes()).ok()?;
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).ok()?;
        let body = reply.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
        reply
            .starts_with(b"HTTP/1.1 200")
            .then(|| reply[body..].to_vec())
    })
}

fn icons(desktop: &Desktop, theme: &str) -> Icons {
    let sources = desktop.sources(theme);
    Icons::new(move || sources, http_get())
}

fn player(id: &str, name: &str, link: &str) -> Player {
    Player {
        id: id.into(),
        name: name.into(),
        link: link.into(),
        own: false,
        discord_first: false,
    }
}

/// What the workers answer. `None` stands for the letter tile.
fn ask(icons: &Icons, player: Player) -> Option<ColorImage> {
    let inner = icons.0.lock().unwrap();
    let key = Key {
        want: Want::Player(player),
        px: 48,
    };
    inner.jobs.send((key, Context::default())).unwrap();
    inner.done.recv_timeout(Duration::from_secs(20)).unwrap().1
}

fn colour(icons: &Icons, player: Player) -> Option<[u8; 3]> {
    ask(icons, player).map(|image| {
        let c: Color32 = image[(image.width() / 2, image.height() / 2)];
        [c.r(), c.g(), c.b()]
    })
}

#[test]
fn an_installed_player_takes_the_theme_then_its_parents_then_hicolor_then_pixmaps() {
    let desktop = Desktop::new();
    desktop
        .entry("vlc", "VLC media player", "vlc")
        .theme("Mine", "Parent")
        .theme("Parent", "")
        .theme("hicolor", "")
        .write("pixmaps/vlc.png", png(48, WHITE));
    let vlc = || player("player:vlc", "VLC Media Player", "");
    let found = || colour(&icons(&desktop, "Mine"), vlc());

    assert_eq!(found(), Some(WHITE));
    desktop.write("icons/hicolor/apps/48/vlc.png", png(48, RED));
    assert_eq!(found(), Some(RED));
    desktop.write("icons/Parent/apps/scalable/vlc.svg", svg(GREEN));
    assert_eq!(found(), Some(GREEN));
    desktop.write("icons/Mine/apps/48/vlc.png", png(48, BLUE));
    assert_eq!(found(), Some(BLUE));
}

#[test]
fn menu_entries_match_whole_names_only() {
    let desktop = Desktop::new();
    desktop.theme("hicolor", "");
    desktop
        .entry("org.kde.elisa", "Elisa", "a")
        .entry("spotify_spotify", "Spotify", "b")
        .entry("org.strawberrymusicplayer.strawberry", "Strawberry", "c")
        .entry("mpv-helper", "mpv helper", "d")
        .entry("org.one.music", "One", "e")
        .entry("org.two.music", "Two", "f");
    for icon in ["a", "b", "c", "d", "e", "f"] {
        desktop.write(&format!("icons/hicolor/apps/48/{icon}.png"), png(48, RED));
    }
    let mut locator = Locator::new(desktop.sources("hicolor"));
    let mut file = |key: &str, name: &str| {
        let path = locator.installed(key, name, 48)?;
        Some(path.file_stem()?.to_str()?.to_string())
    };
    assert_eq!(file("elisa", "Elisa").as_deref(), Some("a"));
    assert_eq!(file("spotify", "Spotify").as_deref(), Some("b"));
    assert_eq!(file("strawberry", "Strawberry").as_deref(), Some("c"));
    assert_eq!(file("mpv", "mpv"), None);
    assert_eq!(file("music", "Music"), None, "two apps end in the word");
}

#[test]
fn a_changed_icon_wins_and_a_shipped_website_icon_needs_no_request() {
    let desktop = Desktop::new();
    desktop
        .entry("vlc", "VLC", "vlc")
        .theme("hicolor", "")
        .write("icons/hicolor/apps/48/vlc.png", png(48, RED));
    let web = Web::start();
    let icons = icons(&desktop, "hicolor");

    let mut own = player("player:vlc", "VLC", &web.url("blue.png"));
    assert_eq!(colour(&icons, own.clone()), Some(RED));
    assert_eq!(web.requests(), 0);
    own.own = true;
    assert_eq!(colour(&icons, own.clone()), Some(BLUE));

    let file = desktop.0.join("mine.png");
    desktop.write("mine.png", png(48, GREEN));
    own.link = file.display().to_string();
    assert_eq!(colour(&icons, own), Some(GREEN));

    let site = player("web:youtube_music", "YouTube Music", &web.url("blue.png"));
    let shipped = ask(&icons, site).expect("built in");
    assert_eq!(shipped.resolution(), [48, 48]);
    assert_eq!(web.requests(), 1);
}

#[test]
fn a_player_that_is_not_installed_takes_the_link_and_keeps_it_on_disk() {
    let desktop = Desktop::new();
    let web = Web::start();
    let other = player("player:gone", "Gone", &web.url("blue.png"));

    assert_eq!(
        colour(&icons(&desktop, "hicolor"), other.clone()),
        Some(BLUE)
    );
    assert_eq!(web.requests(), 1);
    assert_eq!(colour(&icons(&desktop, "hicolor"), other), Some(BLUE));
    assert_eq!(web.requests(), 1, "a restart reads the copy");
}

#[test]
fn the_card_takes_the_link_before_the_installed_icon() {
    let desktop = Desktop::new();
    desktop
        .entry("vlc", "VLC", "vlc")
        .theme("hicolor", "")
        .write("icons/hicolor/apps/48/vlc.png", png(48, RED));
    let web = Web::start();
    let icons = icons(&desktop, "hicolor");
    let mut card = player("player:vlc", "VLC", &web.url("white.png"));
    card.discord_first = true;
    assert_eq!(colour(&icons, card.clone()), Some(WHITE));
    card.link = web.url("missing.png");
    assert_eq!(colour(&icons, card), Some(RED));
}

#[test]
fn what_cannot_be_drawn_ends_in_the_letter_tile() {
    let desktop = Desktop::new();
    desktop
        .entry("broken", "Broken", "broken")
        .theme("hicolor", "")
        .write("icons/hicolor/apps/scalable/broken.svg", "<svg");
    let web = Web::start();
    let icons = icons(&desktop, "hicolor");
    for (name, link) in [
        ("broken", String::new()),
        ("huge", web.url("huge.png")),
        ("missing", web.url("missing.png")),
        ("asset", "discord_asset_name".into()),
    ] {
        let id = format!("player:{name}");
        assert_eq!(colour(&icons, player(&id, name, &link)), None, "{name}");
    }
}

#[test]
fn a_failed_link_is_not_asked_again_at_once() {
    let desktop = Desktop::new();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let sources = desktop.sources("hicolor");
    let fetch: Fetch = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        None
    });
    let icons = Icons::new(move || sources, fetch);
    let gone = player("player:gone", "Gone", "https://example.com/gone.png");
    assert_eq!(colour(&icons, gone.clone()), None);
    assert_eq!(colour(&icons, gone), None);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_row_leaves_the_inherited_link_to_the_card() {
    let settings =
        [("default", "blue"), ("gone", "blue"), ("other", "white")].map(|(key, file)| {
            (
                ("player".to_string(), key.to_string()),
                PlayerIcon {
                    icon: format!("https://example.com/{file}.png"),
                    ..Default::default()
                },
            )
        });
    let players = PlayerIcons(settings.into_iter().collect());
    let inherited = |id| players.is_default(players.for_player(id).unwrap());
    assert!(inherited("player:gone"));
    assert!(inherited("player:never-heard-of"));
    assert!(!inherited("player:other"));
}

#[test]
fn a_website_without_an_icon_leaves_the_shared_link_to_the_card() {
    let path = std::env::temp_dir().join(format!("mprisence-web-{}.toml", std::process::id()));
    std::fs::write(
        &path,
        "[web_player.default]\nicon = \"https://example.com/shared.png\"\n\
         [web_player.mine]\nmatch_patterns = [\"mine.example\"]\nname = \"Mine\"\n",
    )
    .unwrap();
    let settings = crate::store::read_file(&path);
    std::fs::remove_file(&path).unwrap();
    let players = PlayerIcons::from_entries(settings.unwrap().entries());
    let icon = players.for_player("web:mine").unwrap();
    assert_eq!(icon.icon, "https://example.com/shared.png");
    assert!(players.is_default(icon));
    assert!(!icon.own);
}

#[test]
fn a_bundled_website_link_needs_no_request_in_a_row() {
    let desktop = Desktop::new();
    let icons = Icons::new(
        {
            let sources = desktop.sources("hicolor");
            move || sources
        },
        Arc::new(|_| panic!("asked for a link")),
    );
    let link = format!("{SHIPPED_LINK}youtube-music.png");
    let row = ask(
        &icons,
        player("player:youtube_music", "YouTube Music", &link),
    )
    .unwrap();
    assert_eq!(row[(0, 0)], Color32::TRANSPARENT);
}

#[test]
fn a_context_that_installs_nothing_has_no_theme_and_no_link() {
    let icons = Icons::of(&Context::default());
    for id in ["player:vlc", "player:spotify"] {
        let link = player(id, "VLC", "https://example.com/a.png");
        assert_eq!(colour(&icons, link), None);
    }
}

#[test]
fn the_settings_say_which_link_the_user_changed() {
    let path = std::env::temp_dir().join(format!("mprisence-own-{}.toml", std::process::id()));
    std::fs::write(
        &path,
        "[player.vlc]\nicon = \"https://example.com/mine.png\"\n[player.mpv]\nignore = true\n",
    )
    .unwrap();
    let settings = crate::store::read_file(&path);
    std::fs::remove_file(&path).unwrap();
    let players = PlayerIcons::from_entries(settings.unwrap().entries());
    let own = |id| players.for_player(id).map(|icon: &PlayerIcon| icon.own);
    assert_eq!(own("player:vlc"), Some(true));
    assert_eq!(own("player:mpv"), Some(false));
    assert_eq!(own("player:strawberry"), Some(false));
}

#[test]
fn remote_links_are_fetched_in_parallel() {
    let desktop = Desktop::new();
    let sources = desktop.sources("hicolor");
    let delay = Duration::from_millis(120);
    let count = REMOTE_WORKERS * 2;
    let body = png(32, BLUE);
    let fetch: Fetch = Arc::new(move |_| {
        thread::sleep(delay);
        Some(body.clone())
    });
    let icons = Icons::new(move || sources, fetch);
    let started = Instant::now();
    {
        let inner = icons.0.lock().unwrap();
        for i in 0..count {
            let key = Key {
                want: Want::Link(format!("https://example.com/p{i}.png")),
                px: 48,
            };
            inner.jobs.send((key, Context::default())).unwrap();
        }
        for _ in 0..count {
            assert!(inner
                .done
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .1
                .is_some());
        }
    }
    let elapsed = started.elapsed();
    let serial = delay * count as u32;
    assert!(
        elapsed < serial / 2,
        "expected parallel fetch (serial {serial:?}, got {elapsed:?})"
    );
}

#[test]
fn the_same_link_is_never_fetched_twice_at_once() {
    let desktop = Desktop::new();
    let sources = desktop.sources("hicolor");
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let (active_f, peak_f, calls_f) = (active.clone(), peak.clone(), calls.clone());
    let body = png(32, GREEN);
    let fetch: Fetch = Arc::new(move |_| {
        let now = active_f.fetch_add(1, Ordering::SeqCst) + 1;
        peak_f.fetch_max(now, Ordering::SeqCst);
        calls_f.fetch_add(1, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(120));
        active_f.fetch_sub(1, Ordering::SeqCst);
        Some(body.clone())
    });
    let icons = Icons::new(move || sources, fetch);
    let url = "https://example.com/shared.png".to_string();
    let inner = icons.0.lock().unwrap();
    for px in [32, 48, 96, 172] {
        let key = Key {
            want: Want::Link(url.clone()),
            px,
        };
        inner.jobs.send((key, Context::default())).unwrap();
    }
    for _ in 0..4 {
        assert!(inner
            .done
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .1
            .is_some());
    }
    assert_eq!(peak.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn visible_newer_frame_links_are_fetched_before_older_ones() {
    let queue = RemoteQueue::new();
    let make = |name: &str| Job {
        key: Key {
            want: Want::Link(format!("https://example.com/{name}.png")),
            px: 48,
        },
        link: format!("https://example.com/{name}.png"),
        fallback: None,
        ctx: Context::default(),
    };
    let old = make("old");
    let promoted = make("promoted");
    let promoted_key = promoted.key.clone();
    let fresh = make("fresh");
    queue.push(old, 1);
    queue.push(promoted, 1);
    queue.push(fresh, 5);
    queue.prioritize(&promoted_key, 10);

    assert_eq!(
        queue.take_next().as_deref(),
        Some("https://example.com/promoted.png")
    );
    assert_eq!(
        queue.take_next().as_deref(),
        Some("https://example.com/fresh.png")
    );
    assert_eq!(
        queue.take_next().as_deref(),
        Some("https://example.com/old.png")
    );
}
