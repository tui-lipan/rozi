#!/usr/bin/env python3
"""End-to-end session responsiveness regression suite for isolated rozi and rozi-desktop runs.

Measures terminal host-TTY bytes submitted separately from headless-Wayland compositor pixel
presentation. Uses private HOME/XDG dirs and passes `--runtime-dir` first on every command.
"""
import argparse
from collections import deque
import fcntl
import glob
import hashlib
import json
import math
import os
from pathlib import Path
import pty
import selectors
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time

SESSION = "resp"
TIMEOUT = 25.0
PASTE_BYTES = 64 * 1024
WATCHDOG_DEADLINE_S = 2.5
PROBE_KEYS = "0123456789abcdefghijklmnopqrstuvwxyz"
SYNC_BEGIN = b"\x1b[?2026h"
SYNC_END = b"\x1b[?2026l"
STREAM_MAX_CHARS = 131072
STREAM_KEEP_CHARS = 65536
ALL_SCENARIOS = (
    "idle_terminal",
    "cross_pane_flood",
    "paste_nonreading_raw",
    "continuous_resize",
    "deep_history_attach",
    "desktop_input_to_frame",
)


def rozi_cmd(binary, runtime_dir, *args):
    return [str(binary), "--runtime-dir", str(runtime_dir), *args]


def percentiles(values):
    if not values:
        return {"samples": 0, "p50": None, "p95": None, "p99": None, "max": None}
    ordered = sorted(values)
    n = len(ordered)
    stats = {"samples": n}
    for pct in (50, 95, 99):
        stats[f"p{pct}"] = round(ordered[max(0, math.ceil(n * pct / 100) - 1)], 1)
    stats["max"] = round(ordered[-1], 1)
    return stats


def probe_token(seq, key):
    """8-char token using disjoint even/odd alphabets so diff renderers emit every cell."""
    alph = "ABCDEFGHIJKLMNOP" if seq % 2 == 0 else "abcdefghijklmnop"
    digest = hashlib.blake2s(f"{seq}:{key}".encode(), digest_size=4).digest()
    return "".join(alph[b >> 4] + alph[b & 0xF] for b in digest)


