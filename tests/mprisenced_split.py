"""Acceptance tests for the mprisence / mprisenced split."""
import json
import os
import queue
import shutil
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

PROPERTIES = "org.freedesktop.DBus.Properties"
PLAYER = "org.mpris.MediaPlayer2.Player"
ROOT = "org.mpris.MediaPlayer2"
_GLIB_ML = None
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
    def __init__(self, bus_suffix, identity):
        self.identity = identity
        self.props = {
            "Identity": identity,
            "Volume": 1.0,
            "Position": dbus.Int64(5_000_000),
            "PlaybackStatus": "Playing",
            "Metadata": dbus.Dictionary(
                {
                    "xesam:title": "Split Test Song",
                    "mpris:trackid": dbus.ObjectPath("/t/1"),
                    "mpris:length": dbus.Int64(200_000_000),
                    "xesam:url": dbus.String("file:///music/split.flac"),
                },
                signature="sv",
            ),
        }

        def setup():
            self.conn = dbus.bus.BusConnection(
                os.environ["DBUS_SESSION_BUS_ADDRESS"], mainloop=_GLIB_ML
            )
            self.name = dbus.service.BusName(f"org.mpris.MediaPlayer2.{bus_suffix}", self.conn)
            dbus.service.Object.__init__(self, self.conn, "/org/mpris/MediaPlayer2")

        _run_on_glib(setup)

    def close(self):
        def teardown():
            self.remove_from_connection()
            if getattr(self, "name", None) is not None:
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
                        if op == 1:
                            args = msg.get("args", {})
                            if "activity" in args:
                                events.put(args["activity"])
                            c.sendall(
                                struct.pack("<II", 1, len(b'{"evt":null}'))
                                + b'{"evt":null}'
                            )
                except OSError:
                    events.put({"_closed": True})

        threading.Thread(target=handle, args=(conn,), daemon=True).start()


def wait_for(q, pred, desc, timeout=10.0):
    deadline = time.monotonic() + timeout
    seen = []
    while time.monotonic() < deadline:
        try:
            item = q.get(timeout=0.1)
        except queue.Empty:
            continue
        seen.append(item)
        if pred(item):
            return item
    raise AssertionError(f"timed out waiting for {desc}; saw {seen!r}")


def wait_for_comm(pid, expected, timeout=5.0):
    deadline = time.monotonic() + timeout
    comm_path = Path(f"/proc/{pid}/comm")
    last = None
    while time.monotonic() < deadline:
        if comm_path.exists():
            last = comm_path.read_text().strip()
            if last == expected:
                return
        time.sleep(0.05)
    raise AssertionError(f"pid {pid} comm stayed {last!r}, expected {expected!r}")


def make_no_systemctl(bin_dir):
    p = bin_dir / "systemctl"
    p.write_text("#!/bin/sh\nexit 1\n")
    p.chmod(0o755)


def make_fake_systemctl(bin_dir, unit_path, state_file):
    script = bin_dir / "systemctl"
    script.write_text(
        f"""#!/usr/bin/env python3
import sys
from pathlib import Path

args = sys.argv[1:]
if args and args[0] == "--user":
    args = args[1:]
unit = Path({str(unit_path)!r})
state = Path({str(state_file)!r})
cmd = args[0] if args else ""
if cmd == "show-environment":
    sys.exit(0)
if cmd == "daemon-reload":
    sys.exit(0)
if cmd == "show":
    prop = args[args.index("--property") + 1]
    if prop == "LoadState":
        print("loaded" if unit.exists() else "not-found")
    elif prop == "FragmentPath":
        print(str(unit) if unit.exists() else "")
    sys.exit(0)
if cmd == "is-enabled":
    print("enabled" if state.exists() and "enabled" in state.read_text() else "disabled")
    sys.exit(0)
if cmd == "is-active":
    print("active" if state.exists() and "active" in state.read_text() else "inactive")
    sys.exit(0)
if cmd == "enable":
    text = "enabled" if "--now" not in args else "enabled active"
    state.write_text(text)
    sys.exit(0)
if cmd == "disable":
    state.unlink(missing_ok=True)
    sys.exit(0)
sys.exit(0)
"""
    )
    script.chmod(0o755)


