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


class FakePlayer(dbus.service.Object):
    def __init__(self, bus_suffix, identity, path="/org/mpris/MediaPlayer2"):
        self.conn = dbus.bus.BusConnection(os.environ["DBUS_SESSION_BUS_ADDRESS"])
        self.name = dbus.service.BusName(f"org.mpris.MediaPlayer2.{bus_suffix}", self.conn)
        super().__init__(self.conn, path)
        self.identity = identity
        self.props = {
            "Identity": identity,
            "Volume": 1.0,
            "Position": dbus.Int64(5_000_000),
            "PlaybackStatus": "Playing",
            "Metadata": dbus.Dictionary({}, signature="sv"),
        }

    def set_track(self, title, url="file:///music/song.flac", track_id="/t/1", status="Playing"):
        md = {
            "xesam:title": title,
            "mpris:trackid": dbus.ObjectPath(track_id),
            "mpris:length": dbus.Int64(200_000_000),
        }
        if url:
            md["xesam:url"] = dbus.String(url)
        self.props["PlaybackStatus"] = status
        self.props["Metadata"] = dbus.Dictionary(md, signature="sv")
        self.PropertiesChanged(
            PLAYER, {"PlaybackStatus": status, "Metadata": self.props["Metadata"]}, []
        )

    def close(self):
        self.remove_from_connection()
        self.conn.close()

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


def make_fake_systemctl(bin_dir, state_file, log_file, enabled=True, installed=True):
    script = bin_dir / "systemctl"
    script.write_text(f"""#!/usr/bin/env python3
import sys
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
        print({"loaded" if installed else "not-found"!r})
    elif prop == "FragmentPath":
        print("/fake/mprisence.service" if {installed!r} else "")
    sys.exit(0)
if cmd == "is-enabled":
    print({"enabled" if enabled else "disabled"!r})
    sys.exit(0 if {enabled!r} else 1)
if cmd == "is-active":
    active = state.exists() and state.read_text().strip() == "active"
    print("active" if active else "inactive")
    sys.exit(0 if active else 3)
if cmd == "start":
    state.write_text("active")
    sys.exit(0)
if cmd == "stop":
    state.write_text("inactive")
    sys.exit(0)
if cmd in ("enable", "disable"):
    sys.exit(0)
sys.exit(1)
""")
    os.chmod(script, 0o755)


def make_no_systemctl(bin_dir):
    sc = bin_dir / "systemctl"
    sc.write_text("#!/bin/sh\nexit 1\n")
    os.chmod(sc, 0o755)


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
            st = json.loads(run_cli(bin_path, env, "status", "--json").stdout)
            assert st["running"] is True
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
        make_fake_systemctl(fake_bin, state_file, log_file, enabled=True, installed=True)
        env = dict(os.environ, PATH=f"{fake_bin}:{os.environ['PATH']}", XDG_CONFIG_HOME=str(root / "cfg"))

        assert run_cli(bin_path, env, "start").stdout.strip() == "mprisence is running"
        assert "start mprisence.service" in log_file.read_text()
        out = run_cli(bin_path, env, "stop").stdout.strip()
        assert "autostart is on" in out.lower() and "autostart disable" in out.lower()

        log_file.write_text("")
        run_cli(bin_path, env, "autostart", "enable", "--method", "systemd", "--login-only")
        lines = log_file.read_text().splitlines()
        assert "enable mprisence.service" in lines
        assert all("--now" not in line for line in lines), lines

        log_file.write_text("")
        run_cli(bin_path, env, "autostart", "disable", "--login-only")
        lines = log_file.read_text().splitlines()
        assert "disable mprisence.service" in lines
        assert all("--now" not in line for line in lines), lines

        # Desktop --login-only writes entry without spawning daemon
        make_no_systemctl(fake_bin)
        env["XDG_CURRENT_DESKTOP"] = "KDE"
        run_cli(bin_path, env, "autostart", "enable", "--method", "desktop", "--login-only")
        assert (cfg_dir.parent / "autostart/mprisence.desktop").exists()
        assert bus_owner_pid() is None


