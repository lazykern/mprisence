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

Reads MPRIS metadata over D-Bus → renders Discord Rich Presence → syncs with current media.

Works with **VLC, MPV, Rhythmbox, Strawberry, CMUS, MPD, [and more](#supported-players)**. Has a [browser bridge](#web-players) for web players (YouTube Music, SoundCloud, etc.) when browser MPRIS is not enough.

<p align="center">
  <img src="assets/example.gif" alt="mprisence demo: Strawberry playing through Discord" width="548" />
  <br/>
  <em>Local player → Discord status, no config needed</em>
</p>

<p align="center">
  <img src="assets/app-status.png" alt="The mprisence window with the card preview and the players that are open" width="560" />
  <br/>
  <em>The desktop app: see the card, turn players on or off, edit the text</em>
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

- No config required for common local-player setups
- [Desktop app](#6-desktop-app-optional) and optional tray icon to turn players on or off, add new ones and edit the Discord card without touching `config.toml`
- Handlebars templates for title, artist, album, player name, status, duration, IDs, and more
- Per-player and per-site overrides for app ID, icon, activity type, streaming policy, and status text
- Cover art from metadata, local files, Catbox/Litterbox, MusicBrainz, or ImgBB
- Hot reload for most config changes
- Browser bridge for better metadata, cover art, URLs, and controls on web players

## Supported players

Bundled presets in [`config/config.default.toml`](./config/config.default.toml). No setup needed - start `mprisence` and these appear in Discord automatically.

**Local players (MPRIS):** Audacious, Amberol, Clementine, CMUS, Elisa, Euphonica, Feishin, Fooyin, Gapless, Gelly, Haruna, Harmony Music, Kew, Lollypop, Media Player Classic Qute Theater, MPV, MPD, Musikcube, MusicBee, QMMP, Quod Libet, Quester, Rhythmbox, AmpCast, SMPlayer, Spotify (legacy), Strawberry, Supersonic, VLC.

**Web players (browser bridge):** YouTube Music, YouTube, SoundCloud, Bandcamp, Tidal, Apple Music, Qobuz, Amazon Music, Deezer, Yandex Music. Add your own under `[web_player.*]` with `match_patterns`.

## Quick start

> [!NOTE]
> This covers **local media players** (VLC, MPV, Strawberry, etc.).
> For web players (YouTube Music, SoundCloud, etc.), see [Web players](#web-players).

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

Releases after 1.10.2 need Debian 12, Ubuntu 22.04, Linux Mint 21 or newer. Download the `.deb` from [GitHub Releases](https://github.com/lazykern/mprisence/releases). It installs the service, the command line tool and the [desktop app](#6-desktop-app-optional). Then:

```bash
sudo apt install ./mprisence_*.deb
```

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
> Prefer a window to the terminal? Install the [desktop app](#6-desktop-app-optional) too, open it from your application menu and turn on "Show on Discord".

### 2. Start it

```bash
mprisence
```

Run in foreground first to verify it picks up your player. Stop with Ctrl+C.

### 3. Verify

Start media playback, then in another terminal:

```bash
mprisence players list
mprisence players list --detailed
```

If you see your player listed, Discord shows your activity within seconds.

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
name, and also find a 1.11.1 or older mprisence, which has none. If autostart is enabled, `mprisence stop` warns that mprisence will
start again at the next login.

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

The same things are in the [desktop app](#6-desktop-app-optional).

### 6. Desktop app (optional)

`mprisence-desktop` is a window for everything you can otherwise do in the terminal or in `config.toml`.

- **Status:** the Discord card as it is sent now, and the players that are open, each with a switch.
- **Players:** every known player and website, with a button to add your own, from what is playing or by hand.
- **Card:** click any line, the cover or the player icon on the preview to change its text, with conditions and the template code when you want them.
- **Settings:** every setting. Your comments and the order of `config.toml` stay, and each change can be undone.

<p align="center">
  <img src="assets/app-players.png" alt="Players and websites, each with a switch" width="400" />
  <img src="assets/app-card-editor.png" alt="Editing the first line of the card" width="400" />
</p>

Open it from your application menu (the `.deb` and the Arch packages add an entry) or run `mprisence-desktop`. It needs mprisence 1.12.0 or newer, which the packages already pull in. With `cargo install`, install both programs and note that `cargo install` does not add an application menu entry.

It runs on Wayland and X11 and needs OpenGL, xkbcommon and fontconfig at run time.

#### Tray icon

Turn on "Show a tray icon" in Settings. The menu has the on/off switch, a checkmark for each open player, "Open mprisence" and "Remove tray icon". A left click opens the window.

#### GNOME

The window works on GNOME as it is. The tray icon needs the AppIndicator extension, because GNOME has no tray of its own.

- Ubuntu ships it and turns it on.
- Fedora: `sudo dnf install gnome-shell-extension-appindicator`
- Debian: `sudo apt install gnome-shell-extension-appindicator`
- Arch: `sudo pacman -S gnome-shell-extension-appindicator`
- Or get it from [extensions.gnome.org](https://extensions.gnome.org/extension/615/appindicator-support/).

Then enable it, for example with `gnome-extensions enable appindicatorsupport@rgcjonas.gmail.com`, and log out and in once. Without it you can still use the window.

## Configuration

> [!TIP]
> No config file needed for first run. Create one for overrides.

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

```bash
mprisence web install
mprisence web doctor
```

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
tail -f /tmp/bridge-stderr.log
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

The [desktop app](#6-desktop-app-optional) shows the same checks on its Status page, such as "cannot connect to Discord".

```bash
mprisence autostart status
mprisence players list --detailed
journalctl --user -u mprisence -f
```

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
./target/release/mprisence web doctor
tail -f /tmp/bridge-stderr.log
```

### Tray icon missing

Turn on "Show a tray icon" in the app's Settings. GNOME needs the AppIndicator extension, see [GNOME](#gnome). Other desktops need a tray that supports StatusNotifier (KDE and most panels do).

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

If problem persists, open an issue with:

- player name and `mprisence players list --detailed` output
- relevant config snippet
- logs from `journalctl --user -u mprisence -f`
- bridge logs if browser path involved
