"""End-to-end tests for [time] show and timestamps behavior with a fake Discord IPC server."""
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


class FakePlayer(dbus.service.Object):
    def __init__(self, bus_suffix, identity):
        self.conn = dbus.bus.BusConnection(os.environ["DBUS_SESSION_BUS_ADDRESS"])
        self.name = dbus.service.BusName(f"org.mpris.MediaPlayer2.{bus_suffix}", self.conn)
        super().__init__(self.conn, "/org/mpris/MediaPlayer2")
        self.identity = identity
        self.position_error = False
        self.base_position_us = 10_000_000
        self.started_at = time.monotonic()
        self.props = {
            "Identity": identity,
            "Volume": 1.0,
            "PlaybackStatus": "Playing",
            "Metadata": dbus.Dictionary(
                {
                    "xesam:title": "Time Test Song",
                    "xesam:artist": dbus.Array(["Test Artist"], signature="s"),
                    "mpris:trackid": dbus.ObjectPath("/t/1"),
                    "mpris:length": dbus.Int64(200_000_000),
                },
                signature="sv",
            ),
        }

    def set_track(self, title, length_us=200_000_000, position_us=10_000_000, position_error=False):
        self.position_error = position_error
        self.base_position_us = position_us
        self.started_at = time.monotonic()
        metadata = {
            "xesam:title": title,
            "xesam:artist": dbus.Array(["Test Artist"], signature="s"),
            "mpris:trackid": dbus.ObjectPath(f"/t/{abs(hash(title))}"),
        }
        if length_us is not None:
            metadata["mpris:length"] = dbus.Int64(length_us)
        self.props["Metadata"] = dbus.Dictionary(metadata, signature="sv")
        changed = {
            "Metadata": self.props["Metadata"],
            "PlaybackStatus": self.props["PlaybackStatus"],
        }
        self.PropertiesChanged(PLAYER, changed, [])

    def current_position_us(self):
        elapsed_us = int((time.monotonic() - self.started_at) * 1_000_000)
        return self.base_position_us + elapsed_us

    def close(self):
        self.remove_from_connection()
        self.conn.close()

    @dbus.service.method(PROPERTIES, in_signature="ss", out_signature="v")
    def Get(self, interface, name):
        if name == "Position":
            if self.position_error:
                raise dbus.exceptions.DBusException(
                    "Position not supported",
                    name="org.freedesktop.DBus.Error.NotSupported",
                )
            return dbus.Int64(self.current_position_us())
        return self.props[name]

    @dbus.service.method(PROPERTIES, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        if interface == ROOT:
            return {"Identity": self.identity}
        result = dict(self.props)
        if not self.position_error:
            result["Position"] = dbus.Int64(self.current_position_us())
        return result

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
                            break
                        if op == 1:
                            args = msg.get("args", {})
                            if isinstance(args, str):
                                args = json.loads(args)
                            if "activity" in args:
                                events.put(args["activity"])
                            c.sendall(
                                struct.pack("<II", 1, len(b'{"evt":null}'))
                                + b'{"evt":null}'
                            )
                except OSError:
                    pass

        threading.Thread(target=handle, args=(conn,), daemon=True).start()


def wait_for_activity(events, pred, desc, timeout=4.0):
    deadline = time.monotonic() + timeout
    seen = []
    while time.monotonic() < deadline:
        try:
            item = events.get(timeout=0.1)
        except queue.Empty:
            continue
        seen.append(item)
        if isinstance(item, dict) and pred(item):
            return item
    raise AssertionError(f"timed out waiting for {desc}; saw {seen!r}")


def drain_events(events):
    while True:
        try:
            events.get_nowait()
        except queue.Empty:
            return


def write_config(path, show, as_elapsed=False):
    tmp = path.with_suffix(".toml.tmp")
    tmp.write_text(
        f"""event_driven = true
fallback_poll_interval = 30000
interval = 30000

[time]
show = {str(show).lower()}
as_elapsed = {str(as_elapsed).lower()}

[cover.provider]
provider = []
"""
    )
    os.replace(tmp, path)


def run_time_show_tests(exe):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        for sub in ("cfg/mprisence", "rt", "cache", "home", "fake_bin"):
            (root / sub).mkdir(parents=True, mode=0o700)
        fake_systemctl = root / "fake_bin/systemctl"
        fake_systemctl.write_text("#!/bin/sh\nexit 1\n")
        fake_systemctl.chmod(0o755)

        config_path = root / "cfg/mprisence/config.toml"
        write_config(config_path, show=False, as_elapsed=False)

        events = queue.Queue()
        sock = socket.socket(socket.AF_UNIX)
        sock_path = root / "rt/discord-ipc-0"
        sock.bind(str(sock_path))
        sock.listen()
        threading.Thread(target=serve_discord, args=(sock, events), daemon=True).start()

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
        proc = subprocess.Popen(
            [str(exe)],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        try:
            # 1. Starting with show = false must omit timestamps.
            first = wait_for_activity(
                events,
                lambda a: a.get("details") == "Time Test Song",
                "initial activity with show=false",
                timeout=8.0,
            )
            assert "timestamps" not in first, (
                f"expected no timestamps with show=false, got {first!r}"
            )
            print("PASS: initial show=false omits timestamps")

            # Wait briefly so the file watcher is definitely armed.
            time.sleep(0.5)
            drain_events(events)

            # 2. Flipping show = true while playing must update Discord immediately
            #    (fallback_poll_interval is 30s, timeout here is 4s).
            write_config(config_path, show=True, as_elapsed=False)
            shown = wait_for_activity(
                events,
                lambda a: "timestamps" in a and "start" in a["timestamps"] and "end" in a["timestamps"],
                "immediate update with timestamps (start+end) after show=true",
                timeout=4.0,
            )
            assert shown["timestamps"]["end"] > shown["timestamps"]["start"], shown
            print("PASS: live reload show=true sends start+end immediately")

            time.sleep(0.3)
            drain_events(events)

            # 3. Flipping as_elapsed = true while playing must drop end.
            write_config(config_path, show=True, as_elapsed=True)
            elapsed = wait_for_activity(
                events,
                lambda a: "timestamps" in a and "start" in a["timestamps"] and "end" not in a["timestamps"],
                "immediate update with start only after as_elapsed=true",
                timeout=4.0,
            )
            assert "start" in elapsed["timestamps"] and "end" not in elapsed["timestamps"], elapsed
            print("PASS: live reload as_elapsed=true sends start only immediately")

            time.sleep(0.3)
            drain_events(events)

            # 4. Flipping show = false while playing must remove timestamps immediately.
            write_config(config_path, show=False, as_elapsed=True)
            hidden = wait_for_activity(
                events,
                lambda a: a.get("details") == "Time Test Song" and "timestamps" not in a,
                "immediate update without timestamps after show=false",
                timeout=4.0,
            )
            assert "timestamps" not in hidden, hidden
            print("PASS: live reload show=false removes timestamps immediately")

            # 5. Re-enable show = true (as_elapsed = false) and observe missing length / position.
            time.sleep(0.3)
            drain_events(events)
            write_config(config_path, show=True, as_elapsed=False)
            wait_for_activity(
                events,
                lambda a: "timestamps" in a,
                "re-enabled timestamps",
                timeout=4.0,
            )

            drain_events(events)
            now_before = int(time.time())
            player.set_track("No Length Song", length_us=None, position_us=15_000_000)
            no_len = wait_for_activity(
                events,
                lambda a: a.get("details") == "No Length Song",
                "activity for track with no length",
                timeout=4.0,
            )
            assert "timestamps" in no_len and "start" in no_len["timestamps"], no_len
            assert "end" not in no_len["timestamps"], no_len
            print(f"INFO: no-length track timestamps (show=true, as_elapsed=false): {no_len['timestamps']}")

            drain_events(events)
            now_before = int(time.time())
            player.set_track("No Position Song", length_us=200_000_000, position_us=0, position_error=True)
            no_pos = wait_for_activity(
                events,
                lambda a: a.get("details") == "No Position Song",
                "activity for track with no position",
                timeout=4.0,
            )
            assert "timestamps" in no_pos and "start" in no_pos["timestamps"] and "end" in no_pos["timestamps"], no_pos
            assert abs(no_pos["timestamps"]["start"] - now_before) <= 5, no_pos
            print(f"INFO: no-position track timestamps (show=true, as_elapsed=false): {no_pos['timestamps']}")

            # 6. With show = false, even missing length/position sends no timestamps.
            time.sleep(0.3)
            drain_events(events)
            write_config(config_path, show=False, as_elapsed=False)
            no_pos_hidden = wait_for_activity(
                events,
                lambda a: a.get("details") == "No Position Song" and "timestamps" not in a,
                "no-position track without timestamps when show=false",
                timeout=25.0,
            )
            assert "timestamps" not in no_pos_hidden, no_pos_hidden
            print("PASS: no-position track omits timestamps when show=false")
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.SIGTERM)
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
            sock.close()
            sock_path.unlink(missing_ok=True)
            player.close()


def main():
    exe = Path(sys.argv[1]).resolve()
    loop = GLib.MainLoop()
    threading.Thread(target=loop.run, daemon=True).start()
    try:
        run_time_show_tests(exe)
    finally:
        loop.quit()


if __name__ == "__main__":
    main()
