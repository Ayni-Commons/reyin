#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
# SPDX-License-Identifier: MIT OR Apache-2.0
"""Virtual-printer harness: print from the web or desktop editor to a simulated printer
and keep what it printed as PNG files, with no fake printer in the editor.

Two routes, both through a separate process on this computer's loopback:

- Web: `reyin-server --serve 127.0.0.1:PORT --allow-origin ORIGIN --dump DIR`. Type the
  server address under "Advanced: print through a server" on the Print screen. The origin
  must be the editor's own: `*` is refused (any web page could then write files).
- Desktop: `reyin-sim --emulator zpl|tspl --listen 127.0.0.1:PORT --dump DIR`, reached
  through the editor's ordinary network-printer path. The desktop editor finds network
  printers by mDNS only, so `desktop-home` writes a throwaway home folder whose saved
  printers point at the simulators, and prints the line that starts the editor on it: HOME
  (macOS), XDG_DATA_HOME, XDG_CONFIG_HOME and XDG_CACHE_HOME (Linux) and REYIN_DATA_DIR (the
  background service; both) all point inside that folder, so the editor reads and writes no
  real settings and reaches no real print queue. Nothing is written to the real home folder.

Check a printed page against `reyin render` of the same label with
`reyin-sim --compare PAGE.png RENDER.png` (exit 0 equal, 1 not equal, 2 could not compare).

Usage:
  python3 -I scripts/virtual-printer.py desktop-home [HOME] [--zpl PORT] [--tspl PORT]
  python3 -I scripts/virtual-printer.py run --bin DIR [--dump DIR]
        [--web-origin ORIGIN] [--web-port 8632] [--zpl 9100] [--tspl 9101]

Without HOME or --dump a new private folder (0700) is made under the system's temporary
folder and its path printed. A folder you name must be yours and not writable by others;
the HOME folder must be empty. `run` starts the server and both simulators, prints what to
type or launch, and stops them all on Ctrl-C, SIGTERM or SIGHUP, or as soon as one of them
exits. Dumps go to DIR/web, DIR/zpl and DIR/tspl; the simulator folders (zpl, tspl) must
hold no pages yet.
"""

import argparse
import json
import os
import pathlib
import shlex
import signal
import stat
import subprocess
import sys
import tempfile
import time

FIELD = "\x1f"

# The simulated printers the desktop route offers: emulator -> (device profile, nickname).
DESKTOP_PRINTERS = {
    "zpl": ("zebra-zd421-203", "Virtual ZPL printer (reyin-sim)"),
    "tspl": ("generic-tspl-203", "Virtual TSPL printer (reyin-sim)"),
}

# How long a child gets to stop after SIGTERM before it is killed.
STOP_GRACE_SECONDS = 5


def choice_for(port, profile):
    """The Print screen's stored choice for a network printer at 127.0.0.1:PORT."""
    address = f"127.0.0.1:{port}"
    return f"n|tcp:{address}{FIELD}tcp{FIELD}{address}{FIELD}{profile}"


def key_for(port, profile):
    """The key the editor files a printer's settings under (id@profile)."""
    return f"tcp:127.0.0.1:{port}@{profile}"


def desktop_settings(ports):
    """The two settings files: the saved printers list and the printer used last."""
    printers = []
    for emulator, port in ports:
        profile, nickname = DESKTOP_PRINTERS[emulator]
        printers.append(
            {
                "key": key_for(port, profile),
                "name": "",
                "nickname": nickname,
                "choice": choice_for(port, profile),
                "feed": "",
                "right": "",
                "down": "",
            }
        )
    listing = {"version": 2, "printers": printers, "default": ""}
    return json.dumps(listing), printers[0]["choice"]


def check_port(value):
    port = int(value)
    if not 1 <= port <= 65535:
        raise argparse.ArgumentTypeError("a port is 1 to 65535")
    return port


def private_folder(path, prefix):
    """The folder to use: a new private temporary one when `path` is None; otherwise `path`,
    created 0700 when missing, refused when it is not a real folder of this user or others
    can write to it."""
    if path is None:
        return pathlib.Path(tempfile.mkdtemp(prefix=prefix)).resolve()
    folder = pathlib.Path(path)
    if not folder.exists() and not folder.is_symlink():
        folder.mkdir(mode=0o700, parents=True)
    check_private(folder)
    return folder.resolve()


def check_private(folder):
    """Exit unless `folder` is a real folder (not a link) of this user that others cannot
    write to."""
    info = os.lstat(folder)
    if not stat.S_ISDIR(info.st_mode):
        sys.exit(f"virtual-printer: {folder} is not a folder (a link is refused)")
    if hasattr(os, "getuid") and info.st_uid != os.getuid():
        sys.exit(f"virtual-printer: {folder} belongs to another user")
    if info.st_mode & 0o022:
        sys.exit(f"virtual-printer: others can write to {folder}; use a private folder")