def run_exec_to_discord(exe, env, root, stop_via_cli=False):
    events = queue.Queue()
    sock = socket.socket(socket.AF_UNIX)
    sock_path = root / "rt/discord-ipc-0"
    sock.bind(str(sock_path))
    sock.listen()
    threading.Thread(target=serve_discord, args=(sock, events), daemon=True).start()
    player = FakePlayer("vlc", "VLC Media Player")
    stderr_path = root / "split.log"
    stderr_file = open(stderr_path, "w+")
    proc = subprocess.Popen(
        [str(exe)],
        env=dict(env, RUST_LOG="mprisence=debug"),
        stdout=subprocess.DEVNULL,
        stderr=stderr_file,
        text=True,
    )
    orig_pid = proc.pid
    try:
        wait_for_comm(orig_pid, "mprisenced")
        wait_for(
            events,
            lambda a: isinstance(a, dict) and a.get("name") == "VLC Media Player",
            "VLC Media Player reached Discord",
        )
        assert proc.pid == orig_pid
        if stop_via_cli:
            r = subprocess.run(
                [str(exe), "stop"], env=env, capture_output=True, text=True, timeout=10
            )
            assert r.returncode == 0, f"stop failed: {r.stdout} {r.stderr}"
            proc.wait(timeout=5)
        else:
            proc.send_signal(signal.SIGTERM)
            proc.wait(timeout=5)
        wait_for(
            events,
            lambda a: a is None or (isinstance(a, dict) and a.get("_closed")),
            "Discord clear or close",
        )
        stderr_file.flush()
        stderr = stderr_path.read_text()
        assert "mprisence::daemon" in stderr, f"RUST_LOG=mprisence=debug missing: {stderr!r}"
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)
        stderr_file.close()
        sock.close()
        sock_path.unlink(missing_ok=True)
        player.close()


def test_exec_and_lookup(cli_bin, daemon_bin):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        for sub in ("cfg/mprisence", "rt", "cache", "fake_bin"):
            (root / sub).mkdir(parents=True, mode=0o700)
        (root / "cfg/mprisence/config.toml").write_text(
            "event_driven = true\nfallback_poll_interval = 1000\n[cover.provider]\nprovider = []\n"
        )
        make_no_systemctl(root / "fake_bin")
        env = dict(
            os.environ,
            PATH=f"{root / 'fake_bin'}:/usr/bin:/bin",
            XDG_CONFIG_HOME=str(root / "cfg"),
            XDG_RUNTIME_DIR=str(root / "rt"),
            XDG_CACHE_HOME=str(root / "cache"),
        )

        # 1a. Direct plain mprisence execs mprisenced (same PID), stops on SIGTERM
        run_exec_to_discord(cli_bin, env, root, stop_via_cli=False)
        # 1b. Same, stops cleanly via `mprisence stop`
        run_exec_to_discord(cli_bin, env, root, stop_via_cli=True)

        # 2a. Through a symlink (real path sibling lookup)
        link_dir = root / "link_dir"
        link_dir.mkdir()
        link_exe = link_dir / "mprisence"
        link_exe.symlink_to(cli_bin)
        run_exec_to_discord(link_exe, env, root, stop_via_cli=True)

        # 2b. With mprisenced only in PATH
        alone_dir = root / "alone"
        path_dir = root / "only_in_path"
        alone_dir.mkdir()
        path_dir.mkdir()
        alone_cli = alone_dir / "mprisence"
        shutil.copy2(cli_bin, alone_cli)
        shutil.copy2(daemon_bin, path_dir / "mprisenced")
        env_path = dict(env, PATH=f"{path_dir}:{root / 'fake_bin'}:/usr/bin:/bin")
        run_exec_to_discord(alone_cli, env_path, root, stop_via_cli=False)

        # 2c. Missing mprisenced prints one plain sentence and exits non-zero
        env_missing = dict(env, PATH=str(root / "fake_bin"))
        r = subprocess.run([str(alone_cli)], env=env_missing, capture_output=True, text=True, timeout=5)
        assert r.returncode != 0 and r.stdout == ""
        lines = [ln for ln in r.stderr.splitlines() if ln.strip()]
        assert len(lines) == 1 and "mprisenced" in lines[0], r.stderr

        # 2d. Self-symlink mprisenced -> mprisence does not loop
        (alone_dir / "mprisenced").symlink_to(alone_cli)
        r = subprocess.run([str(alone_cli)], env=env_missing, capture_output=True, text=True, timeout=5)
        assert r.returncode != 0 and "mprisenced" in r.stderr, r.stderr

        # 2e. mprisenced flags
        rv = subprocess.run([str(daemon_bin), "--version"], capture_output=True, text=True, timeout=5)
        assert rv.returncode == 0 and rv.stdout.startswith("mprisenced "), rv.stdout
        rh = subprocess.run([str(daemon_bin), "--help"], capture_output=True, text=True, timeout=5)
        assert rh.returncode == 0 and "mprisenced" in rh.stdout, rh.stdout
        rb = subprocess.run([str(daemon_bin), "status"], capture_output=True, text=True, timeout=5)
        assert rb.returncode != 0 and "mprisenced" in rb.stderr, rb.stderr


