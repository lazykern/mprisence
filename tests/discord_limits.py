"""End-to-end tests for Discord activity limits, icon warnings, and reply handling."""
import json
import os
import queue
import signal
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


def utf16_len(text):
    return len(text.encode("utf-16-le")) // 2


class FakePlayer(dbus.service.Object):
    def __init__(self, bus_suffix, identity):
        self.conn = dbus.bus.BusConnection(os.environ["DBUS_SESSION_BUS_ADDRESS"])
        self.name = dbus.service.BusName(f"org.mpris.MediaPlayer2.{bus_suffix}", self.conn)
        super().__init__(self.conn, "/org/mpris/MediaPlayer2")
        self.identity = identity
        self.props = {
            "Identity": identity,
            "Volume": 1.0,
            "PlaybackStatus": "Playing",
            "Position": dbus.Int64(5_000_000),
            "Metadata": dbus.Dictionary(
                {
                    "xesam:title": "Warmup Track",
                    "xesam:artist": dbus.Array(["Warmup Artist"], signature="s"),
                    "xesam:album": "Warmup Album",
                    "mpris:trackid": dbus.ObjectPath("/t/warmup"),
                    "mpris:length": dbus.Int64(200_000_000),
                },
                signature="sv",
            ),
        }

    def set_track(self, track_id, title=None, artists=None, album=None, art_url=None):
        metadata = {
            "mpris:trackid": dbus.ObjectPath(track_id),
            "mpris:length": dbus.Int64(200_000_000),
        }
        if title is not None:
            metadata["xesam:title"] = title
        if artists is not None:
            metadata["xesam:artist"] = dbus.Array(artists, signature="s")
        if album is not None:
            metadata["xesam:album"] = album
        if art_url is not None:
            metadata["mpris:artUrl"] = art_url
        self.props["Metadata"] = dbus.Dictionary(metadata, signature="sv")
        self.props["Position"] = dbus.Int64(5_000_000)
        self.PropertiesChanged(PLAYER, {"Metadata": self.props["Metadata"]}, [])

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


def send_frame(conn, opcode, payload):
    raw = json.dumps(payload).encode("utf-8")
    conn.sendall(struct.pack("<II", opcode, len(raw)) + raw)


class FakeDiscord:
    def __init__(self, sock_path, mode="accept"):
        self.sock_path = sock_path
        self.mode = mode  # "accept", "refuse", "silent"
        self.refusal_reason = "Invalid\n  Payload"
        self.events = queue.Queue()
        self.listener = socket.socket(socket.AF_UNIX)
        self.listener.bind(str(sock_path))
        self.listener.listen()
        self.stop = False
        self.thread = threading.Thread(target=self._accept_loop, daemon=True)
        self.thread.start()

    def _accept_loop(self):
        while not self.stop:
            try:
                conn, _ = self.listener.accept()
            except OSError:
                return
            threading.Thread(target=self._handle, args=(conn,), daemon=True).start()

    def _handle(self, conn):
        with conn, conn.makefile("rb") as stream:
            try:
                op, _ = read_frame(stream)
                if op != 0:
                    return
                send_frame(conn, 1, {"cmd": "DISPATCH", "evt": "READY", "data": {}})
                while not self.stop:
                    op, msg = read_frame(stream)
                    if op is None or op == 2:
                        break
                    if op == 1:
                        args = msg.get("args", {})
                        if isinstance(args, str):
                            args = json.loads(args)
                        if "activity" in args:
                            self.events.put(args["activity"])
                        nonce = msg.get("nonce")
                        if self.mode == "accept":
                            send_frame(
                                conn,
                                1,
                                {"cmd": "SET_ACTIVITY", "data": {}, "evt": None, "nonce": nonce},
                            )
                        elif self.mode == "refuse":
                            send_frame(
                                conn,
                                1,
                                {
                                    "cmd": "SET_ACTIVITY",
                                    "evt": "ERROR",
                                    "data": {"code": 4000, "message": self.refusal_reason},
                                    "nonce": nonce,
                                },
                            )
                        # "silent": send nothing back
            except OSError:
                pass

    def wait_for(self, pred, desc, timeout=6.0):
        deadline = time.monotonic() + timeout
        seen = []
        while time.monotonic() < deadline:
            try:
                item = self.events.get(timeout=0.1)
            except queue.Empty:
                continue
            seen.append(item)
            if isinstance(item, dict) and pred(item):
                return item
        raise AssertionError(f"timed out waiting for {desc}; saw {seen!r}")

    def close(self):
        self.stop = True
        try:
            self.listener.close()
        except OSError:
            pass
        self.sock_path.unlink(missing_ok=True)


