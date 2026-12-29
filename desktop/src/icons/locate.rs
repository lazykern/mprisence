//! Finds the icon of an installed player: its menu entry, then the icon theme.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use dbus::blocking::Connection;

use crate::portal::read_string;

/// Where menu entries, icon themes and the disk copies of link pictures live.
#[derive(Debug, Clone, Default)]
pub struct Sources {
    pub app_dirs: Vec<PathBuf>,
    pub icon_dirs: Vec<PathBuf>,
    pub pixmap_dirs: Vec<PathBuf>,
    /// The desktop's current icon theme.
    pub theme: Option<String>,
    pub cache_dir: Option<PathBuf>,
}

impl Sources {
    /// Reads files and asks the portal, so never on the UI thread.
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let home = var("HOME").map(PathBuf::from);
        let under_home = |path: &str| home.as_ref().map(|h| h.join(path));
        let data_home = var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| under_home(".local/share"));
        let data_dirs = var("XDG_DATA_DIRS").unwrap_or("/usr/local/share:/usr/share".into());
        let mut data: Vec<PathBuf> = Vec::new();
        for dir in data_home
            .iter()
            .cloned()
            .chain(std::env::split_paths(&data_dirs))
            .chain(under_home(".local/share/flatpak/exports/share"))
            .chain([
                "/var/lib/flatpak/exports/share".into(),
                "/var/lib/snapd/desktop".into(),
            ])
        {
            if dir.is_absolute() && !data.contains(&dir) {
                data.push(dir);
            }
        }
        let config_home = var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| under_home(".config"));
        let cache_home = var("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| under_home(".cache"));
        let desktop = var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        Self {
            app_dirs: data.iter().map(|d| d.join("applications")).collect(),
            icon_dirs: under_home(".icons")
                .into_iter()
                .chain(data.iter().map(|d| d.join("icons")))
                .collect(),
            pixmap_dirs: data.iter().map(|d| d.join("pixmaps")).collect(),
            theme: current_theme(&desktop, config_home.as_deref(), home.as_deref()),
            cache_dir: cache_home.map(|d| d.join("mprisence-desktop/icons")),
        }
    }
}

fn current_theme(desktop: &str, config: Option<&Path>, home: Option<&Path>) -> Option<String> {
    let kde = || {
        config
            .map(|c| c.join("kdeglobals"))
            .into_iter()
            .chain([PathBuf::from("/etc/xdg/kdeglobals")])
            .find_map(|file| ini_value(&file, "Icons", "Theme"))
    };
    let gtk = || {
        let settings = ["gtk-3.0/settings.ini", "gtk-4.0/settings.ini"]
            .iter()
            .find_map(|file| ini_value(&config?.join(file), "Settings", "gtk-icon-theme-name"));
        settings.or_else(|| {
            let text = std::fs::read_to_string(home?.join(".gtkrc-2.0")).ok()?;
            text.lines().find_map(|line| {
                let value = line.trim().strip_prefix("gtk-icon-theme-name")?;
                Some(
                    value
                        .trim_start()
                        .strip_prefix('=')?
                        .trim()
                        .trim_matches('"')
                        .to_string(),
                )
            })
        })
    };
    let portal = || {
        let conn = Connection::new_session().ok()?;
        read_string(
            &conn,
            "org.gnome.desktop.interface",
            "icon-theme",
            Duration::from_secs(2),
        )
    };
    let desktop = desktop.to_ascii_lowercase();
    let is = |name: &str| desktop.split(':').any(|d| d == name);
    if is("kde") {
        kde().or_else(|| Some("breeze".into()))
    } else if [
        "gnome",
        "unity",
        "cinnamon",
        "x-cinnamon",
        "budgie",
        "pantheon",
    ]
    .iter()
    .any(|name| is(name))
    {
        portal().or_else(gtk).or_else(|| Some("Adwaita".into()))
    } else {
        gtk().or_else(portal).or_else(kde)
    }
}

/// The value of `key` in `[group]` of an ini style file.
fn ini_value(file: &Path, group: &str, key: &str) -> Option<String> {
    ini_group(&std::fs::read_to_string(file).ok()?, group)
        .remove(key)
        .filter(|v| !v.is_empty())
}