def test_only_one_service_runs(cli_bin, daemon_bin):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        for sub in ("cfg", "rt", "cache", "fake_bin"):
            (root / sub).mkdir(mode=0o700)
        make_no_systemctl(root / "fake_bin")
        env = dict(
            os.environ,
            PATH=f"{root / 'fake_bin'}:/usr/bin:/bin",
            XDG_CONFIG_HOME=str(root / "cfg"),
            XDG_RUNTIME_DIR=str(root / "rt"),
            XDG_CACHE_HOME=str(root / "cache"),
        )
        # Stands in for 1.11.1: that name, no arguments and no bus name.
        old = root / "mprisence"
        old.symlink_to(shutil.which("cat"))
        started = []

        def start(exe, **more):
            started.append(subprocess.Popen([str(exe)], env=env, **more))
            return started[-1]

        try:
            old_proc = start(old, stdin=subprocess.PIPE)
            time.sleep(2.5)
            first = start(daemon_bin)
            assert old_proc.wait(timeout=10) == -signal.SIGTERM
            assert start(daemon_bin).wait(timeout=10) == 0, "a second service must stop"
            assert start(cli_bin).wait(timeout=10) == 0, "also when started as mprisence"
            assert first.poll() is None, "the first service must keep running"

            # One that is on its way out makes room for the next.
            last = start(daemon_bin)
            time.sleep(0.5)
            first.send_signal(signal.SIGTERM)
            first.wait(timeout=5)
            time.sleep(3)
            assert last.poll() is None, "the next service must take over"
        finally:
            for proc in started:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=5)


