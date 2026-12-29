#!/usr/bin/env python3
"""Open one big folder in a file manager and measure it.

  scripts/bench-folder.py quack {}
  scripts/bench-folder.py --gpu /dev/dri/renderD128 --runs 5 target/release/quack {}

{} becomes a folder with 100,000 empty files, made on the first run. The program
opens in an invisible sway, with an empty home and its own D-Bus, so your desktop
and your settings stay out of it. One launch before the first run fills caches that
only an empty home lacks. The method is the one Flea publishes in its
docs/benchmarks.md:

  window   from launch until the compositor lists the window
  ready    from launch until the last CPU tick before 500 ms without one
  memory   highest PSS of the program and the processes it started
  cpu      CPU time those processes spent until ready

Unlike Flea's, this one keeps the folder in the disk cache, since emptying it needs root.
Without --gpu everything is drawn by the CPU, which costs time and memory.
Needs sway and dbus-daemon.

The table on the site is from 29 December 2026, each program in the view it opens with:
Quack 0.1.2, Flea 0.6.1, Strata 1.5.1, Nautilus 51.2, Dolphin 26.12, Thunar 4.20.11 and
PCManFM 1.4.0. Three runs each, with --gpu.
"""

import argparse
import ctypes
import json
import os
import pathlib
import select
import signal
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import time

QUIET = 0.5
LIMIT = 120.0
TICK = os.sysconf("SC_CLK_TCK")
MESA = "/usr/share/glvnd/egl_vendor.d/50_mesa.json"
PR_SET_CHILD_SUBREAPER = 36


def make_folder(folder, count):
    """Make the folder once. One that already exists is only read."""
    if folder.exists():
        found = sum(1 for _ in os.scandir(folder))
        if found != count:
            sys.exit(f"{folder} has {found} files, not {count}: choose another --folder")
        return
    partial = folder.with_name(folder.name + ".partial")
    partial.mkdir(parents=True)
    for number in range(1, count + 1):
        os.close(os.open(partial / f"file-{number:06}.txt", os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644))
    partial.rename(folder)


def wait_for(find, what, seconds=10):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if found := find():
            return found
        time.sleep(0.02)
    sys.exit(f"{what} did not start")


class Desktop:
    """An invisible sway and a private D-Bus. Nothing reaches the real session."""

    def __init__(self, root, home, gpu):
        self.runtime = root / "run"
        self.runtime.mkdir(mode=0o700)
        config = root / "sway.conf"
        config.write_text("output HEADLESS-1 resolution 1440x900 scale 1\ndefault_border none\nxwayland disable\n")
        self.env = {
            "PATH": os.environ["PATH"],
            "LANG": "C.UTF-8",
            "HOME": str(home),
            "XDG_RUNTIME_DIR": str(self.runtime),
            "XDG_SESSION_TYPE": "wayland",
        }
        if os.path.exists(MESA):
            self.env |= {"__EGL_VENDOR_LIBRARY_FILENAMES": MESA, "__GLX_VENDOR_LIBRARY_NAME": "mesa"}
        if not gpu:
            self.env["LIBGL_ALWAYS_SOFTWARE"] = "1"
        drawing = {"WLR_RENDERER": "gles2", "WLR_RENDER_DRM_DEVICE": gpu} if gpu else {"WLR_RENDERER": "pixman"}
        self.log = open(root / "desktop.log", "wb")
        self.sway = subprocess.Popen(
            ["sway", "-c", str(config)],
            env=self.env | drawing | {"WLR_BACKENDS": "headless", "WLR_LIBINPUT_NO_DEVICES": "1"},
            stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log, start_new_session=True,
        )
        self.ipc = wait_for(lambda: next(self.runtime.glob("sway-ipc.*.sock"), None), "sway")
        self.display = wait_for(
            lambda: next((p for p in self.runtime.glob("wayland-*") if p.suffix != ".lock"), None), "Wayland")
        bus = self.runtime / "bus"
        self.bus = subprocess.Popen(
            ["dbus-daemon", "--session", "--nofork", f"--address=unix:path={bus}"],
            env=self.env | {"WAYLAND_DISPLAY": self.display.name},
            stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log, start_new_session=True,
        )
        wait_for(bus.exists, "D-Bus")
        self.env |= {
            "WAYLAND_DISPLAY": self.display.name,
            "DBUS_SESSION_BUS_ADDRESS": f"unix:path={bus}",
            "GDK_BACKEND": "wayland",
            "QT_QPA_PLATFORM": "wayland",
        }

    def window_events(self):
        events = socket.socket(socket.AF_UNIX)
        events.connect(str(self.ipc))
        body = b'["window"]'
        events.sendall(b"i3-ipc" + struct.pack("=II", len(body), 2) + body)
        read_message(events)
        return events

    def stop(self):
        for process in (self.bus, self.sway):
            end(process)
        self.log.close()