def paste_payload(size=PASTE_BYTES):
    base = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz-_"
    data = (base * (size // len(base) + 1))[:size]
    return data, hashlib.sha256(data).hexdigest()


def history_line(tag, row):
    return f"H{tag}:{row:05d} \x1b[38;5;{16 + (row % 200)}mpayload-{(row * 7919) & 0xFFFF:04x}\x1b[0m"


def plain_history_digest(tag, rows):
    h = hashlib.sha256()
    for row in range(rows):
        h.update(f"H{tag}:{row:05d} payload-{(row * 7919) & 0xFFFF:04x}\n".encode())
    return h.hexdigest()


class HostStreamTracker:
    """Bounded incremental host-PTY decoder tracking plain-text tokens and ?2026l frame ends."""

    def __init__(self, max_chars=STREAM_MAX_CHARS, keep_chars=STREAM_KEEP_CHARS):
        self._cond = threading.Condition()
        self._max_chars = max_chars
        self._keep_chars = keep_chars
        self._state = "text"
        self._esc = bytearray()
        self._sync_depth = 0
        self._base = 0
        self._buf = ""
        self._runs = deque()  # (end_offset, ts_ns, in_sync)
        self._sync_ends = deque()  # (offset, ts_ns)
        self.total_bytes = 0
        self.sync_frames = 0

    def _emit_run(self, chars, ts_ns, in_sync):
        if not chars:
            return
        self._buf += "".join(chars)
        end_pos = self._base + len(self._buf)
        self._runs.append((end_pos, ts_ns, in_sync))
        chars.clear()

    def _prune(self):
        if len(self._buf) <= self._max_chars:
            return
        drop = len(self._buf) - self._keep_chars
        self._buf = self._buf[drop:]
        self._base += drop
        while self._runs and self._runs[0][0] <= self._base:
            self._runs.popleft()
        while self._sync_ends and self._sync_ends[0][0] < self._base:
            self._sync_ends.popleft()

    def feed(self, ts_ns, data):
        with self._cond:
            self.total_bytes += len(data)
            pending = []
            pending_sync = self._sync_depth > 0
            for b in data:
                if self._state == "text":
                    if b == 0x1B:
                        self._state = "esc"
                        self._esc = bytearray([b])
                    elif b >= 0x20 or b in (9, 10, 13):
                        cur_sync = self._sync_depth > 0
                        if cur_sync != pending_sync:
                            self._emit_run(pending, ts_ns, pending_sync)
                            pending_sync = cur_sync
                        pending.append(chr(b))
                elif self._state == "esc":
                    self._esc.append(b)
                    if b == 91:
                        self._state = "csi"
                    elif b in (93, 80, 95, 94):
                        self._state = "st"
                    elif not (0x20 <= b <= 0x2F):
                        self._state = "text"
                elif self._state == "csi":
                    self._esc.append(b)
                    if 0x40 <= b <= 0x7E:
                        if self._esc == SYNC_BEGIN:
                            self._emit_run(pending, ts_ns, pending_sync)
                            self._sync_depth += 1
                            pending_sync = True
                        elif self._esc == SYNC_END:
                            self._emit_run(pending, ts_ns, pending_sync)
                            self._sync_depth = max(0, self._sync_depth - 1)
                            pending_sync = self._sync_depth > 0
                            self.sync_frames += 1
                            self._sync_ends.append((self._base + len(self._buf), ts_ns))
                        self._state = "text"
                elif self._state == "st":
                    if b == 7:
                        self._state = "text"
                    elif b == 0x1B:
                        self._state = "st_esc"
                else:
                    self._state = "text" if b == 92 else "st"
            self._emit_run(pending, ts_ns, pending_sync)
            self._prune()
            self._cond.notify_all()

    def mark(self):
        with self._cond:
            return self._base + len(self._buf)

    def _run_at(self, pos):
        for end_pos, ts_ns, in_sync in self._runs:
            if pos < end_pos:
                return ts_ns, in_sync
        return None, False

    def wait_token(self, token, start_pos, timeout=TIMEOUT):
        deadline = time.monotonic() + timeout
        scan_pos = start_pos
        found_end = None
        found_ts = None
        found_in_sync = False
        with self._cond:
            while True:
                if found_end is None:
                    rel_start = max(0, scan_pos - self._base)
                    hit = self._buf.find(token, rel_start)
                    if hit >= 0:
                        found_end = self._base + hit + len(token)
                        found_ts, found_in_sync = self._run_at(found_end - 1)
                    else:
                        end_now = self._base + len(self._buf)
                        scan_pos = max(scan_pos, end_now - len(token) + 1)
                if found_end is not None:
                    if not found_in_sync:
                        return found_ts, None
                    for pos, sync_ns in self._sync_ends:
                        if pos >= found_end:
                            return found_ts, sync_ns
                rem = deadline - time.monotonic()
                if rem <= 0:
                    # An unterminated synchronized update (?2026h without ?2026l) is not visible.
                    return None, None
                self._cond.wait(timeout=min(rem, 0.05))


def ppm_mean_rgb(data):
    """Parse binary P6 PPM (from `grim -t ppm`) and return mean (r, g, b)."""
    toks = []
    i = 0
    n = len(data)
    while len(toks) < 4 and i < n:
        while i < n and data[i] in b" \t\r\n":
            i += 1
        if i < n and data[i] == 35:
            nl = data.find(b"\n", i)
            i = n if nl < 0 else nl + 1
            continue
        start = i
        while i < n and data[i] not in b" \t\r\n":
            i += 1
        toks.append(data[start:i])
    if len(toks) < 4 or toks[0] != b"P6":
        raise ValueError("not a binary P6 PPM")
    w, h, maxv = map(int, toks[1:4])
    if maxv != 255 or i + 1 + w * h * 3 > n:
        raise ValueError("unsupported or truncated PPM")
    pix = data[i + 1 : i + 1 + w * h * 3]
    cnt = w * h
    return (sum(pix[0::3]) / cnt, sum(pix[1::3]) / cnt, sum(pix[2::3]) / cnt)


def classify_flip_color(rgb):
    r, g, b = rgb
    if g > r + 35 and g > b + 35:
        return "green"
    if r > g + 35 and b > g + 35:
        return "magenta"
    return "other"


def cpu_ticks(pid):
    if pid is None:
        return None
    try:
        fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return int(fields[11]) + int(fields[12])
    except (OSError, IndexError, ValueError):
        return None


def cpu_pct(before, after, elapsed):
    if before is None or after is None or elapsed <= 0:
        return None
    return round((after - before) * 100.0 / os.sysconf("SC_CLK_TCK") / elapsed, 2)


def run_watchdog(deadline_s, on_fire):
    """Run `on_fire` after `deadline_s` unless cancelled; returns (cancel_fn, fired_event, thread)."""
    fired = threading.Event()
    cancelled = threading.Event()

    def worker():
        if not cancelled.wait(deadline_s):
            fired.set()
            on_fire()

    thread = threading.Thread(target=worker, daemon=True)
    thread.start()

    def cancel():
        cancelled.set()
        thread.join(timeout=2)
        return not fired.is_set()

    return cancel, fired, thread


def set_raw(full=False):
    attrs = termios.tcgetattr(0)
    attrs[3] &= ~(termios.ECHO | termios.ICANON)
    if full:
        attrs[0] &= ~(termios.IXON | termios.ICRNL | termios.INLCR | termios.IGNCR)
        attrs[3] &= ~(termios.ISIG | termios.IEXTEN)
        attrs[6][termios.VMIN] = 1
        attrs[6][termios.VTIME] = 0
    termios.tcsetattr(0, termios.TCSANOW, attrs)


def record_server_pid(root):
    pid_file = root / "server.pid"
    if not pid_file.exists():
        tmp = root / f"server.{os.getpid()}.pid"
        tmp.write_text(str(os.getppid()), encoding="utf-8")
        tmp.replace(pid_file)


def run_guest(role, arg_dir, extra):
    root = Path(arg_dir)
    record_server_pid(root)
    if role == "interactive":
        hist_rows = int(extra[0]) if extra else 0
        color_flip = len(extra) > 1 and extra[1] == "color"
        set_raw()
        if hist_rows:
            sys.stdout.write("".join(history_line("I", r) + "\r\n" for r in range(hist_rows)))
        sys.stdout.write("\x1b[2J\x1b[1;1HREADY_INTERACTIVE\r\n")
        sys.stdout.flush()
        seq = 0
        with (root / "guest-interactive.jsonl").open("a", encoding="utf-8") as log:
            while raw := os.read(0, 1):
                read_ns = time.monotonic_ns()
                key = raw.decode("latin1")
                tok = probe_token(seq, key)
                frame = f"\x1b[2;1H\x1b[2K{tok}"
                if color_flip:
                    bg = "16;208;32" if seq % 2 == 0 else "208;16;208"
                    block = " " * 40
                    frame += "".join(f"\x1b[{r};1H\x1b[48;2;{bg}m{block}\x1b[0m" for r in range(4, 22))
                sys.stdout.write(frame)
                sys.stdout.flush()
                echoed_ns = time.monotonic_ns()
                log.write(json.dumps({
                    "seq": seq,
                    "key": key,
                    "token": tok,
                    "read_ns": read_ns,
                    "echoed_ns": echoed_ns,
                }) + "\n")
                log.flush()
                seq += 1
    elif role == "flood":
        set_raw()
        os.write(1, b"READY_FLOOD\r\n")
        while not (root / "flood.start").exists():
            time.sleep(0.01)
        chunks = 0
        while not (root / "flood.stop").exists():
            line = f"\x1b[38;5;{16 + (chunks % 200)}mFLOOD:{chunks:07d} {'x' * 96}\x1b[0m\r\n"
            os.write(1, (line * 64).encode())
            chunks += 1
        os.write(1, f"\r\nFLOOD_DONE:{chunks}\r\n".encode())
        signal.pause()
    elif role == "raw_nonreader":
        expected = int(extra[0])
        set_raw(full=True)
        os.write(1, b"READY_RAW\r\n")
        # Read the first byte so the driver can verify paste delivery reached this PTY before
        # probing, then hold stdin unread until released while preserving that byte in checksum.
        first = os.read(0, 1)
        buf = bytearray(first)
        if first:
            (root / "raw.first_byte").touch()
        while not (root / "raw.release").exists():
            time.sleep(0.01)
        deadline = time.monotonic() + TIMEOUT
        with selectors.DefaultSelector() as sel:
            sel.register(0, selectors.EVENT_READ)
            while len(buf) < expected and time.monotonic() < deadline:
                if sel.select(timeout=0.05):
                    chunk = os.read(0, min(65536, expected - len(buf)))
                    if not chunk:
                        break
                    buf.extend(chunk)
        (root / "raw-result.json").write_text(json.dumps({
            "received_bytes": len(buf),
            "sha256": hashlib.sha256(buf).hexdigest(),
        }), encoding="utf-8")
        os.write(1, b"RAW_DONE\r\n")
        signal.pause()
    elif role == "history":
        tag, rows = extra[0], int(extra[1])
        os.write(1, "".join(history_line(tag, r) + "\r\n" for r in range(rows)).encode())
        os.write(1, f"READY_HIST:{tag}:{rows}\r\n".encode())
        signal.pause()


def wait_until(fn, label, timeout=TIMEOUT):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        val = fn()
        if val:
            return val
        time.sleep(0.02)
    raise RuntimeError(f"timed out waiting for {label}")


class PtyClient:
    def __init__(self, lab, cols=160, rows=48, follow=False):
        self.lab = lab
        self.tracker = HostStreamTracker()
        self._stop = False
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, cols * 8, rows * 16))
        existing = set(lab.control_sockets())
        args = ("sessions", "attach", SESSION) + (("--follow",) if follow else ())
        self.proc = subprocess.Popen(
            rozi_cmd(lab.binary, lab.rt, *args),
            env=lab.env,
            stdin=slave,
            stdout=slave,
            stderr=slave,
            preexec_fn=lambda: os.login_tty(0),
        )
        os.close(slave)
        self._thread = threading.Thread(target=self._read_loop, daemon=True)
        self._thread.start()
        self.socket = wait_until(
            lambda: next(iter(set(lab.control_sockets()) - existing), None),
            "PTY client socket",
        )
        self.pid = int(self.socket.stem.removeprefix("control-"))
        self.ep = ("--socket", str(self.socket))

    def _read_loop(self):
        with selectors.DefaultSelector() as sel:
            sel.register(self.master, selectors.EVENT_READ)
            try:
                while not self._stop:
                    for _key, _mask in sel.select(timeout=0.05):
                        chunk = os.read(self.master, 65536)
                        if not chunk:
                            return
                        self.tracker.feed(time.monotonic_ns(), chunk)
            except OSError:
                pass

    def write(self, data):
        view = memoryview(data)
        while view:
            view = view[os.write(self.master, view) :]

    def resize(self, cols, rows):
        fcntl.ioctl(self.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, cols * 8, rows * 16))
        try:
            os.killpg(os.getpgid(self.proc.pid), signal.SIGWINCH)
        except ProcessLookupError:
            pass

    def close(self):
        self._stop = True
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()
        self._thread.join(timeout=2)
        try:
            os.close(self.master)
        except OSError:
            pass


