#!/usr/bin/env python3
"""Drives the real Otter window for tests: an MCP server (stdio) and a scripted smoke test.

Otter runs on its own virtual X screen (Xvfb) with fake pens in a temp folder, a local catalog
server and a dead proxy for everything else, so it never sees the user's pens or the internet.
Widgets are found through the window's accessibility tree (AT-SPI on a private D-Bus); the
Windows build under Wine has none there, so for it text is found with tesseract OCR.

    otter_gui_mcp.py                 MCP server on stdin/stdout (see .mcp.json)
    otter_gui_mcp.py smoke [linux|windows|all] [--out DIR] [--bin PATH] [--record]

Needs: Xvfb, xdotool, ImageMagick, dbus, at-spi2-core, python-gobject (system python3),
tesseract with German data, and wine for the Windows build.
"""

import base64
import concurrent.futures
import fcntl
import hashlib
import http.server
import json
import os
import re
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

ROOT = Path(__file__).resolve().parents[2]
TREE = Path(__file__).resolve().parent / "atspi_tree.py"
SYS_PY = "/usr/bin/python3"
MAGICK = "magick" if shutil.which("magick") else "convert"  # ImageMagick 7, else 6
BINS = {
    "linux": [ROOT / "target/debug/otter", ROOT / "target/release/otter"],
    "windows": [ROOT / "target/x86_64-pc-windows-gnu/debug/otter.exe",
                ROOT / "target/x86_64-pc-windows-gnu/release/otter.exe"],
}
SIZE = (1400, 900)


# ------------------------------------------------------------------ fixture

def gme(pid, date):
    b = bytearray(4096)
    b[0x14:0x18] = struct.pack("<I", pid)
    h = f"1CHOMPTECH DATA FORMAT CopyRight 2009 Ver2.10.0901{date}GERMAN".encode()
    b[0x20:0x20 + len(h)] = h
    return bytes(b) + struct.pack("<I", sum(b) & 0xFFFFFFFF)


def tiptoi_log(serial, fw, lang, build):
    return b"".join(v.encode().ljust(16, b"\xff") for v in (serial, fw, lang, build))


class Files(http.server.BaseHTTPRequestHandler):
    files = {}

    def do_GET(self):
        body = self.files.get(self.path)
        if body is None:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_HEAD(self):
        body = self.files.get(self.path)
        self.send_response(200 if body is not None else 404)
        self.send_header("Content-Length", str(len(body or b"")))
        self.end_headers()

    def log_message(self, *a):
        pass