fn ini_group(text: &str, group: &str) -> HashMap<String, String> {
    ini_groups(text).remove(group).unwrap_or_default()
}

fn ini_groups(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut groups: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut current = String::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            current = name.to_string();
        } else if let Some((key, value)) = line.split_once('=') {
            if !line.starts_with('#') {
                groups
                    .entry(current.clone())
                    .or_default()
                    .entry(key.trim().to_string())
                    .or_insert_with(|| value.trim().to_string());
            }
        }
    }
    groups
}

#[derive(Debug)]
struct MenuEntry {
    stem: String,
    name: String,
    icon: String,
}

fn menu_entries(dirs: &[PathBuf]) -> Vec<MenuEntry> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for dir in dirs {
        let Ok(files) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = files.filter_map(|f| Some(f.ok()?.path())).collect();
        files.sort();
        for path in files {
            if path.extension().is_none_or(|e| e != "desktop") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            // An earlier folder hides the same file in a later one.
            if !seen.insert(stem.to_string()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let mut entry = ini_group(&text, "Desktop Entry");
            if entry.get("Hidden").is_some_and(|v| v == "true")
                || entry.get("Type").is_some_and(|v| v != "Application")
            {
                continue;
            }
            let Some(icon) = entry.remove("Icon").filter(|i| !i.is_empty()) else {
                continue;
            };
            found.push(MenuEntry {
                stem: stem.to_string(),
                name: entry.remove("Name").unwrap_or_default(),
                icon,
            });
        }
    }
    found
}

fn plain(text: &str) -> String {
    text.trim().to_lowercase().replace([' ', '-', '.'], "_")
}

/// The `Icon=` of the menu entry for a player. Only whole names match, and a
/// match naming two different icons counts as none.
fn entry_icon<'a>(entries: &'a [MenuEntry], key: &str, name: &str) -> Option<&'a str> {
    let wanted: Vec<String> = [plain(key), plain(name)]
        .into_iter()
        .filter(|w| !w.is_empty())
        .collect();
    let is = |text: &str| wanted.iter().any(|w| *w == plain(text));
    if let Some(entry) = entries
        .iter()
        .find(|e| is(&e.stem) || wanted.iter().any(|w| plain(&e.stem) == format!("{w}_{w}")))
    {
        return Some(&entry.icon);
    }
    let only = |matches: &dyn Fn(&MenuEntry) -> bool| {
        let mut icons = entries.iter().filter(|e| matches(e)).map(|e| &e.icon);
        let first = icons.next()?;
        icons.all(|icon| icon == first).then_some(first.as_str())
    };
    only(&|e| !name.is_empty() && e.name.to_lowercase() == name.to_lowercase()).or_else(|| {
        only(&|e| {
            let parts: Vec<&str> = e.stem.split('.').collect();
            parts.len() >= 3 && parts.last().is_some_and(|last| is(last))
        })
    })
}

#[derive(Debug)]
struct ThemeDir {
    path: String,
    smallest: u32,
    nominal: u32,
    largest: u32,
}

impl ThemeDir {
    /// How badly this folder fits a picture of `px` pixels.
    fn distance(&self, px: u32) -> u32 {
        if px > self.largest {
            // Scaling up blurs, so it counts double.
            (px - self.largest) * 2
        } else {
            self.smallest.saturating_sub(px)
        }
    }
}

#[derive(Debug, Default)]
struct Theme {
    dirs: Vec<ThemeDir>,
    parents: Vec<String>,
}

