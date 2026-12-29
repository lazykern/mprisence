"""Acceptance tests for service lifecycle and players CLI commands."""
import json
import os
import queue
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

DBusGMainLoop(set_as_default=True)
PROPERTIES = "org.freedesktop.DBus.Properties"
PLAYER = "org.mpris.MediaPlayer2.Player"
ROOT = "org.mpris.MediaPlayer2"
BUS_NAME = "io.github.lazykern.mprisence"
# A closed connection still has messages queued on the GLib loop, and dbus-python
# crashes if its Python object is gone when they are dispatched.
_CLOSED_PLAYERS = []


def _run_on_glib(fn):
    done = threading.Event()
    result = {}

    def wrapper():
        try:
            result["val"] = fn()
        except BaseException as exc:
            result["err"] = exc
        finally:
            done.set()
        return False

    GLib.idle_add(wrapper)
    done.wait()
    if "err" in result:
        raise result["err"]
    return result.get("val")


class FakePlayer(dbus.service.Object):
    def __init__(self, bus_suffix, identity, path="/org/mpris/MediaPlayer2"):
        self.identity = identity
        self.props = {
            "Identity": identity,
            "Volume": 1.0,
            "Position": dbus.Int64(5_000_000),
            "PlaybackStatus": "Playing",
            "Metadata": dbus.Dictionary({}, signature="sv"),
        }

        def setup():
            self.conn = dbus.bus.BusConnection(os.environ["DBUS_SESSION_BUS_ADDRESS"])
            self.name = dbus.service.BusName(f"org.mpris.MediaPlayer2.{bus_suffix}", self.conn)
            dbus.service.Object.__init__(self, self.conn, path)

        _run_on_glib(setup)

    def set_track(self, title, url="file:///music/song.flac", track_id="/t/1", status="Playing"):
        md = {
            "xesam:title": title,
            "mpris:trackid": dbus.ObjectPath(track_id),
            "mpris:length": dbus.Int64(200_000_000),
        }
        if url:
            md["xesam:url"] = dbus.String(url)

        def update():
            self.props["PlaybackStatus"] = status
            self.props["Metadata"] = dbus.Dictionary(md, signature="sv")
            self.PropertiesChanged(
                PLAYER, {"PlaybackStatus": status, "Metadata": self.props["Metadata"]}, []
            )

        _run_on_glib(update)

    def close(self):
        def teardown():
            self.remove_from_connection()
            del self.name
            self.conn.close()

        _run_on_glib(teardown)
        _CLOSED_PLAYERS.append(self)

    @dbus.service.method(PROPERTIES, in_signature="ss", out_signature="v")
    def Get(self, interface, name):
        return self.props[name]

    @dbus.service.method(PROPERTIES, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        if interface == ROOT:
            return {"Identity": self.identity}
        return dict(self.props)

    @dbus.service.signal(PROPERTIES, signature="sa{sv}as")
    def PropertiesChanged(self, interface, changed, invalidated):
        pass


def read_frame(stream):
    header = stream.read(8)
    if not header:
        return None, None
    opcode, length = struct.unpack("<II", header)
    return opcode, json.loads(stream.read(length))


def serve_discord(listener, events):
    while True:
        try:
            conn, _ = listener.accept()
        except OSError:
            return

        def handle(c):
            with c, c.makefile("rb") as s:
                try:
                    op, _ = read_frame(s)
                    if op != 0:
                        return
                    c.sendall(struct.pack("<II", 1, 2) + b"{}")
                    while True:
                        op, msg = read_frame(s)
                        if op is None or op == 2:
                            events.put({"_closed": True})
                            break
                        if op != 1:
                            continue
                        args = msg.get("args", {})
                        if isinstance(args, str):
                            args = json.loads(args)
                        events.put(args.get("activity"))
                except (OSError, ValueError):
                    events.put({"_closed": True})

        threading.Thread(target=handle, args=(conn,), daemon=True).start()


def wait_for(events, predicate, desc, timeout=8):
    deadline = time.time() + timeout
    seen = []
    while time.time() < deadline:
        try:
            item = events.get(timeout=max(0.05, deadline - time.time()))
            seen.append(item)
            if predicate(item):
                return item
        except queue.Empty:
            break
    raise AssertionError(f"timed out waiting for {desc}; saw {seen!r}")


def bus_owner_pid():
    bus = dbus.SessionBus()
    proxy = bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus")
    iface = dbus.Interface(proxy, "org.freedesktop.DBus")
    try:
        return int(iface.GetConnectionUnixProcessID(BUS_NAME))
    except dbus.DBusException:
        return None


def run_cli(bin_path, env, *args, check=True):
    return subprocess.run([bin_path, *args], env=env, capture_output=True, text=True, check=check)


def players_by_id(bin_path, env):
    res = run_cli(bin_path, env, "players", "list", "--json")
    assert res.stderr == "", res.stderr
    data = json.loads(res.stdout)
    assert data["format"] == 1
    return {p["id"]: p for p in data["players"]}


def make_no_systemctl(bin_dir):
    sc = bin_dir / "systemctl"
    sc.write_text("#!/bin/sh\nexit 1\n")
    os.chmod(sc, 0o755)


def make_fake_systemctl(bin_dir, state_file, log_file, real_bin, spawn=True, enabled=True):
    script = bin_dir / "systemctl"
    script.write_text(f"""#!/usr/bin/env python3
import os, signal, subprocess, sys
from pathlib import Path
args = sys.argv[1:]
if args and args[0] == "--user":
    args = args[1:]
Path({str(log_file)!r}).open("a").write(" ".join(args) + "\\n")
state = Path({str(state_file)!r})
cmd = args[0] if args else ""
if cmd in ("show-environment", "daemon-reload"):
    sys.exit(0)
if cmd == "show":
    prop = args[args.index("--property") + 1] if "--property" in args else ""
    if prop == "LoadState":
        print("loaded")
    elif prop == "FragmentPath":
        print("/fake/mprisence.service")
    sys.exit(0)
if cmd == "is-enabled":
    print({"enabled" if enabled else "disabled"!r})
    sys.exit(0 if {enabled!r} else 1)
if cmd == "is-active":
    active = state.exists() and state.read_text().strip().startswith("active")
    print("active" if active else "inactive")
    sys.exit(0 if active else 3)
if cmd == "start":
    if {spawn!r}:
        p = subprocess.Popen([{real_bin!r}], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        state.write_text(f"active:{{p.pid}}")
    else:
        state.write_text("active:0")
    sys.exit(0)
if cmd == "stop":
    if state.exists():
        txt = state.read_text().strip()
        if ":" in txt:
            pid = int(txt.split(":")[1])
            if pid > 0:
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
    state.write_text("inactive")
    sys.exit(0)
if cmd in ("enable", "disable"):
    sys.exit(0)
sys.exit(1)
""")
    os.chmod(script, 0o755)


def test_start_stop_and_status(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        rt = root / "rt"
        rt.mkdir(mode=0o700)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        (cfg_dir / "config.toml").write_text(
            "event_driven = true\nfallback_poll_interval = 1000\n[cover.provider]\nprovider = []\n"
        )
        fake_bin = root / "bin"
        fake_bin.mkdir()
        make_no_systemctl(fake_bin)
        env = dict(
            os.environ,
            PATH=f"{fake_bin}:{os.environ['PATH']}",
            XDG_CONFIG_HOME=str(root / "cfg"),
            XDG_RUNTIME_DIR=str(rt),
            XDG_CACHE_HOME=str(root / "cache"),
        )
        events = queue.Queue()
        sock = socket.socket(socket.AF_UNIX)
        sock.bind(str(rt / "discord-ipc-0"))
        sock.listen()
        threading.Thread(target=serve_discord, args=(sock, events), daemon=True).start()

        player = FakePlayer("vlc.instance1", "VLC Media Player")
        player.set_track("Song One")
        try:
            st = json.loads(run_cli(bin_path, env, "status", "--json").stdout)
            assert st["format"] == 1 and st["running"] is False and st["autostart"] is False
            assert st["config_path"].endswith("config.toml") and st["version"]

            assert "not running" in run_cli(bin_path, env, "stop").stdout.lower()
            assert run_cli(bin_path, env, "start").stdout.strip() == "mprisence is running"
            assert run_cli(bin_path, env, "start").stdout.strip() == "mprisence is already running"
            assert bus_owner_pid() is not None
            assert json.loads(run_cli(bin_path, env, "status", "--json").stdout)["running"] is True
            wait_for(events, lambda a: isinstance(a, dict) and a.get("details") == "Song One", "Song One")

            assert run_cli(bin_path, env, "stop").stdout.strip() == "mprisence stopped"
            assert bus_owner_pid() is None
            wait_for(events, lambda a: a is None or (isinstance(a, dict) and a.get("_closed")), "clear or close")
            assert run_cli(bin_path, env, "stop").stdout.strip() == "mprisence is not running"

            assert run_cli(bin_path, env, "start").stdout.strip() == "mprisence is running"
            wait_for(events, lambda a: isinstance(a, dict) and a.get("details") == "Song One", "Song One after restart")
        finally:
            run_cli(bin_path, env, "stop")
            sock.close()
            player.close()


def test_fake_systemd_and_login_only(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        (cfg_dir / "config.toml").write_text("[cover.provider]\nprovider = []\n")
        fake_bin = root / "bin"
        fake_bin.mkdir()
        state_file = root / "unit_state"
        log_file = root / "systemctl.log"
        state_file.write_text("inactive")
        make_fake_systemctl(fake_bin, state_file, log_file, bin_path, spawn=True, enabled=True)
        env = dict(os.environ, PATH=f"{fake_bin}:{os.environ['PATH']}", XDG_CONFIG_HOME=str(root / "cfg"))

        assert run_cli(bin_path, env, "start").stdout.strip() == "mprisence is running"
        assert "start mprisence.service" in log_file.read_text()
        assert bus_owner_pid() is not None
        out = run_cli(bin_path, env, "stop").stdout.strip()
        assert "autostart is on" in out.lower() and "autostart disable" in out.lower()
        assert bus_owner_pid() is None

        # Dead Type=simple unit that reports active without claiming the bus name must fail start
        make_fake_systemctl(fake_bin, state_file, log_file, bin_path, spawn=False, enabled=True)
        dead = run_cli(bin_path, env, "start", check=False)
        assert dead.returncode != 0 and bus_owner_pid() is None, (dead.returncode, dead.stdout, dead.stderr)
        state_file.write_text("inactive")

        log_file.write_text("")
        run_cli(bin_path, env, "autostart", "enable", "--method", "systemd", "--login-only")
        lines = log_file.read_text().splitlines()
        assert "enable mprisence.service" in lines and all("--now" not in line for line in lines), lines

        log_file.write_text("")
        run_cli(bin_path, env, "autostart", "disable", "--login-only")
        lines = log_file.read_text().splitlines()
        assert "disable mprisence.service" in lines and all("--now" not in line for line in lines), lines

        make_no_systemctl(fake_bin)
        env["XDG_CURRENT_DESKTOP"] = "KDE"
        run_cli(bin_path, env, "autostart", "enable", "--method", "desktop", "--login-only")
        assert (cfg_dir.parent / "autostart/mprisence.desktop").exists()
        assert bus_owner_pid() is None


def test_rapid_edits_and_commands(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        rt = root / "rt"
        rt.mkdir(mode=0o700)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        cfg_path = cfg_dir / "config.toml"
        cfg_path.write_text(
            "event_driven = true\nfallback_poll_interval = 1000\n[cover.provider]\nprovider = []\n"
            "[player.strawberry]\nignore = true\n"
        )
        fake_bin = root / "bin"
        fake_bin.mkdir()
        make_no_systemctl(fake_bin)
        env = dict(
            os.environ,
            PATH=f"{fake_bin}:{os.environ['PATH']}",
            XDG_CONFIG_HOME=str(root / "cfg"),
            XDG_RUNTIME_DIR=str(rt),
            XDG_CACHE_HOME=str(root / "cache"),
        )
        events = queue.Queue()
        sock = socket.socket(socket.AF_UNIX)
        sock.bind(str(rt / "discord-ipc-0"))
        sock.listen()
        threading.Thread(target=serve_discord, args=(sock, events), daemon=True).start()

        tricky_title = 'Quote "hi"\nLine 2 🎵'
        vlc = FakePlayer("vlc", "VLC Media Player")
        vlc.set_track(tricky_title, url="file:///music/vlc.flac")
        vlc_dup = FakePlayer("vlc.instance2", "VLC Media Player")
        vlc_dup.set_track(tricky_title, url="file:///music/vlc.flac")
        strawberry = FakePlayer("strawberry", "Strawberry")
        strawberry.set_track("Berry Song", url="file:///music/strawberry.flac")
        unknown = FakePlayer("mysteryplayer", "Mystery Player")
        unknown.set_track("Local Track", url="file:///tmp/a.mp3")
        web = FakePlayer("chromium.instance9", "Chromium")
        web.set_track("Cool Video", url="https://example.org/watch?v=1")
        manual = FakePlayer("handyapp", "Handy App")
        manual.set_track("Stream Track", url="https://stream.invalid/live.mp3")

        try:
            run_cli(bin_path, env, "start")
            wait_for(events, lambda a: isinstance(a, dict) and a.get("details") == tricky_title, "VLC tricky title")

            items = players_by_id(bin_path, env)
            assert items["player:vlc"]["title"] == tricky_title and items["player:vlc"]["shown"] is True
            assert items["player:strawberry"]["shown"] is False
            assert items["new-player:bus:mysteryplayer"]["shown"] is False
            assert items["new-web:example.org"]["shown"] is False

            # Quick back-to-back edits with no sleep: trailing reload must win
            run_cli(bin_path, env, "players", "enable", "strawberry")
            time.sleep(0.04)
            run_cli(bin_path, env, "players", "disable", "vlc")
            saw_strawberry = False
            saw_clear = False
            deadline = time.time() + 8
            while time.time() < deadline and not (saw_strawberry and saw_clear):
                try:
                    item = events.get(timeout=max(0.05, deadline - time.time()))
                except queue.Empty:
                    break
                if item is None:
                    saw_clear = True
                elif isinstance(item, dict) and item.get("name") == "Strawberry":
                    saw_strawberry = True
            assert saw_strawberry and saw_clear, (saw_strawberry, saw_clear)
            after = players_by_id(bin_path, env)
            assert after["player:strawberry"]["shown"] is True
            assert after["player:vlc"]["shown"] is False

            # Unknown player, website, bundled player, manual add (no sleep between actions)
            run_cli(bin_path, env, "players", "enable", "new-player:bus:mysteryplayer")
            wait_for(events, lambda a: isinstance(a, dict) and a.get("name") == "Mystery Player", "Mystery Player shown")
            assert players_by_id(bin_path, env)["player:mystery_player"]["shown"] is True

            run_cli(bin_path, env, "players", "disable", "player:mystery_player")
            assert players_by_id(bin_path, env)["player:mystery_player"]["shown"] is False

            run_cli(bin_path, env, "players", "enable", "new-web:example.org")
            wait_for(events, lambda a: isinstance(a, dict) and a.get("name") == "example.org", "example.org shown")
            assert players_by_id(bin_path, env)["web:example_org"]["shown"] is True

            run_cli(bin_path, env, "players", "disable", "web:example_org")
            assert players_by_id(bin_path, env)["web:example_org"]["shown"] is False

            run_cli(bin_path, env, "players", "add", "Handy App", "--player", "handyapp")
            wait_for(events, lambda a: isinstance(a, dict) and a.get("name") == "Handy App", "Handy App shown")
            assert players_by_id(bin_path, env)["player:handy_app"]["shown"] is True

            out = run_cli(bin_path, env, "players", "add", "VLC Copy", "--player", "vlc").stdout
            assert "already" in out.lower() and "vlc_copy" not in cfg_path.read_text().lower(), out
            assert players_by_id(bin_path, env)["player:vlc"]["shown"] is True

            run_cli(bin_path, env, "players", "add", "YouTube Dup", "--website", "https://www.youtube.com/watch?v=1")
            assert "youtube_dup" not in cfg_path.read_text().lower()

            bad = run_cli(bin_path, env, "players", "enable", "does-not-exist", check=False)
            assert bad.returncode != 0 and bad.stdout == "" and len(bad.stderr.strip().splitlines()) == 1
        finally:
            run_cli(bin_path, env, "stop")
            sock.close()
            for p in (vlc, vlc_dup, strawberry, unknown, web, manual):
                p.close()


def test_identity_allowed_and_blocked(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        cfg_path = cfg_dir / "config.toml"
        cfg_path.write_text(
            'allowed_players = ["identity:vlc_media_player"]\n'
            '[player.haruna]\nignore = false\n'
        )
        env = dict(os.environ, XDG_CONFIG_HOME=str(root / "cfg"))
        vlc = FakePlayer("vlc", "VLC Media Player")
        vlc.set_track("Song")
        try:
            items = players_by_id(bin_path, env)
            assert items["player:vlc"]["shown"] is True and items["player:vlc"]["blocked_option"] is None
            # Unknowable identity:/unscoped rule must not falsely mark non-running entry blocked
            assert items["player:haruna"]["blocked_option"] is None
            run_cli(bin_path, env, "players", "disable", "vlc")
            assert players_by_id(bin_path, env)["player:vlc"]["shown"] is False
            run_cli(bin_path, env, "players", "enable", "vlc")
            assert players_by_id(bin_path, env)["player:vlc"]["shown"] is True
        finally:
            vlc.close()

        # Scoped-only allowed_players and web_player_enabled = false still block enable, never disable
        original = (
            'allowed_players = ["player:vlc"]\nweb_player_enabled = false\n'
            '[player.haruna]\nignore = false\n'
            '[web_player.demo]\nmatch_patterns = ["demo.example"]\nname = "Demo"\n'
        )
        cfg_path.write_text(original)
        items = players_by_id(bin_path, env)
        assert items["player:haruna"]["blocked_option"] == "allowed_players"
        assert items["web:demo"]["blocked_option"] == "web_player_enabled"
        r1 = run_cli(bin_path, env, "players", "enable", "player:haruna", check=False)
        r2 = run_cli(bin_path, env, "players", "enable", "web:demo", check=False)
        assert r1.returncode != 0 and "allowed_players" in r1.stderr
        assert r2.returncode != 0 and "web_player_enabled" in r2.stderr
        assert cfg_path.read_text() == original
        # Hiding is never refused as blocked
        run_cli(bin_path, env, "players", "disable", "player:haruna")
        assert players_by_id(bin_path, env)["player:haruna"]["shown"] is False


def test_shared_wildcard_rule(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        cfg_path = cfg_dir / "config.toml"
        cfg_path.write_text('[player."*"]\nignore = false\n')
        env = dict(os.environ, XDG_CONFIG_HOME=str(root / "cfg"))
        vlc = FakePlayer("vlc", "VLC Media Player")
        vlc.set_track("VLC Track", url="file:///music/vlc.flac")
        strawberry = FakePlayer("strawberry", "Strawberry")
        strawberry.set_track("Berry Track", url="file:///music/strawberry.flac")
        mystery = FakePlayer("mysteryapp", "Mystery App")
        mystery.set_track("Mystery Track", url="file:///music/mystery.flac")
        try:
            items = players_by_id(bin_path, env)
            assert "player:*" not in items, items
            assert items["player:vlc"]["shown"] is True
            assert items["player:strawberry"]["shown"] is True
            assert items["new-player:bus:mysteryapp"]["shown"] is True

            # Disable only VLC; Strawberry and Mystery stay shown
            run_cli(bin_path, env, "players", "disable", "player:vlc")
            after = players_by_id(bin_path, env)
            assert after["player:vlc"]["shown"] is False
            assert after["player:strawberry"]["shown"] is True
            assert after["new-player:bus:mysteryapp"]["shown"] is True

            # Disable only Mystery; Strawberry stays shown
            run_cli(bin_path, env, "players", "disable", "new-player:bus:mysteryapp")
            after = players_by_id(bin_path, env)
            assert after["player:mystery_app"]["shown"] is False
            assert after["player:strawberry"]["shown"] is True

            # Re-enable VLC under shared ignore = true
            cfg_path.write_text('[player."*"]\nignore = true\n')
            run_cli(bin_path, env, "players", "enable", "player:vlc")
            after = players_by_id(bin_path, env)
            assert after["player:vlc"]["shown"] is True
            assert after["player:strawberry"]["shown"] is False
        finally:
            vlc.close()
            strawberry.close()
            mystery.close()


def test_www_website_matching(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        cfg_path = cfg_dir / "config.toml"
        cfg_path.write_text("")
        env = dict(os.environ, XDG_CONFIG_HOME=str(root / "cfg"))
        run_cli(bin_path, env, "players", "add", "Mixcloud", "--website", "https://www.mixcloud.com/live")
        assert '"mixcloud.com"' in cfg_path.read_text() and '"www.mixcloud.com"' not in cfg_path.read_text()
        bare = FakePlayer("chromium.instance1", "Chromium")
        bare.set_track("Show 1", url="https://mixcloud.com/show1")
        with_www = FakePlayer("firefox.instance1", "Firefox")
        with_www.set_track("Show 2", url="https://www.mixcloud.com/show2")
        try:
            items = players_by_id(bin_path, env)
            assert items["web:mixcloud"]["shown"] is True
            assert "new-web:mixcloud.com" not in items and "new-web:www.mixcloud.com" not in items
        finally:
            bare.close()
            with_www.close()


def test_hidden_source_does_not_shadow_shown_sharing_url(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        rt = root / "rt"
        rt.mkdir(mode=0o700)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        (cfg_dir / "config.toml").write_text(
            "event_driven = true\nfallback_poll_interval = 1000\n[cover.provider]\nprovider = []\n"
            '[player.hidden_app]\nmatch_patterns = ["bus:hidden_app"]\nname = "Hidden App"\nignore = true\n'
            '[player.shown_app]\nmatch_patterns = ["bus:shown_app"]\nname = "Shown App"\nignore = false\nallow_streaming = true\n'
        )
        fake_bin = root / "bin"
        fake_bin.mkdir()
        make_no_systemctl(fake_bin)
        env = dict(
            os.environ,
            PATH=f"{fake_bin}:{os.environ['PATH']}",
            XDG_CONFIG_HOME=str(root / "cfg"),
            XDG_RUNTIME_DIR=str(rt),
            XDG_CACHE_HOME=str(root / "cache"),
        )
        events = queue.Queue()
        sock = socket.socket(socket.AF_UNIX)
        sock.bind(str(rt / "discord-ipc-0"))
        sock.listen()
        threading.Thread(target=serve_discord, args=(sock, events), daemon=True).start()

        # Give the hidden player richer metadata so it would win if merged before filtering
        hidden = FakePlayer("hidden_app", "Shared")
        hidden.set_track("Shared Track", url="https://shared.example/track")
        hidden.props["Metadata"]["xesam:artist"] = dbus.Array(["Rich Artist"], signature="s")
        hidden.props["Metadata"]["xesam:album"] = dbus.String("Rich Album")
        shown = FakePlayer("shown_app", "Shared")
        shown.set_track("Shared Track", url="https://shared.example/track")
        try:
            run_cli(bin_path, env, "start")
            wait_for(events, lambda a: isinstance(a, dict) and a.get("name") == "Shown App", "Shown App reached Discord")
            items = players_by_id(bin_path, env)
            assert items["player:shown_app"]["shown"] is True
            assert items["player:hidden_app"]["shown"] is False
        finally:
            run_cli(bin_path, env, "stop")
            sock.close()
            hidden.close()
            shown.close()


def test_concurrent_edits(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        cfg_path = cfg_dir / "config.toml"
        cfg_path.write_text('[player.oddone]\nmatch_patterns = ["bus:oddone"]\nname = "Odd One"\n')
        env = dict(os.environ, XDG_CONFIG_HOME=str(root / "cfg"))
        targets = [
            ("enable", "vlc", "ignore = false"),
            ("disable", "strawberry", "ignore = true"),
            ("enable", "oddone", "ignore = false"),
            ("disable", "mpv", "ignore = true"),
            ("enable", "haruna", "ignore = false"),
            ("disable", "kew", "ignore = true"),
        ]
        procs = [
            subprocess.Popen(
                [bin_path, "players", action, name],
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            for action, name, _ in targets
        ]
        for (action, name, _), p in zip(targets, procs):
            out, err = p.communicate(timeout=15)
            assert p.returncode == 0, f"{action} {name} failed: {out} {err}"
        text = cfg_path.read_text()
        items = players_by_id(bin_path, env)
        for action, name, expected in targets:
            assert f"[player.{name}]" in text, f"missing [player.{name}] in:\n{text}"
            assert items[f"player:{name}"]["shown"] is (action == "enable"), f"{name}: {items[f'player:{name}']}"


def test_targeted_wildcard_and_regex_entries(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        cfg_path = cfg_dir / "config.toml"
        cfg_path.write_text(
            '[player.mpdris2]\n'
            'name = "My MPD"\n'
            'match_patterns = [\'identity:re:.*mpdris2.*\', "bus:*mpdris2*"]\n'
            'ignore = false\n'
            '\n'
            '[player.youtube_music]\n'
            'ignore = false\n'
        )
        env = dict(os.environ, XDG_CONFIG_HOME=str(root / "cfg"))

        # Both appear in the list when not running
        items = players_by_id(bin_path, env)
        assert items["player:mpdris2"]["name"] == "My MPD"
        assert items["player:mpdris2"]["shown"] is True
        assert items["player:youtube_music"]["name"] == "YouTube Music"
        assert items["player:youtube_music"]["shown"] is True

        # Switch both in place while not running; names unchanged, no second entries
        for pid, expected_name in (("player:mpdris2", "My MPD"), ("player:youtube_music", "YouTube Music")):
            run_cli(bin_path, env, "players", "disable", pid)
            after = players_by_id(bin_path, env)
            assert after[pid]["shown"] is False and after[pid]["name"] == expected_name
            run_cli(bin_path, env, "players", "enable", pid)
            after = players_by_id(bin_path, env)
            assert after[pid]["shown"] is True and after[pid]["name"] == expected_name
        text = cfg_path.read_text()
        assert text.count("[player.") == 2, text

        # Same when matching players are running
        mpd = FakePlayer("mpdris2_rs", "Music Player Daemon (mpdris2)")
        mpd.set_track("MPD Song", url="file:///music/mpd.flac")
        yt = FakePlayer("youtube_music_desktop_app", "YouTube Music")
        yt.set_track("YT Song", url="file:///music/yt.flac")
        try:
            items = players_by_id(bin_path, env)
            assert items["player:mpdris2"]["running"] is True
            assert items["player:mpdris2"]["name"] == "My MPD"
            assert items["player:youtube_music"]["running"] is True
            assert items["player:youtube_music"]["name"] == "YouTube Music"
            run_cli(bin_path, env, "players", "disable", "player:mpdris2")
            run_cli(bin_path, env, "players", "disable", "player:youtube_music")
            after = players_by_id(bin_path, env)
            assert after["player:mpdris2"]["shown"] is False
            assert after["player:youtube_music"]["shown"] is False
            run_cli(bin_path, env, "players", "add", "MPD Dup", "--player", "mpdris2_rs")
            run_cli(bin_path, env, "players", "add", "YT Dup", "--player", "youtube_music_desktop_app")
            after = players_by_id(bin_path, env)
            assert after["player:mpdris2"]["shown"] is True and after["player:mpdris2"]["name"] == "My MPD"
            assert after["player:youtube_music"]["shown"] is True and after["player:youtube_music"]["name"] == "YouTube Music"
            assert cfg_path.read_text().count("[player.") == 2, cfg_path.read_text()

            # Two running players matching youtube_music make it shared while both run
            yt2 = FakePlayer("youtube_music_2", "YouTube Music 2")
            yt2.set_track("YT Song 2", url="file:///music/yt2.flac")
            try:
                shared = players_by_id(bin_path, env)
                assert "player:youtube_music" not in shared, shared
                assert "new-player:bus:youtube_music_desktop_app" in shared
                assert "new-player:bus:youtube_music_2" in shared
            finally:
                yt2.close()
        finally:
            mpd.close()
            yt.close()


def main():
    bin_path = os.path.abspath(sys.argv[1])
    loop = GLib.MainLoop()
    threading.Thread(target=loop.run, daemon=True).start()
    try:
        test_start_stop_and_status(bin_path)
        print("PASS: start/stop/status")
        test_fake_systemd_and_login_only(bin_path)
        print("PASS: fake systemd & --login-only")
        test_rapid_edits_and_commands(bin_path)
        print("PASS: rapid edits & players commands")
        test_identity_allowed_and_blocked(bin_path)
        print("PASS: identity allowed & blocked rules")
        test_shared_wildcard_rule(bin_path)
        print("PASS: shared wildcard rule")
        test_www_website_matching(bin_path)
        print("PASS: www website matching")
        test_hidden_source_does_not_shadow_shown_sharing_url(bin_path)
        print("PASS: hidden source does not shadow shown sharing URL")
        test_concurrent_edits(bin_path)
        print("PASS: concurrent edits")
        test_targeted_wildcard_and_regex_entries(bin_path)
        print("PASS: targeted wildcard and regex entries")
    finally:
        loop.quit()


if __name__ == "__main__":
    main()