class Fixture:
    """Temp folder with OTTER_HOME, fake pens and a catalog server on 127.0.0.1."""

    def __init__(self, pens=("tiptoi", "bookii")):
        self.dir = Path(tempfile.mkdtemp(prefix="otter-gui-"))
        handler = type("H", (Files,), {"files": {}})
        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        base = f"http://127.0.0.1:{self.httpd.server_port}"
        titles = [(57, "20141105", "Weltkarte"), (68, "20190101", "QuizSport"),
                  (901, "20220202", "Grimms_Märchen"), (810, "20201010", "WWW_Wald")]
        rows = "".join(f"{i},{d},{base}/{i}.gme,{n}\r\n" for i, d, n in titles)
        csv = ("CSV file version,Firmware version,Firmware checksum,Firmware download address\r\n"
               f"26092403,6GE027,0,{base}/Update6E.upd\r\n"
               "Items._id,Items._version,Items._url,Items._fileName\r\n" + rows)
        handler.files["/tiptoi.csv"] = csv.encode("latin-1")
        # Service page lists Weltkarte as article 00057; its cover is solid magenta (see cover_pixels).
        handler.files["/portal.html"] = b'<a href="http://x/tiptoi_Audiodateien/W/Weltkarte_00057">Weltkarte</a>'
        handler.files["/covers/00057.jpg"] = subprocess.run(
            [MAGICK, "-size", "520x445", "xc:#ff00ff", "jpg:-"], capture_output=True, check=True).stdout
        for i, d, _ in titles:
            handler.files[f"/{i}.gme"] = gme(i, d)
        self.base = base
        self.pens = {}
        if "tiptoi" in pens:
            p = self.dir / "tiptoi"
            p.mkdir()
            (p / ".tiptoi.log").write_bytes(tiptoi_log("SER00001", "6GE020", "GERMAN", "3202N"))
            (p / "Weltkarte.gme").write_bytes(gme(57, "20130417"))
            (p / "QuizSport.gme").write_bytes(gme(68, "20190101"))
            self.pens["tiptoi"] = p
        if "bookii" in pens:
            p = self.dir / "PEN"
            (p / "configure").mkdir(parents=True)
            (p / "book").mkdir()
            (p / "configure/settings.ini").write_text("firmwareVersion=12\r\nImageVersion=7\r\nPenId=TEST01\r\n")
            for mid, name in (("09540", "Drachen"), ("01234", "Bauernhof")):
                (p / f"book/{mid}_de.kii").write_bytes(b"\x01" * 2048)
                (p / f"book/{mid}_de.txt").write_text(f"Name: {name}\r\nPublisher: Test\r\nBook Version: 3\r\n")
            self.pens["bookii"] = p
        cache = self.dir / "home/cache"
        cache.mkdir(parents=True)
        media = lambda mid, t: {"mid": mid, "title": t, "bookAreaCode": "de",
                                "publisher": {"publisherId": 1, "name": "Test"}}
        (cache / "catalog.json").write_text(json.dumps(
            [{"9540": 5, "7777": 2}, [media(9540, "Drachen"), media(7777, "Ritterburg")]]))

    def config(self, language, store, win):
        conf = self.dir / "home/config"
        conf.mkdir(parents=True, exist_ok=True)
        (conf / "config.json").write_text(json.dumps({
            "update_url": "", "auto_check_app_update": False, "auto_sync_on_connect": False,
            "connections": 4, "parallel": 2, "keep_cache": True, "include_software_updates": True,
            "include_kondoo": False, "error_reports": False,
            "recordings_dir": winpath(self.dir / "recordings", win),
            "always_backup_recordings": False, "recordings_backup_made": False,
            "store": store, "tiptoi_pen": None,
            "tiptoi_backup_dir": winpath(self.dir / "backups", win), "language": language,
        }, indent=2))

    def env(self, win):
        sep = ";" if win else ":"
        e = {
            "OTTER_HOME": winpath(self.dir / "home", win),
            "OTTER_NO_AUTOMOUNT": "1",
            "OTTER_MOUNTS": sep.join(winpath(p, win) for p in self.pens.values()),
            "OTTER_TIPTOI_CATALOG_URL": f"{self.base}/tiptoi.csv",
            "OTTER_TIPTOI_PORTAL_URL": f"{self.base}/portal.html",
            "OTTER_TIPTOI_COVER_URL": f"{self.base}/covers",
            "NO_PROXY": "127.0.0.1,localhost", "no_proxy": "127.0.0.1,localhost",
        }
        for v in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"):
            e[v] = "http://127.0.0.1:9"
        return e

    def files(self, pen):
        root = self.pens[pen]
        out = []
        for f in sorted(root.rglob("*")):
            if f.is_file():
                b = f.read_bytes()
                date = re.search(rb"0901(\d{8})", b[:0x100])
                out.append({"file": str(f.relative_to(root)), "size": len(b),
                            "sha256": hashlib.sha256(b).hexdigest()[:16],
                            "gme_date": date.group(1).decode() if date else None})
        return out

    def close(self):
        self.httpd.shutdown()
        shutil.rmtree(self.dir, ignore_errors=True)


def winpath(p, win):
    return "Z:" + str(p).replace("/", "\\") if win else str(p)


# ------------------------------------------------------------------ session

