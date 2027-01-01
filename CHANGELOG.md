# Changelog

## [Unreleased]

### Added

- Add **Open folder** to the Logs window in Settings.

## [1.12.2] - 2027-01-01

### Added

- Add bounded local log files for service and browser bridge warnings and errors.
- Add browser bridge setup and status controls to Settings.
- Add **Show logs** in Settings to read and copy the logs for a bug report, with private values removed.
- Allow the AppImage to run the `mprisence` command with arguments.
- Add an AppImage app-menu button in Settings.
- Add an AppImage uninstall button in Settings.

### Fixed

- Stop the browser bridge from writing song titles and page URLs to `/tmp/bridge-stderr.log`, delete the old file on start, and default bridge stderr logging to warnings and errors.
- Fix the **Set up** button under **Settings**, **Browser extension**, which previously only opened the README instead of setting up the bridge.
- Fix an AppImage renamed to `mprisence` being shown as an older version that is still running.

## [1.12.1] - 2026-12-31

### Added

- Add an `x86_64` AppImage (`mprisence-v<version>-x86_64.AppImage`) that contains the desktop app, the background service and the command line tool.

### Fixed

- Replace the README in the `.deb` `Description` with a short summary stating that it contains the desktop app, the background service and the command line tool.
- Version the `provides` entry in `mprisence-bin` and `mprisence-desktop-bin` on the AUR so `mprisence-bin` satisfies `mprisence>=1.12.0`.
- Report when `mprisence start` launches a packaged version older than 1.12.0 instead of timing out with a generic message.
- Correct the Discord progress bar after the computer wakes from sleep or a player stops to buffer.

## [1.12.0] - 2026-12-30

### Changed

- The background service is now its own program, `mprisenced`. `mprisence` with
  no arguments still starts it, and an existing user service keeps working.
- Starting mprisence stops an older one that is still running, and a second one
  exits, so Discord never gets two cards.
- The packaged service restarts after a failure only.
- The service reads each player once per check and waits for Discord's replies
  instead of polling for them, so it wakes up less often than 1.11.1.
- Your own `match_pattern` or `match_patterns` now replaces the built-in ones
  instead of adding to them. If you added an address to YouTube Music, Apple
  Music, Bandcamp or Deezer, add the old address to your list to keep it.
- `match_patterns = []` now matches no address on a website and no name on a
  player.
- Changing or resetting `match_patterns` in the app or over D-Bus also covers a
  `match_pattern` in the same entry.

### Added

