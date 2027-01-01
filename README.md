<!-- prettier-ignore -->
<div align="center">

<img src="assets/icon.png" alt="mprisence logo" width="96" />

# mprisence

**Discord Rich Presence for Linux media players**

[![crates.io](https://img.shields.io/crates/v/mprisence?style=flat-square)](https://crates.io/crates/mprisence)
[![AUR version](https://img.shields.io/aur/version/mprisence?style=flat-square)](https://aur.archlinux.org/packages/mprisence)
[![Nixpkgs](https://img.shields.io/badge/NixOS-nixpkgs-blue?logo=nixos&style=flat-square)](https://search.nixos.org/packages?query=mprisence)
[![MIT](https://img.shields.io/badge/license-MIT-4b5563?style=flat-square)](LICENSE)

[Overview](#overview) • [Supported players](#supported-players) • [Quick start](#quick-start) • [Configuration](#configuration) • [Web players](#web-players) • [Development](#development) • [Troubleshooting](#troubleshooting)

</div>

mprisence reads what your media player is playing over MPRIS and shows it on Discord.

It works with **VLC, MPV, Rhythmbox, Strawberry, CMUS, MPD and [more](#supported-players)**. A [browser bridge](#web-players) covers web players such as YouTube Music and SoundCloud when the browser's own MPRIS data falls short.

<p align="center">
  <img src="assets/example.gif" alt="mprisence demo: Strawberry playing through Discord" width="548" />
  <br/>
  <em>Strawberry on Discord with the default config</em>
</p>

<p align="center">
  <img src="assets/app-status.png" alt="The mprisence window with the card preview and the players that are open" width="560" />
  <br/>
  <em>The desktop app with the card preview and the open players</em>
</p>

## Overview

### How it works

```text
local player or browser tab
  → MPRIS metadata on D-Bus
  → mprisence
  → Discord Rich Presence
```

Browser bridge path (optional - see [Web players](#web-players)):

```text
supported website
  → browser extension
  → MPRIS bridge (native host)
  → mprisence
  → Discord Rich Presence
```

### Highlights

- Common local players work without a config
- A [desktop app](#6-desktop-app-optional) with an optional tray icon edits the card, adds players and turns them on or off without `config.toml`
- Handlebars templates for title, artist, album, player name, status, duration and IDs
- Per-player and per-site overrides for app ID, icon, activity type, streaming policy and status text
- Cover art from metadata, local files, Catbox/Litterbox, MusicBrainz, or ImgBB
- Hot reload for most config changes
- A browser bridge for the metadata, cover art, URLs and controls of web players

## Supported players

The presets are in [`config/config.default.toml`](./config/config.default.toml). Start `mprisence` and these players show up on Discord.

**Local players (MPRIS):** Audacious, Amberol, Clementine, CMUS, Elisa, Euphonica, Feishin, Fooyin, Gapless, Gelly, Haruna, Harmony Music, Kew, Lollypop, Media Player Classic Qute Theater, MPV, MPD, Musikcube, MusicBee, QMMP, Quod Libet, Quester, Rhythmbox, AmpCast, SMPlayer, Spotify (legacy), Strawberry, Supersonic, VLC.

**Web players (browser bridge):** YouTube Music, YouTube, SoundCloud, Bandcamp, Tidal, Apple Music, Qobuz, Amazon Music, Deezer, Yandex Music. Add your own under `[web_player.*]` with `match_patterns`.

## Quick start

> [!NOTE]
> This covers local media players such as VLC, MPV and Strawberry.
> Web players such as YouTube Music and SoundCloud are in [Web players](#web-players).

### 1. Install

#### Arch Linux

```bash
yay -S mprisence
# or: yay -S mprisence-bin

# the desktop app (optional)
yay -S mprisence-desktop
# or: yay -S mprisence-desktop-bin
```

#### Nix / NixOS

```bash
# without flakes
nix-env -iA nixpkgs.mprisence

# with flakes
nix profile install nixpkgs#mprisence
```

The desktop app needs mprisence 1.12.0 or newer. If nixpkgs is behind, use the prebuilt archives below or `cargo install mprisence-desktop`.

#### Debian / Ubuntu

Releases after 1.10.2 need Debian 12, Ubuntu 22.04, Linux Mint 21 or newer. Download the `.deb` from [GitHub Releases](https://github.com/lazykern/mprisence/releases). It contains the [desktop app](#6-desktop-app-optional), the service and the command line tool. Install it with:

```bash
sudo apt install ./mprisence_*.deb
```

#### AppImage

Download the `.AppImage` from [GitHub Releases](https://github.com/lazykern/mprisence/releases). It contains the [desktop app](#6-desktop-app-optional), the service and the command line tool. Run it with:

```bash
chmod +x mprisence-*.AppImage
./mprisence-*.AppImage
```

Without FUSE, you can start the AppImage with `--appimage-extract-and-run`. Login start and the browser connection need FUSE, so use the prebuilt archive instead.

##### Use the `mprisence` command with the AppImage

If `mprisence` is already installed another way, remove that copy first or skip this step. Put the AppImage at `~/.local/bin/mprisence` to use it as the `mprisence` command:

```bash
chmod +x mprisence-v1.12.2-x86_64.AppImage
mkdir -p ~/.local/bin
mv -i mprisence-v1.12.2-x86_64.AppImage ~/.local/bin/mprisence
```

`mprisence` opens the app. `mprisence web install` runs a command. Make sure `~/.local/bin` is in your `PATH`.

Moving a new version to `~/.local/bin/mprisence` keeps autostart, the tray icon and the browser bridge working. If you already turned those on, turn them on again once after this first move.

To set up the browser bridge from a terminal, run `mprisence web install`. You can also open Settings and use **Set up** in **Browser extension**. The **App menu** row in Settings adds or removes the AppImage from your app menu.

#### Other Linux (prebuilt)

Download `mprisence-v<version>-x86_64-unknown-linux-gnu.tar.gz` from [GitHub Releases](https://github.com/lazykern/mprisence/releases) and put `mprisence` and `mprisenced` in a folder on your `PATH`. For the desktop app also download `mprisence-desktop-v<version>-x86_64-unknown-linux-gnu.tar.gz`. It holds the program, the menu entry (`.desktop`) and the icons to copy to `~/.local/share/applications` and `~/.local/share/icons`.

#### crates.io

```bash
cargo install mprisence
cargo install mprisence-desktop   # the desktop app, optional
```

#### From source

```bash
git clone https://github.com/lazykern/mprisence.git
cd mprisence
cargo install --path .
cargo install --path desktop   # the desktop app, optional
```

> [!TIP]
> The [desktop app](#6-desktop-app-optional) does the same from a window. Open it from your application menu and turn on "Show on Discord".

### Uninstall

For an AppImage, open **Settings**, go to **Help**, and press **Uninstall** beside **Uninstall mprisence**. Confirm the dialog. The app stops mprisence, removes its login, app menu and browser entries, and moves the AppImage to the trash. Your settings stay on disk.

For every other install, turn off the tray icon in the app, then run:

```bash
mprisence autostart disable
mprisence stop
mprisence web uninstall
```

`mprisence web uninstall` removes the browser connection for every copy, so if another copy stays, run `mprisence web install` from that copy afterwards.

Remove the package with your package manager:

```bash
# Debian / Ubuntu
sudo apt remove mprisence

# Arch Linux / AUR
yay -R mprisence mprisence-desktop
# or: yay -R mprisence-bin mprisence-desktop-bin
# without the desktop app: yay -R mprisence (or mprisence-bin)

# crates.io
cargo uninstall mprisence
cargo uninstall mprisence-desktop
```

For the prebuilt archive, delete the files you copied from it.

If you want your settings gone too, delete these folders after uninstalling:

- `~/.config/mprisence`
- `~/.cache/mprisence/cover_art`
- `~/.cache/mprisence-desktop/icons`
- `~/.local/share/mprisence`
- `~/.local/state/mprisence`
- `~/.local/state/mprisence-desktop`

These are the default paths. `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `XDG_DATA_HOME` and `XDG_STATE_HOME` change their parent folders.

### 2. Start it

```bash
mprisence
```

Run it in the foreground first to see whether it finds your player. Ctrl+C stops it.

### 3. Verify

Start media playback, then in another terminal:

```bash
mprisence players list
mprisence players list --detailed
```

Once your player is listed, Discord shows your activity within seconds.

Example:
```
$ mprisence players list --detailed
Name       Identity               Bus Name                                    Source
────       ────────               ────────                                    ──────
VLC        vlc_media_player       org.mpris.MediaPlayer2.vlc                  D-Bus
Strawberry strawberry           org.mpris.MediaPlayer2.strawberry          D-Bus
```

### 4. Start automatically (optional)

```bash
mprisence autostart enable
```

This reuses a packaged systemd user service when available. For source and
`cargo install` builds, it creates a user service that points to
`mprisenced`. When no systemd user manager is available in a graphical session, it
uses the freedesktop XDG Autostart specification instead. Standalone window
managers may require a compatible XDG autostart runner.

Check or disable autostart at any time:

```bash
mprisence autostart
mprisence autostart disable
```

To explicitly choose the desktop-login fallback:

```bash
mprisence autostart enable --method desktop
```

Use `--login-only` with `autostart enable` or `autostart disable` to change
login start without starting or stopping mprisence right now.

### 5. Control mprisence and players

Start or stop the background process without changing autostart:

```bash
mprisence start
mprisence stop
mprisence status --json
```

When a systemd user unit is installed, `start` and `stop` use
`systemctl --user`. Otherwise they manage the process using its session bus
name. They also find a 1.11.1 or older mprisence, which has no such name. With autostart enabled, `mprisence stop` warns that mprisence starts again at the next login.

Inspect, show, hide, or add players and websites:

```bash
mprisence players list --json
mprisence players enable vlc
mprisence players disable vlc
mprisence players add "My Player" --player my_player
mprisence players add "Example" --website https://example.com
```

JSON commands print `"format": 1` to stdout only, and errors print one plain
sentence to stderr with a non-zero exit code.

The [desktop app](#6-desktop-app-optional) does all of this too.

### 6. Desktop app (optional)

`mprisence-desktop` is a window that does what the terminal commands and `config.toml` do.

- **Status** shows the card Discord gets right now and the open players, each with a switch.
- **Players** lists every known player and website. You can add your own from what is playing or by hand.
- **Card** lets you click a line, the cover or the player icon on the preview and change its text. Conditions and the template code are there when you need them.
- **Settings** has every setting. Your comments and the order of `config.toml` stay, and each change can be undone.

<p align="center">
  <img src="assets/app-players.png" alt="Players and websites, each with a switch" width="400" />
  <img src="assets/app-card-editor.png" alt="Editing the first line of the card" width="400" />
</p>

Open it from your application menu or run `mprisence-desktop`. The `.deb` and the Arch packages add the menu entry, `cargo install` does not. The app needs mprisence 1.12.0 or newer, which the packages pull in, so with `cargo install` install both programs.

It runs on Wayland and X11 and needs OpenGL, xkbcommon and fontconfig.

#### Tray icon

Turn on "Show a tray icon" in Settings. The menu has the on/off switch, a checkmark for each open player, "Open mprisence" and "Remove tray icon", and a left click opens the window.

#### GNOME

The window works on GNOME as it is. The tray icon needs the AppIndicator extension because GNOME has no tray.

- Ubuntu ships it and turns it on.
- Fedora: `sudo dnf install gnome-shell-extension-appindicator`
- Debian: `sudo apt install gnome-shell-extension-appindicator`
- Arch: `sudo pacman -S gnome-shell-extension-appindicator`
- Anywhere else, get it from [extensions.gnome.org](https://extensions.gnome.org/extension/615/appindicator-support/).

Enable it with `gnome-extensions enable appindicatorsupport@rgcjonas.gmail.com` and log out and in once.

## Configuration

> [!TIP]
> The first run needs no config file. Create one to override defaults.

Config path: `~/.config/mprisence/config.toml`

Start from example config:

```bash
mkdir -p ~/.config/mprisence
curl -o ~/.config/mprisence/config.toml \
  https://raw.githubusercontent.com/lazykern/mprisence/main/config/config.example.toml
```

Reference files:
- [`config/config.example.toml`](./config/config.example.toml) - documented example
- [`config/config.default.toml`](./config/config.default.toml) - bundled player and web-player presets
- [`src/metadata.rs`](./src/metadata.rs) - template variable reference

### Common knobs

- `template.details`, `template.state`, `template.large_text`, `template.small_text`
- `[player.*]` - overrides for specific local players
- `[activity_type]` and `[time]` - Discord display behavior
- `[cover.provider]` - cover-art sources

Player preset keys are stable names. `match_patterns` selects the MPRIS
sources they apply to. Unscoped patterns match either normalized identity or
canonical bus name; `identity:` and `bus:` restrict the target. A `[player.*]`
or `[web_player.*]` entry that sets `match_pattern` or `match_patterns` replaces
the bundled patterns of that entry:

```toml
[player.vlc]
match_patterns = ["vlc_media_player", "bus:vlc"]
show_icon = true
```

Bundled presets keep separate Discord application IDs and define an explicit
`name` for the displayed activity and `{{{player}}}` template value.

Use the name registered for a custom Discord application instead of bundled
player names:

```toml
[player.default]
app_id = "YOUR_DISCORD_APP_ID"
use_app_name = true
```

`use_app_name` defaults to `false`.

Restrict discovery with the same selectors, or by resolved preset/site key:

```toml
allowed_players = ["player:vlc", "web_player:youtube_music", "bus:*mpdris2*"]
```

Example: show track title in Discord status instead of player name:

```toml
[player.default]
status_display_type = "details"
```

### Video file names

[anitomy](https://github.com/erengy/anitomy) reads anime and other video file
names. These two lines show the title and episode of a video file, and songs
keep their normal title and artist.

```toml
[template]
details = "{{#if anitomy}}{{{anitomy.title}}}{{else}}{{{title}}}{{/if}}"
state = "{{#if anitomy.episode}}Episode {{{anitomy.episode}}}{{else}}{{{artist_display}}}{{/if}}"
```

The other values are `anitomy.season`, `anitomy.episode_title`, `anitomy.year`,
`anitomy.release_group` and `anitomy.video_resolution`.

Some names are read wrongly. A number in a film name, such as "Apollo 13", can
be read as an episode.

### Status display types

`status_display_type` controls which text Discord shows in your status:

| Mode | Preview |
|------|---------|
| `name` - player/app name | ![status_name](assets/status_name.png) |
| `state` - `template.state` render (default: artists) | ![status_state](assets/status_state.png) |
| `details` - `template.details` render (default: title) | ![status_details](assets/status_details.png) |

### Inspect resolved config

```bash
mprisence config
```

Web-player config options (`[web_player.*]`) are documented in the [Web players](#web-players) section.

## Web players

To run with local players only, turn website detection off:

```toml
web_player_enabled = false
```

With this off, `xesam:url` and title suffixes are not inspected. Browsers
resolve through `[player.*]` like any other player and `[web_player.*]` rules
are inert. Because `[player.default]` has `allow_streaming = false`, a native
browser needs an explicit player entry to remain visible:

```toml
[player.firefox]
match_patterns = ["firefox"]
ignore = false
allow_streaming = true
```

To hide one site instead of all websites, set `ignore = true` on that site's
entry. A website without a matching `[web_player.*]` entry is always hidden.
Matched web players always allow streaming. For most sites you add yourself,
turn on "Other websites" in the browser extension settings so the page address
is sent to mprisence.

mprisence supports two paths for browser media. Try Browser MPRIS first; switch to the bridge if metadata or controls are lacking.

| | Browser MPRIS | Bridge + extension |
|---|---|---|
| Setup | None | Native host + extension |
| Metadata | Title, maybe artist, URL | Title, artist, album, cover, canonical URL |
| Controls | Play/pause | Full (prev, next, seek) |
| Works with | Any browser with MPRIS support | Bundled sites + presets |

### Bridge + extension

Use this path for richer title, cover art, canonical URL, duration, and controls.

Bundled site support includes:
- YouTube Music, YouTube, SoundCloud, Bandcamp, TIDAL, Apple Music
- Plus presets for Deezer, Qobuz, Amazon Music, Yandex Music, and more

#### Install extension

- **Firefox:** [mprisence bridge on AMO](https://addons.mozilla.org/en-US/firefox/addon/mprisence-bridge/)
- **Chrome / Chromium:** [mprisence bridge on Chrome Web Store](https://chromewebstore.google.com/detail/pnkkjbdopihogobhhjbgapbpfccinjjo)

#### Install native host

For a regular installation:

```bash
mprisence web install
mprisence web doctor
```

For an AppImage, run `./mprisence-*.AppImage web install`. The desktop app also has a **Set up** button under **Settings**, **Browser extension**.

Open a supported site (e.g. music.youtube.com) and play a track. Check with `playerctl -l | grep mprisence_web`.

<details>
<summary>Development: build and load unpacked</summary>

```bash
cd extension
npm install
npm run build:firefox   # or: npm run build:chromium
```

- **Firefox:** `about:debugging#/runtime/this-firefox` → **Load Temporary Add-on** → `extension/dist/firefox/manifest.json`
- **Chromium:** `chrome://extensions` → Developer mode → **Load unpacked** → `extension/dist/chromium/`

Reloading the extension kills content scripts on existing tabs. Refresh media tabs after reload.

</details>

#### Debugging

```bash
playerctl -l | grep mprisence_web
tail -f ~/.local/state/mprisence/bridge.log
```

For full detail: [`extension/README.md`](./extension/README.md)

### Browser MPRIS

Some browsers expose media tabs as MPRIS players with page URL metadata. When quality is adequate, mprisence matches these against `[web_player.*]` presets.

Check what your browser exposes:

```bash
playerctl -l
mprisence players list --detailed
```

Enable specific sites via config.

Bundled site (patterns inherited from bundled entry - un-ignore to activate):

```toml
[web_player.youtube]
ignore = false
```

Custom site (not in bundle - provide match_pattern and app_id):

```toml
[web_player.my_site]
match_pattern = "mysite.com"
name = "My Site"
app_id = "YOUR_DISCORD_APP_ID"
icon = "https://mysite.com/icon.png"
ignore = false
```

## Development

### Build workspace

```bash
cargo build --release -p mprisence
./target/release/mprisence web install
cd extension && npm install && npm run build:firefox
```

### Release packages

`./packaging/package.sh` builds the `.deb` and the `.tar.gz` archives into `dist/` inside an Ubuntu 22.04 container, so it needs Docker.

### Repository layout

| Path | Purpose |
| --- | --- |
| [`src/`](./src) | core daemon: MPRIS discovery, metadata, cover art, config, Discord presence |
| [`src/web_bridge/`](./src/web_bridge) | native host mode for browser sources |
| [`desktop/`](./desktop) | desktop app and tray icon |
| [`extension/`](./extension) | browser extension for supported web players |
| [`config/`](./config) | bundled defaults and example config |
| [`tests/`](./tests) | integration and metadata tests |
| [`packaging/`](./packaging) | packaging scripts and distro assets |

### Useful commands

```bash
# verbose logging
RUST_LOG=debug mprisence
RUST_LOG=trace mprisence

# validate version string logic
mprisence version validate 1.7.0-beta.3
```

## Troubleshooting

### Discord activity not showing

Check:

1. Discord desktop client running
2. Activity-sharing setting enabled
3. `mprisence` process or service running
4. Player visible in `mprisence players list`
5. Logs show no errors

The [desktop app](#6-desktop-app-optional) shows the same checks on its Status page, for example "cannot connect to Discord".

```bash
mprisence autostart status
mprisence players list --detailed
journalctl --user -u mprisence -f
tail -f ~/.local/state/mprisence/service.log
```

Without the desktop app, warnings and errors are saved in `~/.local/state/mprisence/service.log` (or `$XDG_STATE_HOME/mprisence/service.log`). With the desktop app, open **Settings**, **Help**, **Logs** and press **Show logs**, then **Open folder** to open the log folder.

### Player detected, but presence still hidden

Player may be ignored by config or blocked as streaming source.

```bash
mprisence config
mprisence players list --detailed
```

Add matching `[player.*]` override or adjust `[web_player.*]` entry.

### Browser tab missing or wrong

- Browser MPRIS path: browser may not expose enough metadata
- Bridge path: extension may not be loaded, native host may not be installed, or tab may need refresh after extension reload

Useful checks:

```bash
playerctl -l
playerctl -l | grep mprisence_web
mprisence web doctor
tail -f ~/.local/state/mprisence/bridge.log
```

### Tray icon missing

Turn on "Show a tray icon" in the app's Settings. GNOME needs the AppIndicator extension, see [GNOME](#gnome). Other desktops need a tray that supports StatusNotifier, which KDE and most panels do.

### Cover art missing

```bash
RUST_LOG=debug mprisence
rm -rf ~/.cache/mprisence/cover_art
```

Then verify provider config and metadata quality.

### Snap Discord

Snap Discord needs no setup.

### Flatpak Discord clients

If you use Vesktop Flatpak, native IPC may need extra setup. See Vesktop guide for native applications:
<https://github.com/flathub/dev.vencord.Vesktop?tab=readme-ov-file#native-applications>

If problem persists, open an issue with the output of **Show logs** from **Settings**, **Help**, or include:

- player name and `mprisence players list --detailed` output
- relevant config snippet
- logs from `~/.local/state/mprisence/service.log` or `journalctl --user -u mprisence -f`
- `~/.local/state/mprisence/bridge.log` if browser path involved