def run_limits_test(exe):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        for sub in ("cfg/mprisence", "rt", "cache", "home", "fake_bin"):
            (root / sub).mkdir(parents=True, mode=0o700)
        fake_systemctl = root / "fake_bin/systemctl"
        fake_systemctl.write_text("#!/bin/sh\nexit 1\n")
        fake_systemctl.chmod(0o755)
        log_file = root / "mprisenced.log"

        config_path = root / "cfg/mprisence/config.toml"
        config_path.write_text(
            """event_driven = true
fallback_poll_interval = 30000
interval = 30000

[cover.provider]
provider = []

[player.vlc]
icon = "https://example.com/bad-icon.svg"
show_icon = true
"""
        )

        discord = FakeDiscord(root / "rt/discord-ipc-0", mode="accept")
        player = FakePlayer("vlc", "VLC Media Player")
        env = dict(
            os.environ,
            HOME=str(root / "home"),
            PATH=f"{root / 'fake_bin'}:/usr/bin:/bin",
            XDG_CONFIG_HOME=str(root / "cfg"),
            XDG_RUNTIME_DIR=str(root / "rt"),
            XDG_CACHE_HOME=str(root / "cache"),
            RUST_LOG="warn",
        )
        with log_file.open("w") as log_out:
            proc = subprocess.Popen(
                [str(exe)],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=log_out,
            )
            try:
                discord.wait_for(lambda a: a.get("details") == "Warmup Track", "warmup")

                # 1. Whitespace-only lines and hover texts are omitted.
                player.set_track("/t/ws", title="   ", artists=["", "  "], album="\t\n")
                ws = discord.wait_for(
                    lambda a: a.get("details") != "Warmup Track",
                    "whitespace-only track",
                )
                assert "details" not in ws, f"whitespace details sent: {ws!r}"
                assert "state" not in ws, f"whitespace state sent: {ws!r}"
                assert "large_text" not in ws.get("assets", {}), (
                    f"whitespace large_text sent: {ws!r}"
                )
                print("PASS: whitespace-only details/state/large_text omitted")

                # 2. One-character lines/hover texts become at least 2 UTF-16 code units.
                player.set_track("/t/one", title="4", artists=["愛"], album="A")
                one = discord.wait_for(
                    lambda a: str(a.get("details", "")).startswith("4"),
                    "one-char track",
                )
                assert utf16_len(one["details"]) >= 2, one
                assert one["state"].startswith("愛") and utf16_len(one["state"]) >= 2, one
                assert one["assets"]["large_text"].startswith("A") and utf16_len(
                    one["assets"]["large_text"]
                ) >= 2, one
                print("PASS: 1-char lines padded to >= 2 UTF-16 code units")

                # 3. Over-128 UTF-16 lines truncate at char boundary and end in ellipsis.
                player.set_track(
                    "/t/long",
                    title="X" * 129,
                    artists=["🎵" * 65],
                    album="a" * 126 + "ก้x",
                )
                long_act = discord.wait_for(
                    lambda a: str(a.get("details", "")).startswith("XXXX"),
                    "long text track",
                )
                assert utf16_len(long_act["details"]) <= 128 and long_act["details"].endswith("…"), long_act
                assert utf16_len(long_act["state"]) <= 128 and long_act["state"].endswith("…"), long_act
                assert utf16_len(long_act["assets"]["large_text"]) <= 128
                assert long_act["assets"]["large_text"].endswith("…"), long_act
                assert long_act["assets"]["large_text"] == "a" * 126 + "…", long_act
                print("PASS: >128 UTF-16 lines truncated safely with ellipsis")

                # 4. Cover URL > 300 chars is not sent directly.
                long_url = "https://example.com/" + ("a" * 285) + ".jpg"
                assert len(long_url) > 300
                player.set_track(
                    "/t/longurl",
                    title="Long Cover URL",
                    artists=["Artist"],
                    album="Album",
                    art_url=long_url,
                )
                long_cover_act = discord.wait_for(
                    lambda a: a.get("details") == "Long Cover URL",
                    "long cover url track",
                )
                assert long_cover_act.get("assets", {}).get("large_image") != long_url, long_cover_act
                print("PASS: >300-char cover URL is not sent directly")

                # 5. Refusal is logged once with clean one-line reason.
                discord.mode = "refuse"
                player.set_track("/t/refuse1", title="Refused One", artists=["Artist"], album="Album")
                discord.wait_for(lambda a: a.get("details") == "Refused One", "refused track 1")
                time.sleep(0.3)
                player.set_track("/t/refuse2", title="Refused Two", artists=["Artist"], album="Album")
                discord.wait_for(lambda a: a.get("details") == "Refused Two", "refused track 2")
                time.sleep(0.3)

                # 6. Silent Discord (never answers) never blocks sending.
                discord.mode = "silent"
                player.set_track("/t/silent1", title="Silent One", artists=["Artist"], album="Album")
                discord.wait_for(lambda a: a.get("details") == "Silent One", "silent track 1", timeout=3.0)
                player.set_track("/t/silent2", title="Silent Two", artists=["Artist"], album="Album")
                discord.wait_for(lambda a: a.get("details") == "Silent Two", "silent track 2", timeout=3.0)
                print("PASS: silent Discord never blocks sending")
            finally:
                if proc.poll() is None:
                    proc.send_signal(signal.SIGTERM)
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait(timeout=5)
                discord.close()
                player.close()

        logs = log_file.read_text()
        icon_warnings = [line for line in logs.splitlines() if "bad-icon.svg" in line and "WARN" in line]
        assert len(icon_warnings) == 1, f"expected 1 icon warning, got {icon_warnings!r}\nfull logs:\n{logs}"
        print("PASS: invalid icon warned once")

        refusal_warnings = [
            line for line in logs.splitlines() if "code 4000: Invalid Payload" in line and "WARN" in line
        ]
        assert len(refusal_warnings) == 1, (
            f"expected 1 refusal warning with clean one-line reason, got {refusal_warnings!r}\nfull logs:\n{logs}"
        )
        print("PASS: Discord refusal logged once with clean one-line reason")


def main():
    exe = Path(sys.argv[1]).resolve()
    loop = GLib.MainLoop()
    threading.Thread(target=loop.run, daemon=True).start()
    try:
        run_limits_test(exe)
    finally:
        loop.quit()


if __name__ == "__main__":
    main()