- Add `mprisence-desktop`, an optional app to turn players and websites on or
  off, add new ones, edit the Discord card and change every setting, with an
  optional tray icon
  ([#87](https://github.com/lazykern/mprisence/issues/87),
  [#88](https://github.com/lazykern/mprisence/issues/88)).
- Add a D-Bus interface, `io.github.lazykern.mprisence1`, that the app uses.
- The card preview in the app shows your Discord name and avatar. Player icons load several at a time.
- Add `mprisence start`, `mprisence stop`, and `mprisence status [--json]` to
  manage the running process via the systemd user service when installed or a
  session bus name otherwise, without changing autostart.
- Clear Discord activity cleanly on `SIGTERM` and `SIGINT` before exiting.
- Add `mprisence players list --json`, `mprisence players enable <id>`,
  `mprisence players disable <id>`, and
  `mprisence players add <name> --player|--website` for managing sources and
  writing `config.toml` atomically while preserving comments, order, unknown
  keys, and file permissions.
- Add `--login-only` to `mprisence autostart enable` and `disable` to change
  login start without starting or stopping the running process.

### Fixed

- A player that stops answering no longer delays the others.
- Send an activity again when Discord ignores it or closes the connection.
- Send each song change to Discord once instead of twice.
- Show a changed card text on Discord at once instead of with the next song.
- Errors about `config.toml` no longer quote the file, which could put an ImgBB
  key or Catbox hash in the log.
- Show the file name for a local file without a title.
- A lower `cover.cache.ttl_hours` also applies to covers already saved.
- Do not send the ImgBB key along with a redirect, and keep the key and the
  Catbox hash out of the log when a host repeats them.
- Leave "Verified" out of the artist name on SoundCloud.
- Resetting a setting or removing an entry keeps your comments in `config.toml`.
- Undo in the app after removing or allowing a player or website, or changing or
  resetting a setting gives back your own lines and comments.
- Writing `config.toml` keeps its `\r\n` line endings and byte order mark.

## [1.11.1] - 2026-12-29

### Fixed

- Connect to the running Discord when another Discord package left an old
  socket file behind, without restarting the computer
  ([#125](https://github.com/lazykern/mprisence/pull/125)).

## [1.11.0] - 2026-12-29

### Added

- Add `anitomy` values to templates, such as `anitomy.title` and
  `anitomy.episode`, read from the file names of anime and other videos
  ([#55](https://github.com/lazykern/mprisence/issues/55)). Default templates
  are unchanged.

### Fixed

- Find Discord installed from Snap
  ([#65](https://github.com/lazykern/mprisence/issues/65)).
- Show the activity again after Discord restarts without waiting for the next
  track change.

## [1.10.3] - 2026-12-29

### Fixed

- The `.deb` and `.tar.gz` run on Debian 12, Ubuntu 22.04 and Linux Mint 21.
  They are now built on Ubuntu 22.04 and need glibc 2.34 instead of 2.39
  ([#122](https://github.com/lazykern/mprisence/pull/122)).

## [1.10.2] - 2026-12-28

### Changed

- Catbox and ImgBB uploads use rustls and trust the Mozilla root certificates
  built into the binary instead of the system certificate store.

### Fixed

- Release binaries no longer need the system OpenSSL, so mprisence starts on
  Debian Trixie and other systems without OpenSSL 4
  ([#120](https://github.com/lazykern/mprisence/issues/120)).
- The `.deb` declares the libraries it needs, including glibc 2.39 or newer.

## [1.10.1] - 2026-12-26

### Changed

- Default `cover.provider.catbox.use_litter` to `false`, so Catbox uploads go
  to regular Catbox instead of temporary Litterbox unless enabled.

### Fixed

- Restart artwork lookups when a local `file://` cover URL arrives after a
  track's initial update had no art URL.

## [1.10.0] - 2026-12-15

### Added

- Add `cover.while_artwork_loads` to choose what Discord shows while a new
  song's cover is still loading
  ([#118](https://github.com/lazykern/mprisence/pull/118)) by @Bot-37.
  `icon` (default) shows the song right away with the player icon, `previous`
  keeps the previous song until the cover is ready, and `hidden` clears the
  activity until then. `cover.artwork_timeout_ms` (default 3000, minimum 500)
  sets how long `previous` and `hidden` wait before falling back to the icon.

### Fixed

- Show the presence again after Discord restarts.
- Update the title in polling mode for players that keep the same track ID
  across songs, and ignore the blank title some players send during a skip.

## [1.9.2] - 2026-11-04

### Fixed

- Show the release year instead of the file's download date for Strawberry
  ([#115](https://github.com/lazykern/mprisence/issues/115)). `{{{year}}}` now
  reads the bare `year` key and prefers file tags over `xesam:contentCreated`.
  A local file without a year tag shows no year.

## [1.9.1] - 2026-10-06

### Fixed

- Stop re-uploading the same cover every day
  ([#109](https://github.com/lazykern/mprisence/issues/109)). A cached URL is
  now rechecked after `cover.cache.ttl_hours` and reused while it still works.
- Keep the uploaded URL when the track changes mid-upload; concurrent lookups
  share one upload.
- Keep cached URLs through network errors; only a deleted or empty file
  triggers a new upload.
- Retry a failed cover after 10 minutes instead of on every presence update.
- Catbox: detect empty files correctly and retry a broken upload once.
- Add timeouts for uploads and URL checks.
- Keep the ImgBB API key out of logs.

### Changed

- The cover cache stores URLs instead of image copies;
  `cover.cache.max_entries` now defaults to 8192. Don't clear it, or every
  cover is uploaded again.

## [1.9.0] - 2026-09-30

### Added

- Add `cover.normalize_uploads` to control whether cover art is re-encoded to
  a 512x512 JPEG before upload. It stays enabled by default; set it to `false`
  to upload artwork at full resolution. Each mode keeps its own cached URL.

### Fixed

- Read MPRIS track and disc numbers sent as integers, and text fields such as
  composer or lyricist sent as lists, instead of leaving template fields empty.
- Show `{{{year}}}` for players that send the release date only as
  `xesam:contentCreated` or send `xesam:year` as a number
  ([#111](https://github.com/lazykern/mprisence/issues/111)) by @Gonaah.
- Read BPM from `xesam:audioBPM` when players provide it.
- Fall back to the MusicBrainz track ID tag when a file has no recording ID.

## [1.8.8] - 2026-09-26

### Changed

- Update Rust dependencies to their latest releases, including `lofty` 0.25,
  `dirs` 7 and `base64` 0.23, and replace the yanked `chacha20` 0.10.1 with
  0.10.2.
- Building from source now requires Rust 1.89 or newer.

## [1.8.7] - 2026-09-25

### Fixed

- Follow track loops and track changes in browser players instead of freezing
  the position or keeping the previous track's length
  ([#108](https://github.com/lazykern/mprisence/issues/108)).
- Keep browser players on Discord when they reach the end of a track, so a
  looping or advancing track is no longer cleared as ended.
- Stop treating a cover art refresh as a new track, so Discord no longer
  restarts the activity when only the artwork changes.

## [1.8.6] - 2026-09-17

### Fixed

- Upload normalized JPEG covers to Catbox and Litterbox with a `.jpg` filename
  and refresh cached `.img` uploads that Discord cannot render
  ([#107](https://github.com/lazykern/mprisence/issues/107)).

## [1.8.5] - 2026-09-15

### Added

- Manage login autostart from `mprisence autostart` with systemd user services
  and XDG desktop autostart.

### Fixed

- Start mprisence immediately when enabling XDG desktop autostart and report
  when automatic fallback cannot detect a graphical session.
- Normalize local cover artwork before provider uploads so recoverable malformed
  images are repaired and oversized images are bounded consistently.
- Use YouTube Music's actual media playback state and reject transient duration
  placeholders during track changes.

### Changed

- Automate source and binary AUR package updates for releases.

## [1.8.4] - 2026-08-23

### Fixed

- Keep explicitly matched native players on their `[player.*]` configuration
  when track metadata contains an HTTP URL. Known browsers, unknown unmatched
  browsers, and the mprisence web bridge continue to use web-player routing.
- Use consistent browser detection for source routing, health handling,
  duplicate suppression, and `mprisence web doctor`.

### Changed

- Show whether each source uses native, web-player, or unmatched-web routing in
  `mprisence players list -d`.

## [1.8.3] - 2026-08-18

### Fixed

- Keep discovering responsive MPRIS players when another player fails to reply,
  and identify the failing bus name and operation in the warning
  ([#101](https://github.com/lazykern/mprisence/issues/101)) by
  @choimadeleine.

  Example warning:

  ```text
  Warning: failed to initialize MPRIS player 'org.mpris.MediaPlayer2.player' while reading org.mpris.MediaPlayer2.Identity: D-Bus error: Did not receive a reply.
  ```

## [1.8.2] - 2026-08-11

### Fixed

- Add `use_app_name` to let Discord use the name registered for `app_id`, even
  when a bundled player preset defines its own name
  ([#98](https://github.com/lazykern/mprisence/issues/98)) by @narukoshin in
  [#100](https://github.com/lazykern/mprisence/pull/100).

## [1.8.1] - 2026-08-08

### Fixed

- Use the configured player `name` as the Discord activity name, while omitting
  empty names ([#96](https://github.com/lazykern/mprisence/issues/96)) by
  @narukoshin in [#97](https://github.com/lazykern/mprisence/pull/97).
- Fix the Lollypop preset icon using the current Flathub image.

### Changed

- Add explicit activity names to bundled native-player presets and preserve
  name-based status display when an activity name is configured.

## [1.8.0] - 2026-08-06

### Added

- Add Support for tomu by @6z7y in https://github.com/lazykern/mprisence/pull/86
- Change app_id in finamp player settings by @anoraktrend in https://github.com/lazykern/mprisence/pull/91
- Configurable cover-cache size, entry-count, and TTL limits under
  `[cover.cache]`.

```toml
[cover.cache]
max_size_mb = 32
max_entries = 1024
ttl_hours = 24
```

- `player:`, `web_player:`, `identity:`, and `bus:` selectors for
  `allowed_players`. Existing unscoped entries remain supported with a
  deprecation warning.

```toml
allowed_players = ["player:vlc", "web_player:youtube_music", "bus:*mpdris2*"]
```

- `mprisence config show`; `mprisence config` remains an alias.

### Changed
- Config changes
  - Removed `ignore` from `[web_player.default]`. To disable web player site detection, please set
  `web_player_enabled = false` to disable website detection.
  - Removed web-player `ignore_unmatched`. Unmatched websites are now always
  hidden.
  - Removed web-player `allow_streaming`. Matched websites now always allow
  streaming; set per-site `ignore = true` to hide a site.
```toml
# Disable website detection.
web_player_enabled = false

# Hide one site.
[web_player.youtube_music]
ignore = true
```
  - Native-player presets now use stable keys with explicit `match_pattern` or
  `match_patterns`. Optional `identity:` and `bus:` selectors restrict matching
  to the identity or bus name; implicit table-key patterns remain supported
  with a deprecation warning.

```toml
[player.vlc]
match_patterns = ["vlc_media_player", "bus:vlc"]
show_icon = true
```

- Cached uploads are reused when the same artwork arrives from different
  sources.
- Embedded artwork is loaded from local files only when needed.
- Cache cleanup removes orphaned artwork files.


## [1.7.0] - 2026-06-17

**Web player support, now bundled in `mprisence`.**

mprisence can now show your browser tabs in Discord alongside your
native MPRIS players. Install the browser extension from the Chrome
Web Store or Firefox AMO, run `mprisence web install` once, and
you're done.

**Supported sites:** YouTube Music, Apple Music, Bandcamp, Tidal,
SoundCloud, Qobuz, Amazon Music, Deezer, Yandex Music. YouTube ships
ignored by default; enable it with `[web_player.youtube] ignore = false`.

**Per-site overrides**

Add `[web_player.<site>]` to set a custom icon or `app_id`:

```toml
[web_player.youtube_music]
app_id = "1121632048155742288"
icon = "https://example.com/icon.png"
```

**Heads up**

- `discovery_interval` was renamed to `fallback_poll_interval`. Old key
  still works.
- Unknown players are hidden by default. Add `[player.<name>] ignore = false`
  to bring one back.

## [1.6.0](https://github.com/lazykern/mprisence/compare/v1.5.2...v1.6.0)

* Player
  * Replace polling with D-Bus event monitoring
* Config
  * Add `event_driven` (default: `true`; set `false` to use polling)
  * Remove deprecated `clear_on_pause`
  * Default cover providers now prefer Catbox with Litterbox
* Rich Presence
  * Fall back from `name` to `state` for the bundled app ID

## [1.5.2](https://github.com/lazykern/mprisence/compare/v1.5.1...v1.5.2)

* Dependencies
  * Upgrade `lofty` `0.23.3` -> `0.24.0`

## [1.5.1](https://github.com/lazykern/mprisence/compare/v1.5.0...v1.5.1)

* Template
  * Add `icontains` for case-insensitive substring matching in Handlebars templates alongside the existing `contains` and regex helpers

## [1.5.0](https://github.com/lazykern/mprisence/compare/v1.4.5...v1.5.0)

* Template
  * Add `contains`, plus `regex_is_match` and `regex_captures` from [`handlebars_misc_helpers`](https://github.com/davidB/handlebars_misc_helpers), for substring and regex-based matching in presence templates
* Dependencies
  * Update core Rust dependencies: `clap` `4.5` -> `4.6.0`, `env_logger` `0.11.8` -> `0.11.10`, `smol_str` `0.3.4` -> `0.3.6`, `tokio` `1.48.0` -> `1.50.0`, `futures` `0.3` -> `0.3.32`, and `interprocess` `2.2.3` -> `2.4.0`
  * Upgrade `toml` `0.9.12` -> `1.1.0`, `reqwest` `0.12.24` -> `0.13.2`, and `lofty` `0.22.3` -> `0.23.3`

## [1.4.6](https://github.com/lazykern/mprisence/compare/v1.4.5...v1.4.6)

* Config
  * Removed deprecated `clear_on_pause` setting (Discord activity is now always cleared on pause)

## [1.4.5](https://github.com/lazykern/mprisence/compare/v1.4.4...v1.4.5)

* Config
  * Add Gelly support (`bus name: io.m51.Gelly`)
  * Enable `allow_streaming = true` for hosted music server players (Feishin, Supersonic, Gelly)

## [1.4.4](https://github.com/lazykern/mprisence/compare/v1.4.3...v1.4.4)

* Cover Art
  * Treat authenticated/self-hosted API image URLs (Subsonic/OpenSubsonic/Navidrome/Jellyfin patterns) as non-direct and re-host them through configured providers instead of caching them as `direct`
  * Invalidate cached `direct` entries that are no longer eligible under the stricter URL policy and fall back to provider-based hosting

## [1.4.3](https://github.com/lazykern/mprisence/compare/v1.4.2...v1.4.3)

* Fix
  * Handle `playerctld`'s `NoActivePlayer` D-Bus error without leaving stale Discord presence behind ([#76](https://github.com/lazykern/mprisence/issues/76))
  * Deduplicate proxy and real MPRIS bus names by player identity so the same player is only tracked once ([#77](https://github.com/lazykern/mprisence/issues/77))

## [1.4.2](https://github.com/lazykern/mprisence/compare/v1.4.1...v1.4.2)

* Config
  * Add Ampcast and MPC-QT player entries to the default config
* README
  * Add `mprisence-bin` AUR install option

## [1.4.1](https://github.com/lazykern/mprisence/compare/v1.4.0...v1.4.1)

* Config
  * Add [Haruna player](https://haruna.kde.org/)
  * Set `ignore = false` explicitly for bundled supported players so `[player.default].ignore = true` does not unintentionally ignore them

## [1.4.0](https://github.com/lazykern/mprisence/compare/v1.3.3...v1.4.0)

* Config
  * Add `status_display_type` for controlling status text source (`name`, `state`, `details`) globally and per-player #70
  * Rename `template.detail` to `template.details`
  * Keep backward compatibility for deprecated `template.detail` and preserve legacy override precedence
  * Simplify default `template.large_text` and `template.small_text`
  * Add Quester player entry to default config #69 #71
* Rich Presence
  * Apply `status_display_type` to Discord activity payload

## [1.3.3](https://github.com/lazykern/mprisence/compare/v1.3.2...v1.3.3)

* Cover Art
  * Allow metadata-only providers (MusicBrainz) to run when `mpris:artUrl` and local tagged cover data are unavailable (addresses [#68](https://github.com/lazykern/mprisence/issues/68))
* Player
  * Add `cmus-remote` metadata enrichment to improve local file URL/tag resolution for metadata and cover lookup
* Rich Presence
  * Clear Discord activity before closing IPC connection to reduce stale presence lingering (helps with [#67](https://github.com/lazykern/mprisence/issues/67))
  * Trigger an immediate first-cycle presence update when a newly discovered player is initialized

## [1.3.2](https://github.com/lazykern/mprisence/compare/v1.3.1...v1.3.2)

* Config
  * Add MusicBee player entry to default config
* Assets
  * Update Euphonica player icon

## [1.3.1](https://github.com/lazykern/mprisence/compare/v1.3.0...v1.3.1)

* Fix
  * Preserve full reverse-DNS player bus names (e.g. `io.github.htkhiem.euphonica`) while stripping MPRIS prefixes

## [1.3.0](https://github.com/lazykern/mprisence/compare/v1.2.14...v1.3.0)

* Player Matching
  * Player identities and bus names now support regex patterns (prefix with `re:` or wrap in `/.../`) for both player config and allowed lists
  * Matching also checks the player bus name, allowing configs to apply even when the displayed identity differs
  * New `allowed_players` configuration lets you limit discovery to specific players using exact, wildcard, or regex patterns
  * Addresses [#62](https://github.com/lazykern/mprisence/issues/62) and [#63](https://github.com/lazykern/mprisence/issues/63)

## [1.2.14](https://github.com/lazykern/mprisence/compare/v1.2.13...v1.2.14)

* Config
  * Added Qmmp player to default config

## [1.2.13](https://github.com/lazykern/mprisence/compare/v1.2.12...v1.2.13)

* Cover Art
  * Support catbox and litterbox uploader
  * Switch to catbox as default image hosting service instead of imgbb
  * Improve musicbrainz track search strategy

## [1.2.12](https://github.com/lazykern/mprisence/compare/v1.2.11...v1.2.12)

* Fix
  * `allow_streaming = false` now enforces itself by clearing Discord activity for HTTP/HTTPS sources
* Config
  * Ignore `firefox` by default (another identity of `mozilla_firefox`)

## [1.2.11](https://github.com/lazykern/mprisence/compare/v1.2.10...v1.2.11)

* CLI
  * `mprisence players list` now shows whether each detected player is currently ignored

## [1.2.10](https://github.com/lazykern/mprisence/compare/v1.2.9...v1.2.10)

* Config
  * Added a wait loop so hot reload pauses until the config file is written again, preventing reload failures when editors swap files
  * Added Quod Libet and Euphonica player entries to the default configuration

## [1.2.9](https://github.com/lazykern/mprisence/compare/v1.2.8...v1.2.9)

* Config
  * Added wildcard player config support
  * Example:
    ```
    [player."*youtube_music*"]
    show_icon = true
    allow_streaming = true
    ```


All notable changes to mprisence will be documented in this file.

## [1.2.8](https://github.com/lazykern/mprisence/compare/v1.2.7...v1.2.8)

* Config
  * Added Gapless and Harmony Music to default config

## [1.2.7](https://github.com/lazykern/mprisence/compare/v1.2.6...v1.2.7)

* Template
  * No escape for handlebars

## [1.2.6](https://github.com/lazykern/mprisence/compare/v1.2.5...v1.2.6)

* Config
  * Added kew to default config

## [1.2.5](https://github.com/lazykern/mprisence/compare/v1.2.4...v1.2.5)

* Cover Art
  * Fixed album cover path that is derived from artUrl (`file://`) not getting decoded #51

## [1.2.4](https://github.com/lazykern/mprisence/compare/v1.2.3...v1.2.4)

* Config
  * Added Supersonic and Feishin to default config

## [1.2.3](https://github.com/lazykern/mprisence/compare/v1.2.2...v1.2.3)

* Dependencies
  * Upgraded `notify` from 8.0.0 to 8.1.0
  * Upgraded `toml` from 0.8.20 to 0.9
  * Upgraded `blake3` from 1.8.1 to 1.8.2

## [1.2.2](https://github.com/lazykern/mprisence/compare/v1.2.1...v1.2.2)

* Config
  * Added fooyin music player to default config

## [1.2.1](https://github.com/lazykern/mprisence/compare/v1.2.0...v1.2.1)

* Cover Art
  * Use album artists for MusicBrainz release group search


## [1.2.0](https://github.com/lazykern/mprisence/compare/v1.1.2...v1.2.0)

* Config
  * Added `cover.provider.musicbrainz.min_score` to set the minimum score for MusicBrainz cover art
  * Added `cover.local_search_depth` to set the depth of local cover art search
* Cover Art
  * Increased MusicBrainz query duration range from 3 seconds to 5 seconds
  * Added album name to MusicBrainz track search query
  * Escape Lucene special characters in MusicBrainz search queries

## [1.1.2](https://github.com/lazykern/mprisence/compare/v1.1.1...v1.1.2)

* Fix [#41](https://github.com/lazykern/mprisence/issues/41) 
* Check discord status with a IPC socket connection attempt instead of `SingletonLock`

## [1.1.1](https://github.com/lazykern/mprisence/compare/v1.1.0...v1.1.1)

* Fixed issue when hot reloading config only updates when the config file is changed for the first time

## [1.1.0](https://github.com/lazykern/mprisence/compare/v1.0.6...v1.1.0)

* Use MusicBrainz ID from tags to fetch cover art if available
* Increased base MusicBrainz query score from 90% to 95%

## [1.0.6](https://github.com/lazykern/mprisence/compare/v1.0.5...v1.0.6)

* Prevent program crash when updating presence fails
* Set D-Bus timeout before fetching players to 5 seconds

## [1.0.5](https://github.com/lazykern/mprisence/compare/v1.0.4...v1.0.5)

* Create `PlayerFinder` within the update loop instead of storing it in app state.

## [1.0.4](https://github.com/lazykern/mprisence/compare/v1.0.3...v1.0.4)

* Fix potential panic when fetching player status due to D-Bus errors
* Refine position jump detection logic to reduce false positives caused by D-Bus latency
* Set D-Bus timeout explicitly when iterating players to 5 seconds

## [1.0.3](https://github.com/lazykern/mprisence/compare/v1.0.2...v1.0.3)

* Show player icon as large image if cover art is not available

## [1.0.2](https://github.com/lazykern/mprisence/compare/v1.0.1...v1.0.2)

* Show normalized player identity in CLI

## [1.0.1](https://github.com/lazykern/mprisence/compare/v1.0.0...v1.0.1)

* Fixed issue with stale player configuration state after config reload

## [1.0.0](https://github.com/lazykern/mprisence/compare/v0.5.2...v1.0.0)

> Major release with comprehensive improvements to configuration, cover art handling, templating, and Discord integration

### Upgrade Steps
* **Configuration File Updates Required:**
  1. Update template variables usage:
     - Replace `artists` with `artist_display` for formatted output
     - Use new `track_display` instead of manual `track_number`/`track_total`
     - New audio info variables: `bitrate_display`, `sample_rate_display`

### Breaking Changes
* Template system updated to Handlebars 6.x - verify your custom templates
* Status icon handling changed in templates - now accessed via separate `status_icon` variable
* Configuration structure changes require updates to existing config files

### New Features
* **Configuration**
  - Live config reloading while running
  - New `[activity_type]` section with:
    - Configurable default activity type (listening/watching/playing/competing)
    - Content type detection from media URLs

* **Cover Art**
  - Disk caching with configurable TTL (24 hours default)
  - Enhanced ImgBB provider with expiration control

* **Template**
  - New template variables:
    - Audio details: `bitrate_display`, `sample_rate_display`
    - Extended metadata: `composer`, `lyricist`, `genre_display`
    - Formatted values: `track_display`, `duration_display`
    - Separated `status_icon` variable
  - Full template variable reference available in [`src/metadata.rs`](./src/metadata.rs)
  - Template rendering implementation details in [`src/template.rs`](./src/template.rs)

* **CLI**
  - New subcommands structure:
    - `mprisence players list [--detailed]`
    - `mprisence config`
    - `mprisence version`

### Other Changes
* Enhanced Discord connection reliability with auto-reconnection
* Improved support for all Discord activity types
* Better player name normalization

## [0.5.2](https://github.com/lazykern/mprisence/compare/v0.5.1...v0.5.2)

For changes before v1.0.0, please refer to the [releases page](https://github.com/lazykern/mprisence/releases).