fn read_theme(roots: &[PathBuf], name: &str) -> Theme {
    let Some(text) = roots
        .iter()
        .find_map(|r| std::fs::read_to_string(r.join(name).join("index.theme")).ok())
    else {
        return Theme::default();
    };
    let mut groups = ini_groups(&text);
    let head = groups.remove("Icon Theme").unwrap_or_default();
    let list = |key: &str| {
        head.get(key)
            .into_iter()
            .flat_map(|v| v.split(','))
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.contains(".."))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let dirs = list("Directories")
        .into_iter()
        .chain(list("ScaledDirectories"))
        .filter_map(|path| {
            let group = groups.get(&path)?;
            let number = |key: &str| group.get(key).and_then(|v| v.parse::<u32>().ok());
            let size = number("Size")?.min(4096);
            let scale = number("Scale").unwrap_or(1).clamp(1, 8);
            let (low, high) = match group.get("Type").map(String::as_str) {
                Some("Fixed") => (size, size),
                Some("Scalable") => (
                    number("MinSize").unwrap_or(size),
                    number("MaxSize").unwrap_or(size),
                ),
                _ => {
                    let slack = number("Threshold").unwrap_or(2);
                    (size.saturating_sub(slack), size.saturating_add(slack))
                }
            };
            Some(ThemeDir {
                smallest: low.min(4096) * scale,
                nominal: size * scale,
                largest: high.min(4096) * scale,
                path,
            })
        })
        .collect();
    Theme {
        dirs,
        parents: list("Inherits"),
    }
}

pub struct Locator {
    sources: Sources,
    entries: Option<Vec<MenuEntry>>,
    themes: HashMap<String, Theme>,
}

impl Locator {
    pub fn new(sources: Sources) -> Self {
        Self {
            sources,
            entries: None,
            themes: HashMap::new(),
        }
    }

    /// The icon file of the installed player, best for `px` pixels.
    pub fn installed(&mut self, key: &str, name: &str, px: u32) -> Option<PathBuf> {
        let entries = self
            .entries
            .get_or_insert_with(|| menu_entries(&self.sources.app_dirs));
        let icon = entry_icon(entries, key, name)?.to_string();
        if icon.starts_with('/') {
            let path = PathBuf::from(icon);
            return path.is_file().then_some(path);
        }
        if icon.contains('/') {
            return None;
        }
        let icon = [".png", ".svg", ".xpm"]
            .iter()
            .find_map(|end| icon.strip_suffix(end))
            .unwrap_or(&icon);
        self.themed(icon, px)
    }

    fn themed(&mut self, icon: &str, px: u32) -> Option<PathBuf> {
        let mut waiting: Vec<String> = self.sources.theme.iter().cloned().collect();
        let mut chain: Vec<String> = Vec::new();
        while !waiting.is_empty() {
            let name = waiting.remove(0);
            if name == "hicolor" || chain.contains(&name) || name.contains(['/', '\\']) {
                continue;
            }
            let theme = self
                .themes
                .entry(name.clone())
                .or_insert_with(|| read_theme(&self.sources.icon_dirs, &name));
            waiting.splice(0..0, theme.parents.iter().cloned());
            chain.push(name);
        }
        chain.push("hicolor".into());
        for name in chain {
            let theme = self
                .themes
                .entry(name.clone())
                .or_insert_with(|| read_theme(&self.sources.icon_dirs, &name));
            let roots: Vec<PathBuf> = self
                .sources
                .icon_dirs
                .iter()
                .map(|r| r.join(&name))
                .filter(|r| r.is_dir())
                .collect();
            let mut dirs: Vec<&ThemeDir> = theme.dirs.iter().collect();
            // Closest first; among equals the one drawn nearest to the size.
            dirs.sort_by_key(|d| (d.distance(px), d.nominal.abs_diff(px)));
            let mut best: Option<((u32, bool, u32), PathBuf)> = None;
            for dir in dirs {
                let distance = dir.distance(px);
                if best.as_ref().is_some_and(|((d, ..), _)| distance > *d) {
                    break;
                }
                for root in &roots {
                    for (not_svg, end) in [(false, "svg"), (true, "png")] {
                        let rank = (distance, not_svg, dir.nominal.abs_diff(px));
                        if best.as_ref().is_some_and(|(b, _)| *b <= rank) {
                            continue;
                        }
                        let path = root.join(&dir.path).join(format!("{icon}.{end}"));
                        if path.is_file() {
                            best = Some((rank, path));
                        }
                    }
                }
            }
            if let Some((_, path)) = best {
                return Some(path);
            }
        }
        self.sources
            .pixmap_dirs
            .iter()
            .chain(&self.sources.icon_dirs)
            .flat_map(|dir| ["svg", "png"].map(|end| dir.join(format!("{icon}.{end}"))))
            .find(|path| path.is_file())
    }
}
