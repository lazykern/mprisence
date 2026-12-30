"""Acceptance tests for the io.github.lazykern.mprisence1 D-Bus interface."""
import atexit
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

# Keep a default loop when imported by external helper scripts that call
# dbus.SessionBus() directly; when run as a script, leave the default loop unset
# so blocking connections never share the GLib main loop thread.
if __name__ != "__main__":
    DBusGMainLoop(set_as_default=True)
BUS_NAME = "io.github.lazykern.mprisence"
OBJ_PATH = "/io/github/lazykern/mprisence"
IFACE = "io.github.lazykern.mprisence1"
PROPERTIES = "org.freedesktop.DBus.Properties"
PLAYER = "org.mpris.MediaPlayer2.Player"
ROOT = "org.mpris.MediaPlayer2"

_CLEANUP_LOCK = threading.Lock()
_ACTIVE_PROCS = set()
_ACTIVE_BUS_PIDS = set()


def _track_proc(proc):
    with _CLEANUP_LOCK:
        _ACTIVE_PROCS.add(proc)
    return proc


def _stop_proc(proc, timeout=5):
    if proc is None:
        return
    try:
        if proc.poll() is None:
            proc.send_signal(signal.SIGTERM)
            try:
                proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=timeout)
    except ProcessLookupError:
        pass
    finally:
        with _CLEANUP_LOCK:
            _ACTIVE_PROCS.discard(proc)


