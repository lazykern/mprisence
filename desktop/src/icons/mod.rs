//! The icons of players and websites. The first that works wins: the user's own
//! icon, the file shipped for a website, the installed player's themed icon, the
//! link Discord gets, and last a tile with the first letter.

mod decode;
mod locate;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use dbus::blocking::Connection;
use egui::emath::GuiRounding;
use egui::{Context, Id, Rect, TextureHandle, TextureOptions, Ui, Vec2};

pub use locate::{Locator, Sources};

use crate::cover::{fetch_through_service, is_web_url, local_path};
use crate::model::PlayerIcons;

/// Lets icons that arrive together share a frame.
const REPAINT_IN: Duration = Duration::from_millis(50);
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// The waits after a link's first and second failure. A third one ends the tries.
const LINK_RETRY: [Duration; 2] = [RETRY_AFTER, Duration::from_secs(10 * 60)];
const COPY_KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_PICTURES: usize = 256;
/// The card crops one picture for every size.
const LINK_PX: u32 = 172;

/// Gets the bytes behind a web link.
pub type Fetch = Arc<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;

/// Where the bundled settings point for the website icons.
const SHIPPED_LINK: &str =
    "https://raw.githubusercontent.com/lazykern/mprisence/main/assets/icons/web-player/";

fn shipped_by_link(link: &str) -> Option<&'static [u8]> {
    let file = link.strip_prefix(SHIPPED_LINK)?.strip_suffix(".png")?;
    shipped(&file.replace('-', "_"))
}

macro_rules! shipped {
    ($($key:literal => $file:literal),+ $(,)?) => {
        /// The website icons in `assets/icons/web-player`.
        fn shipped(key: &str) -> Option<&'static [u8]> {
            match key {
                $($key => Some(include_bytes!(concat!(
                    "../../../assets/icons/web-player/", $file, ".png"
                ))),)+
                _ => None,
            }
        }
    };
}