def test_players_commands_and_hot_reload(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        rt = root / "rt"
        rt.mkdir(mode=0o700)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        cfg_path = cfg_dir / "config.toml"
        cfg_path.write_text("event_driven = true\nfallback_poll_interval = 1000\n[cover.provider]\nprovider = []\n")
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
        vlc.set_track(tricky_title)
        vlc_dup = FakePlayer("vlc.instance2", "VLC Media Player")
        vlc_dup.set_track(tricky_title)
        unknown = FakePlayer("mysteryplayer", "Mystery Player")
        unknown.set_track("Local Track", url="file:///tmp/a.mp3")
        web = FakePlayer("chromium.instance9", "Chromium")
        web.set_track("Cool Video", url="https://example.org/watch?v=1")
        manual = FakePlayer("handyapp", "Handy App")
        manual.set_track("Stream Track", url="https://stream.invalid/live.mp3")

        try:
            run_cli(bin_path, env, "start")
            wait_for(events, lambda a: isinstance(a, dict) and a.get("details") == tricky_title, "VLC tricky title")

            res = run_cli(bin_path, env, "players", "list", "--json")
            assert res.stderr == "", res.stderr
            data = json.loads(res.stdout)
            assert data["format"] == 1
            players = data["players"]
            vlc_rows = [p for p in players if p["name"] == "VLC Media Player"]
            assert len(vlc_rows) == 1 and vlc_rows[0]["title"] == tricky_title
            mystery = next(p for p in players if p["name"] == "Mystery Player")
            site = next(p for p in players if p["name"] == "example.org")
            assert mystery["shown"] is False and site["shown"] is False

            # Enable and disable unknown local player
            run_cli(bin_path, env, "players", "enable", mystery["id"])
            wait_for(events, lambda a: isinstance(a, dict) and a.get("name") == "Mystery Player", "Mystery Player shown")
            time.sleep(0.35)
            run_cli(bin_path, env, "players", "disable", mystery["id"])
            wait_for(events, lambda a: a is None, "Mystery Player cleared")

            # Enable and disable website
            time.sleep(0.35)
            run_cli(bin_path, env, "players", "enable", site["id"])
            wait_for(events, lambda a: isinstance(a, dict) and a.get("name") == "example.org", "example.org shown")
            time.sleep(0.35)
            run_cli(bin_path, env, "players", "disable", site["id"])
            wait_for(events, lambda a: a is None, "example.org cleared")

            # Bundled player by plain name
            time.sleep(0.35)
            run_cli(bin_path, env, "players", "disable", "vlc")
            assert "[player.vlc]\nignore = true" in cfg_path.read_text()
            time.sleep(0.35)
            run_cli(bin_path, env, "players", "enable", "vlc")
            wait_for(events, lambda a: isinstance(a, dict) and a.get("name") == "VLC Media Player", "VLC re-enabled")

            # Manual add player (including http stream) and duplicate add turns existing on
            time.sleep(0.35)
            run_cli(bin_path, env, "players", "add", "Handy App", "--player", "handyapp")
            wait_for(events, lambda a: isinstance(a, dict) and a.get("name") == "Handy App", "Handy App shown")
            time.sleep(0.35)
            run_cli(bin_path, env, "players", "disable", "vlc")
            out = run_cli(bin_path, env, "players", "add", "VLC Copy", "--player", "vlc").stdout
            assert "already" in out.lower() and "vlc_copy" not in cfg_path.read_text().lower(), out

            # Manual add website and duplicate add
            time.sleep(0.35)
            run_cli(bin_path, env, "players", "add", "YouTube Dup", "--website", "https://www.youtube.com/watch?v=1")
            text = cfg_path.read_text()
            assert "youtube_dup" not in text.lower() and "[web_player.youtube]" in text

            # Error output goes to stderr in one plain line
            bad = run_cli(bin_path, env, "players", "enable", "does-not-exist", check=False)
            assert bad.returncode != 0 and bad.stdout == "" and len(bad.stderr.strip().splitlines()) == 1
        finally:
            run_cli(bin_path, env, "stop")
            sock.close()
            for p in (vlc, vlc_dup, unknown, web, manual):
                p.close()


def test_blocked_sources(bin_path):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        cfg_dir = root / "cfg/mprisence"
        cfg_dir.mkdir(parents=True)
        cfg_path = cfg_dir / "config.toml"
        original = (
            'allowed_players = ["player:vlc"]\nweb_player_enabled = false\n'
            '[player.haruna]\nignore = false\n'
            '[web_player.demo]\nmatch_patterns = ["demo.example"]\nname = "Demo"\n'
        )
        cfg_path.write_text(original)
        env = dict(os.environ, XDG_CONFIG_HOME=str(root / "cfg"))
        data = json.loads(run_cli(bin_path, env, "players", "list", "--json").stdout)
        items = {p["name"]: p for p in data["players"]}
        assert items["Haruna"]["blocked_option"] == "allowed_players"
        assert items["Demo"]["blocked_option"] == "web_player_enabled"
        r1 = run_cli(bin_path, env, "players", "enable", items["Haruna"]["id"], check=False)
        r2 = run_cli(bin_path, env, "players", "enable", items["Demo"]["id"], check=False)
        assert r1.returncode != 0 and "allowed_players" in r1.stderr
        assert r2.returncode != 0 and "web_player_enabled" in r2.stderr
        assert cfg_path.read_text() == original


def main():
    bin_path = os.path.abspath(sys.argv[1])
    loop = GLib.MainLoop()
    threading.Thread(target=loop.run, daemon=True).start()
    try:
        test_start_stop_and_status(bin_path)
        print("PASS: start/stop/status")
        test_fake_systemd_and_login_only(bin_path)
        print("PASS: fake systemd & --login-only")
        test_players_commands_and_hot_reload(bin_path)
        print("PASS: players commands & hot reload")
        test_blocked_sources(bin_path)
        print("PASS: blocked sources")
    finally:
        loop.quit()


if __name__ == "__main__":
    main()