class Lab:
    def __init__(self, binary, scrollback=5000, initial_role=("interactive",)):
        self.binary = str(Path(binary).resolve(strict=True))
        self.root = Path(tempfile.mkdtemp(prefix="rzr.", dir="/tmp")).resolve()
        self.home = self.root / "home"
        self.rt = self.root / "rt"
        self.xdg = self.root / "xdg"
        for directory in (self.home, self.rt, self.rt / "config", self.xdg):
            directory.mkdir(mode=0o700)
        drop = ("ROZI", "XDG_", "SSH_", "DISPLAY", "WAYLAND_DISPLAY", "SWAYSOCK", "HYPRLAND_")
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(drop)}
        self.env.update(
            HOME=str(self.home),
            SHELL="/bin/sh",
            TERM="xterm-256color",
            XDG_RUNTIME_DIR=str(self.xdg),
        )
        (self.rt / "config" / "config.toml").write_text(
            f"shell = {json.dumps(self.guest_argv(*initial_role))}\n"
            f"scrollback = {scrollback}\n"
            '[shell_integration]\nmode = "off"\n'
            '[session]\nautosave = false\nresurrect = false\n'
            '[animations]\nenabled = false\n[confirm]\nkill_session = false\n'
            '[updates]\ncheck = false\ncount_usage = false\nrelease_notes = false\n',
            encoding="utf-8",
        )
        self.clients = []
        self.server_pid = None

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        self.close()

    def guest_argv(self, role, *extra):
        return [sys.executable, str(Path(__file__).resolve()), "--guest", role, str(self.root), *map(str, extra)]

    def rozi(self, *args, timeout=TIMEOUT):
        res = subprocess.run(
            rozi_cmd(self.binary, self.rt, *args),
            env=self.env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        if res.returncode:
            raise RuntimeError(f"rozi {' '.join(args)} failed: {res.stderr or res.stdout}")
        return res.stdout

    def start_session(self):
        self.rozi("sessions", "new", SESSION, "--detach", "--no-resurrect", "--cwd", str(self.home))
        pid_file = self.root / "server.pid"
        wait_until(pid_file.exists, "owned guest server.pid")
        self.server_pid = int(pid_file.read_text(encoding="utf-8").strip())
        return self.list_panes("--session", SESSION)[0]["id"]

    def control_sockets(self):
        return sorted(self.rt.rglob("control-*.sock"))

    def list_panes(self, *ep):
        return json.loads(self.rozi(*ep, "list-panes", "--format", "json"))["data"]

    def wait_joined(self, ep):
        refs = [p["reference"] for p in self.list_panes("--session", SESSION)]
        wait_until(lambda: [p["reference"] for p in self.list_panes(*ep)] == refs, "client session join")

    def split_guest(self, role, *extra):
        before = {p["id"] for p in self.list_panes("--session", SESSION)}
        self.rozi("--session", SESSION, "split", "--cwd", str(self.home), "--argv", *self.guest_argv(role, *extra))
        return wait_until(
            lambda: next(iter({p["id"] for p in self.list_panes("--session", SESSION)} - before), None),
            f"{role} pane",
        )

    def wait_pane(self, pane_id, marker, *ep):
        self.rozi(
            *(ep or ("--session", SESSION)),
            "capture-pane",
            "--target",
            str(pane_id),
            "--wait-for",
            marker,
            "--timeout",
            f"{int(TIMEOUT)}s",
        )

    def capture_pane(self, pane_id, *ep, scrollback=False, spans=False):
        extra = (["--scrollback", "full"] if scrollback else []) + (["--render", "spans"] if spans else [])
        out = self.rozi(*(ep or ("--session", SESSION)), "capture-pane", "--target", str(pane_id), *extra, "--format", "json")
        return json.loads(out)["data"]

    def metrics(self, socket):
        self.rozi("--socket", str(socket), "metrics", "--format", "json")
        time.sleep(0.05)
        return json.loads(self.rozi("--socket", str(socket), "metrics", "--format", "json"))["data"]

    def attach_pty(self, cols=160, rows=48, follow=False, focus_pane=None, ready_marker=None):
        client = PtyClient(self, cols=cols, rows=rows, follow=follow)
        self.clients.append(client)
        self.wait_joined(client.ep)
        if focus_pane is not None:
            self.rozi(*client.ep, "focus", str(focus_pane))
        if ready_marker is not None and focus_pane is not None:
            self.wait_pane(focus_pane, ready_marker, *client.ep)
        return client

    def add_history_panes(self, prefix, count, rows):
        panes = [(self.split_guest("history", f"{prefix}{i}", rows), f"{prefix}{i}") for i in range(count)]
        for pid, tag in panes:
            self.wait_pane(pid, f"READY_HIST:{tag}:{rows}")
        return panes

    def close(self):
        for client in reversed(self.clients):
            client.close()
        if list(self.rt.rglob(f"session-{SESSION}*.sock")):
            subprocess.run(
                rozi_cmd(self.binary, self.rt, "sessions", "kill", SESSION),
                env=self.env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=10,
            )
        shutil.rmtree(self.root, ignore_errors=True)


def compact_metrics(metrics):
    srv = metrics.get("server") or {}
    tg = metrics.get("terminal_graphics") or {}
    return {
        "frames_written": tg.get("frames_written"),
        "frame_interval_p50_us": tg.get("frame_interval_p50_us"),
        "frame_interval_p95_us": tg.get("frame_interval_p95_us"),
        "frame_interval_max_us": tg.get("frame_interval_max_us"),
        "client_inbound_high_water": (metrics.get("client_inbound") or {}).get("high_water_bytes"),
        "pty_ingress_high_water": (srv.get("pty_ingress") or {}).get("high_water_bytes"),
        "server_outbox_high_water": (srv.get("client_outboxes") or {}).get("high_water_bytes"),
        "resync_shed_bytes": (srv.get("client_resync") or {}).get("shed_bytes"),
        "attach_seed": srv.get("attach_seed"),
    }


def sample_probes(client, lab, count, delay_ms=35, jitter_ms=17):
    t0 = time.monotonic()
    c0 = cpu_ticks(client.pid)
    s0 = cpu_ticks(lab.server_pid)
    records = []
    for seq in range(count):
        key = PROBE_KEYS[seq % len(PROBE_KEYS)]
        tok = probe_token(seq, key)
        mark = client.tracker.mark()
        send_ns = time.monotonic_ns()
        client.write(key.encode("ascii"))
        bytes_ns, sync_ns = client.tracker.wait_token(tok, mark, timeout=TIMEOUT)
        records.append((seq, tok, send_ns, bytes_ns, sync_ns))
        time.sleep((delay_ms + ((seq * 5) % jitter_ms)) / 1000.0)
    elapsed = time.monotonic() - t0
    cpu = {
        "client": cpu_pct(c0, cpu_ticks(client.pid), elapsed),
        "server": cpu_pct(s0, cpu_ticks(lab.server_pid), elapsed),
    }
    log_path = lab.root / "guest-interactive.jsonl"
    guest = {}
    if log_path.exists():
        for line in log_path.read_text(encoding="utf-8").splitlines():
            row = json.loads(line)
            guest[row["seq"]] = row
    send_to_read, echo_to_bytes, send_to_bytes, send_to_sync = [], [], [], []
    missing = 0
    for seq, tok, send_ns, bytes_ns, sync_ns in records:
        row = guest.get(seq)
        if not row or row["token"] != tok or bytes_ns is None:
            missing += 1
            continue
        send_to_read.append((row["read_ns"] - send_ns) / 1000.0)
        echo_to_bytes.append((bytes_ns - row["echoed_ns"]) / 1000.0)
        send_to_bytes.append((bytes_ns - send_ns) / 1000.0)
        if sync_ns is not None:
            send_to_sync.append((sync_ns - send_ns) / 1000.0)
    return {
        "boundary": "host_tty_bytes_submitted (PTY master read, excludes host terminal/GPU scanout)",
        "probes": count,
        "missing": missing,
        "sync_frames_observed": client.tracker.sync_frames,
        "send_to_guest_read_us": percentiles(send_to_read),
        "guest_echo_to_host_bytes_us": percentiles(echo_to_bytes),
        "send_to_host_bytes_us": percentiles(send_to_bytes),
        "send_to_sync_frame_end_us": percentiles(send_to_sync),
        "last_token": records[-1][1] if records else "",
    }, cpu


def scenario_idle_terminal(binary, probes):
    with Lab(binary) as lab:
        pane = lab.start_session()
        lab.wait_pane(pane, "READY_INTERACTIVE")
        client = lab.attach_pty(focus_pane=pane, ready_marker="READY_INTERACTIVE")
        lat, cpu = sample_probes(client, lab, probes)
        cap_ui = json.loads(lab.rozi(*client.ep, "capture-ui", "--format", "json"))["data"]["text"]
        ok = (
            lat["missing"] == 0
            and lat["last_token"] in lab.capture_pane(pane, *client.ep)["text"]
            and lat["last_token"] in cap_ui
        )
        return {
            "scenario": "idle_terminal",
            "ok": ok,
            "latency": lat,
            "cpu_percent": cpu,
            "metrics": compact_metrics(lab.metrics(client.socket)),
        }


def scenario_cross_pane_flood(binary, probes):
    with Lab(binary, initial_role=("flood",)) as lab:
        flood_pane = lab.start_session()
        lab.wait_pane(flood_pane, "READY_FLOOD")
        inter_pane = lab.split_guest("interactive")
        lab.wait_pane(inter_pane, "READY_INTERACTIVE")
        client = lab.attach_pty(focus_pane=inter_pane, ready_marker="READY_INTERACTIVE")
        (lab.root / "flood.start").touch()
        time.sleep(0.3)
        lat, cpu = sample_probes(client, lab, probes)
        metrics = compact_metrics(lab.metrics(client.socket))
        (lab.root / "flood.stop").touch()
        lab.wait_pane(flood_pane, "FLOOD_DONE:")
        ok = (
            lat["missing"] == 0
            and lat["last_token"] in lab.capture_pane(inter_pane, *client.ep)["text"]
            and "FLOOD_DONE:" in lab.capture_pane(flood_pane, *client.ep)["text"]
        )
        return {
            "scenario": "cross_pane_flood",
            "ok": ok,
            "latency": lat,
            "cpu_percent": cpu,
            "metrics": metrics,
        }


def scenario_paste_nonreading_raw(binary, probes):
    payload, expected_sha = paste_payload(PASTE_BYTES)
    with Lab(binary, initial_role=("raw_nonreader", PASTE_BYTES)) as lab:
        raw_pane = lab.start_session()
        lab.wait_pane(raw_pane, "READY_RAW")
        inter_pane = lab.split_guest("interactive")
        lab.wait_pane(inter_pane, "READY_INTERACTIVE")
        inter_client = lab.attach_pty(focus_pane=inter_pane, ready_marker="READY_INTERACTIVE")
        paste_client = lab.attach_pty(follow=True, focus_pane=raw_pane)
        paste_thread = threading.Thread(
            target=lambda: paste_client.write(b"\x1b[200~" + payload + b"\x1b[201~"),
            daemon=True,
        )
        paste_thread.start()
        first_byte_path = lab.root / "raw.first_byte"
        wait_until(first_byte_path.exists, "raw pane first paste byte")
        cancel_wd, wd_fired, _ = run_watchdog(
            WATCHDOG_DEADLINE_S,
            lambda: (lab.root / "raw.release").touch(),
        )
        lat, cpu = sample_probes(inter_client, lab, min(probes, 20), delay_ms=25, jitter_ms=11)
        completed_before_watchdog = cancel_wd()
        (lab.root / "raw.release").touch()
        paste_thread.join(timeout=TIMEOUT)
        lab.wait_pane(raw_pane, "RAW_DONE")
        raw_res = json.loads((lab.root / "raw-result.json").read_text(encoding="utf-8"))
        raw_ok = raw_res["received_bytes"] == PASTE_BYTES and raw_res["sha256"] == expected_sha
        ok = (
            lat["missing"] == 0
            and lat["last_token"] in lab.capture_pane(inter_pane, *inter_client.ep)["text"]
            and raw_ok
        )
        return {
            "scenario": "paste_nonreading_raw",
            "ok": ok,
            "paste_bytes": PASTE_BYTES,
            "raw_first_byte_observed": first_byte_path.exists(),
            "watchdog_deadline_s": WATCHDOG_DEADLINE_S,
            "released_by_watchdog": wd_fired.is_set(),
            "completed_while_raw_blocked": completed_before_watchdog,
            "raw_payload_verified": raw_ok,
            "raw_received_bytes": raw_res["received_bytes"],
            "latency": lat,
            "cpu_percent": cpu,
            "metrics": compact_metrics(lab.metrics(inter_client.socket)),
        }


def scenario_continuous_resize(binary, probes):
    with Lab(binary) as lab:
        inter_pane = lab.start_session()
        lab.wait_pane(inter_pane, "READY_INTERACTIVE")
        hist = lab.add_history_panes("R", 3, 500)
        client = lab.attach_pty(cols=160, rows=48, focus_pane=inter_pane, ready_marker="READY_INTERACTIVE")
        steps = [(120 + (i % 15) * 4, 34 + (i % 9) * 2) for i in range(45)]
        done = threading.Event()

        def sweep():
            for cols, rows in steps:
                client.resize(cols, rows)
                time.sleep(0.035)
            client.resize(160, 48)
            done.set()

        thread = threading.Thread(target=sweep, daemon=True)
        thread.start()
        lat, cpu = sample_probes(client, lab, min(probes, 25), delay_ms=45, jitter_ms=13)
        thread.join(timeout=TIMEOUT)
        all_panes = [inter_pane] + [p for p, _ in hist]

        def geometry_converged():
            for pid in all_panes:
                sf = lab.capture_pane(pid, "--session", SESSION, spans=True)["frame"]
                cf = lab.capture_pane(pid, *client.ep, spans=True)["frame"]
                if (sf["width"], sf["height"]) != (cf["width"], cf["height"]):
                    return False
            return True

        wait_until(geometry_converged, "pane geometry convergence")
        hist_ok = all(f"READY_HIST:{tag}:500" in lab.capture_pane(pid, *client.ep)["text"] for pid, tag in hist)
        ok = (
            lat["missing"] == 0
            and lat["last_token"] in lab.capture_pane(inter_pane, *client.ep)["text"]
            and hist_ok
            and done.is_set()
        )
        return {
            "scenario": "continuous_resize",
            "ok": ok,
            "panes": len(all_panes),
            "resize_steps": len(steps),
            "latency": lat,
            "cpu_percent": cpu,
            "metrics": compact_metrics(lab.metrics(client.socket)),
        }


def scenario_deep_history_attach(binary, probes, rows=5000):
    with Lab(binary, scrollback=rows + 200, initial_role=("interactive", rows)) as lab:
        inter_pane = lab.start_session()
        lab.wait_pane(inter_pane, "READY_INTERACTIVE")
        hist = lab.add_history_panes("D", 3, rows)
        c1 = lab.attach_pty(focus_pane=inter_pane, ready_marker="READY_INTERACTIVE")
        attach_info = {}

        def attach_second():
            t0 = time.monotonic_ns()
            c2 = lab.attach_pty(follow=True)
            first_ns, _ = c2.tracker.wait_token("READY_INTERACTIVE", 0, timeout=TIMEOUT)
            attach_info["client"] = c2
            attach_info["first_us"] = None if first_ns is None else round((first_ns - t0) / 1000.0, 1)

        thread = threading.Thread(target=attach_second, daemon=True)
        thread.start()
        lat, cpu = sample_probes(c1, lab, min(probes, 25), delay_ms=25, jitter_ms=11)
        thread.join(timeout=TIMEOUT)
        c2 = attach_info["client"]
        wait_until(
            lambda: (lab.metrics(c1.socket).get("server") or {}).get("attach_seed", {}).get("active_clients") == 0,
            "attach seed completion",
        )
        matches = []
        for pid, tag in hist:
            srv = [
                line
                for line in lab.capture_pane(pid, "--session", SESSION, scrollback=True)["text"].splitlines()
                if line.startswith(f"H{tag}:")
            ]
            cli = [
                line
                for line in lab.capture_pane(pid, *c2.ep, scrollback=True)["text"].splitlines()
                if line.startswith(f"H{tag}:")
            ]
            digest = hashlib.sha256(("\n".join(cli) + "\n").encode()).hexdigest()
            matches.append(len(srv) == rows and cli == srv and digest == plain_history_digest(tag, rows))
        ok = lat["missing"] == 0 and all(matches) and attach_info.get("first_us") is not None
        return {
            "scenario": "deep_history_attach",
            "ok": ok,
            "panes": 4,
            "rows_per_pane": rows,
            "existing_client_latency": lat,
            "cpu_percent": cpu,
            "new_client_attach_to_first_host_bytes_us": attach_info.get("first_us"),
            "history_panes_verified": sum(matches),
            "metrics": compact_metrics(lab.metrics(c1.socket)),
        }


def scenario_desktop_input_to_frame(binary, desktop, probes):
    missing_tools = [t for t in ("sway", "swaymsg", "wtype", "grim") if not shutil.which(t)]
    if not desktop or missing_tools:
        blocker = "--desktop not supplied" if not desktop else f"missing tools: {', '.join(missing_tools)}"
        return {"scenario": "desktop_input_to_frame", "status": "skipped", "ok": True, "blocker": blocker}
    desktop = str(Path(desktop).resolve(strict=True))
    procs = []
    with Lab(binary, initial_role=("interactive", 0, "color")) as lab:
        try:
            pane = lab.start_session()
            lab.wait_pane(pane, "READY_INTERACTIVE")
            conf = lab.root / "sway.conf"
            conf.write_text(
                "xwayland disable\noutput HEADLESS-1 mode --custom 1280x720@60Hz\ndefault_border none\n",
                encoding="utf-8",
            )
            sway = subprocess.Popen(
                ["sway", "--unsupported-gpu", "-c", str(conf)],
                env={**lab.env, "WLR_BACKENDS": "headless", "WLR_LIBINPUT_NO_DEVICES": "1"},
                stdout=(lab.root / "sway.log").open("wb"),
                stderr=subprocess.STDOUT,
                stdin=subprocess.DEVNULL,
            )
            procs.append(sway)

            def sway_ready():
                socks = glob.glob(f"{lab.xdg}/sway-ipc.*.{sway.pid}.sock")
                disps = [p for p in glob.glob(f"{lab.xdg}/wayland-*") if not p.endswith(".lock")]
                return (socks[0], os.path.basename(disps[0])) if socks and disps else None

            swaysock, wayland = wait_until(sway_ready, "private headless sway")
            desk_env = {**lab.env, "SWAYSOCK": swaysock, "WAYLAND_DISPLAY": wayland}
            procs.append(subprocess.Popen(["wtype", "-s", "3600000", "-k", "Shift_L"], env=desk_env))
            desk_proc = subprocess.Popen(
                rozi_cmd(desktop, lab.rt, "sessions", "attach", SESSION),
                env=desk_env,
                stdout=(lab.root / "desktop.log").open("wb"),
                stderr=subprocess.STDOUT,
                stdin=subprocess.DEVNULL,
            )
            procs.append(desk_proc)
            sock = wait_until(lambda: next(iter(lab.control_sockets()), None), "rozi-desktop socket", timeout=30)
            ep = ("--socket", str(sock))
            lab.wait_joined(ep)
            lab.wait_pane(pane, "READY_INTERACTIVE", *ep)
            lab.rozi(*ep, "focus", str(pane))
            subprocess.run(["swaymsg", "[app_id=.*] focus"], env=desk_env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            time.sleep(0.2)
            crop = "40,120 120x120"
            grim_us = []
            for _ in range(5):
                g0 = time.monotonic_ns()
                subprocess.check_output(["grim", "-t", "ppm", "-g", crop, "-"], env=desk_env)
                grim_us.append((time.monotonic_ns() - g0) / 1000.0)
            n_probes = min(probes, 10)
            send_to_read, echo_to_pixel, send_to_pixel = [], [], []
            missing = 0
            last_tok = ""
            t0 = time.monotonic()
            d0 = cpu_ticks(desk_proc.pid)
            s0 = cpu_ticks(lab.server_pid)
            for seq in range(n_probes):
                key = PROBE_KEYS[seq % len(PROBE_KEYS)]
                last_tok = probe_token(seq, key)
                expect = "green" if seq % 2 == 0 else "magenta"
                send_ns = time.monotonic_ns()
                subprocess.run(["wtype", "--", key], env=desk_env, check=True)
                pix_ns = None
                deadline = time.monotonic() + 5.0
                while time.monotonic() < deadline:
                    ppm = subprocess.check_output(["grim", "-t", "ppm", "-g", crop, "-"], env=desk_env)
                    if classify_flip_color(ppm_mean_rgb(ppm)) == expect:
                        pix_ns = time.monotonic_ns()
                        break
                rows = {
                    r["seq"]: r
                    for r in map(json.loads, (lab.root / "guest-interactive.jsonl").read_text(encoding="utf-8").splitlines())
                }
                row = rows.get(seq)
                if not row or row["token"] != last_tok or pix_ns is None:
                    missing += 1
                else:
                    send_to_read.append((row["read_ns"] - send_ns) / 1000.0)
                    echo_to_pixel.append((pix_ns - row["echoed_ns"]) / 1000.0)
                    send_to_pixel.append((pix_ns - send_ns) / 1000.0)
                time.sleep(0.05)
            elapsed = time.monotonic() - t0
            cap_ui = json.loads(lab.rozi(*ep, "capture-ui", "--format", "json"))["data"]["text"]
            return {
                "scenario": "desktop_input_to_frame",
                "status": "ok",
                "ok": missing == 0 and last_tok in cap_ui,
                "boundary": "compositor_pixel_presentation (headless sway HEADLESS-1 crop via grim -t ppm)",
                "probes": n_probes,
                "missing": missing,
                "grim_capture_overhead_us": percentiles(grim_us),
                "send_to_guest_read_us": percentiles(send_to_read),
                "guest_echo_to_compositor_pixel_us": percentiles(echo_to_pixel),
                "send_to_compositor_pixel_us": percentiles(send_to_pixel),
                "cpu_percent": {
                    "client": cpu_pct(d0, cpu_ticks(desk_proc.pid), elapsed),
                    "server": cpu_pct(s0, cpu_ticks(lab.server_pid), elapsed),
                },
                "metrics": compact_metrics(lab.metrics(sock)),
                "limitations": [
                    "send_to_guest_read_us includes wtype subprocess startup per key",
                    "guest_echo_to_compositor_pixel_us is quantized by grim -t ppm capture overhead",
                    "headless wlroots HEADLESS-1 exercises Wayland commit/present without physical GPU scanout",
                    "rozi-desktop/tui-lipan-desktop does not emit host TTY bytes or populate terminal_graphics.frames_written",
                ],
            }
        finally:
            for proc in reversed(procs):
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()


def binary_version(binary):
    with tempfile.TemporaryDirectory(prefix="rzv.", dir="/tmp") as tmp_rt:
        return subprocess.check_output(rozi_cmd(binary, tmp_rt, "--version"), text=True).strip()


def main():
    if sys.argv[1:2] == ["--guest"]:
        run_guest(sys.argv[2], sys.argv[3], sys.argv[4:])
        return 0
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("binary", help="built rozi binary to measure")
    parser.add_argument("--desktop", help="built rozi-desktop binary for isolated headless sway run")
    parser.add_argument("--scenario", action="append", choices=ALL_SCENARIOS, help="scenario (repeatable; default: all)")
    parser.add_argument("--probes", type=int, default=30, help="probes per scenario (default: 30)")
    args = parser.parse_args()
    if sys.platform != "linux":
        parser.error("requires Linux PTYs and /proc")
    resolved = str(Path(args.binary).resolve(strict=True))
    runners = {
        "idle_terminal": lambda: scenario_idle_terminal(resolved, args.probes),
        "cross_pane_flood": lambda: scenario_cross_pane_flood(resolved, args.probes),
        "paste_nonreading_raw": lambda: scenario_paste_nonreading_raw(resolved, args.probes),
        "continuous_resize": lambda: scenario_continuous_resize(resolved, args.probes),
        "deep_history_attach": lambda: scenario_deep_history_attach(resolved, args.probes),
        "desktop_input_to_frame": lambda: scenario_desktop_input_to_frame(resolved, args.desktop, args.probes),
    }
    results = [runners[name]() for name in (args.scenario or list(ALL_SCENARIOS))]
    report = {"binary": resolved, "version": binary_version(resolved), "results": results}
    print(json.dumps(report, indent=2), flush=True)
    return 0 if all(r.get("ok") for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