shipped! {
    "amazon_music" => "amazon-music",
    "apple_music" => "apple-music",
    "apple_podcasts" => "apple-podcasts",
    "bandcamp" => "bandcamp",
    "deezer" => "deezer",
    "pocket_casts" => "pocket-casts",
    "podurama" => "podurama",
    "qobuz" => "qobuz",
    "soundcloud" => "soundcloud",
    "spotify" => "spotify",
    "tidal" => "tidal",
    "yandex_music" => "yandex-music",
    "youtube" => "youtube",
    "youtube_music" => "youtube-music",
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Player {
    id: String,
    name: String,
    link: String,
    /// The user changed the link from the bundled one.
    own: bool,
    /// The card shows what Discord shows, so the link goes before the theme.
    discord_first: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Want {
    Player(Player),
    Link(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    want: Want,
    px: u32,
}

enum Slot {
    Loading,
    Ready(TextureHandle),
    Failed(Instant),
}

type Done = (Key, Option<egui::ColorImage>);

struct Inner {
    players: PlayerIcons,
    slots: HashMap<Key, Slot>,
    jobs: mpsc::Sender<(Key, Context)>,
    done: mpsc::Receiver<Done>,
}

/// Shared by every place that draws an icon.
#[derive(Clone)]
pub struct Icons(Arc<Mutex<Inner>>);

fn store_id() -> Id {
    Id::unique("player-icons")
}

struct Job {
    key: Key,
    link: String,
    /// Painted when the link fails and something comes after it.
    fallback: Option<egui::ColorImage>,
    ctx: Context,
}

/// Works through the sources that need no network.
struct Local {
    locator: Locator,
    cache_dir: Option<PathBuf>,
    remote: mpsc::Sender<Job>,
}

enum Found {
    Picture(egui::ColorImage),
    Fetch(String, Option<egui::ColorImage>),
    Nothing,
}

impl Local {
    fn link(&self, link: &str, px: u32, square: bool) -> Found {
        if let Some(bytes) = shipped_by_link(link).filter(|_| !square) {
            return decode::filled_tile(bytes, px).map_or(Found::Nothing, Found::Picture);
        }
        let bytes = if is_web_url(link) {
            match self
                .cache_dir
                .as_deref()
                .and_then(|dir| kept_copy(dir, link))
            {
                Some(bytes) => Some(bytes),
                None => return Found::Fetch(link.to_string(), None),
            }
        } else {
            local_path(link).and_then(|path| decode::read_capped(&path))
        };
        bytes
            .and_then(|b| decode::picture(&b, px, square))
            .map_or(Found::Nothing, Found::Picture)
    }

    fn find(&mut self, key: &Key) -> Found {
        let player = match &key.want {
            Want::Link(link) => return self.link(link, key.px, true),
            Want::Player(player) => player,
        };
        // Discord asset names cannot be fetched.
        let loadable = is_web_url(&player.link) || local_path(&player.link).is_some();
        if player.own && loadable {
            return self.link(&player.link, key.px, player.discord_first);
        }
        let (kind, name) = player.id.split_once(':').unwrap_or(("", &player.id));
        let name = name
            .strip_prefix("bus:")
            .or_else(|| name.strip_prefix("identity:"))
            .unwrap_or(name);
        let website = matches!(kind, "web" | "new-web");
        if let Some(bytes) = shipped(name).filter(|_| website) {
            let image = if player.discord_first {
                decode::picture(bytes, key.px, false)
            } else {
                decode::filled_tile(bytes, key.px)
            };
            if let Some(image) = image {
                return Found::Picture(image);
            }
        }
        let installed = |locator: &mut Locator| {
            (!website)
                .then(|| locator.installed(name, &player.name, key.px))
                .flatten()
                .and_then(|path| decode::read_capped(&path))
                .and_then(|bytes| decode::picture(&bytes, key.px, false))
        };
        if player.discord_first && loadable {
            match self.link(&player.link, key.px, true) {
                Found::Nothing => {}
                Found::Fetch(link, _) => return Found::Fetch(link, installed(&mut self.locator)),
                found => return found,
            }
        }
        if let Some(image) = installed(&mut self.locator) {
            return Found::Picture(image);
        }
        if !player.discord_first && loadable {
            return self.link(&player.link, key.px, false);
        }
        Found::Nothing
    }

    fn work(mut self, jobs: mpsc::Receiver<(Key, Context)>, done: mpsc::Sender<Done>) {
        for (key, ctx) in jobs {
            let image = match self.find(&key) {
                Found::Picture(image) => Some(image),
                Found::Nothing => None,
                Found::Fetch(link, fallback) => {
                    let job = Job {
                        key,
                        link,
                        fallback,
                        ctx,
                    };
                    let _ = self.remote.send(job);
                    continue;
                }
            };
            let _ = done.send((key, image));
            ctx.request_repaint_after(REPAINT_IN);
        }
    }
}

fn copy_path(dir: &Path, link: &str) -> PathBuf {
    // FNV-1a, which stays the same from one build to the next.
    let hash = link.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    dir.join(format!("{hash:016x}-{}", link.len()))
}

fn kept_copy(dir: &Path, link: &str) -> Option<Vec<u8>> {
    let path = copy_path(dir, link);
    let age = SystemTime::now()
        .duration_since(path.metadata().ok()?.modified().ok()?)
        .unwrap_or_default();
    (age < COPY_KEPT)
        .then(|| decode::read_capped(&path))
        .flatten()
        .filter(|bytes| decode::picture(bytes, 16, false).is_some())
}

fn keep_copy(dir: &Path, link: &str, bytes: &[u8]) {
    let path = copy_path(dir, link);
    let partial = path.with_extension(format!("{}.part", std::process::id()));
    let written = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&partial, bytes))
        .and_then(|()| std::fs::rename(&partial, &path));
    if let Err(err) = written {
        let _ = std::fs::remove_file(&partial);
        log::debug!("Could not keep an icon: {err}");
    }
}

/// One link at a time, so the service is never asked for many at once.
fn work_remote(
    jobs: mpsc::Receiver<Job>,
    done: mpsc::Sender<Done>,
    fetch: Fetch,
    cache_dir: Option<PathBuf>,
) {
    let mut failed: HashMap<String, (usize, Instant)> = HashMap::new();
    for job in jobs {
        let Job {
            key,
            link,
            fallback,
            ctx,
        } = job;
        let square = match &key.want {
            Want::Link(_) => true,
            Want::Player(player) => player.discord_first,
        };
        // Another size of the same link may have fetched it meanwhile.
        let bytes = cache_dir
            .as_deref()
            .and_then(|dir| kept_copy(dir, &link))
            .or_else(|| {
                let waits = failed.get(&link).is_some_and(|(times, at)| {
                    LINK_RETRY
                        .get(times - 1)
                        .is_none_or(|wait| at.elapsed() < *wait)
                });
                if waits {
                    return None;
                }
                let Some(bytes) =
                    fetch(&link).filter(|bytes| decode::picture(bytes, 16, false).is_some())
                else {
                    let entry = failed.entry(link.clone()).or_insert((0, Instant::now()));
                    *entry = (entry.0 + 1, Instant::now());
                    return None;
                };
                failed.remove(&link);
                if let Some(dir) = &cache_dir {
                    keep_copy(dir, &link, &bytes);
                }
                Some(bytes)
            });
        let image = bytes
            .and_then(|b| decode::picture(&b, key.px, square))
            .or(fallback);
        let _ = done.send((key, image));
        ctx.request_repaint_after(REPAINT_IN);
    }
}

fn through_service() -> Fetch {
    Arc::new(|link| fetch_through_service(&Connection::new_session().ok()?, link))
}

impl Icons {
    /// The icons of this computer's theme, and links loaded by the service.
    pub fn desktop() -> Self {
        Self::new(Sources::from_env, through_service())
    }

    /// Built-in icons only.
    fn quiet() -> Self {
        Self::new(Sources::default, Arc::new(|_| None))
    }

    /// `sources` is read on the worker thread.
    pub fn new(sources: impl FnOnce() -> Sources + Send + 'static, fetch: Fetch) -> Self {
        let (jobs, job_queue) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("mprisence-icons".into())
            .spawn(move || {
                let sources = sources();
                let cache_dir = sources.cache_dir.clone();
                let (remote, remote_queue) = mpsc::channel();
                let (done, dir) = (done_tx.clone(), cache_dir.clone());
                let _ = thread::Builder::new()
                    .name("mprisence-icon-links".into())
                    .spawn(move || work_remote(remote_queue, done, fetch, dir));
                Local {
                    locator: Locator::new(sources),
                    cache_dir,
                    remote,
                }
                .work(job_queue, done_tx);
            });
        Self(Arc::new(Mutex::new(Inner {
            players: PlayerIcons::default(),
            slots: HashMap::new(),
            jobs,
            done,
        })))
    }

    /// Draws with these sources in place of the desktop's.
    pub fn install(self, ctx: &Context) {
        ctx.data_mut(|d| d.insert_temp(store_id(), self));
    }

    fn of(ctx: &Context) -> Self {
        if let Some(icons) = ctx.data(|d| d.get_temp::<Self>(store_id())) {
            return icons;
        }
        let icons = Self::quiet();
        icons.clone().install(ctx);
        icons
    }

    fn get(&self, ctx: &Context, key: Key) -> Option<TextureHandle> {
        let mut inner = self.0.lock().unwrap_or_else(|e| e.into_inner());
        while let Ok((key, image)) = inner.done.try_recv() {
            let slot = match image {
                Some(image) => {
                    Slot::Ready(ctx.load_texture("player-icon", image, TextureOptions::LINEAR))
                }
                None => Slot::Failed(Instant::now()),
            };
            inner.slots.insert(key, slot);
        }
        match inner.slots.get(&key) {
            Some(Slot::Ready(texture)) => return Some(texture.clone()),
            Some(Slot::Loading) => return None,
            Some(Slot::Failed(at)) if at.elapsed() < RETRY_AFTER => return None,
            _ => {}
        }
        if inner.slots.len() >= MAX_PICTURES {
            inner.slots.clear();
        }
        inner.slots.insert(key.clone(), Slot::Loading);
        let _ = inner.jobs.send((key, ctx.clone()));
        None
    }
}

/// The settings that say which link each player has.
pub fn set_players(ctx: &Context, players: &PlayerIcons) {
    let icons = Icons::of(ctx);
    let mut inner = icons.0.lock().unwrap_or_else(|e| e.into_inner());
    if inner.players != *players {
        inner.players = players.clone();
    }
}

/// The picture of an icon link, cut square as Discord shows it.
pub fn link(ctx: &Context, url: &str) -> Option<TextureHandle> {
    let want = Want::Link(url.to_string());
    Icons::of(ctx).get(ctx, Key { want, px: LINK_PX })
}

/// Paints the icon inside `rect`. Returns false while there is none to paint.
pub fn paint(
    ui: &Ui,
    rect: Rect,
    id: &str,
    name: &str,
    discord_first: bool,
    tint: egui::Color32,
) -> bool {
    let ctx = ui.ctx();
    let icons = Icons::of(ctx);
    let (link, own) = {
        let inner = icons.0.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .players
            .for_player(id)
            .filter(|icon| discord_first || icon.own || !inner.players.is_default(icon))
            .map_or_else(Default::default, |icon| (icon.icon.clone(), icon.own))
    };
    let scale = ctx.pixels_per_point();
    let px = (rect.width().max(rect.height()) * scale)
        .round()
        .clamp(16.0, 512.0) as u32;
    let want = Want::Player(Player {
        id: id.to_string(),
        name: name.to_string(),
        link,
        own,
        discord_first,
    });
    let Some(texture) = icons.get(ctx, Key { want, px }) else {
        return false;
    };
    // One pixel of the picture to one pixel of the screen.
    let [width, height] = texture.resolution().map(|side| side as f32);
    let fit = (rect.width() * scale / width).min(rect.height() * scale / height);
    let size = Vec2::new(width, height) * fit / scale;
    let place = Rect::from_center_size(rect.center(), size).round_to_pixels(scale);
    let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    ui.painter().image(texture.id(), place, uv, tint);
    true
}

#[cfg(test)]
mod tests;