def launch_line(home):
    """The command that starts the desktop editor on the throwaway home (as text)."""
    variables = [("REYIN_DATA_DIR", home / "reyin-service")]
    if sys.platform != "darwin":
        variables += [
            ("XDG_DATA_HOME", home / ".local" / "share"),
            ("XDG_CONFIG_HOME", home / ".config"),
            ("XDG_CACHE_HOME", home / ".cache"),
        ]
    variables.append(("HOME", home))
    assignments = " ".join(f"{name}={shlex.quote(str(value))}" for name, value in variables)
    return f"env {assignments} <path to the editor binary>"


def desktop_home(args):
    home = private_folder(args.home, "reyin-vp-home-")
    real_home = pathlib.Path.home().resolve()
    if home == real_home or real_home.is_relative_to(home):
        sys.exit("virtual-printer: refusing to write into the real home folder")
    if any(home.iterdir()):
        sys.exit(f"virtual-printer: {home} is not empty; use a new folder")
    ports = [("zpl", args.zpl), ("tspl", args.tspl)]
    listing, last = desktop_settings(ports)
    if sys.platform == "darwin":
        data = home / "Library" / "Application Support" / "Reyin"
    else:
        data = home / ".local" / "share" / "Reyin"
    data.mkdir(mode=0o700, parents=True)
    (home / "reyin-service").mkdir(mode=0o700)
    (data / "print-printer-settings.setting").write_text(listing, encoding="utf-8")
    (data / "print-last-printer.setting").write_text(last, encoding="utf-8")
    print(f"wrote {data}")
    for emulator, port in ports:
        print(f"  {DESKTOP_PRINTERS[emulator][1]}: 127.0.0.1:{port}")
    print(f"start the editor with: {launch_line(home)}")


class Stop(Exception):
    """SIGTERM or SIGHUP arrived."""


def on_stop_signal(number, _frame):
    raise Stop(signal.Signals(number).name)


def stop_all(processes):
    """Stop every child still running: SIGTERM, a short wait, then SIGKILL."""
    for process in processes:
        if process.poll() is None:
            process.terminate()
    deadline = time.monotonic() + STOP_GRACE_SECONDS
    for process in processes:
        try:
            process.wait(timeout=max(0.0, deadline - time.monotonic()))
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def run(args):
    if args.web_origin == "*":
        sys.exit("virtual-printer: --web-origin '*' is refused: name the web editor's origin")
    binaries = pathlib.Path(args.bin)
    dump = private_folder(args.dump, "reyin-vp-dump-")
    for name in ("web", "zpl", "tspl"):
        if (dump / name).exists() or (dump / name).is_symlink():
            check_private(dump / name)
    commands = []
    if args.web_origin:
        commands.append(
            [
                str(binaries / "reyin-server"),
                "--serve",
                f"127.0.0.1:{args.web_port}",
                "--allow-origin",
                args.web_origin,
                "--dump",
                str(dump / "web"),
            ]
        )
    for emulator, port in (("zpl", args.zpl), ("tspl", args.tspl)):
        commands.append(
            [
                str(binaries / "reyin-sim"),
                "--emulator",
                emulator,
                "--listen",
                f"127.0.0.1:{port}",
                "--dump",
                str(dump / emulator),
            ]
        )
    signal.signal(signal.SIGTERM, on_stop_signal)
    if hasattr(signal, "SIGHUP"):
        signal.signal(signal.SIGHUP, on_stop_signal)
    processes = []
    status = 0
    try:
        for command in commands:
            processes.append(subprocess.Popen(command))
        if args.web_origin:
            print(f"web: Print screen, Advanced, server address http://127.0.0.1:{args.web_port}")
        print(f"pages are written under {dump}; Ctrl-C stops")
        while True:
            for process, command in zip(processes, commands):
                code = process.poll()
                if code is not None:
                    print(
                        f"virtual-printer: {pathlib.Path(command[0]).name} exited ({code}); "
                        "stopping the others",
                        file=sys.stderr,
                    )
                    status = 1
                    return status
            time.sleep(0.2)
    except (KeyboardInterrupt, Stop):
        return status
    except OSError as error:
        print(f"virtual-printer: cannot start: {error}", file=sys.stderr)
        return 1
    finally:
        stop_all(processes)


def main():
    parser = argparse.ArgumentParser(description="Virtual-printer harness")
    commands = parser.add_subparsers(dest="command", required=True)
    home = commands.add_parser("desktop-home", help="write a throwaway HOME for the desktop editor")
    home.add_argument("home", nargs="?", help="an empty folder (default: a new private one)")
    home.add_argument("--zpl", type=check_port, default=9100)
    home.add_argument("--tspl", type=check_port, default=9101)
    start = commands.add_parser("run", help="start the print server and the simulators")
    start.add_argument("--bin", required=True, help="folder with reyin-server and reyin-sim")
    start.add_argument("--dump", help="where pages go (default: a new private folder)")
    start.add_argument("--web-origin", help="the web editor's origin, e.g. http://127.0.0.1:8090")
    start.add_argument("--web-port", type=check_port, default=8632)
    start.add_argument("--zpl", type=check_port, default=9100)
    start.add_argument("--tspl", type=check_port, default=9101)
    args = parser.parse_args()
    if args.command == "desktop-home":
        desktop_home(args)
    else:
        sys.exit(run(args))


if __name__ == "__main__":
    os.umask(0o077)
    main()
