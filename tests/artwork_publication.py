"""Private MPRIS player, HTTP artwork origin, and Discord IPC recorder."""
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
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

DBusGMainLoop(set_as_default=True)
PROPERTIES = "org.freedesktop.DBus.Properties"
PLAYER = "org.mpris.MediaPlayer2.Player"


class Player(dbus.service.Object):
    def change(self, title, position=5, status="Playing"):
        self.values = {
            "Identity": "Elisa",
            "Volume": 1.0,
            "Position": dbus.Int64(position * 1000000),
            "PlaybackStatus": status,
            "Metadata": dbus.Dictionary({
                "xesam:title": title,
                "mpris:length": dbus.Int64(200000000),
            }, signature="sv"),
        }
        self.PropertiesChanged(PLAYER, self.values, [])

    @dbus.service.method(PROPERTIES, in_signature="ss", out_signature="v")
    def Get(self, interface, name):
        return self.values[name]

    @dbus.service.signal(PROPERTIES, signature="sa{sv}as")
    def PropertiesChanged(self, interface, changed, invalidated):
        pass


def read_frame(stream):
    header = stream.read(8)
    if not header:
        return None, None
    opcode, length = struct.unpack("<II", header)
    return opcode, json.loads(stream.read(length))


def discord(listener, activity):
    while True:
        connection, _ = listener.accept()
        with connection, connection.makefile("rb") as stream:
            opcode, _ = read_frame(stream)
            assert opcode == 0
            connection.sendall(struct.pack("<II", 1, 2) + b"{}")
            while True:
                opcode, message = read_frame(stream)
                if opcode != 1:
                    break
                activity.put(message["args"].get("activity"))


def exercise(player, root, event_driven, wait=True):
    frames = queue.Queue()
    started = queue.Queue()
    release = threading.Event()

    class Artwork(BaseHTTPRequestHandler):
        def do_HEAD(self):
            started.put(self.path)
            release.wait(5)
            self.send_response(200)
            self.send_header("Content-Length", "400")
            self.end_headers()

        def log_message(self, *_):
            pass

    http = ThreadingHTTPServer(("127.0.0.1", 0), Artwork)
    threading.Thread(target=http.serve_forever, daemon=True).start()
    base = f"http://127.0.0.1:{http.server_port}"
    socket_path = root / "discord-ipc-0"
    listener = socket.socket(socket.AF_UNIX)
    listener.bind(str(socket_path))
    listener.listen()
    threading.Thread(target=discord, args=(listener, frames), daemon=True).start()

    config = root / "config/mprisence"
    config.mkdir(parents=True)
    (config / "config.toml").write_text(f"""
event_driven = {str(event_driven).lower()}
interval = 100
fallback_poll_interval = {1200 if event_driven else 100}
[cover]
while_artwork_loads = "{('previous' if wait else 'icon')}"
artwork_timeout_ms = 700
[cover.provider]
provider = []
""")
    cache = root / "cache/mprisence/cover_art"
    cache.mkdir(parents=True)
    for title, key in zip(["Cached", "Slow", "Skip", "Timeout"], sys.argv[2:]):
        deadline = int(time.time()) + 3600 if title == "Cached" else 1
        (cache / key).write_text(json.dumps({
            "url": f"{base}/{title}", "provider": "mock", "format": 1,
            "expires_at": {"secs_since_epoch": deadline, "nanos_since_epoch": 0},
        }))

    def expect(title, image=None, position=None):
        item = frames.get(timeout=6)
        assert item is not None and item["details"] == title, (title, item)
        if image is not None:
            assert item["assets"]["large_image"] == image, item
        if position is not None:
            elapsed = time.time() - item["timestamps"]["start"]
            assert abs(elapsed - position) < 3, item
        return item

    player.change("Cached")
    env = dict(os.environ, XDG_RUNTIME_DIR=str(root), XDG_CONFIG_HOME=str(root / "config"),
               XDG_CACHE_HOME=str(root / "cache"), NO_PROXY="127.0.0.1", RUST_LOG="warn")
    proc = subprocess.Popen([sys.argv[1]], env=env)
    try:
        expect("Cached", base + "/Cached")
        # Allow the event listener to attach after initial discovery.
        time.sleep(0.15)
        player.change("Slow")
        assert started.get(timeout=5) == "/Slow"
        if not wait:
            icon = expect("Slow")["assets"]["large_image"]
            assert icon != base + "/Slow"
            release.set()
            expect("Slow", base + "/Slow")
            return
        player.change("Slow", position=63)
        assert frames.empty()
        release.set()
        expect("Slow", base + "/Slow", position=63)
        player.change("Slow", position=63, status="Paused")
        # A seek signal may legitimately produce another completed playing frame.
        while (frame := frames.get(timeout=5)) is not None:
            assert frame["assets"]["large_image"] == base + "/Slow"
        player.change("Slow", position=65)
        expect("Slow", base + "/Slow", position=65)

        release.clear()
        player.change("Skip")
        assert started.get(timeout=5) == "/Skip"
        player.change("Cached")
        expect("Cached", base + "/Cached")
        release.set()
        # Missing provider result and deadline both publish the icon.
        player.change("Missing")
        icon = expect("Missing")["assets"]["large_image"]
        assert not icon.startswith(base)
        release.clear()
        player.change("Timeout")
        assert started.get(timeout=5) == "/Timeout"
        expect("Timeout", icon)
        release.set()
        assert started.empty(), "duplicate HTTP artwork lookup"

        # Simulate Discord's IPC socket disappearing for a discovery cycle.
        socket_path.rename(root / "hidden-socket")
        assert frames.get(timeout=5) is None
        (root / "hidden-socket").rename(socket_path)
        player.change("Cached")
        expect("Cached", base + "/Cached")
    finally:
        release.set()
        proc.terminate()
        proc.wait(timeout=5)
        http.shutdown()
        http.server_close()
        listener.close()


if __name__ == "__main__":
    bus_name = dbus.service.BusName("org.mpris.MediaPlayer2.elisa", dbus.SessionBus())
    player = Player(bus_name, "/org/mpris/MediaPlayer2")
    loop = GLib.MainLoop()
    threading.Thread(target=loop.run, daemon=True).start()
    for mode, wait in [(False, True), (True, True), (False, False)]:
        with tempfile.TemporaryDirectory() as directory:
            exercise(player, Path(directory), mode, wait)