def _kill_bus(bus_pid):
    if bus_pid is None:
        return
    try:
        os.kill(bus_pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    finally:
        with _CLEANUP_LOCK:
            _ACTIVE_BUS_PIDS.discard(bus_pid)


def _cleanup_all():
    with _CLEANUP_LOCK:
        procs = list(_ACTIVE_PROCS)
        bus_pids = list(_ACTIVE_BUS_PIDS)
    for proc in procs:
        _stop_proc(proc, timeout=2)
    for pid in bus_pids:
        _kill_bus(pid)


atexit.register(_cleanup_all)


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
    def __init__(self, bus_suffix, identity, delay=0.0, mainloop=None):
        self._own_glib = mainloop is not None
        self._bus_suffix = bus_suffix
        self.identity = identity
        self.delay = delay
        self.broken = False
        self.props = {
            "Identity": identity,
            "Volume": 1.0,
            "Position": dbus.Int64(12_000_000),
            "PlaybackStatus": "Playing",
            "Metadata": dbus.Dictionary(
                {
                    "xesam:title": "DBus Test Song",
                    "xesam:artist": dbus.Array(["DBus Artist"], signature="s"),
                    "xesam:album": dbus.String("DBus Album"),
                    "mpris:trackid": dbus.ObjectPath("/t/1"),
                    "mpris:length": dbus.Int64(200_000_000),
                    "xesam:url": dbus.String(f"file:///music/{bus_suffix}.flac"),
                },
                signature="sv",
            ),
        }

        def setup():
            addr = os.environ["DBUS_SESSION_BUS_ADDRESS"]
            if mainloop is not None:
                self.conn = dbus.bus.BusConnection(addr, mainloop=mainloop)
            else:
                self.conn = dbus.bus.BusConnection(addr)
            self.name = dbus.service.BusName(f"org.mpris.MediaPlayer2.{bus_suffix}", self.conn)
            dbus.service.Object.__init__(self, self.conn, "/org/mpris/MediaPlayer2")

        if self._own_glib:
            _run_on_glib(setup)
        else:
            setup()

    def set_track(self, title, track_id="/t/2"):
        def emit():
            md = dict(self.props["Metadata"])
            md["xesam:title"] = dbus.String(title)
            md["mpris:trackid"] = dbus.ObjectPath(track_id)
            self.props["Metadata"] = dbus.Dictionary(md, signature="sv")
            self.PropertiesChanged(
                PLAYER, {"PlaybackStatus": self.props["PlaybackStatus"], "Metadata": self.props["Metadata"]}, []
            )

        if self._own_glib:
            _run_on_glib(emit)
        else:
            emit()

    @dbus.service.signal(PROPERTIES, signature="sa{sv}as")
    def PropertiesChanged(self, interface, changed, invalidated):
        pass

    def close(self):
        def teardown():
            self.remove_from_connection()
            if getattr(self, "name", None) is not None:
                del self.name
            if not self._own_glib:
                self.conn.close()

        if self._own_glib:
            _run_on_glib(teardown)
        else:
            teardown()

    @dbus.service.method(PROPERTIES, in_signature="ss", out_signature="v")
    def Get(self, interface, name):
        if self.delay and interface == ROOT and name == "Identity":
            time.sleep(self.delay)
        if self.broken and name == "Metadata":
            raise dbus.exceptions.DBusException("metadata is unreadable")
        return self.props[name]

    @dbus.service.method(PROPERTIES, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        if self.delay and interface == ROOT:
            time.sleep(self.delay)
        if interface == ROOT:
            return {"Identity": self.identity}
        props = dict(self.props)
        if self.broken:
            del props["Metadata"]
        return props


def read_frame(stream):
    header = stream.read(8)
    if not header:
        return None, None
    opcode, length = struct.unpack("<II", header)
    return opcode, json.loads(stream.read(length))


def serve_discord(listener, events, reply_mode=None, accepted=None, ready_payload=None):
    """Serve fake Discord IPC frames.

    If `reply_mode` is a dict with key `"refuse"` (a string reason or None),
    `SET_ACTIVITY` replies with an `ERROR` payload containing that message;
    otherwise it replies with an accepted frame echoing the nonce.
    """
    ready_bytes = (
        json.dumps(ready_payload).encode() if ready_payload is not None else b"{}"
    )
    while True:
        try:
            conn, _ = listener.accept()
        except OSError:
            return
        if accepted is not None:
            accepted.append(conn)

        def handle(c):
            with c, c.makefile("rb") as s:
                try:
                    op, _ = read_frame(s)
                    if op != 0:
                        return
                    c.sendall(struct.pack("<II", 1, len(ready_bytes)) + ready_bytes)
                    while True:
                        op, msg = read_frame(s)
                        if op is None or op == 2:
                            events.put({"_closed": True})
                            break
                        if op == 1:
                            args = msg.get("args", {})
                            if "activity" in args:
                                events.put(args["activity"])
                            refuse = reply_mode.get("refuse") if reply_mode else None
                            if refuse and msg.get("cmd") == "SET_ACTIVITY":
                                reply = {
                                    "cmd": "SET_ACTIVITY",
                                    "evt": "ERROR",
                                    "data": {"code": 4000, "message": refuse},
                                    "nonce": msg.get("nonce"),
                                }
                            else:
                                reply = {
                                    "cmd": msg.get("cmd"),
                                    "evt": None,
                                    "nonce": msg.get("nonce"),
                                }
                            body = json.dumps(reply).encode()
                            c.sendall(struct.pack("<II", 1, len(body)) + body)
                except OSError:
                    pass

        threading.Thread(target=handle, args=(conn,), daemon=True).start()


def serve_deaf_discord(listener, events, deaf_connections, connected):
    """Accept the handshake, then refuse every write on the first `deaf_connections`."""
    while True:
        try:
            conn, _ = listener.accept()
        except OSError:
            return
        connected.append(time.monotonic())

        def handle(c, deaf):
            with c, c.makefile("rb") as s:
                try:
                    read_frame(s)
                    if deaf:
                        c.shutdown(socket.SHUT_RD)
                    c.sendall(struct.pack("<II", 1, 2) + b"{}")
                    while True:
                        op, msg = read_frame(s)
                        if op != 1:
                            return
                        if "activity" in msg.get("args", {}):
                            events.put(msg["args"]["activity"])
                except OSError:
                    pass

        threading.Thread(target=handle, args=(conn, len(connected) <= deaf_connections), daemon=True).start()


def wait_for(fn, desc, timeout=10.0):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        val = fn()
        if val:
            return val
        last = val
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {desc}; last={last!r}")


def wait_for_bus(timeout=6.0, bus=None):
    owned = bus is None
    if owned:
        bus = dbus.bus.BusConnection(os.environ["DBUS_SESSION_BUS_ADDRESS"])
    try:
        return wait_for(lambda: bus.name_has_owner(BUS_NAME), f"bus name {BUS_NAME}", timeout)
    finally:
        if owned:
            bus.close()


def iface_proxy(bus):
    obj = bus.get_object(BUS_NAME, OBJ_PATH)
    return dbus.Interface(obj, IFACE)


def call_json(proxy, method, *args):
    raw = getattr(proxy, method)(*args)
    data = json.loads(str(raw))
    assert data.get("format") == 1, f"{method} missing format=1: {data}"
    return data


def expect_dbus_err(proxy, method, *args):
    try:
        getattr(proxy, method)(*args)
    except dbus.exceptions.DBusException as e:
        return str(e)
    raise AssertionError(f"expected D-Bus error for {method}{args!r}")


def read_cpu_ticks(pid):
    parts = Path(f"/proc/{pid}/stat").read_text().split()
    return int(parts[13]) + int(parts[14])


def test_killed_bus(daemon_bin):
    """Run daemon on its own dbus-launch bus, SIGKILL the bus, verify CPU stays flat or it exits."""
    bus_pid = None
    daemon = None
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        for sub in ("cfg/mprisence", "rt", "cache"):
            (root / sub).mkdir(parents=True, mode=0o700)
        (root / "cfg/mprisence/config.toml").write_text("[cover.provider]\nprovider = []\n")
        launched = subprocess.run(
            ["dbus-launch", "--sh-syntax"],
            capture_output=True,
            text=True,
            check=True,
        )
        bus_env = {}
        for line in launched.stdout.splitlines():
            line = line.strip()
            if "=" in line and not line.startswith("export "):
                k, v = line.split("=", 1)
                bus_env[k] = v.rstrip(";").strip("'\"")
        bus_pid = int(bus_env["DBUS_SESSION_BUS_PID"])
        with _CLEANUP_LOCK:
            _ACTIVE_BUS_PIDS.add(bus_pid)
        bus_addr = bus_env["DBUS_SESSION_BUS_ADDRESS"]
        env = dict(
            os.environ,
            DBUS_SESSION_BUS_ADDRESS=bus_addr,
            DBUS_SESSION_BUS_PID=str(bus_pid),
            XDG_CONFIG_HOME=str(root / "cfg"),
            XDG_RUNTIME_DIR=str(root / "rt"),
            XDG_CACHE_HOME=str(root / "cache"),
            RUST_LOG="mprisence=warn",
        )
        err_path = root / "lostbus.log"
        err_file = open(err_path, "w+")
        try:
            daemon = _track_proc(
                subprocess.Popen(
                    [str(daemon_bin)],
                    env=env,
                    stdout=subprocess.DEVNULL,
                    stderr=err_file,
                    text=True,
                )
            )
            conn = dbus.bus.BusConnection(bus_addr)
            conn.set_exit_on_disconnect(False)
            try:
                wait_for(lambda: conn.name_has_owner(BUS_NAME), "private bus owner", timeout=6.0)
            finally:
                conn.close()

            _kill_bus(bus_pid)
            bus_pid = None
            time.sleep(0.5)
            if daemon.poll() is None:
                c0 = read_cpu_ticks(daemon.pid)
                time.sleep(2.0)
                if daemon.poll() is None:
                    c1 = read_cpu_ticks(daemon.pid)
                    delta = c1 - c0
                    assert delta <= 5, f"daemon burned CPU after bus died: {delta} ticks in 2s"
        finally:
            _stop_proc(daemon)
            _kill_bus(bus_pid)
            err_file.flush()
            err_file.close()
        log = err_path.read_text()
        assert "Lost session bus connection" in log, f"missing disconnect warning in log:\n{log}"
    print("PASS: killed private bus leaves CPU flat (or exits) with single warning")


def test_config_lines_once(cli_bin, daemon_bin):
    """Reads that only answer a request say nothing about the file again."""
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        for sub in ("cfg/mprisence", "rt", "cache"):
            (root / sub).mkdir(parents=True, mode=0o700)
        cfg = root / "cfg/mprisence/config.toml"
        text = (
            'allowed_players = ["re:("]\n[cover.provider]\nprovider = []\n'
            '[web_player.default]\nignore = true\n[web_player.broken]\nmatch_pattern = "re:["\n'
        )
        cfg.write_text(text)
        env = dict(
            os.environ,
            XDG_CONFIG_HOME=str(root / "cfg"),
            XDG_RUNTIME_DIR=str(root / "rt"),
            XDG_CACHE_HOME=str(root / "cache"),
            RUST_LOG="mprisence=info",
        )
        log = root / "daemon.log"
        conn = dbus.bus.BusConnection(os.environ["DBUS_SESSION_BUS_ADDRESS"])

        def said():
            lines = log.read_text()
            return tuple(lines.count(line) for line in ("Loading configuration", "is no longer supported", "Invalid pattern"))

        def ask():
            proxy = iface_proxy(conn)
            for _ in range(3):
                call_json(proxy, "GetSettings")
                call_json(proxy, "GetPlayers")

        with open(log, "w") as err:
            daemon = _track_proc(subprocess.Popen([str(daemon_bin)], env=env, stdout=subprocess.DEVNULL, stderr=err))
            try:
                wait_for_bus(bus=conn)
                ask()
                assert said() == (1, 1, 2), log.read_text()
                cfg.write_text(text + "# changed\n")
                wait_for(lambda: "Reloading configuration" in log.read_text(), "reload")
                time.sleep(1.0)
                ask()
                assert said() == (2, 2, 4), log.read_text()
                iface_proxy(conn).SetSetting(dbus.Array(["interval"], signature="s"), "1500")
                wait_for(lambda: log.read_text().count("Reloading configuration") == 2, "reload after a save")
                time.sleep(1.0)
                ask()
                assert said() == (3, 3, 6), log.read_text()
            finally:
                _stop_proc(daemon)
                conn.close()
        for _ in range(2):
            cli = subprocess.run([str(cli_bin), "players", "list"], env=env, capture_output=True, text=True, timeout=20)
            assert cli.stderr.count("is no longer supported") == 1, cli.stderr
            assert cli.stderr.count("Invalid pattern") == 2, cli.stderr
        cli = subprocess.run([str(cli_bin), "players", "disable", "vlc"], env=env, capture_output=True, text=True, timeout=20)
        assert cli.returncode == 0 and cli.stderr.count("is no longer supported") >= 1, cli.stderr
    print("PASS: config warnings once per change of the file and once per command")


def main():
    cli_bin = Path(sys.argv[1]).resolve()
    daemon_bin = Path(sys.argv[2]).resolve()

    def _handle_term(signum, _frame):
        _cleanup_all()
        raise SystemExit(128 + signum)

    signal.signal(signal.SIGTERM, _handle_term)
    signal.signal(signal.SIGINT, _handle_term)

    # The default main loop is unset when run as __main__, so worker/main
    # blocking connections are never attached to the GLib thread's loop.
    glib_ml = DBusGMainLoop()
    loop = GLib.MainLoop()
    glib_thread = threading.Thread(target=loop.run, daemon=True)
    glib_thread.start()

    lostbus_err = []

    def run_lostbus():
        try:
            test_killed_bus(daemon_bin)
        except BaseException as exc:
            lostbus_err.append(exc)

    lostbus_thread = threading.Thread(target=run_lostbus)
    lostbus_thread.start()

    signal_bus = None
    call_bus = None
    glib_conns = []
    try:
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            for sub in ("cfg/mprisence", "rt", "cache"):
                (root / sub).mkdir(parents=True, mode=0o700)
            cfg_path = root / "cfg/mprisence/config.toml"
            cfg_path.write_text(
                "# keep this comment\n\n"
                "event_driven = true\n"
                "fallback_poll_interval = 1000\n"
                "[cover.provider]\n"
                "provider = []\n"
            )
            env = dict(
                os.environ,
                XDG_CONFIG_HOME=str(root / "cfg"),
                XDG_RUNTIME_DIR=str(root / "rt"),
                XDG_CACHE_HOME=str(root / "cache"),
                RUST_LOG="mprisence=debug",
            )
            bus_addr = os.environ["DBUS_SESSION_BUS_ADDRESS"]
            call_bus = dbus.bus.BusConnection(bus_addr)
            changed = queue.Queue()

            def setup_signal_bus():
                sb = dbus.bus.BusConnection(bus_addr, mainloop=glib_ml)
                sb.add_signal_receiver(
                    lambda what: changed.put(str(what)),
                    signal_name="Changed",
                    dbus_interface=IFACE,
                    bus_name=BUS_NAME,
                    path=OBJ_PATH,
                )
                return sb

            signal_bus = _run_on_glib(setup_signal_bus)

            stderr_file = open(root / "daemon.log", "w+")
            proc = _track_proc(
                subprocess.Popen(
                    [str(daemon_bin)],
                    env=env,
                    stdout=subprocess.DEVNULL,
                    stderr=stderr_file,
                    text=True,
                )
            )
            player = None
            slow_player = None
            sock = None
            sock_path = root / "rt/discord-ipc-0"
            discord_events = queue.Queue()
            try:
                wait_for_bus(bus=call_bus)
                p = iface_proxy(call_bus)

                # 1. GetState when Discord is disconnected
                st = call_json(p, "GetState")
                assert st["discord_connected"] is False
                assert st["config_error"] is None
                assert st["config_writable"] is True
                assert st["activities"] == []

                # 2. PreviewText with sample context when nothing plays
                prev = call_json(p, "PreviewText", dbus.Array(["{{{title}}}", "{{#bad}}", "{{{album}}}"], signature="s"))
                assert prev["source"] == "example" and prev["is_live"] is False, prev
                assert prev["lines"][0]["text"] == "Sample Track" and prev["lines"][0]["error"] is None
                assert prev["lines"][1]["text"] is None and prev["lines"][1]["error"]
                assert prev["lines"][1]["line"] == 1 and prev["lines"][1]["column"] is not None, prev["lines"][1]
                assert prev["lines"][2]["text"] == "Sample Album" and prev["lines"][2]["error"] is None

                # PreviewTextForPlayer distinguishes YouTube Music app and website
                ytm_tpl = '{{#if (eq player_id "player:youtube_music")}}app{{else if (eq player_id "web:youtube_music")}}web{{else}}other{{/if}}'
                prev_app = call_json(p, "PreviewTextForPlayer", "player:youtube_music", dbus.Array([ytm_tpl], signature="s"))
                prev_web = call_json(p, "PreviewTextForPlayer", "web:youtube_music", dbus.Array([ytm_tpl], signature="s"))
                assert prev_app["source"] == "example" and prev_app["player_id"] == "player:youtube_music"
                assert prev_app["lines"][0]["text"] == "app", prev_app
                assert prev_web["lines"][0]["text"] == "web", prev_web

                # 3. Connect Discord + start player -> Changed("state") and live fields
                reply_mode = {"refuse": None}
                sock = socket.socket(socket.AF_UNIX)
                sock.bind(str(sock_path))
                sock.listen()
                threading.Thread(target=serve_discord, args=(sock, discord_events, reply_mode), daemon=True).start()
                player = FakePlayer("vlc", "VLC Media Player", mainloop=glib_ml)
                glib_conns.append(player.conn)

                def _accepted():
                    cur = call_json(p, "GetState")
                    acts = cur.get("activities") or []
                    if acts and acts[0].get("discord_status") == "accepted":
                        return cur
                    return None

                st = wait_for(
                    _accepted,
                    "discord_status=accepted in GetState",
                    timeout=3.0,
                )
                assert st["discord_connected"] is True
                act = st["activities"][0]
                assert act["player_id"] == "player:vlc", act
                assert act["player_name"] == "VLC Media Player"
                assert act["details"] == "DBus Test Song"
                assert act["state"] == "DBus Artist"
                assert act["duration_ms"] == 200000
                assert act["playback_state"] == "playing"
                assert act["discord_status"] == "accepted", act
                assert act["discord_error"] is None, act
                accepted_sigs = []
                t_dead = time.monotonic() + 1.0
                while time.monotonic() < t_dead and "state" not in accepted_sigs:
                    try:
                        accepted_sigs.append(changed.get(timeout=0.05))
                    except queue.Empty:
                        pass
                assert "state" in accepted_sigs, f"missing Changed(state) on accepted transition: {accepted_sigs}"

                # Refusal reply updates GetState promptly and emits Changed("state")
                # Even with a 30s fallback_poll_interval, the daemon reacts via status_notify.
                call_json(p, "SetSetting", dbus.Array(["fallback_poll_interval"], signature="s"), "30000")
                time.sleep(0.3)
                while not changed.empty():
                    changed.get_nowait()
                reply_mode["refuse"] = "Unknown Application ID"
                player.set_track("Refused Song", "/t/refuse")

                def _refused():
                    cur = call_json(p, "GetState")
                    acts = cur.get("activities") or []
                    if acts and acts[0].get("discord_status") == "refused":
                        return cur
                    return None

                st_refused = wait_for(
                    _refused,
                    "discord_status=refused in GetState",
                    timeout=3.0,
                )
                ref_act = st_refused["activities"][0]
                assert ref_act["discord_status"] == "refused", ref_act
                assert ref_act["discord_error"] and "Unknown Application ID" in ref_act["discord_error"], ref_act
                refused_sigs = []
                t_dead = time.monotonic() + 1.0
                while time.monotonic() < t_dead and "state" not in refused_sigs:
                    try:
                        refused_sigs.append(changed.get(timeout=0.05))
                    except queue.Empty:
                        pass
                assert "state" in refused_sigs, f"missing Changed(state) on refused transition: {refused_sigs}"

                # Restore accept mode, 1s fallback poll, and original track for subsequent assertions
                call_json(p, "SetSetting", dbus.Array(["fallback_poll_interval"], signature="s"), "1000")
                reply_mode["refuse"] = None
                player.set_track("DBus Test Song", "/t/1")
                def _restored():
                    cur = call_json(p, "GetState")
                    acts = cur.get("activities") or []
                    if acts and acts[0].get("details") == "DBus Test Song" and acts[0].get("discord_status") == "accepted":
                        return cur
                    return None

                st = wait_for(
                    _restored,
                    "restored accepted DBus Test Song",
                    timeout=3.0,
                )
                act = st["activities"][0]

                # PreviewText now uses the live track and exposes player_id
                prev_live = call_json(p, "PreviewText", dbus.Array(["{{{title}}} - {{{player}}} ({{{player_id}}})"], signature="s"))
                assert prev_live["source"] == "live" and prev_live["is_live"] is True, prev_live
                assert prev_live["player_id"] == "player:vlc", prev_live
                assert prev_live["lines"][0]["text"] == "DBus Test Song - VLC Media Player (player:vlc)", prev_live

                prev_live_p = call_json(p, "PreviewTextForPlayer", "player:vlc", dbus.Array(["{{{player_id}}}: {{{title}}}"], signature="s"))
                assert prev_live_p["is_live"] is True and prev_live_p["lines"][0]["text"] == "player:vlc: DBus Test Song", prev_live_p
                prev_miss_p = call_json(p, "PreviewTextForPlayer", "player:mpv", dbus.Array(["{{{player_id}}}: {{{title}}}"], signature="s"))
                assert prev_miss_p["is_live"] is False and prev_miss_p["source"] == "example", prev_miss_p
                assert prev_miss_p["lines"][0]["text"] == "player:mpv: Sample Track", prev_miss_p

                # Drain signals, verify NO per-second Changed("state") for position,
                # and verify daemon CPU stays flat while idle.
                pos1 = act["position_ms"]
                time.sleep(0.25)
                while not changed.empty():
                    changed.get_nowait()
                cpu_before = read_cpu_ticks(proc.pid)
                time.sleep(2.0)
                cpu_after = read_cpu_ticks(proc.pid)
                assert cpu_after - cpu_before <= 5, f"daemon burned CPU while idle: {cpu_before} -> {cpu_after}"
                state_sigs = []
                while not changed.empty():
                    state_sigs.append(changed.get_nowait())
                assert "state" not in state_sigs, f"unexpected per-second state signals: {state_sigs}"
                pos2 = call_json(p, "GetState")["activities"][0]["position_ms"]
                assert pos2 > pos1, (pos1, pos2)
                print("PASS: GetState, live position without signal spam, idle CPU flat, PreviewText")

                # 3b. Changed("state") on track change and Changed("settings") on hand edit
                # with NO method calls while waiting.
                while not changed.empty():
                    changed.get_nowait()
                player.set_track("Second Song", "/t/2")
                got = []
                t_dead = time.monotonic() + 1.0
                while time.monotonic() < t_dead and "state" not in got:
                    try:
                        got.append(changed.get(timeout=0.05))
                    except queue.Empty:
                        pass
                assert "state" in got, f"missing proactive state signal after track change: {got}"
                while not changed.empty():
                    changed.get_nowait()
                cfg_path.write_text(cfg_path.read_text() + "\n# hand edit\n")
                got_s = []
                t_dead = time.monotonic() + 1.0
                while time.monotonic() < t_dead and "settings" not in got_s:
                    try:
                        got_s.append(changed.get(timeout=0.05))
                    except queue.Empty:
                        pass
                assert "settings" in got_s, f"missing proactive settings signal after hand edit: {got_s}"
                print("PASS: proactive Changed(state) and Changed(settings) signals")

                # 4. GetPlayers with built-ins + 3 calls cause NO false Changed("players")
                for _ in range(3):
                    gp = call_json(p, "GetPlayers")
                while not changed.empty():
                    changed.get_nowait()
                time.sleep(2.2)
                p_sigs = []
                while not changed.empty():
                    p_sigs.append(changed.get_nowait())
                assert "players" not in p_sigs, f"false players signal after GetPlayers: {p_sigs}"
                by_id = {it["id"]: it for it in gp["players"]}
                assert by_id["player:vlc"]["running"] is True
                assert by_id["player:vlc"]["built_in"] is True
                assert by_id["player:vlc"]["no_details"] is False
                assert by_id["player:strawberry"]["running"] is False
                assert by_id["player:strawberry"]["built_in"] is True
                assert by_id["web:youtube_music"]["built_in"] is True

                # TestPattern uses service matching code and validates patterns
                tp_plain = call_json(p, "TestPattern", "player", "vlc")
                assert tp_plain["valid"] is True and tp_plain["mode"] == "plain"
                assert any(m["id"] == "player:vlc" for m in tp_plain["matches"]), tp_plain
                tp_wild = call_json(p, "TestPattern", "player", "bus:vl*")
                assert tp_wild["valid"] is True and tp_wild["mode"] == "wildcard"
                assert any(m["id"] == "player:vlc" for m in tp_wild["matches"]), tp_wild
                tp_re = call_json(p, "TestPattern", "player", "identity:re:^vlc")
                assert tp_re["valid"] is True and tp_re["mode"] == "regex"
                assert any(m["id"] == "player:vlc" for m in tp_re["matches"]), tp_re
                tp_bad = call_json(p, "TestPattern", "player", "re:[unclosed")
                assert tp_bad["valid"] is False and tp_bad["error"] and tp_bad["matches"] == [], tp_bad
                expect_dbus_err(p, "TestPattern", "bogus", "vlc")

                # CheckImageUrl enforces length, scheme, and blocks local/private addresses
                chk_len = call_json(p, "CheckImageUrl", "https://example.com/" + "a" * 300)
                assert chk_len["ok"] is False and "300" in chk_len["error"], chk_len
                chk_ftp = call_json(p, "CheckImageUrl", "ftp://example.com/a.png")
                assert chk_ftp["ok"] is False and "http" in chk_ftp["error"].lower(), chk_ftp
                chk_local = call_json(p, "CheckImageUrl", "http://127.0.0.1/a.png")
                assert chk_local["ok"] is False and "private or local" in chk_local["error"].lower(), chk_local
                print("PASS: TestPattern and CheckImageUrl validation")

                # Slow player must not block GetState during GetPlayers, TestPattern, SetPlayerShown, or AddPlayer
                slow_player = FakePlayer("slowapp", "Slow App", delay=1.2, mainloop=glib_ml)
                glib_conns.append(slow_player.conn)
                for label, fn in (
                    ("GetPlayers", lambda b: iface_proxy(b).GetPlayers(timeout=15)),
                    ("TestPattern", lambda b: iface_proxy(b).TestPattern("player", "vlc", timeout=15)),
                    ("SetPlayerShown", lambda b: iface_proxy(b).SetPlayerShown("player:vlc", True, timeout=15)),
                    ("AddPlayer", lambda b: iface_proxy(b).AddPlayer("Tmp", "player", "tmpapp", timeout=15)),
                ):
                    holder = {}
                    def run_call(fn=fn, holder=holder):
                        cb = dbus.bus.BusConnection(os.environ["DBUS_SESSION_BUS_ADDRESS"])
                        try:
                            holder["raw"] = str(fn(cb))
                        finally:
                            cb.close()
                    th = threading.Thread(target=run_call, daemon=True)
                    th.start()
                    time.sleep(0.15)
                    t0 = time.monotonic()
                    call_json(p, "GetState")
                    dt = time.monotonic() - t0
                    assert dt < 0.5, f"slow player blocked GetState during {label} for {dt:.2f}s"
                    th.join(timeout=15)
                    assert json.loads(holder["raw"])["format"] == 1
                call_json(p, "RemoveEntry", "player", "tmp")
                slow_player.close()
                slow_player = None
                print("PASS: GetPlayers built-ins, no false signal, slow player non-blocking on all 3 methods")

                # 5. GetSettings / SetSetting / ResetSetting for every global option + dotted key + secrets
                gs = call_json(p, "GetSettings")
                paths = {tuple(e["path"]): e for e in gs["settings"]}
                assert ("player", "default", "ignore") in paths
                assert ("web_player", "default", "show_icon") in paths
                assert ("player", "gelly", "ignore") in paths
                # Check effective values: inherited, website
                assert paths[("player", "vlc", "show_icon")]["value"] is None
                assert paths[("player", "vlc", "show_icon")]["effective"] is False
                assert paths[("web_player", "youtube", "ignore")]["effective"] is True
                assert paths[("web_player", "youtube", "show_icon")]["effective"] is False
                # Override and verify effective reflects it
                call_json(p, "SetSetting", dbus.Array(["player", "vlc", "show_icon"], signature="s"), "true")
                ov_map = {tuple(e["path"]): e for e in call_json(p, "GetSettings")["settings"]}
                assert ov_map[("player", "vlc", "show_icon")]["value"] is True
                assert ov_map[("player", "vlc", "show_icon")]["effective"] is True
                call_json(p, "ResetSetting", dbus.Array(["player", "vlc", "show_icon"], signature="s"))

                secret_imgbb = "SUPER_SECRET_IMGBB_KEY_999"
                secret_catbox = "SUPER_SECRET_CATBOX_HASH_888"
                test_values = [
                    (["interval"], 3500),
                    (["event_driven"], False),
                    (["fallback_poll_interval"], 15000),
                    (["allowed_players"], ["vlc"]),
                    (["web_player_enabled"], False),
                    (["template", "details"], "{{{title}}}!"),
                    (["template", "state"], "{{{album}}}"),
                    (["template", "large_text"], "{{{title}}}"),
                    (["template", "small_text"], "{{{player}}}"),
                    (["time", "show"], False),
                    (["time", "as_elapsed"], True),
                    (["activity_type", "use_content_type"], False),
                    (["activity_type", "default"], "playing"),
                    (["cover", "while_artwork_loads"], "hidden"),
                    (["cover", "artwork_timeout_ms"], 1200),
                    (["cover", "file_names"], ["cover"]),
                    (["cover", "local_search_depth"], 3),
                    (["cover", "normalize_uploads"], False),
                    (["cover", "cache", "max_size_mb"], 64),
                    (["cover", "cache", "max_entries"], 1024),
                    (["cover", "cache", "ttl_hours"], 12),
                    (["cover", "provider", "provider"], ["musicbrainz"]),
                    (["cover", "provider", "musicbrainz", "min_score"], 80),
                    (["cover", "provider", "imgbb", "expiration"], 3600),
                    (["cover", "provider", "imgbb", "api_key"], secret_imgbb),
                    (["cover", "provider", "catbox", "user_hash"], secret_catbox),
                    (["cover", "provider", "catbox", "use_litter"], True),
                    (["cover", "provider", "catbox", "litter_hours"], 12),
                    (["player", "io.m51.gelly", "ignore"], True),
                ]
                for path, val in test_values:
                    call_json(p, "SetSetting", dbus.Array(path, signature="s"), json.dumps(val))
                gs_after = call_json(p, "GetSettings")
                gs_text = json.dumps(gs_after)
                assert secret_imgbb not in gs_text and secret_catbox not in gs_text
                after_map = {tuple(e["path"]): e for e in gs_after["settings"]}
                assert after_map[("cover", "provider", "imgbb", "api_key")]["secret"] is True
                assert after_map[("cover", "provider", "imgbb", "api_key")]["is_set"] is True
                assert after_map[("cover", "provider", "imgbb", "api_key")]["value"] is None
                assert after_map[("cover", "provider", "catbox", "user_hash")]["is_set"] is True
                assert after_map[("player", "io.m51.gelly", "ignore")]["value"] is True
                assert after_map[("player", "io.m51.gelly", "ignore")]["modified"] is True

                # Reset every option we set, verify comments kept and empty tables pruned
                for path, _ in test_values:
                    call_json(p, "ResetSetting", dbus.Array(path, signature="s"))
                cfg_text = cfg_path.read_text()
                assert "# keep this comment" in cfg_text, repr(cfg_text)
                assert "io.m51.gelly" not in cfg_text
                assert secret_imgbb not in cfg_text and secret_catbox not in cfg_text
                print("PASS: GetSettings, SetSetting/ResetSetting for all options, dotted key, secrets redacted")

                # 6. Bad inputs rejected byte-for-byte with plain messages (no Figment leak)
                before = cfg_path.read_text()
                for path, bad in [
                    (["nonexistent"], "1"),
                    (["template"], "{}"),
                    (["player", "vlc", "nope"], "true"),
                    (["event_driven"], '"true"'),
                    (["event_driven"], "1"),
                    (["interval"], "1.5"),
                    (["interval"], "0"),
                    (["fallback_poll_interval"], "0"),
                    (["template", "details"], '"{{#bad}}"'),
                    (["activity_type", "default"], '"bogus"'),
                    (["cover", "artwork_timeout_ms"], "100"),
                    (["cover", "cache", "max_size_mb"], "0"),
                    (["cover", "provider", "provider"], '["unknown_provider"]'),
                    (["cover", "provider", "musicbrainz", "min_score"], "101"),
                    (["cover", "provider", "catbox", "litter_hours"], "5"),
                    (["cover", "provider", "imgbb", "expiration"], "30"),
                    (["cover", "provider", "imgbb", "expiration"], "15552001"),
                    (["allowed_players"], '["re:[bad"]'),
                    (["player", "re:[bad", "ignore"], "true"),
                    (["player", "vlc", "match_pattern"], '"re:[bad"'),
                ]:
                    err = expect_dbus_err(p, "SetSetting", dbus.Array(path, signature="s"), bad)
                    assert "Figment" not in err, f"raw Figment error leaked for {path}: {err}"
                assert cfg_path.read_text() == before
                # ImgBB expiration 0 and 60 stay allowed
                call_json(p, "SetSetting", dbus.Array(["cover", "provider", "imgbb", "expiration"], signature="s"), "0")
                call_json(p, "SetSetting", dbus.Array(["cover", "provider", "imgbb", "expiration"], signature="s"), "60")
                call_json(p, "ResetSetting", dbus.Array(["cover", "provider", "imgbb", "expiration"], signature="s"))
                print("PASS: bad inputs refused cleanly byte-for-byte")

                # 6b. Inline tables at both depths keep inline style and sibling keys
                inline_cfg = (
                    "cover = { cache = { max_size_mb = 32, ttl_hours = 24 } }\n"
                    "[player]\n"
                    "default = { ignore = false, show_icon = false }\n"
                    "[web_player]\n"
                    "youtube = { ignore = true, show_icon = false }\n"
                )
                cfg_path.write_text(inline_cfg)
                call_json(p, "SetSetting", dbus.Array(["player", "default", "show_icon"], signature="s"), "true")
                call_json(p, "SetSetting", dbus.Array(["web_player", "youtube", "show_icon"], signature="s"), "true")
                call_json(p, "SetSetting", dbus.Array(["cover", "cache", "max_size_mb"], signature="s"), "64")
                itxt = cfg_path.read_text()
                assert "default = { ignore = false, show_icon = true }" in itxt, itxt
                assert "youtube = { ignore = true, show_icon = true }" in itxt, itxt
                assert "cover = { cache = { max_size_mb = 64, ttl_hours = 24 } }" in itxt, itxt
                print("PASS: inline tables edited in place at both depths")

                # 7. SetPlayerShown, AddPlayer, AddPlayerWithDetails, AllowAndShowPlayer, RemoveEntry
                added = call_json(p, "AddPlayerWithDetails", "Custom App", "player", "customapp", "my_icon-1", "1234567890")
                assert added["key"] == "custom_app" and added["id"] == "player:custom_app" and added["created"] is True
                txt_added = cfg_path.read_text()
                assert 'icon = "my_icon-1"' in txt_added and 'app_id = "1234567890"' in txt_added
                gp2 = {it["id"]: it for it in call_json(p, "GetPlayers")["players"]}
                assert gp2["player:custom_app"]["built_in"] is False
                assert gp2["player:custom_app"]["seen_since_start"] is False

                # Running player with empty metadata reports no_details=True and flips seen_since_start=True
                empty_player = FakePlayer("customapp", "Custom App", mainloop=glib_ml)
                glib_conns.append(empty_player.conn)
                empty_player.props["Metadata"] = dbus.Dictionary({}, signature="sv")
                empty_player.props["PlaybackStatus"] = "Stopped"
                gp_seen = {it["id"]: it for it in call_json(p, "GetPlayers")["players"]}
                assert gp_seen["player:custom_app"]["running"] is True, gp_seen["player:custom_app"]
                assert gp_seen["player:custom_app"]["no_details"] is True, gp_seen["player:custom_app"]
                assert gp_seen["player:custom_app"]["seen_since_start"] is True, gp_seen["player:custom_app"]
                empty_player.close()
                gp_after_close = {it["id"]: it for it in call_json(p, "GetPlayers")["players"]}
                assert gp_after_close["player:custom_app"]["running"] is False
                assert gp_after_close["player:custom_app"]["seen_since_start"] is True

                shown_res = call_json(p, "SetPlayerShown", "player:custom_app", False)
                assert shown_res["key"] == "custom_app" and shown_res["id"] == "player:custom_app"
                assert {it["id"]: it for it in call_json(p, "GetPlayers")["players"]}["player:custom_app"]["shown"] is False

                # A web address is reported as blocked until streaming is allowed
                stream = FakePlayer("streamapp", "Stream App", mainloop=glib_ml)
                glib_conns.append(stream.conn)
                md = dict(stream.props["Metadata"])
                md["xesam:url"] = dbus.String("https://open.spotify.com/track/1")
                stream.props["Metadata"] = dbus.Dictionary(md, signature="sv")
                call_json(p, "AddPlayer", "Stream App", "player", "streamapp")
                flag = dbus.Array(["player", "stream_app", "allow_streaming"], signature="s")
                call_json(p, "SetSetting", flag, "false")

                def stream_row():
                    return {it["id"]: it for it in call_json(p, "GetPlayers")["players"]}["player:stream_app"]

                row = stream_row()
                assert row["running"] is True and row["blocked_option"] == "allow_streaming", row
                assert row["blocked_reason"], row
                call_json(p, "SetSetting", flag, "true")
                row = stream_row()
                assert row["blocked_option"] is None and row["blocked_reason"] is None, row
                call_json(p, "SetSetting", flag, "false")
                time.sleep(6.0)
                while not changed.empty():
                    changed.get_nowait()
                md["xesam:url"] = dbus.String("file:///music/streamapp.flac")
                stream.props["Metadata"] = dbus.Dictionary(md, signature="sv")
                told = []
                deadline = time.monotonic() + 8.0
                while time.monotonic() < deadline and "players" not in told:
                    try:
                        told.append(changed.get(timeout=0.05))
                    except queue.Empty:
                        pass
                assert "players" in told, f"no players signal when the block ended: {told}"
                assert stream_row()["blocked_option"] is None, stream_row()
                stream.close()
                call_json(p, "RemoveEntry", "player", "stream_app")
                print("PASS: streaming block reported while the track is a web address")

                # Adding existing player changes nothing and reports which entry it is
                before_dup = cfg_path.read_text()
                dup = call_json(p, "AddPlayer", "Custom App Again", "player", "customapp")
                assert dup["already_exists"] is True and dup["created"] is False and dup["key"] == "custom_app", dup
                assert cfg_path.read_text() == before_dup

                # Validation for app_id, name, icon
                for path, bad in [
                    (["player", "custom_app", "app_id"], '"abc123"'),
                    (["player", "custom_app", "app_id"], '""'),
                    (["player", "custom_app", "name"], '""'),
                    (["player", "custom_app", "icon"], '"file:///tmp/a.png"'),
                    (["player", "custom_app", "icon"], '"ftp://example.com/a.png"'),
                    (["player", "custom_app", "icon"], '"bad icon"'),
                    (["player", "custom_app", "icon"], '"a/b"'),
                ]:
                    expect_dbus_err(p, "SetSetting", dbus.Array(path, signature="s"), bad)
                assert cfg_path.read_text() == before_dup

                # Inline comment preserved + SetSettings atomic batch with single Changed signal
                cfg_path.write_text(
                    "interval = 2000 # keep inline\n"
                    "event_driven = true\n"
                    "fallback_poll_interval = 1000\n"
                    "allowed_players = [\"player:vlc\"]\n"
                    "[cover.provider]\nprovider = []\n"
                    "[player.custom_app]\nignore = true # stay here\n"
                )
                time.sleep(0.35)
                while not changed.empty():
                    changed.get_nowait()
                before_batch = cfg_path.read_text()
                expect_dbus_err(
                    p,
                    "SetSettings",
                    dbus.Array(
                        [
                            (dbus.Array(["interval"], signature="s"), "3333"),
                            (dbus.Array(["player", "custom_app", "app_id"], signature="s"), '"nope"'),
                        ],
                        signature="(ass)",
                    ),
                )
                assert cfg_path.read_text() == before_batch
                call_json(
                    p,
                    "SetSettings",
                    dbus.Array(
                        [
                            (dbus.Array(["interval"], signature="s"), "3333"),
                            (dbus.Array(["fallback_poll_interval"], signature="s"), "1500"),
                        ],
                        signature="(ass)",
                    ),
                )
                batch_txt = cfg_path.read_text()
                assert "interval = 3333 # keep inline" in batch_txt, batch_txt
                assert "fallback_poll_interval = 1500" in batch_txt, batch_txt
                got_settings_sigs = []
                t_dead = time.monotonic() + 1.0
                while time.monotonic() < t_dead:
                    try:
                        s = changed.get(timeout=0.05)
                        if s == "settings":
                            got_settings_sigs.append(s)
                    except queue.Empty:
                        pass
                assert len(got_settings_sigs) == 1, f"expected 1 settings signal, got {got_settings_sigs}"

                # AllowAndShowPlayer adds one entry, removes nothing, and shows player
                allowed_res = call_json(p, "AllowAndShowPlayer", "player:custom_app")
                assert allowed_res["key"] == "custom_app" and allowed_res["added_rule"] == "player:custom_app", allowed_res
                after_allow = cfg_path.read_text()
                assert "player:vlc" in after_allow and "player:custom_app" in after_allow
                assert "ignore = false # stay here" in after_allow, after_allow

                expect_dbus_err(p, "RemoveEntry", "player", "vlc")
                expect_dbus_err(p, "RemoveEntry", "player", "default")
                expect_dbus_err(p, "RemoveEntry", "player", "missing")
                before_remove = cfg_path.read_text()
                removed = call_json(p, "RemoveEntry", "player", "custom_app")
                assert "[player.custom_app]" not in cfg_path.read_text()
                assert "SECRET" not in json.dumps(removed).upper(), removed
                no_changes = dbus.Array([], signature="(ass)")
                call_json(p, "UndoWrite", removed["undo"], no_changes)
                assert cfg_path.read_text() == before_remove
                expect_dbus_err(p, "UndoWrite", removed["undo"], no_changes)
                expect_dbus_err(p, "UndoWrite", "not a token", no_changes)
                assert cfg_path.read_text() == before_remove
                call_json(p, "RemoveEntry", "player", "custom_app")
                path = dbus.Array(["interval"], signature="s")
                written = call_json(p, "SetSetting", path, "4444")
                call_json(p, "UndoWrite", written["undo"], dbus.Array([(path, "3333")], signature="(ass)"))
                assert "interval = 3333 # keep inline" in cfg_path.read_text()
                secret = dbus.Array(["cover", "provider", "imgbb", "api_key"], signature="s")
                was = cfg_path.read_text()
                assert "undo" not in call_json(p, "SetSetting", secret, '"SECRET_new"')
                assert "undo" not in call_json(p, "ResetSetting", secret)
                cfg_path.write_text(was)
                call_json(p, "ResetSetting", dbus.Array(["allowed_players"], signature="s"))
                print("PASS: SetPlayerShown, AddPlayerWithDetails, SetSettings, inline comments, AllowAndShowPlayer, RemoveEntry")

                # 8. Concurrent edits via D-Bus and CLI at the same time
                def dbus_set(k, v):
                    cb = dbus.bus.BusConnection(bus_addr)
                    try:
                        call_json(iface_proxy(cb), "SetSetting", dbus.Array(["player", k, "ignore"], signature="s"), json.dumps(v))
                    finally:
                        cb.close()
                threads = [
                    threading.Thread(target=dbus_set, args=(k, v))
                    for k, v in (("vlc", True), ("mpv", True), ("strawberry", False))
                ]
                cli_procs = [
                    _track_proc(subprocess.Popen([str(cli_bin), "players", act, name], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
                    for act, name in (("enable", "haruna"), ("disable", "kew"), ("enable", "elisa"))
                ]
                try:
                    for t in threads:
                        t.start()
                    for t in threads:
                        t.join(timeout=10)
                        assert not t.is_alive(), "dbus_set thread hung"
                    for cp in cli_procs:
                        assert cp.wait(timeout=10) == 0
                finally:
                    for cp in cli_procs:
                        _stop_proc(cp)
                txt = cfg_path.read_text()
                for k in ("vlc", "mpv", "strawberry", "haruna", "kew", "elisa"):
                    assert f"[player.{k}]" in txt, f"missing {k}:\n{txt}"
                print("PASS: concurrent D-Bus and CLI edits")

                # 9. Broken config and read-only config
                good = cfg_path.read_text()
                cfg_path.write_text(
                    "event_driven = true\n[template]\ndetails = \"{{#if title}}\"\n"
                )
                st_line = wait_for(
                    lambda: (s := call_json(p, "GetState")) if call_json(p, "GetState")["config_error"] else None,
                    "config_error on a text line mistake",
                    timeout=6.0,
                )
                assert "details" in st_line["config_error"], st_line
                assert st_line["config_error_line"] == 3, st_line
                cfg_path.write_text(good)
                wait_for(lambda: call_json(p, "GetState")["config_error"] is None, "text line mistake cleared", timeout=6.0)

                cfg_path.write_text("event_driven = true\nbroken = [toml\n")
                st_err = wait_for(
                    lambda: (s := call_json(p, "GetState")) if call_json(p, "GetState")["config_error"] else None,
                    "config_error on broken TOML",
                    timeout=6.0,
                )
                assert st_err["config_error"]
                assert st_err["config_error_line"] == 2, st_err
                gs_broken = call_json(p, "GetSettings")
                assert gs_broken["config_error"] and gs_broken["config_error_line"] == 2, gs_broken
                assert gs_broken["settings"], "GetSettings should return last loaded settings"
                gp_broken = call_json(p, "GetPlayers")
                assert gp_broken["config_error"] and gp_broken["config_error_line"] == 2, gp_broken
                assert gp_broken["players"], "GetPlayers should return last loaded players"
                broken_bytes = cfg_path.read_bytes()
                expect_dbus_err(p, "SetSetting", dbus.Array(["interval"], signature="s"), "4000")
                expect_dbus_err(
                    p,
                    "SetSettings",
                    dbus.Array([(dbus.Array(["interval"], signature="s"), "4000")], signature="(ass)"),
                )
                expect_dbus_err(p, "AddPlayer", "NewApp", "player", "newapp")
                expect_dbus_err(p, "SetPlayerShown", "player:vlc", False)
                assert cfg_path.read_bytes() == broken_bytes

                # Backup & RestoreDefaults & UndoRestoreDefaults (with symlink + private mode)
                real_cfg = root / "real_config.toml"
                real_cfg.write_bytes(broken_bytes)
                real_cfg.chmod(0o640)
                cfg_path.unlink()
                cfg_path.symlink_to(real_cfg)

                b1 = call_json(p, "BackupConfig")
                b2 = call_json(p, "BackupConfig")
                b1_path = Path(b1["backup_path"])
                b2_path = Path(b2["backup_path"])
                assert b1_path.parent == real_cfg.parent
                assert b1_path.name.startswith("config.toml.bak-")
                assert b2_path.name == f"{b1_path.name}-2", (b1_path.name, b2_path.name)
                assert b1_path.read_bytes() == broken_bytes
                assert (b1_path.stat().st_mode & 0o777) <= 0o600

                rd = call_json(p, "RestoreDefaults")
                rd_bak = Path(rd["backup_path"])
                assert rd["can_undo"] is True
                assert rd_bak.read_bytes() == broken_bytes
                assert call_json(p, "GetState")["restore_undo_available"] is True
                wait_for(lambda: call_json(p, "GetState")["config_error"] is None, "config_error cleared after restore", timeout=6.0)

                # Undo works while unchanged
                call_json(p, "UndoRestoreDefaults")
                assert real_cfg.read_bytes() == broken_bytes
                assert call_json(p, "GetState")["restore_undo_available"] is False

                # Undo refused after file changes
                call_json(p, "RestoreDefaults")
                real_cfg.write_text("# modified\nevent_driven = true\nfallback_poll_interval = 1000\n[cover.provider]\nprovider = []\n")
                assert call_json(p, "GetState")["restore_undo_available"] is False
                expect_dbus_err(p, "UndoRestoreDefaults")
                cfg_path.unlink()
                cfg_path.write_text("# restored\nevent_driven = true\nfallback_poll_interval = 1000\n[cover.provider]\nprovider = []\n")
                wait_for(lambda: call_json(p, "GetState")["config_error"] is None, "config_error cleared", timeout=6.0)

                cfg_path.chmod(0o444)
                assert call_json(p, "GetState")["config_writable"] is False
                expect_dbus_err(p, "SetSetting", dbus.Array(["interval"], signature="s"), "4000")
                cfg_path.chmod(0o644)
                print("PASS: broken config fallback+line, backup/restore/undo with symlink, read-only config")

                # 10. No reply or log line repeats text from a config with a mistake
                mark = "MARKSECRET9f2c"
                imgbb = "[cover.provider.imgbb]\n"
                catbox = "[cover.provider.catbox]\n"
                mistakes = [
                    imgbb + f'api_key = "{mark}\n',
                    imgbb + f"api_key = '{mark}\n",
                    imgbb + f'api_key = {mark}"\n',
                    imgbb + f'api_key = "{mark}" {mark}\n',
                    catbox + f"user_hash = {mark}\n",
                    imgbb + f'api_key = """{mark}\nexpiration = 0\n',
                    imgbb + f'expiration = "\napi_key = "{mark}"\n',
                    imgbb + f"{mark}\n",
                    imgbb + f"{mark} = 1\n{mark} = 2\n",
                    f"[{mark}\n",
                    imgbb + "api_key = 918273645\n",
                    imgbb + f'api_key = ["{mark}"]\n',
                    f"[cover.provider.imgbb.api_key]\n{mark} = 1\n",
                    catbox + "user_hash = 918273645\n",
                    catbox + f'user_hash = ["{mark}"]\n',
                    catbox + f'user_hash = {{ {mark} = "{mark}" }}\n',
                    f'interval = "{mark}"\n',
                    f'[player.{mark}]\nshow_icon = "{mark}"\n',
                    f'[web_player.{mark}]\nignore = "{mark}"\n',
                    f"[interval]\n{mark} = 1\n",
                ]
                secrets = (mark, "918273645")
                no_undo = dbus.Array([], signature="(ass)")
                interval = dbus.Array(["interval"], signature="s")
                good = "event_driven = true\n"

                def reply_of(method, *args):
                    try:
                        return str(getattr(p, method)(*args))
                    except dbus.exceptions.DBusException as e:
                        return str(e)

                for text in mistakes:
                    cfg_path.write_text(good)
                    wait_for(lambda: call_json(p, "GetState")["config_error"] is None, "good config", timeout=6.0)
                    token = call_json(p, "SetSetting", interval, "3000")["undo"]
                    cfg_path.write_text(text)
                    wait_for(lambda: call_json(p, "GetState")["config_error"], f"config_error for {text!r}", timeout=6.0)
                    for method, *args in (
                        ("GetState",),
                        ("GetSettings",),
                        ("GetPlayers",),
                        ("SetSetting", interval, "4000"),
                        ("SetSettings", dbus.Array([(interval, "4000")], signature="(ass)")),
                        ("ResetSetting", interval),
                        ("UndoWrite", token, no_undo),
                        ("SetPlayerShown", "player:vlc", False),
                        ("AllowAndShowPlayer", "player:vlc"),
                        ("AddPlayer", "NewApp", "player", "newapp"),
                        ("AddPlayerWithDetails", "NewApp", "player", "newapp", "", ""),
                        ("RemoveEntry", "player", "newapp"),
                        ("PreviewText", dbus.Array(["{{title}}"], signature="s")),
                        ("BackupConfig",),
                        ("RestoreDefaults",),
                        ("UndoRestoreDefaults",),
                    ):
                        reply = reply_of(method, *args)
                        assert not any(x in reply for x in secrets), f"{method} repeats text from {text!r}: {reply}"
                cfg_path.write_text(good)
                wait_for(lambda: call_json(p, "GetState")["config_error"] is None, "good config", timeout=6.0)
                stderr_file.flush()
                log = (root / "daemon.log").read_text()
                assert not any(x in log for x in secrets), [l for l in log.splitlines() if any(x in l for x in secrets)][:5]
                print("PASS: no D-Bus reply or log line repeats text from a config with a mistake")

                # 11. Caller that never reads replies + large messages + bursts + Discord disconnect
                raw_conn = dbus.bus.BusConnection(os.environ["DBUS_SESSION_BUS_ADDRESS"])
                for _ in range(5):
                    m = dbus.lowlevel.MethodCallMessage(BUS_NAME, OBJ_PATH, IFACE, "GetState")
                    raw_conn.send_message(m)
                raw_conn.flush()
                # Another client still gets replies immediately
                assert call_json(p, "GetState")["discord_connected"] is True
                raw_conn.close()

                for size in (5_000, 100_000, 300_000, 500_000, 1_000_000):
                    limit = 2.0 if size <= 100_000 else 6.0
                    t0 = time.monotonic()
                    res = json.loads(str(p.PreviewText(dbus.Array(["x" * size], signature="s"), timeout=limit)))
                    dt = time.monotonic() - t0
                    assert dt < limit, f"PreviewText({size}) took {dt:.2f}s"
                    assert res["format"] == 1 and len(res["lines"][0]["text"]) == size
                assert call_json(p, "GetState")["discord_connected"] is True
                print("PASS: PreviewText large messages (5 KB, 100 KB, 300 KB, 500 KB, 1 MB) + GetState")

                for rnd in range(2):
                    done_ev = threading.Event()
                    done = [0, 0]

                    def on_ok(*_a, done=done, done_ev=done_ev):
                        done[0] += 1
                        if done[0] + done[1] >= 300:
                            done_ev.set()

                    def on_err(*_a, done=done, done_ev=done_ev):
                        done[1] += 1
                        if done[0] + done[1] >= 300:
                            done_ev.set()

                    def send_burst(on_ok=on_ok, on_err=on_err):
                        bb = dbus.bus.BusConnection(bus_addr, mainloop=glib_ml)
                        bp = iface_proxy(bb)
                        for _ in range(145):
                            bp.GetState(reply_handler=on_ok, error_handler=on_err, timeout=10)
                            bp.PreviewText(
                                dbus.Array(["y" * 300], signature="s"),
                                reply_handler=on_ok,
                                error_handler=on_err,
                                timeout=10,
                            )
                        for _ in range(10):
                            bp.GetPlayers(reply_handler=on_ok, error_handler=on_err, timeout=10)
                        return bb

                    t0 = time.monotonic()
                    burst_bus = _run_on_glib(send_burst)
                    glib_conns.append(burst_bus)
                    done_ev.wait(timeout=10.0)
                    dt = time.monotonic() - t0
                    assert done == [300, 0], f"burst {rnd} failed after {dt:.2f}s: ok/err={done}"
                    assert call_json(p, "GetState")["discord_connected"] is True
                print("PASS: 2x 300-call mixed bursts + follow-up GetState")

                sock.close()
                sock = None
                sock_path.unlink(missing_ok=True)
                wait_for(lambda: call_json(p, "GetState")["discord_connected"] is False, "discord disconnect", timeout=6.0)
                print("PASS: unread caller non-blocking and Discord disconnect")
            finally:
                _stop_proc(proc)
                stderr_file.flush()
                stderr_file.close()
                stderr = (root / "daemon.log").read_text()
                assert "SUPER_SECRET_IMGBB_KEY_999" not in stderr, "ImgBB secret leaked to logs!"
                assert "SUPER_SECRET_CATBOX_HASH_888" not in stderr, "Catbox secret leaked to logs!"
                if sock:
                    sock.close()
                sock_path.unlink(missing_ok=True)
                if player:
                    player.close()
                if slow_player:
                    slow_player.close()

            # 11. Bus name already taken -> this daemon stops and sends nothing
            holder = dbus.bus.BusConnection(bus_addr)
            _name = dbus.service.BusName(BUS_NAME, holder)
            events2 = queue.Queue()
            sock2 = socket.socket(socket.AF_UNIX)
            sock2.bind(str(sock_path))
            sock2.listen()
            threading.Thread(target=serve_discord, args=(sock2, events2), daemon=True).start()
            p2 = FakePlayer("vlc", "VLC Media Player", mainloop=glib_ml)
            glib_conns.append(p2.conn)
            err2_file = open(root / "daemon2.log", "w+")
            d2 = _track_proc(subprocess.Popen([str(daemon_bin)], env=env, stdout=subprocess.DEVNULL, stderr=err2_file, text=True))
            try:
                assert d2.wait(timeout=8) == 0
                assert events2.empty(), "a second service must not reach Discord"
            finally:
                _stop_proc(d2)
                err2_file.flush()
                err2_file.close()
                err2 = (root / "daemon2.log").read_text()
                assert "already running" in err2, err2
                sock2.close()
                sock_path.unlink(missing_ok=True)
                p2.close()
                del _name
                holder.close()
            print("PASS: stops when the bus name is taken")

            test_config_lines_once(cli_bin, daemon_bin)

            # 12. Hand-written interval = 0 and fallback_poll_interval = 0 do not panic
            for toml_text in (
                "event_driven = false\ninterval = 0\n[cover.provider]\nprovider = []\n",
                "event_driven = true\nfallback_poll_interval = 0\n[cover.provider]\nprovider = []\n",
            ):
                cfg_path.write_text(toml_text)
                dp = _track_proc(subprocess.Popen([str(daemon_bin)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
                try:
                    time.sleep(0.4)
                    assert dp.poll() is None, f"mprisenced exited/panicked for {toml_text!r}"
                finally:
                    _stop_proc(dp)
            print("PASS: interval=0 and fallback_poll_interval=0 do not panic")

            # 13. A ticked, playing player that is not on Discord says why
            cfg_path.write_text(
                "event_driven = true\nfallback_poll_interval = 500\n[cover.provider]\nprovider = []\n"
            )
            sock_path.unlink(missing_ok=True)
            stale = socket.socket(socket.AF_UNIX)
            stale.bind(str(sock_path))
            stale.close()
            why = FakePlayer("strawberry", "Strawberry", mainloop=glib_ml)
            glib_conns.append(why.conn)
            d3 = _track_proc(subprocess.Popen([str(daemon_bin)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
            sock3 = None
            try:
                wait_for_bus(bus=call_bus)
                p3 = iface_proxy(call_bus)

                def expect_reason(reason):
                    told = []

                    def matches():
                        while not changed.empty():
                            told.append(changed.get_nowait())
                        rows = {it["id"]: it for it in call_json(p3, "GetPlayers")["players"]}
                        row = rows["player:strawberry"]
                        return row["running"] and row["not_shown_reason"] == reason and "players" in told

                    wait_for(matches, f"not_shown_reason={reason} with a players signal", timeout=20.0)

                accepted = []

                def listen_again():
                    sock_path.unlink()
                    server = socket.socket(socket.AF_UNIX)
                    server.bind(str(sock_path))
                    server.listen()
                    threading.Thread(target=serve_discord, args=(server, queue.Queue(), None, accepted), daemon=True).start()
                    return server

                expect_reason("discord_connection")
                while not changed.empty():
                    changed.get_nowait()
                sock3 = listen_again()
                expect_reason(None)

                # Discord dies after a push and leaves its socket file behind
                sock3.shutdown(socket.SHUT_RDWR)
                sock3.close()
                for connection in accepted:
                    connection.shutdown(socket.SHUT_RDWR)
                while not changed.empty():
                    changed.get_nowait()
                why.set_track("After The Crash", "/t/crash")
                expect_reason("discord_connection")
                assert call_json(p3, "GetState")["activities"] == []
                while not changed.empty():
                    changed.get_nowait()
                sock3 = listen_again()
                expect_reason(None)
                wait_for(lambda: call_json(p3, "GetState")["activities"], "activity after Discord returns", timeout=20.0)

                why.broken = True
                _stop_proc(d3)
                while not changed.empty():
                    changed.get_nowait()
                d3 = _track_proc(subprocess.Popen([str(daemon_bin)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
                wait_for_bus(bus=call_bus)
                p3 = iface_proxy(call_bus)
                expect_reason("unreadable_player")
                why.broken = False
                expect_reason(None)

                why.props["Position"] = dbus.Int64(200_000_000)
                why.set_track("Ended Song", "/t/ended")
                expect_reason("stalled")
                why.props["Position"] = dbus.Int64(5_000_000)
                why.set_track("Next Song", "/t/next")
                expect_reason(None)
            finally:
                _stop_proc(d3)
                if sock3 is not None:
                    sock3.close()
                sock_path.unlink(missing_ok=True)
                why.close()
            print("PASS: not_shown_reason for connection, unreadable player and stall")

            # 14. A first push that fails to write is retried, at the reconnect pace
            for deaf_connections in (1, 1000):
                server = socket.socket(socket.AF_UNIX)
                server.bind(str(sock_path))
                server.listen()
                connected = []
                pushed = queue.Queue()
                threading.Thread(
                    target=serve_deaf_discord, args=(server, pushed, deaf_connections, connected), daemon=True
                ).start()
                retried = FakePlayer("strawberry", "Strawberry", mainloop=glib_ml)
                glib_conns.append(retried.conn)
                d4 = _track_proc(subprocess.Popen([str(daemon_bin)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
                try:
                    if deaf_connections == 1:
                        activity = pushed.get(timeout=25.0)
                        assert activity["details"] == "DBus Test Song", activity
                    else:
                        wait_for(lambda: len(connected) >= 3, "two reconnects", timeout=35.0)
                        gaps = [later - earlier for earlier, later in zip(connected, connected[1:])]
                        assert min(gaps) >= 9.0, f"reconnecting too fast: {gaps}"
                finally:
                    _stop_proc(d4)
                    server.close()
                    sock_path.unlink(missing_ok=True)
                    retried.close()
            print("PASS: failed first push is retried without hammering Discord")

            # 15. GetState exposes discord_user from READY and clears it on disconnect
            for label, user_obj, expected in (
                (
                    "full user",
                    {
                        "id": "123456789",
                        "username": "alice",
                        "global_name": "Alice Display",
                        "avatar": "abc_def",
                    },
                    {
                        "name": "Alice Display",
                        "avatar_url": "https://cdn.discordapp.com/avatars/123456789/abc_def.png?size=64",
                    },
                ),
                (
                    "username only without avatar",
                    {"id": "123456789", "username": "alice"},
                    {"name": "alice", "avatar_url": None},
                ),
            ):
                sock5 = socket.socket(socket.AF_UNIX)
                sock5.bind(str(sock_path))
                sock5.listen()
                accepted5 = []
                events5 = queue.Queue()
                ready_frame = {"cmd": "DISPATCH", "evt": "READY", "data": {"user": user_obj}}
                threading.Thread(
                    target=serve_discord,
                    args=(sock5, events5),
                    kwargs={"accepted": accepted5, "ready_payload": ready_frame},
                    daemon=True,
                ).start()
                user_player = FakePlayer("vlc", "VLC Media Player", mainloop=glib_ml)
                glib_conns.append(user_player.conn)
                d5 = _track_proc(
                    subprocess.Popen(
                        [str(daemon_bin)],
                        env=env,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                    )
                )
                try:
                    wait_for_bus(bus=call_bus)
                    p5 = iface_proxy(call_bus)
                    def _want_user():
                        cur = call_json(p5, "GetState")
                        return cur if cur.get("discord_user") == expected else None

                    st5 = wait_for(
                        _want_user,
                        f"discord_user for {label}",
                        timeout=5.0,
                    )
                    assert st5["discord_user"] == expected, st5
                    for conn in list(accepted5):
                        try:
                            conn.shutdown(socket.SHUT_RDWR)
                        except OSError:
                            pass
                        conn.close()
                    sock5.close()
                    sock5 = None
                    wait_for(
                        lambda: call_json(p5, "GetState").get("discord_user") is None,
                        f"discord_user cleared after close for {label}",
                        timeout=5.0,
                    )
                finally:
                    _stop_proc(d5)
                    if sock5 is not None:
                        sock5.close()
                    sock_path.unlink(missing_ok=True)
                    user_player.close()
            print("PASS: GetState discord_user from READY and cleared on disconnect")
    finally:
        if call_bus is not None:
            call_bus.close()
        loop.quit()
        glib_thread.join(timeout=5)
        if signal_bus is not None:
            signal_bus.close()
        for gc in glib_conns:
            try:
                gc.close()
            except Exception:
                pass
        lostbus_thread.join(timeout=15)
        _cleanup_all()
    if lostbus_err:
        raise lostbus_err[0]


def s_ok(st):
    return st["discord_connected"] and st["activities"]


if __name__ == "__main__":
    main()