def read_message(sock):
    def exactly(size):
        data = b""
        while len(data) < size:
            piece = sock.recv(size - len(data))
            if not piece:
                sys.exit("sway stopped")
            data += piece
        return data

    size, _ = struct.unpack("=II", exactly(14)[6:])
    return json.loads(exactly(size))


def end(process):
    for sign in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(process.pid, sign)
            process.wait(3)
        except (ProcessLookupError, subprocess.TimeoutExpired):
            pass


def children(pid):
    found = []
    for path in pathlib.Path(f"/proc/{pid}/task").glob("*/children"):
        try:
            found += map(int, path.read_text().split())
        except OSError:
            pass
    return found


def started_by_program(desktop):
    """Orphans land on us (we are the subreaper), so nothing it starts gets away."""
    todo = [pid for pid in children(os.getpid()) if pid not in (desktop.sway.pid, desktop.bus.pid)]
    found = []
    while todo:
        found.append(todo.pop())
        todo += children(found[-1])
    return found


def cpu_ticks(pid):
    try:
        fields = pathlib.Path(f"/proc/{pid}/stat").read_text().rpartition(")")[2].split()
    except OSError:
        return 0
    return sum(map(int, fields[11:15]))


def pss_kib(pid):
    try:
        for line in pathlib.Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
            if line.startswith("Pss:"):
                return int(line.split()[1])
    except OSError:
        pass
    return 0


def gpu_kib(pids):
    """Memory the GPU driver holds for the program. PSS does not see it."""
    clients = {}
    for pid in pids:
        for path in pathlib.Path(f"/proc/{pid}/fdinfo").glob("*"):
            try:
                info = dict(line.split(":", 1) for line in path.read_text().splitlines() if ":" in line)
            except OSError:
                continue
            if client := info.get("drm-client-id"):
                clients[client.strip()] = sum(
                    int(value.split()[0]) // (1 if "KiB" in value else 1024)
                    for key, value in info.items() if key.startswith("drm-resident-"))
    return sum(clients.values())


def measure(command, folder, home, gpu):
    with tempfile.TemporaryDirectory(prefix="bench-folder-", ignore_cleanup_errors=True) as root:
        desktop = Desktop(pathlib.Path(root), home, gpu)
        events = desktop.window_events()
        with open(pathlib.Path(root) / "program.log", "wb") as log:
            start = time.monotonic()
            program = subprocess.Popen(
                [part.replace("{}", str(folder)) for part in command], env=desktop.env, cwd=home,
                stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True,
            )
        try:
            window, ticks, last, peak, next_look = None, 0, start, 0, start
            while True:
                if select.select([events], [], [], 0.01)[0] and read_message(events).get("change") == "new":
                    window = window or time.monotonic() - start
                now = time.monotonic()
                pids = started_by_program(desktop)
                if program.poll() is not None and not pids:
                    sys.exit(f"{command[0]} closed by itself:\n{(pathlib.Path(root) / 'program.log').read_text()[-2000:]}")
                if (total := sum(map(cpu_ticks, pids))) != ticks:
                    ticks, last = total, now
                if now >= next_look:
                    peak, next_look = max(peak, sum(map(pss_kib, pids))), now + 0.05
                if window and now - last >= QUIET:
                    break
                if now - start > LIMIT:
                    sys.exit(f"{command[0]} was still busy after {LIMIT:.0f} s")
            return {
                "window_ms": round(window * 1000),
                "ready_ms": round(max(last - start, window) * 1000),
                "memory_mib": round(peak / 1024, 1),
                "gpu_mib": round(gpu_kib(pids) / 1024, 1),
                "cpu_s": round(ticks / TICK, 2),
            }
        finally:
            events.close()
            end(program)
            for pid in started_by_program(desktop):
                os.kill(pid, signal.SIGKILL)
            desktop.stop()


def main():
    cache = pathlib.Path(os.environ.get("XDG_CACHE_HOME") or pathlib.Path.home() / ".cache")
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--files", type=int, default=100_000)
    parser.add_argument("--folder", type=pathlib.Path, help="default: ~/.cache/bench-folder/<files>")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--gpu", metavar="/dev/dri/renderD128", help="draw with this GPU")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.command:
        parser.error("say which program to open, like: quack {}")
    folder = (args.folder or cache / "bench-folder" / str(args.files)).absolute()
    make_folder(folder, args.files)
    ctypes.CDLL(None).prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0)

    runs = []
    with tempfile.TemporaryDirectory(prefix="bench-home-", ignore_cleanup_errors=True) as home:
        for number in range(args.runs + 1):
            result = measure(args.command, folder, home, args.gpu)
            print(f"{f'run {number}' if number else 'warm-up'}  load {os.getloadavg()[0]:.1f}  {json.dumps(result)}", file=sys.stderr)
            if number:
                runs.append(result)
    print(json.dumps({key: statistics.median(run[key] for run in runs) for key in runs[0]}))


if __name__ == "__main__":
    main()
