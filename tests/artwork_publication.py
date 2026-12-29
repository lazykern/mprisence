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
    def change(self, title, position=5, status="Playing", url="file:///music/song.flac"):
        metadata = {
            "xesam:title": title,
            "mpris:trackid": dbus.ObjectPath("/track/1"),
            "mpris:length": dbus.Int64(200000000),
        }
        if url:
            metadata["xesam:url"] = dbus.String(url)
        self.values = {
            "Identity": "Elisa",
            "Volume": 1.0,
            "Position": dbus.Int64(position * 1000000),
            "PlaybackStatus": status,
            "Metadata": dbus.Dictionary(metadata, signature="sv"),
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
                args = message.get("args")
                if isinstance(args, str):
                    args = json.loads(args)
                activity.put(args.get("activity"))


def fingerprint(item):
    """Activity identity without timestamps, which change on every push."""
    if item is None:
        return None
    return (
        item["details"],
        item.get("name"),
        item.get("assets", {}).get("large_image"),
    )


class Watcher:
    """Collects Discord IPC activity frames and asserts on their order."""

    def __init__(self):
        self.frames = queue.Queue()
        self.last = None

    def expect(self, title, image=None, position=None, timeout=6):
        """Wait for the next activity frame that shows `title`.

        Clear frames (a `None` activity) are skipped: the waiting modes clear
        the activity before they publish, and the cleared frame is not the
        point here.
        """
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                item = self.frames.get(timeout=max(0.05, deadline - time.time()))
            except queue.Empty:
                break
            if item is None:
                self.last = None
                continue
            assert item["details"] == title, (title, item)
            if image is not None:
                assert item["assets"]["large_image"] == image, item
            if position is not None:
                elapsed = time.time() - item["timestamps"]["start"]
                assert abs(elapsed - position) < 3, item
            self.last = fingerprint(item)
            return item
        raise AssertionError(f"no activity frame with details {title!r}")

    def poll_silent(self, seconds):
        """Fail when the activity changes within `seconds`.

        The app re-pushes the current activity when a Refresh event follows a
        track change; a repeat of `last` is that, not a new publication.
        """
        deadline = time.time() + seconds
        while time.time() < deadline:
            try:
                item = self.frames.get(timeout=deadline - time.time())
            except queue.Empty:
                return
            if fingerprint(item) != self.last:
                raise AssertionError(f"unexpected activity change: {item}")

    def poll_clear(self, image=None, timeout=6):
        """Wait for a clear frame, checking any activity frame before it."""
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                item = self.frames.get(timeout=max(0.05, deadline - time.time()))
            except queue.Empty:
                break
            if item is None:
                self.last = None
                return
            if image is not None:
                assert item["assets"]["large_image"] == image, item
        raise AssertionError("no clear frame")

    def settle(self, quiet=0.4, timeout=5):
        """Wait until no activity frame has arrived for `quiet` seconds.

        Replaces a fixed sleep after discovery: the listener needs a moment to
        attach, and polling keeps the wait as short as the machine allows.
        """
        last_frame = time.time()
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                item = self.frames.get(timeout=0.05)
                last_frame = time.time()
                if item is not None:
                    self.last = fingerprint(item)
            except queue.Empty:
                if time.time() - last_frame >= quiet:
                    return
        raise AssertionError("activity frames never settled")


def expect_waiting_for_cover():
    proxy = dbus.SessionBus(private=True).get_object("io.github.lazykern.mprisence", "/io/github/lazykern/mprisence")
    deadline = time.time() + 0.5
    while True:
        reply = json.loads(str(proxy.GetPlayers(dbus_interface="io.github.lazykern.mprisence1")))
        reasons = [row["not_shown_reason"] for row in reply["players"] if row["running"]]
        if reasons == ["waiting_for_cover"]:
            return
        assert time.time() < deadline, reply
        time.sleep(0.02)


def exercise(player, root, event_driven, mode):
    """Run one mode. `mode` is one of icon, previous, hidden."""
    watcher = Watcher()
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
    threading.Thread(
        target=discord, args=(listener, watcher.frames), daemon=True
    ).start()

    config = root / "config/mprisence"
    config.mkdir(parents=True)
    (config / "config.toml").write_text(f"""
event_driven = {str(event_driven).lower()}
interval = 100
fallback_poll_interval = {1200 if event_driven else 100}
[player.elisa]
allow_streaming = true
[cover]
while_artwork_loads = "{mode}"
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

    player.change("Cached")
    env = dict(os.environ, XDG_RUNTIME_DIR=str(root), XDG_CONFIG_HOME=str(root / "config"),
               XDG_CACHE_HOME=str(root / "cache"), NO_PROXY="127.0.0.1")
    env.setdefault("RUST_LOG", "warn")
    proc = subprocess.Popen([sys.argv[1]], env=env)
    try:
        watcher.expect("Cached", base + "/Cached")
        watcher.settle()

        # A blank title mid-skip is not a track change: the player keeps the
        # known title instead of publishing a blank one.
        player.change("")
        watcher.poll_silent(0.8)
        player.change("Cached")
        watcher.poll_silent(0.8)

        player.change("Slow")
        assert started.get(timeout=5) == "/Slow"
        if mode == "icon":
            icon = watcher.expect("Slow")["assets"]["large_image"]
            assert icon != base + "/Slow"
            release.set()
            watcher.expect("Slow", base + "/Slow")
        else:
            if mode == "hidden":
                # The track change clears the activity until the cover lands.
                watcher.poll_clear()
                expect_waiting_for_cover()
            # A seek on the same track neither restarts the lookup nor pushes
            # the cover before it is ready; the next frame is the player icon.
            player.change("Slow", position=63)
            icon = watcher.expect("Slow")["assets"]["large_image"]
            assert not icon.startswith(base)
            release.set()
            watcher.expect("Slow", base + "/Slow", position=63)

        player.change("Slow", position=63, status="Paused")
        # Pausing clears the activity; any playing frame before it keeps the cover.
        watcher.poll_clear(base + "/Slow")
        player.change("Slow", position=65)
        watcher.expect("Slow", base + "/Slow", position=65)

        release.clear()
        player.change("Skip")
        assert started.get(timeout=5) == "/Skip"
        if mode == "icon":
            icon = watcher.expect("Skip")["assets"]["large_image"]
            assert icon != base + "/Skip"
        elif mode == "previous":
            pass  # No push until the cover is ready or the timeout passes.
        else:
            watcher.poll_clear()
        player.change("Cached")
        watcher.expect("Cached", base + "/Cached")
        release.set()
        # The cancelled skip lookup publishes nothing for the old track.
        watcher.poll_silent(0.5)

        # Missing provider result and deadline both publish the icon.
        player.change("Missing")
        icon = watcher.expect("Missing")["assets"]["large_image"]
        assert not icon.startswith(base)

        release.clear()
        player.change("Timeout")
        assert started.get(timeout=5) == "/Timeout"
        watcher.expect("Timeout", icon)
        release.set()
        # The late lookup result swaps the cover in for the same track.
        watcher.expect("Timeout", base + "/Timeout")
        assert started.empty(), "duplicate HTTP artwork lookup"

        # A title-only change on the same track id and url is a new track.
        player.change("Second")
        icon = watcher.expect("Second")["assets"]["large_image"]
        assert not icon.startswith(base)
        player.change("Cached")
        watcher.expect("Cached", base + "/Cached")

        # A url that matches a [web_player.*] rule swaps the app id in place
        # without an extra push on the next tick.
        player.change("Cached", url="https://music.youtube.com/watch?v=abc")
        watcher.expect("Cached")
        watcher.poll_silent(1.2)
        player.change("Cached")
        watcher.expect("Cached", base + "/Cached")

        # A quick failed lookup publishes the icon without touching the origin.
        player.change("Missing")
        watcher.expect("Missing", icon)

        # Simulate Discord's IPC socket disappearing for a discovery cycle.
        socket_path.rename(root / "hidden-socket")
        assert watcher.frames.get(timeout=5) is None
        (root / "hidden-socket").rename(socket_path)
        player.change("Cached")
        watcher.expect("Cached", base + "/Cached")
        watcher.settle()

        # A restarted Discord binds a new socket, and the track does not change.
        socket_path.unlink()
        restarted = socket.socket(socket.AF_UNIX)
        restarted.bind(str(socket_path))
        restarted.listen()
        threading.Thread(
            target=discord, args=(restarted, watcher.frames), daemon=True
        ).start()
        watcher.expect("Cached", base + "/Cached")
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
    for event_driven, mode in [
        (False, "icon"),
        (True, "icon"),
        (False, "previous"),
        (False, "hidden"),
    ]:
        with tempfile.TemporaryDirectory() as directory:
            exercise(player, Path(directory), event_driven, mode)