def test_autostart_migration(cli_bin, daemon_bin):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        fake_bin = root / "bin"
        fake_bin.mkdir()
        unit_path = root / "cfg/systemd/user/mprisence.service"
        unit_path.parent.mkdir(parents=True)
        desktop_path = root / "cfg/autostart/mprisence.desktop"
        desktop_path.parent.mkdir(parents=True)
        state_file = root / "systemd_state"
        make_fake_systemctl(fake_bin, unit_path, state_file)

        env = dict(
            os.environ,
            PATH=f"{fake_bin}:/usr/bin:/bin",
            XDG_CONFIG_HOME=str(root / "cfg"),
            XDG_CURRENT_DESKTOP="KDE",
        )

        # Old managed systemd unit -> rewritten to mprisenced
        unit_path.write_text(
            "# Managed by `mprisence autostart`\n[Service]\nExecStart=/old/mprisence\n"
        )
        r = subprocess.run(
            [str(cli_bin), "autostart", "enable", "--login-only"],
            env=env, capture_output=True, text=True, timeout=10,
        )
        assert r.returncode == 0, f"{r.stdout} {r.stderr}"
        assert f'ExecStart="{daemon_bin}"' in unit_path.read_text(), unit_path.read_text()

        # Old legacy unit (%h/.cargo/bin/mprisence) -> rewritten to mprisenced
        state_file.unlink(missing_ok=True)
        unit_path.write_text("[Unit]\nDescription=old\n[Service]\nExecStart=%h/.cargo/bin/mprisence\n")
        r = subprocess.run(
            [str(cli_bin), "autostart", "enable", "--login-only"],
            env=env, capture_output=True, text=True, timeout=10,
        )
        assert r.returncode == 0, f"{r.stdout} {r.stderr}"
        assert f'ExecStart="{daemon_bin}"' in unit_path.read_text(), unit_path.read_text()

        # Hand-edited systemd unit -> never rewritten
        state_file.unlink(missing_ok=True)
        custom_unit = "[Unit]\nDescription=mine\n[Service]\nExecStart=/custom/mprisence\n"
        unit_path.write_text(custom_unit)
        r = subprocess.run(
            [str(cli_bin), "autostart", "enable", "--login-only"],
            env=env, capture_output=True, text=True, timeout=10,
        )
        assert r.returncode == 0, f"{r.stdout} {r.stderr}"
        assert unit_path.read_text() == custom_unit

        # Desktop backend (no systemctl)
        no_sys = root / "no_sys"
        no_sys.mkdir()
        make_no_systemctl(no_sys)
        env_d = dict(env, PATH=f"{no_sys}:/usr/bin:/bin")

        # Old managed desktop entry -> rewritten to mprisenced
        desktop_path.write_text(
            "# Managed by `mprisence autostart`\n[Desktop Entry]\nType=Application\nName=mprisence\nExec=/old/mprisence\nHidden=false\n"
        )
        r = subprocess.run(
            [str(cli_bin), "autostart", "enable", "--method", "desktop", "--login-only"],
            env=env_d, capture_output=True, text=True, timeout=10,
        )
        assert r.returncode == 0, f"{r.stdout} {r.stderr}"
        assert f'Exec="{daemon_bin}"' in desktop_path.read_text(), desktop_path.read_text()

        # Hand-edited desktop entry (Hidden=false) -> untouched
        custom_desktop = "[Desktop Entry]\nType=Application\nName=Custom\nExec=/custom/mprisence\nHidden=false\n"
        desktop_path.write_text(custom_desktop)
        r = subprocess.run(
            [str(cli_bin), "autostart", "enable", "--method", "desktop", "--login-only"],
            env=env_d, capture_output=True, text=True, timeout=10,
        )
        assert r.returncode == 0, f"{r.stdout} {r.stderr}"
        assert desktop_path.read_text() == custom_desktop

        # Hand-edited desktop entry (Hidden=true) -> only Hidden flips, Exec kept
        desktop_path.write_text(custom_desktop.replace("Hidden=false", "Hidden=true"))
        r = subprocess.run(
            [str(cli_bin), "autostart", "enable", "--method", "desktop", "--login-only"],
            env=env_d, capture_output=True, text=True, timeout=10,
        )
        assert r.returncode == 0, f"{r.stdout} {r.stderr}"
        assert desktop_path.read_text() == custom_desktop


def test_web_host_stays_in_mprisence(cli_bin):
    with tempfile.TemporaryDirectory() as d:
        env = dict(os.environ, XDG_CONFIG_HOME=d, XDG_RUNTIME_DIR=d, XDG_CACHE_HOME=d)
        for args in (
            ["web", "host"],
            ["chrome-extension://pnkkjbdopihogobhhjbgapbpfccinjjo/"],
        ):
            r = subprocess.run(
                [str(cli_bin), *args],
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                timeout=5,
            )
            assert r.returncode == 0, f"{args} failed: {r.returncode} {r.stderr}"


def main():
    global _GLIB_ML
    cli_bin = Path(sys.argv[1]).resolve()
    daemon_bin = Path(sys.argv[2]).resolve()
    _GLIB_ML = DBusGMainLoop()
    loop = GLib.MainLoop()
    glib_thread = threading.Thread(target=loop.run, daemon=True)
    glib_thread.start()
    try:
        test_exec_and_lookup(cli_bin, daemon_bin)
        print("PASS: exec, symlink, PATH, missing, self-symlink, mprisenced flags")
        test_only_one_service_runs(cli_bin, daemon_bin)
        print("PASS: replaces an older service and never runs twice")
        test_autostart_migration(cli_bin, daemon_bin)
        print("PASS: autostart managed/legacy/hand-edited migration")
        test_web_host_stays_in_mprisence(cli_bin)
        print("PASS: mprisence web host and browser native host invocation")
    finally:
        loop.quit()
        glib_thread.join(timeout=5)


if __name__ == "__main__":
    main()