class Session:
    def __init__(self):
        self.xvfb = self.app = self.fx = None
        self.display = None
        self.log = None
        self.env = {}
        self.helpers = []
        self.dbus_pid = None
        self.has_tree = False
        self.recorder = None
        self.record_to = None
        self.shots = Path(tempfile.mkdtemp(prefix="otter-shots-"))
        self.n = 0
        self._ocr_cache = (0.0, [])

    def run(self, *cmd, check=True, **kw):
        return subprocess.run(cmd, env=self.env, check=check, capture_output=True, text=True, **kw)

    def _a11y_socket_alive(self, addr):
        if not addr.startswith("unix:path="):
            return False
        sock_path = addr.split("=", 1)[1].split(",", 1)[0]
        try:
            with socket.socket(socket.AF_UNIX) as u:
                u.connect(sock_path)
            return True
        except OSError:
            return False

    def start_a11y(self):
        """Private session bus with the AT-SPI bus and registry, accessibility switched on."""
        out = subprocess.run(["dbus-launch", "--sh-syntax"], env=self.env, capture_output=True, text=True).stdout
        for k in ("DBUS_SESSION_BUS_ADDRESS", "DBUS_SESSION_BUS_PID"):
            m = re.search(rf"{k}='?([^';]+)", out)
            if m:
                self.env[k] = m.group(1)
        self.dbus_pid = int(self.env.get("DBUS_SESSION_BUS_PID", 0)) or None
        launcher = None
        for exe in ("/usr/lib/at-spi-bus-launcher", "/usr/libexec/at-spi-bus-launcher"):
            if Path(exe).exists():
                launcher = subprocess.Popen([exe, "--launch-immediately"], env=self.env,
                                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                self.helpers.append(launcher)
                break
        addr = ""
        if launcher:
            end = time.time() + 1.5
            while time.time() < end and launcher.poll() is None:
                r = self.run("dbus-send", "--session", "--print-reply", "--dest=org.a11y.Bus",
                             "/org/a11y/bus", "org.a11y.Bus.GetAddress", check=False)
                m = re.search(r'string "([^"]+)"', r.stdout)
                if m:
                    addr = m.group(1)
                    break
                time.sleep(0.1)
        if not launcher or launcher.poll() is not None or not self._a11y_socket_alive(addr):
            if launcher and launcher.poll() is None:
                launcher.terminate()
                launcher.wait()
                self.helpers.remove(launcher)
            sock = Path(self.env["XDG_RUNTIME_DIR"]) / "at-spi-bus"
            sock.unlink(missing_ok=True)
            addr = f"unix:path={sock}"
            cfg = next((p for p in ("/usr/share/defaults/at-spi2/accessibility.conf",
                                    "/etc/at-spi2/accessibility.conf") if Path(p).exists()), None)
            bus_cmd = ["dbus-daemon", f"--config-file={cfg}" if cfg else "--session",
                       "--nofork", f"--address={addr}"]
            self.helpers.append(subprocess.Popen(bus_cmd, env=self.env,
                                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
            end = time.time() + 1.0
            while time.time() < end and not sock.exists():
                time.sleep(0.05)
            if Path(SYS_PY).exists():
                self.helpers.append(subprocess.Popen([SYS_PY, str(TREE), "--bus", addr], env=self.env,
                                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
                end = time.time() + 1.0
                while time.time() < end:
                    r = self.run("dbus-send", "--session", "--print-reply", "--dest=org.a11y.Bus",
                                 "/org/a11y/bus", "org.a11y.Bus.GetAddress", check=False)
                    if "string" in r.stdout:
                        break
                    time.sleep(0.05)
        self.env["AT_SPI_BUS_ADDRESS"] = addr
        for exe in ("/usr/lib/at-spi2-registryd", "/usr/libexec/at-spi2-registryd",
                    "/usr/lib/at-spi2-core/at-spi2-registryd"):
            if Path(exe).exists():
                self.helpers.append(subprocess.Popen([exe], env=self.env,
                                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
                break
        self.run("dbus-send", "--session", "--print-reply", "--dest=org.a11y.Bus", "/org/a11y/bus",
                 "org.freedesktop.DBus.Properties.Set", "string:org.a11y.Status", "string:IsEnabled",
                 "variant:boolean:true", check=False)

    def tree(self):
        """Labelled widgets on screen from AT-SPI: [{role, name, x, y, w, h}]; [] if unavailable."""
        if not Path(SYS_PY).exists():
            return []
        r = self.run(SYS_PY, str(TREE), "", check=False, timeout=20)
        try:
            return json.loads(r.stdout or "[]")
        except json.JSONDecodeError:
            return []

    def launch(self, platform="linux", scenario="both", language="de", store="tiptoi", binary=None):
        self.stop()
        win = platform == "windows"
        exe = Path(binary).resolve() if binary else next((b for b in BINS[platform] if b.exists()), None)
        if not exe or not exe.exists():
            raise RuntimeError(f"no {platform} build found; build it first (cargo build"
                               + (" --target x86_64-pc-windows-gnu)" if win else ")"))
        pens = {"both": ("tiptoi", "bookii"), "tiptoi": ("tiptoi",), "bookii": ("bookii",), "none": ()}[scenario]
        self.fx = Fixture(pens)
        self.fx.config(language, store, win)
        with open("/tmp/otter-xvfb.lock", "w") as lf:
            fcntl.flock(lf, fcntl.LOCK_EX)
            n = next((i for i in range(91, 160)
                      if not Path(f"/tmp/.X11-unix/X{i}").exists() and not Path(f"/tmp/.X{i}-lock").exists()), None)
            if n is None:
                raise RuntimeError("no free X display")
            self.display = f":{n}"
            self.xvfb = subprocess.Popen(
                ["Xvfb", self.display, "-screen", "0", f"{SIZE[0]}x{SIZE[1]}x24", "-nolisten", "tcp"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            for _ in range(60):
                if Path(f"/tmp/.X11-unix/X{n}").exists() or self.xvfb.poll() is not None:
                    break
                time.sleep(0.05)
            if self.xvfb.poll() is not None:
                raise RuntimeError(f"Xvfb failed on {self.display}")
        if self.record_to and shutil.which("ffmpeg"):
            self.recorder = subprocess.Popen(
                ["ffmpeg", "-loglevel", "error", "-y", "-f", "x11grab", "-framerate", "8",
                 "-video_size", f"{SIZE[0]}x{SIZE[1]}", "-i", self.display, "-pix_fmt", "yuv420p",
                 "-vf", "crop=1296:860:0:0", str(self.record_to)],
                stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        drop = ("WAYLAND_DISPLAY", "XDG_SESSION_TYPE", "DBUS_SESSION_BUS_ADDRESS", "AT_SPI_BUS_ADDRESS", "NO_AT_BRIDGE")
        self.env = {k: v for k, v in os.environ.items() if k not in drop}
        self.env["DISPLAY"] = self.display
        xdg_data = self.fx.dir / "xdg-data"
        xdg_cache = self.fx.dir / "xdg-cache"
        xdg_run = self.fx.dir / "xdg-run"
        for d, mode in ((xdg_data, 0o755), (xdg_cache, 0o755), (xdg_run, 0o700)):
            d.mkdir(parents=True, exist_ok=True)
            os.chmod(d, mode)
        self.env.update(XDG_DATA_HOME=str(xdg_data), XDG_CACHE_HOME=str(xdg_cache), XDG_RUNTIME_DIR=str(xdg_run))
        if not win:
            self.start_a11y()
        env = dict(self.env, LIBGL_ALWAYS_SOFTWARE="1", RUST_BACKTRACE="1", **self.fx.env(win))
        # AppImage runs without FUSE and past AppImageLauncher, which would move and integrate it.
        env["APPIMAGELAUNCHER_DISABLE"] = "1"
        if exe.name.lower().endswith(".appimage"):
            env["APPIMAGE_EXTRACT_AND_RUN"] = "1"
        cmd = [str(exe)]
        if win:
            prefix = Path(os.environ.get("OTTER_GUI_WINEPREFIX") or Path.home() / ".cache/otter-gui-mcp/wine")
            prefix.mkdir(parents=True, exist_ok=True)
            env.update(WINEPREFIX=str(prefix), WINEDEBUG="-all", WINEDLLOVERRIDES="winemenubuilder.exe=d")
            cmd = ["wine", str(exe)]
        self.log = open(self.fx.dir / "app.log", "w")
        self.app = subprocess.Popen(cmd, env=env, stdout=self.log, stderr=subprocess.STDOUT,
                                    cwd=self.fx.dir, start_new_session=True)
        deadline = time.time() + (180 if win else 60)
        while time.time() < deadline:
            if self.app.poll() is not None:
                raise RuntimeError(f"Otter exited ({self.app.returncode}):\n{self.app_log()}")
            if self.run("xdotool", "search", "--name", "Project Otter", check=False).stdout.strip():
                break
            time.sleep(0.5)
        else:
            raise RuntimeError(f"no Otter window after {int(deadline)}s:\n{self.app_log()}")
        self.has_tree = False
        if not win:
            for _ in range(15):
                if self.tree():
                    self.has_tree = True
                    break
                time.sleep(0.2)
        return {"accessibility": self.has_tree, "display": self.display, "exe": str(exe), "fixture": str(self.fx.dir),
                "pens": {k: str(v) for k, v in self.fx.pens.items()}}

    def entry_role(self):
        roles = {n["role"] for n in self.tree()}
        return next((r for r in ("entry", "text", "password text") if r in roles), "entry")

    def need(self):
        if not self.app or self.app.poll() is not None:
            raise RuntimeError("Otter is not running; call launch first" + (f"\n{self.app_log()}" if self.fx else ""))

    def app_log(self, lines=40):
        """The start of Otter's output (where its error message is) and the last lines."""
        try:
            all_lines = (self.fx.dir / "app.log").read_text(errors="replace").splitlines()
        except OSError:
            return ""
        if len(all_lines) <= lines:
            return "\n".join(all_lines)
        return "\n".join(all_lines[:15] + ["..."] + all_lines[-(lines - 15):])

    def screenshot(self, name=None):
        self.need()
        self.n += 1
        path = self.shots / f"{self.n:02d}-{name or 'shot'}.png"
        self.run("import", "-window", "root", str(path))
        return path

    def ocr(self):
        """Words on screen by OCR: [{text, x, y, w, h, line}] in screen pixels. Three passes, merged:
        background removed (text on coloured buttons and pills), plain grayscale, and adaptive
        threshold (low-contrast text on the selected nav item)."""
        if time.monotonic() - self._ocr_cache[0] < 0.45:
            return self._ocr_cache[1]
        shot = self.screenshot("ocr")
        passes = [
            ("bg", 3, ["-resize", "300%", "-colorspace", "Gray", "(", "+clone", "-statistic", "Median", "15x15", ")",
                       "-compose", "difference", "-composite", "-normalize", "-negate"]),
            ("gray", 2, ["-colorspace", "Gray", "-negate", "-resize", "200%"]),
            ("lat", 3, ["-resize", "300%", "-colorspace", "Gray", "-negate", "-lat", "45x45-5%"]),
        ]

        def run_pass(spec):
            name, scale, args = spec
            p1 = subprocess.Popen([MAGICK, str(shot), *args, "pgm:-"],
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            p2 = subprocess.Popen(["tesseract", "stdin", "-", "-l", "deu", "--psm", "11", "tsv"],
                                  stdin=p1.stdout, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
            p1.stdout.close()
            tsv = p2.communicate()[0]
            if p1.wait() != 0:
                raise RuntimeError(f"{MAGICK} failed for OCR pass {name}")
            return name, scale, tsv

        words = []
        try:
            with concurrent.futures.ThreadPoolExecutor(len(passes)) as ex:
                results = list(ex.map(run_pass, passes))
        finally:
            shot.unlink(missing_ok=True)
        for name, scale, tsv in results:
            for row in tsv.splitlines()[1:]:
                c = row.split("\t")
                if len(c) != 12 or not c[11].strip() or float(c[10]) < 30:
                    continue
                words.append({"text": c[11].strip(), "x": int(c[6]) // scale, "y": int(c[7]) // scale,
                              "w": int(c[8]) // scale, "h": int(c[9]) // scale, "line": (name, c[2], c[3], c[4])})
        self._ocr_cache = (time.monotonic(), words)
        return words

    def find(self, text, nth=0, role=None):
        """Centre of the nth on-screen widget showing `text` (or of the given role): exact label
        before case-insensitive before contained. Without an accessibility tree, OCR."""
        nodes = self.tree()
        if nodes or role:
            fold = lambda v: re.sub(r"\s+", " ", v).strip().lower()
            if role:
                hits = [n for n in nodes if n["role"] == role]
            else:
                hits = ([n for n in nodes if n["name"].strip() == text]
                        or [n for n in nodes if fold(n["name"]) == fold(text)]
                        or [n for n in nodes if fold(text) in fold(n["name"])])
                hits.sort(key=lambda n: n["role"] != "button")
            if len(hits) > nth:
                n = hits[nth]
                return n["x"] + n["w"] // 2, n["y"] + n["h"] // 2
            return None
        return self.find_ocr(text, nth)

    def find_ocr(self, text, nth=0):
        """Like find, by OCR: case-sensitive before not, and text standing alone (a button)
        before the same words inside a longer line."""
        words = self.ocr()
        want = text.split()
        norm = lambda s, cs: re.sub(r"[^\w]", "", s if cs else s.lower())
        line_len = {}
        for w in words:
            line_len[w["line"]] = line_len.get(w["line"], 0) + 1
        for cs in (True, False):
            hits = []
            for i in range(len(words) - len(want) + 1):
                seq = words[i:i + len(want)]
                if all(norm(w["text"], cs) == norm(t, cs) for w, t in zip(seq, want)) and \
                        len({w["line"] for w in seq}) == 1:
                    x0, y0 = seq[0]["x"], min(w["y"] for w in seq)
                    x1 = seq[-1]["x"] + seq[-1]["w"]
                    y1 = max(w["y"] + w["h"] for w in seq)
                    alone = line_len[seq[0]["line"]] == len(want)
                    hits.append((not alone, ((x0 + x1) // 2, (y0 + y1) // 2)))
            # One OCR word holding the text, spaces dropped ("My pen" read as "Mypen").
            joined = norm("".join(want), cs)
            if not hits and joined:
                hits = [(True, (w["x"] + w["w"] // 2, w["y"] + w["h"] // 2)) for w in words
                        if joined in norm(w["text"], cs)]
            hits.sort(key=lambda h: h[0])
            if len(hits) > nth:
                return hits[nth][1]
        return None

    def wait_for(self, text, timeout=30, gone=False, role=None):
        end = time.time() + timeout
        delay = 0.25 if self.has_tree else 0.8
        while True:
            self.need()
            found = self.find(text, role=role)
            if (found is None) == gone:
                return found or True
            if time.time() > end:
                return False
            time.sleep(delay)

    def click(self, x=None, y=None, text=None, nth=0, role=None):
        self.need()
        if text is not None or role is not None:
            pos = self.wait_for(text, timeout=15, role=role)
            if pos and nth > 0:
                pos = self.find(text, nth, role)
            if not isinstance(pos, tuple):
                raise RuntimeError(f"{text or role!r} not on screen; seen:\n{self.screen_text()[:1500]}")
            x, y = pos
        self.run("xdotool", "mousemove", "--sync", str(x), str(y), "click", "1")
        self._ocr_cache = (0.0, [])
        time.sleep(0.35 if self.has_tree else 1.0)
        return x, y

    def type(self, text):
        self.need()
        win = self.run("xdotool", "search", "--name", "Project Otter").stdout.split()[0]
        self.run("xdotool", "windowfocus", "--sync", win, check=False)
        self.run("xdotool", "type", "--delay", "60", text)
        self._ocr_cache = (0.0, [])
        time.sleep(1)

    def key(self, keys):
        self.need()
        self.run("xdotool", "key", keys)
        self._ocr_cache = (0.0, [])
        time.sleep(0.8)

    def scroll(self, x, y, direction="down", amount=3):
        self.need()
        self.run("xdotool", "mousemove", "--sync", str(x), str(y), "click", "--repeat", str(amount),
                 "5" if direction == "down" else "4")
        self._ocr_cache = (0.0, [])
        time.sleep(0.8)

    def cover_pixels(self):
        """Pixels of the magenta test cover on screen (0 while only placeholders show)."""
        shot = self.screenshot("cover")
        out = self.run(MAGICK, str(shot), "-fuzz", "20%", "-fill", "white", "-opaque", "#ff00ff",
                       "-fill", "black", "+opaque", "white", "-format", "%[fx:mean*w*h]", "info:").stdout
        shot.unlink(missing_ok=True)
        return int(float(out or 0))

    def screen_text(self):
        nodes = self.tree()
        if nodes:
            return "\n".join(f"({n['x']},{n['y']}) {n['role']}: {n['name']}" for n in nodes)
        lines = {}
        for w in self.ocr():
            lines.setdefault(w["line"], []).append(w)
        return "\n".join(f"({ws[0]['x']},{ws[0]['y']}) " + " ".join(w["text"] for w in ws)
                         for ws in sorted(lines.values(), key=lambda ws: (ws[0]["y"], ws[0]["x"])))

    def stop(self):
        if self.app and self.app.poll() is None:
            try:
                os.killpg(self.app.pid, signal.SIGTERM)
                self.app.wait(5)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                os.killpg(self.app.pid, signal.SIGKILL)
        if self.recorder:
            try:
                self.recorder.communicate(b"q", timeout=10)
            except subprocess.TimeoutExpired:
                self.recorder.kill()
            self.recorder = None
        for h in self.helpers:
            h.terminate()
            h.wait()
        self.helpers = []
        if self.dbus_pid:
            try:
                os.kill(self.dbus_pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            self.dbus_pid = None
        if self.xvfb:
            self.xvfb.terminate()
            self.xvfb.wait()
        if self.log:
            self.log.close()
        if self.fx:
            self.fx.close()
        self.app = self.xvfb = self.fx = self.log = None
        self._ocr_cache = (0.0, [])


# ------------------------------------------------------------------ MCP

TOOLS = [
    ("launch", "Start Otter on a virtual screen with fake pens (tiptoi SER00001 with an outdated Weltkarte, "
               "BOOKii TEST01) and a local catalog. platform linux or windows (Wine).",
     {"platform": {"type": "string", "enum": ["linux", "windows"]},
      "scenario": {"type": "string", "enum": ["both", "tiptoi", "bookii", "none"]},
      "language": {"type": "string", "enum": ["de", "en"]},
      "store": {"type": "string", "enum": ["tiptoi", "bookii"]},
      "binary": {"type": "string", "description": "Path to otter or otter.exe (default: target/debug)"}}, []),
    ("screenshot", "Screenshot of the Otter window.", {}, []),
    ("read_screen", "Widgets on screen with position, role and label (accessibility tree; OCR under Wine).", {}, []),
    ("click", "Click at x,y, on a widget by its label, or on the nth widget of a role (entry = text field).",
     {"x": {"type": "integer"}, "y": {"type": "integer"}, "text": {"type": "string"},
      "role": {"type": "string"}, "nth": {"type": "integer", "description": "Which match, from 0"}}, []),
    ("type", "Type text into the focused field.", {"text": {"type": "string"}}, ["text"]),
    ("key", "Press keys, xdotool names (Return, ctrl+a, BackSpace).", {"keys": {"type": "string"}}, ["keys"]),
    ("scroll", "Scroll at x,y.", {"x": {"type": "integer"}, "y": {"type": "integer"},
                                  "direction": {"type": "string", "enum": ["up", "down"]},
                                  "amount": {"type": "integer"}}, ["x", "y"]),
    ("wait_for_text", "Wait until text is shown (or gone).",
     {"text": {"type": "string"}, "timeout": {"type": "number"}, "gone": {"type": "boolean"}}, ["text"]),
    ("pen_files", "Files on a fake pen with size, hash and .gme version date.",
     {"pen": {"type": "string", "enum": ["tiptoi", "bookii"]}}, ["pen"]),
    ("app_log", "Last lines of Otter's output.", {"lines": {"type": "integer"}}, []),
    ("cover_pixels", "How many pixels of the magenta test cover (Weltkarte) are on screen.", {}, []),
    ("stop", "Close Otter and the virtual screen.", {}, []),
]


def call(s, name, a):
    img = False
    if name == "launch":
        out = s.launch(a.get("platform", "linux"), a.get("scenario", "both"), a.get("language", "de"),
                       a.get("store", "tiptoi"), a.get("binary"))
        img = True
    elif name == "screenshot":
        out, img = "ok", True
    elif name == "read_screen":
        out = s.screen_text()
    elif name == "click":
        out = {"clicked": s.click(a.get("x"), a.get("y"), a.get("text"), a.get("nth", 0), a.get("role"))}
        img = True
    elif name == "type":
        s.type(a["text"])
        out, img = "typed", True
    elif name == "key":
        s.key(a["keys"])
        out, img = "pressed", True
    elif name == "scroll":
        s.scroll(a["x"], a["y"], a.get("direction", "down"), a.get("amount", 3))
        out, img = "scrolled", True
    elif name == "wait_for_text":
        r = s.wait_for(a["text"], a.get("timeout", 30), a.get("gone", False))
        out = {"ok": r is not False, "at": r if isinstance(r, tuple) else None}
        img = True
    elif name == "pen_files":
        out = s.fx.files(a["pen"]) if s.fx else "not launched"
    elif name == "cover_pixels":
        out = {"pixels": s.cover_pixels()}
    elif name == "app_log":
        out = s.app_log(a.get("lines", 40))
    elif name == "stop":
        s.stop()
        out = "stopped"
    else:
        raise RuntimeError(f"unknown tool {name}")
    content = [{"type": "text", "text": out if isinstance(out, str) else json.dumps(out, ensure_ascii=False)}]
    if img:
        p = s.screenshot(name)
        content.append({"type": "image", "mimeType": "image/png", "data": base64.b64encode(p.read_bytes()).decode()})
        content.append({"type": "text", "text": f"screenshot: {p}"})
    return content


def serve():
    s = Session()
    out = sys.stdout
    for line in sys.stdin:
        if not line.strip():
            continue
        msg = json.loads(line)
        mid, method, params = msg.get("id"), msg.get("method"), msg.get("params") or {}
        if mid is None:
            continue
        try:
            if method == "initialize":
                res = {"protocolVersion": params.get("protocolVersion", "2025-06-18"),
                       "capabilities": {"tools": {}},
                       "serverInfo": {"name": "otter-gui", "version": "1.0"}}
            elif method == "tools/list":
                res = {"tools": [{"name": n, "description": d,
                                  "inputSchema": {"type": "object", "properties": p, "required": r}}
                                 for n, d, p, r in TOOLS]}
            elif method == "tools/call":
                try:
                    res = {"content": call(s, params["name"], params.get("arguments") or {})}
                except Exception as e:  # reported to the client as a tool error
                    res = {"content": [{"type": "text", "text": f"error: {e}"}], "isError": True}
            elif method == "ping":
                res = {}
            else:
                out.write(json.dumps({"jsonrpc": "2.0", "id": mid,
                                      "error": {"code": -32601, "message": f"no method {method}"}}) + "\n")
                out.flush()
                continue
            out.write(json.dumps({"jsonrpc": "2.0", "id": mid, "result": res}) + "\n")
            out.flush()
        except Exception as e:
            out.write(json.dumps({"jsonrpc": "2.0", "id": mid, "error": {"code": -32603, "message": str(e)}}) + "\n")
            out.flush()
    s.stop()


# ------------------------------------------------------------------ smoke test

def smoke(platform, out_dir, binary=None, record=False):
    """The main path on the real binary: start, update a title, search with umlauts, switch store."""
    s = Session()
    s.shots = out_dir / platform
    s.shots.mkdir(parents=True, exist_ok=True)
    s.record_to = out_dir / f"{platform}.mp4" if record else None
    de = platform == "linux"
    t = (lambda en, g: g) if de else (lambda en, g: en)
    steps = []

    def check(what, ok):
        steps.append((what, bool(ok)))
        print(f"  {'ok ' if ok else 'FAIL'} {what}", flush=True)
        if not ok:
            s.screenshot("failed")
            raise AssertionError(f"{what}\n--- screen ---\n{s.screen_text()}\n--- app log ---\n{s.app_log()}")

    try:
        info = s.launch(platform, "both", "de" if de else "en", "tiptoi", binary)
        print(f"{platform}: {info['exe']} on {info['display']}", flush=True)
        s.screenshot("start")
        check("window shows the tiptoi pen", s.wait_for(t("My pen", "Mein Stift"), 60))
        check("outdated title listed", s.wait_for("Weltkarte"))
        end = time.time() + 30
        while time.time() < end and s.cover_pixels() < 5000:
            time.sleep(0.25)
        px = s.cover_pixels()
        print(f"       test cover: {px} px", flush=True)
        check("cover downloaded and drawn", px >= 5000)
        badge = "1 Update" if s.has_tree else t("Update all (1)", "Alle aktualisieren (1)")
        check("update offered", s.wait_for(badge))
        before = {f["file"]: f["gme_date"] for f in s.fx.files("tiptoi")}
        check("old Weltkarte on pen", before.get("Weltkarte.gme") == "20130417")
        s.click(text=t("Update", "Aktualisieren"))
        end = time.time() + 60
        while time.time() < end and {f["file"]: f["gme_date"] for f in s.fx.files("tiptoi")}.get("Weltkarte.gme") != "20141105":
            time.sleep(0.25)
        after = {f["file"]: f["gme_date"] for f in s.fx.files("tiptoi")}
        check("Weltkarte written to the pen (2014-11-05)", after.get("Weltkarte.gme") == "20141105")
        check("other title untouched", after.get("QuizSport.gme") == "20190101")
        check("update badge gone", s.wait_for(badge, gone=True))
        check("success message shown", s.wait_for(t("Weltkarte updated", "Weltkarte aktualisiert"), 10))
        s.screenshot("updated")
        # The message goes after a few seconds and moves the page up; clicks wait for that.
        check("success message gone", s.wait_for(t("Weltkarte updated", "Weltkarte aktualisiert"), 30, gone=True))

        s.click(text=t("tiptoi catalog", "tiptoi-Katalog"))
        check("catalog lists titles", s.wait_for("Wald"))
        if s.has_tree:
            s.click(role=s.entry_role())
        else:
            s.click(text=t("Search titles", "Titel suchen"))
        s.type("maerchen")
        check("umlaut search finds Märchen", s.wait_for("Märchen"))
        check("other titles filtered out", s.wait_for("Wald", gone=True, timeout=10))
        s.screenshot("search")

        s.click(text="BOOKii")
        check("BOOKii pen books shown", s.wait_for("Bauernhof", 30))
        s.screenshot("bookii")
        if record:
            time.sleep(2)
    finally:
        s.stop()
    return steps


def main():
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    args = sys.argv[1:]
    if not args:
        serve()
        return
    if args[0] != "smoke":
        print(__doc__)
        sys.exit(2)
    out = Path(args[args.index("--out") + 1]) if "--out" in args else Path(tempfile.mkdtemp(prefix="otter-smoke-"))
    binary = args[args.index("--bin") + 1] if "--bin" in args else None
    which = next((a for a in args[1:] if a in ("linux", "windows", "all")), "linux")
    platforms = ["linux", "windows"] if which == "all" else [which]
    record = "--record" in args

    def run_one(platform):
        try:
            steps = smoke(platform, out, binary, record)
            print(f"{platform}: {len(steps)} checks passed", flush=True)
            return True
        except Exception as e:
            print(f"{platform}: FAILED: {e}", flush=True)
            return False

    if len(platforms) > 1:
        with concurrent.futures.ThreadPoolExecutor(len(platforms)) as ex:
            failed = not all(ex.map(run_one, platforms))
    else:
        failed = not run_one(platforms[0])
    print(f"screenshots: {out}")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
