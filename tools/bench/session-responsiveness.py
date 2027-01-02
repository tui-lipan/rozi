#!/usr/bin/env python3
"""End-to-end session responsiveness regression suite for isolated rozi and rozi-desktop runs.

Measures terminal host-TTY bytes submitted separately from headless-Wayland compositor pixel
presentation. Uses private HOME/XDG dirs and passes `--runtime-dir` first on every command.
"""
import argparse, fcntl, glob, hashlib, json, math, os, pty, selectors, shutil, signal, struct
import subprocess, sys, tempfile, termios, threading, time
from pathlib import Path

SESSION, TIMEOUT, PASTE_BYTES, RAW_RELEASE_S = "resp", 25.0, 64 * 1024, 2.5
PROBE_KEYS = "0123456789abcdefghijklmnopqrstuvwxyz"
SYNC_BEGIN, SYNC_END = b"\x1b[?2026h", b"\x1b[?2026l"
ALL_SCENARIOS = (
    "idle_terminal", "cross_pane_flood", "paste_nonreading_raw",
    "continuous_resize", "deep_history_attach", "desktop_input_to_frame",
)


def rozi_cmd(binary, runtime_dir, *args):
    return [str(binary), "--runtime-dir", str(runtime_dir), *args]


def percentiles(values):
    if not values:
        return {"samples": 0, "p50": None, "p95": None, "p99": None, "max": None}
    s, n = sorted(values), len(values)
    return {"samples": n, **{f"p{p}": round(s[max(0, math.ceil(n * p / 100) - 1)], 1) for p in (50, 95, 99)},
            "max": round(s[-1], 1)}


def probe_token(seq, key):
    """8-char token using disjoint even/odd alphabets so diff renderers emit every cell."""
    alph = "ABCDEFGHIJKLMNOP" if seq % 2 == 0 else "abcdefghijklmnop"
    d = hashlib.blake2s(f"{seq}:{key}".encode(), digest_size=4).digest()
    return "".join(alph[b >> 4] + alph[b & 0xF] for b in d)


def paste_payload(size=PASTE_BYTES):
    base = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz-_"
    data = (base * (size // len(base) + 1))[:size]
    return data, hashlib.sha256(data).hexdigest()


def history_line(tag, row):
    return f"H{tag}:{row:05d} \x1b[38;5;{16 + (row % 200)}mpayload-{(row * 7919) & 0xFFFF:04x}\x1b[0m"


def plain_history_digest(tag, rows):
    h = hashlib.sha256()
    for r in range(rows):
        h.update(f"H{tag}:{r:05d} payload-{(r * 7919) & 0xFFFF:04x}\n".encode())
    return h.hexdigest()


class HostStreamTracker:
    """Decode incremental host-PTY chunks into stripped text timestamps and ?2026l frame ends."""

    def __init__(self):
        self._cond = threading.Condition()
        self._state, self._esc, self._sync_depth = "text", bytearray(), 0
        self._text, self._times, self._in_sync, self._sync_ends = [], [], [], []
        self.total_bytes = self.sync_frames = 0

    def feed(self, ts_ns, data):
        with self._cond:
            self.total_bytes += len(data)
            for b in data:
                if self._state == "text":
                    if b == 0x1B:
                        self._state, self._esc = "esc", bytearray([b])
                    elif b >= 0x20 or b in (9, 10, 13):
                        self._text.append(chr(b)); self._times.append(ts_ns); self._in_sync.append(self._sync_depth > 0)
                elif self._state == "esc":
                    self._esc.append(b)
                    self._state = "csi" if b == 91 else ("st" if b in (93, 80, 95, 94) else ("esc" if 0x20 <= b <= 0x2F else "text"))
                elif self._state == "csi":
                    self._esc.append(b)
                    if 0x40 <= b <= 0x7E:
                        if self._esc == SYNC_BEGIN:
                            self._sync_depth += 1
                        elif self._esc == SYNC_END:
                            self._sync_depth = max(0, self._sync_depth - 1)
                            self.sync_frames += 1; self._sync_ends.append((len(self._text), ts_ns))
                        self._state = "text"
                elif self._state == "st":
                    self._state = "text" if b == 7 else ("st_esc" if b == 0x1B else "st")
                else:
                    self._state = "text" if b == 92 else "st"
            self._cond.notify_all()

    def mark(self):
        with self._cond:
            return len(self._text)

    def wait_token(self, token, start_idx, timeout=TIMEOUT):
        deadline = time.monotonic() + timeout
        with self._cond:
            end_pos = None
            while True:
                if end_pos is None and (pos := "".join(self._text[start_idx:]).find(token)) >= 0:
                    end_pos = start_idx + pos + len(token)
                if end_pos is not None:
                    b_ns = self._times[end_pos - 1]
                    if not self._in_sync[end_pos - 1]:
                        return b_ns, None
                    for pos, s_ns in self._sync_ends:
                        if pos >= end_pos:
                            return b_ns, s_ns
                rem = deadline - time.monotonic()
                if rem <= 0:
                    return (self._times[end_pos - 1], None) if end_pos is not None else (None, None)
                self._cond.wait(timeout=min(rem, 0.05))


def ppm_mean_rgb(data):
    """Parse binary P6 PPM (from `grim -t ppm`) and return mean (r, g, b)."""
    toks, i, n = [], 0, len(data)
    while len(toks) < 4 and i < n:
        while i < n and data[i] in b" \t\r\n":
            i += 1
        if i < n and data[i] == 35:
            i = (data.find(b"\n", i) + 1) or n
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
    pix, cnt = data[i + 1 : i + 1 + w * h * 3], w * h
    return (sum(pix[0::3]) / cnt, sum(pix[1::3]) / cnt, sum(pix[2::3]) / cnt)


def classify_flip_color(rgb):
    r, g, b = rgb
    return "green" if g > r + 35 and g > b + 35 else ("magenta" if r > g + 35 and b > g + 35 else "other")


def cpu_ticks(pid):
    try:
        f = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        return int(f[11]) + int(f[12])
    except (OSError, IndexError, ValueError):
        return None


def cpu_pct(before, after, elapsed):
    return None if None in (before, after) or elapsed <= 0 else round((after - before) * 100.0 / os.sysconf("SC_CLK_TCK") / elapsed, 2)


def set_raw(full=False):
    a = termios.tcgetattr(0)
    a[3] &= ~(termios.ECHO | termios.ICANON)
    if full:
        a[0] &= ~(termios.IXON | termios.ICRNL | termios.INLCR | termios.IGNCR)
        a[3] &= ~(termios.ISIG | termios.IEXTEN)
        a[6][termios.VMIN], a[6][termios.VTIME] = 1, 0
    termios.tcsetattr(0, termios.TCSANOW, a)


def run_guest(role, arg_dir, extra):
    root = Path(arg_dir)
    if role == "interactive":
        hist_rows, color_flip = (int(extra[0]) if extra else 0), (len(extra) > 1 and extra[1] == "color")
        set_raw()
        if hist_rows:
            sys.stdout.write("".join(history_line("I", r) + "\r\n" for r in range(hist_rows)))
        sys.stdout.write("\x1b[2J\x1b[1;1HREADY_INTERACTIVE\r\n"); sys.stdout.flush()
        log_path, seq = root / "guest-interactive.jsonl", 0
        while raw := os.read(0, 1):
            read_ns, key = time.monotonic_ns(), raw.decode("latin1")
            tok = probe_token(seq, key)
            frame = f"\x1b[2;1H\x1b[2K{tok}"
            if color_flip:
                bg = "16;208;32" if seq % 2 == 0 else "208;16;208"
                frame += "".join(f"\x1b[{r};1H\x1b[48;2;{bg}m{' ' * 40}\x1b[0m" for r in range(4, 22))
            sys.stdout.write(frame); sys.stdout.flush()
            with log_path.open("a", encoding="utf-8") as log:
                log.write(json.dumps({"seq": seq, "key": key, "token": tok, "read_ns": read_ns, "echoed_ns": time.monotonic_ns()}) + "\n")
            seq += 1
    elif role == "flood":
        set_raw(); os.write(1, b"READY_FLOOD\r\n")
        while not (root / "flood.start").exists():
            time.sleep(0.01)
        chunks = 0
        while not (root / "flood.stop").exists():
            os.write(1, (f"\x1b[38;5;{16 + (chunks % 200)}mFLOOD:{chunks:07d} {'x' * 96}\x1b[0m\r\n" * 64).encode())
            chunks += 1
        os.write(1, f"\r\nFLOOD_DONE:{chunks}\r\n".encode()); signal.pause()
    elif role == "raw_nonreader":
        expected = int(extra[0]); set_raw(full=True); os.write(1, b"READY_RAW\r\n")
        while not (root / "raw.release").exists():
            time.sleep(0.01)
        buf, deadline = bytearray(), time.monotonic() + TIMEOUT
        with selectors.DefaultSelector() as sel:
            sel.register(0, selectors.EVENT_READ)
            while len(buf) < expected and time.monotonic() < deadline:
                if sel.select(timeout=0.05):
                    if not (chunk := os.read(0, min(65536, expected - len(buf)))):
                        break
                    buf.extend(chunk)
        (root / "raw-result.json").write_text(json.dumps({"received_bytes": len(buf), "sha256": hashlib.sha256(buf).hexdigest()}))
        os.write(1, b"RAW_DONE\r\n"); signal.pause()
    elif role == "history":
        tag, rows = extra[0], int(extra[1])
        os.write(1, "".join(history_line(tag, r) + "\r\n" for r in range(rows)).encode())
        os.write(1, f"READY_HIST:{tag}:{rows}\r\n".encode()); signal.pause()


def wait_until(fn, label, timeout=TIMEOUT):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if val := fn():
            return val
        time.sleep(0.02)
    raise RuntimeError(f"timed out waiting for {label}")


class PtyClient:
    def __init__(self, lab, cols=160, rows=48, follow=False):
        self.lab, self.tracker, self._stop = lab, HostStreamTracker(), False
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, cols * 8, rows * 16))
        existing = set(lab.control_sockets())
        args = ("sessions", "attach", SESSION) + (("--follow",) if follow else ())
        self.proc = subprocess.Popen(rozi_cmd(lab.binary, lab.rt, *args), env=lab.env, stdin=slave,
                                     stdout=slave, stderr=slave, preexec_fn=lambda: os.login_tty(0))
        os.close(slave)
        self._thread = threading.Thread(target=self._read_loop, daemon=True)
        self._thread.start()
        self.socket = wait_until(lambda: next(iter(set(lab.control_sockets()) - existing), None), "PTY client socket")
        self.pid, self.ep = int(self.socket.stem.removeprefix("control-")), ("--socket", str(self.socket))

    def _read_loop(self):
        with selectors.DefaultSelector() as sel:
            sel.register(self.master, selectors.EVENT_READ)
            try:
                while not self._stop:
                    for _k, _m in sel.select(timeout=0.05):
                        if not (chunk := os.read(self.master, 65536)):
                            return
                        self.tracker.feed(time.monotonic_ns(), chunk)
            except OSError:
                pass

    def write(self, data):
        view = memoryview(data)
        while view:
            view = view[os.write(self.master, view):]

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
                self.proc.kill(); self.proc.wait()
        self._thread.join(timeout=2)
        try:
            os.close(self.master)
        except OSError:
            pass


class Lab:
    def __init__(self, binary, scrollback=5000, initial_role=("interactive",)):
        self.binary = str(Path(binary).resolve(strict=True))
        self.root = Path(tempfile.mkdtemp(prefix="rzr.", dir="/tmp")).resolve()
        self.home, self.rt, self.xdg = self.root / "home", self.root / "rt", self.root / "xdg"
        for d in (self.home, self.rt, self.rt / "config", self.xdg):
            d.mkdir(mode=0o700)
        drop = ("ROZI", "XDG_", "SSH_", "DISPLAY", "WAYLAND_DISPLAY", "SWAYSOCK", "HYPRLAND_")
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(drop)}
        self.env.update(HOME=str(self.home), SHELL="/bin/sh", TERM="xterm-256color", XDG_RUNTIME_DIR=str(self.xdg))
        (self.rt / "config" / "config.toml").write_text(
            f"shell = {json.dumps(self.guest_argv(*initial_role))}\nscrollback = {scrollback}\n"
            '[shell_integration]\nmode = "off"\n[session]\nautosave = false\nresurrect = false\n'
            '[animations]\nenabled = false\n[confirm]\nkill_session = false\n'
            '[updates]\ncheck = false\ncount_usage = false\nrelease_notes = false\n'
        )
        self.clients, self.server_pid = [], None

    def __enter__(self): return self
    def __exit__(self, *_): self.close()

    def guest_argv(self, role, *extra):
        return [sys.executable, str(Path(__file__).resolve()), "--guest", role, str(self.root), *map(str, extra)]

    def rozi(self, *args, timeout=TIMEOUT):
        res = subprocess.run(rozi_cmd(self.binary, self.rt, *args), env=self.env,
                             stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=timeout)
        if res.returncode:
            raise RuntimeError(f"rozi {' '.join(args)} failed: {res.stderr or res.stdout}")
        return res.stdout

    def start_session(self):
        self.rozi("sessions", "new", SESSION, "--detach", "--no-resurrect", "--cwd", str(self.home))
        rt_b = str(self.rt).encode()
        for e in Path("/proc").iterdir():
            if e.name.isdigit():
                try:
                    cmd = (e / "cmdline").read_bytes()
                    if (b"--server" in cmd or b"--fresh-server" in cmd) and rt_b in (e / "environ").read_bytes():
                        self.server_pid = int(e.name)
                        break
                except OSError:
                    pass
        return self.list_panes("--session", SESSION)[0]["id"]

    def control_sockets(self): return sorted(self.rt.rglob("control-*.sock"))
    def list_panes(self, *ep): return json.loads(self.rozi(*ep, "list-panes", "--format", "json"))["data"]

    def wait_joined(self, ep):
        refs = [p["reference"] for p in self.list_panes("--session", SESSION)]
        wait_until(lambda: [p["reference"] for p in self.list_panes(*ep)] == refs, "client session join")

    def split_guest(self, role, *extra):
        before = {p["id"] for p in self.list_panes("--session", SESSION)}
        self.rozi("--session", SESSION, "split", "--cwd", str(self.home), "--argv", *self.guest_argv(role, *extra))
        return wait_until(lambda: next(iter({p["id"] for p in self.list_panes("--session", SESSION)} - before), None), f"{role} pane")

    def wait_pane(self, pane_id, marker, *ep):
        self.rozi(*(ep or ("--session", SESSION)), "capture-pane", "--target", str(pane_id), "--wait-for", marker, "--timeout", f"{int(TIMEOUT)}s")

    def capture_pane(self, pane_id, *ep, scrollback=False, spans=False):
        extra = (["--scrollback", "full"] if scrollback else []) + (["--render", "spans"] if spans else [])
        return json.loads(self.rozi(*(ep or ("--session", SESSION)), "capture-pane", "--target", str(pane_id), *extra, "--format", "json"))["data"]

    def metrics(self, socket):
        self.rozi("--socket", str(socket), "metrics", "--format", "json"); time.sleep(0.05)
        return json.loads(self.rozi("--socket", str(socket), "metrics", "--format", "json"))["data"]

    def attach_pty(self, cols=160, rows=48, follow=False, focus_pane=None, ready_marker=None):
        c = PtyClient(self, cols=cols, rows=rows, follow=follow)
        self.clients.append(c)
        self.wait_joined(c.ep)
        if focus_pane is not None:
            self.rozi(*c.ep, "focus", str(focus_pane))
        if ready_marker is not None and focus_pane is not None:
            self.wait_pane(focus_pane, ready_marker, *c.ep)
        return c

    def add_history_panes(self, prefix, count, rows):
        panes = [(self.split_guest("history", f"{prefix}{i}", rows), f"{prefix}{i}") for i in range(count)]
        for pid, tag in panes:
            self.wait_pane(pid, f"READY_HIST:{tag}:{rows}")
        return panes

    def close(self):
        for c in reversed(self.clients):
            c.close()
        if list(self.rt.rglob(f"session-{SESSION}*.sock")):
            subprocess.run(rozi_cmd(self.binary, self.rt, "sessions", "kill", SESSION), env=self.env,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
        shutil.rmtree(self.root, ignore_errors=True)


def compact_metrics(m):
    srv, tg = m.get("server") or {}, m.get("terminal_graphics") or {}
    return {
        "frames_written": tg.get("frames_written"),
        "frame_interval_p50_us": tg.get("frame_interval_p50_us"),
        "frame_interval_p95_us": tg.get("frame_interval_p95_us"),
        "frame_interval_max_us": tg.get("frame_interval_max_us"),
        "client_inbound_high_water": (m.get("client_inbound") or {}).get("high_water_bytes"),
        "pty_ingress_high_water": (srv.get("pty_ingress") or {}).get("high_water_bytes"),
        "server_outbox_high_water": (srv.get("client_outboxes") or {}).get("high_water_bytes"),
        "resync_shed_bytes": (srv.get("client_resync") or {}).get("shed_bytes"),
        "attach_seed": srv.get("attach_seed"),
    }


def sample_probes(client, lab, count, delay_ms=35, jitter_ms=17):
    t0, c0, s0, recs = time.monotonic(), cpu_ticks(client.pid), cpu_ticks(lab.server_pid), []
    for seq in range(count):
        key = PROBE_KEYS[seq % len(PROBE_KEYS)]
        tok, mark, send_ns = probe_token(seq, key), client.tracker.mark(), time.monotonic_ns()
        client.write(key.encode("ascii"))
        b_ns, s_ns = client.tracker.wait_token(tok, mark, timeout=TIMEOUT)
        recs.append((seq, tok, send_ns, b_ns, s_ns))
        time.sleep((delay_ms + ((seq * 5) % jitter_ms)) / 1000.0)
    elapsed = time.monotonic() - t0
    cpu = {"client": cpu_pct(c0, cpu_ticks(client.pid), elapsed), "server": cpu_pct(s0, cpu_ticks(lab.server_pid), elapsed)}
    log_path = lab.root / "guest-interactive.jsonl"
    guest = {r["seq"]: r for r in map(json.loads, log_path.read_text().splitlines())} if log_path.exists() else {}
    s2r, e2b, s2b, s2s, missing = [], [], [], [], 0
    for seq, tok, send_ns, b_ns, s_ns in recs:
        g = guest.get(seq)
        if not g or g["token"] != tok or b_ns is None:
            missing += 1; continue
        s2r.append((g["read_ns"] - send_ns) / 1000.0)
        e2b.append((b_ns - g["echoed_ns"]) / 1000.0)
        s2b.append((b_ns - send_ns) / 1000.0)
        if s_ns is not None:
            s2s.append((s_ns - send_ns) / 1000.0)
    return {
        "boundary": "host_tty_bytes_submitted (PTY master read, excludes host terminal/GPU scanout)",
        "probes": count, "missing": missing, "sync_frames_observed": client.tracker.sync_frames,
        "send_to_guest_read_us": percentiles(s2r), "guest_echo_to_host_bytes_us": percentiles(e2b),
        "send_to_host_bytes_us": percentiles(s2b), "send_to_sync_frame_end_us": percentiles(s2s),
        "last_token": recs[-1][1] if recs else "",
    }, cpu


def scenario_idle_terminal(binary, probes):
    with Lab(binary) as lab:
        pane = lab.start_session(); lab.wait_pane(pane, "READY_INTERACTIVE")
        c = lab.attach_pty(focus_pane=pane, ready_marker="READY_INTERACTIVE")
        lat, cpu = sample_probes(c, lab, probes)
        cap_ui = json.loads(lab.rozi(*c.ep, "capture-ui", "--format", "json"))["data"]["text"]
        ok = lat["missing"] == 0 and lat["last_token"] in lab.capture_pane(pane, *c.ep)["text"] and lat["last_token"] in cap_ui
        return {"scenario": "idle_terminal", "ok": ok, "latency": lat, "cpu_percent": cpu, "metrics": compact_metrics(lab.metrics(c.socket))}


def scenario_cross_pane_flood(binary, probes):
    with Lab(binary, initial_role=("flood",)) as lab:
        fp = lab.start_session(); lab.wait_pane(fp, "READY_FLOOD")
        ip = lab.split_guest("interactive"); lab.wait_pane(ip, "READY_INTERACTIVE")
        c = lab.attach_pty(focus_pane=ip, ready_marker="READY_INTERACTIVE")
        (lab.root / "flood.start").touch(); time.sleep(0.3)
        lat, cpu = sample_probes(c, lab, probes)
        m = compact_metrics(lab.metrics(c.socket))
        (lab.root / "flood.stop").touch(); lab.wait_pane(fp, "FLOOD_DONE:")
        ok = lat["missing"] == 0 and lat["last_token"] in lab.capture_pane(ip, *c.ep)["text"] and "FLOOD_DONE:" in lab.capture_pane(fp, *c.ep)["text"]
        return {"scenario": "cross_pane_flood", "ok": ok, "latency": lat, "cpu_percent": cpu, "metrics": m}


def scenario_paste_nonreading_raw(binary, probes):
    payload, expected_sha = paste_payload(PASTE_BYTES)
    with Lab(binary, initial_role=("raw_nonreader", PASTE_BYTES)) as lab:
        rp = lab.start_session(); lab.wait_pane(rp, "READY_RAW")
        ip = lab.split_guest("interactive"); lab.wait_pane(ip, "READY_INTERACTIVE")
        ic = lab.attach_pty(focus_pane=ip, ready_marker="READY_INTERACTIVE")
        pc = lab.attach_pty(follow=True, focus_pane=rp)
        released_by_timer, stop_timer = threading.Event(), threading.Event()
        wd = threading.Thread(target=lambda: None if stop_timer.wait(RAW_RELEASE_S) else (released_by_timer.set(), (lab.root / "raw.release").touch()), daemon=True)
        pt = threading.Thread(target=lambda: pc.write(b"\x1b[200~" + payload + b"\x1b[201~"), daemon=True)
        pt.start(); wd.start(); time.sleep(0.05)
        lat, cpu = sample_probes(ic, lab, min(probes, 20), delay_ms=25, jitter_ms=11)
        while_blocked = not released_by_timer.is_set()
        stop_timer.set(); (lab.root / "raw.release").touch(); pt.join(timeout=TIMEOUT); wd.join(timeout=2)
        lab.wait_pane(rp, "RAW_DONE")
        raw_res = json.loads((lab.root / "raw-result.json").read_text())
        raw_ok = raw_res["received_bytes"] == PASTE_BYTES and raw_res["sha256"] == expected_sha
        ok = lat["missing"] == 0 and lat["last_token"] in lab.capture_pane(ip, *ic.ep)["text"] and raw_ok
        return {"scenario": "paste_nonreading_raw", "ok": ok, "paste_bytes": PASTE_BYTES,
                "raw_release_deadline_s": RAW_RELEASE_S, "completed_while_raw_blocked": while_blocked,
                "raw_payload_verified": raw_ok, "raw_received_bytes": raw_res["received_bytes"],
                "latency": lat, "cpu_percent": cpu, "metrics": compact_metrics(lab.metrics(ic.socket))}


def scenario_continuous_resize(binary, probes):
    with Lab(binary) as lab:
        ip = lab.start_session(); lab.wait_pane(ip, "READY_INTERACTIVE")
        hist = lab.add_history_panes("R", 3, 500)
        c = lab.attach_pty(cols=160, rows=48, focus_pane=ip, ready_marker="READY_INTERACTIVE")
        steps, done = [(120 + (i % 15) * 4, 34 + (i % 9) * 2) for i in range(45)], threading.Event()
        def sweep():
            for cols, rows in steps:
                c.resize(cols, rows); time.sleep(0.035)
            c.resize(160, 48); done.set()
        th = threading.Thread(target=sweep, daemon=True); th.start()
        lat, cpu = sample_probes(c, lab, min(probes, 25), delay_ms=45, jitter_ms=13); th.join(timeout=TIMEOUT)
        all_p = [ip] + [p for p, _ in hist]
        wait_until(lambda: all(
            (lab.capture_pane(p, "--session", SESSION, spans=True)["frame"]["width"],
             lab.capture_pane(p, "--session", SESSION, spans=True)["frame"]["height"]) ==
            (lab.capture_pane(p, *c.ep, spans=True)["frame"]["width"],
             lab.capture_pane(p, *c.ep, spans=True)["frame"]["height"]) for p in all_p), "pane geometry convergence")
        hist_ok = all(f"READY_HIST:{t}:500" in lab.capture_pane(p, *c.ep)["text"] for p, t in hist)
        ok = lat["missing"] == 0 and lat["last_token"] in lab.capture_pane(ip, *c.ep)["text"] and hist_ok and done.is_set()
        return {"scenario": "continuous_resize", "ok": ok, "panes": len(all_p), "resize_steps": len(steps),
                "latency": lat, "cpu_percent": cpu, "metrics": compact_metrics(lab.metrics(c.socket))}


def scenario_deep_history_attach(binary, probes, rows=5000):
    with Lab(binary, scrollback=rows + 200, initial_role=("interactive", rows)) as lab:
        ip = lab.start_session(); lab.wait_pane(ip, "READY_INTERACTIVE")
        hist = lab.add_history_panes("D", 3, rows)
        c1 = lab.attach_pty(focus_pane=ip, ready_marker="READY_INTERACTIVE")
        res2 = {}
        def attach2():
            t0 = time.monotonic_ns()
            c2 = lab.attach_pty(follow=True)
            first_ns, _ = c2.tracker.wait_token("READY_INTERACTIVE", 0, timeout=TIMEOUT)
            res2.update(client=c2, first_us=None if first_ns is None else round((first_ns - t0) / 1000.0, 1))
        th = threading.Thread(target=attach2, daemon=True); th.start()
        lat, cpu = sample_probes(c1, lab, min(probes, 25), delay_ms=25, jitter_ms=11); th.join(timeout=TIMEOUT)
        c2 = res2["client"]
        wait_until(lambda: (lab.metrics(c1.socket).get("server") or {}).get("attach_seed", {}).get("active_clients") == 0, "attach seed")
        matches = []
        for pid, tag in hist:
            srv = [l for l in lab.capture_pane(pid, "--session", SESSION, scrollback=True)["text"].splitlines() if l.startswith(f"H{tag}:")]
            cli = [l for l in lab.capture_pane(pid, *c2.ep, scrollback=True)["text"].splitlines() if l.startswith(f"H{tag}:")]
            matches.append(len(srv) == rows and cli == srv and hashlib.sha256(("\n".join(cli) + "\n").encode()).hexdigest() == plain_history_digest(tag, rows))
        ok = lat["missing"] == 0 and all(matches) and res2.get("first_us") is not None
        return {"scenario": "deep_history_attach", "ok": ok, "panes": 4, "rows_per_pane": rows,
                "existing_client_latency": lat, "cpu_percent": cpu, "new_client_attach_to_first_host_bytes_us": res2.get("first_us"),
                "history_panes_verified": sum(matches), "metrics": compact_metrics(lab.metrics(c1.socket))}


def scenario_desktop_input_to_frame(binary, desktop, probes):
    missing_tools = [t for t in ("sway", "swaymsg", "wtype", "grim") if not shutil.which(t)]
    if not desktop or missing_tools:
        return {"scenario": "desktop_input_to_frame", "status": "skipped", "ok": True,
                "blocker": "--desktop not supplied" if not desktop else f"missing tools: {', '.join(missing_tools)}"}
    desktop, procs = str(Path(desktop).resolve(strict=True)), []
    with Lab(binary, initial_role=("interactive", 0, "color")) as lab:
        try:
            pane = lab.start_session(); lab.wait_pane(pane, "READY_INTERACTIVE")
            conf = lab.root / "sway.conf"
            conf.write_text("xwayland disable\noutput HEADLESS-1 mode --custom 1280x720@60Hz\ndefault_border none\n")
            sway = subprocess.Popen(["sway", "--unsupported-gpu", "-c", str(conf)],
                                    env={**lab.env, "WLR_BACKENDS": "headless", "WLR_LIBINPUT_NO_DEVICES": "1"},
                                    stdout=(lab.root / "sway.log").open("wb"), stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
            procs.append(sway)
            swaysock, wayland = wait_until(lambda: (
                (s[0], os.path.basename(d[0])) if (s := glob.glob(f"{lab.xdg}/sway-ipc.*.{sway.pid}.sock"))
                and (d := [p for p in glob.glob(f"{lab.xdg}/wayland-*") if not p.endswith(".lock")]) else None
            ), "private headless sway")
            desk_env = {**lab.env, "SWAYSOCK": swaysock, "WAYLAND_DISPLAY": wayland}
            procs.append(subprocess.Popen(["wtype", "-s", "3600000", "-k", "Shift_L"], env=desk_env))
            desk_proc = subprocess.Popen(rozi_cmd(desktop, lab.rt, "sessions", "attach", SESSION), env=desk_env,
                                         stdout=(lab.root / "desktop.log").open("wb"), stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
            procs.append(desk_proc)
            sock = wait_until(lambda: next(iter(lab.control_sockets()), None), "rozi-desktop socket", timeout=30)
            ep = ("--socket", str(sock))
            lab.wait_joined(ep); lab.wait_pane(pane, "READY_INTERACTIVE", *ep); lab.rozi(*ep, "focus", str(pane))
            subprocess.run(["swaymsg", "[app_id=.*] focus"], env=desk_env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            time.sleep(0.2)
            crop, grim_us = "40,120 120x120", []
            for _ in range(5):
                g0 = time.monotonic_ns()
                subprocess.check_output(["grim", "-t", "ppm", "-g", crop, "-"], env=desk_env)
                grim_us.append((time.monotonic_ns() - g0) / 1000.0)
            n_probes, s2r, e2p, s2p, missing, last_tok = min(probes, 10), [], [], [], 0, ""
            t0, d0, s0 = time.monotonic(), cpu_ticks(desk_proc.pid), cpu_ticks(lab.server_pid)
            for seq in range(n_probes):
                key = PROBE_KEYS[seq % len(PROBE_KEYS)]
                last_tok, expect = probe_token(seq, key), ("green" if seq % 2 == 0 else "magenta")
                send_ns = time.monotonic_ns()
                subprocess.run(["wtype", "--", key], env=desk_env, check=True)
                pix_ns, deadline = None, time.monotonic() + 5.0
                while time.monotonic() < deadline:
                    if classify_flip_color(ppm_mean_rgb(subprocess.check_output(["grim", "-t", "ppm", "-g", crop, "-"], env=desk_env))) == expect:
                        pix_ns = time.monotonic_ns(); break
                rows = {r["seq"]: r for r in map(json.loads, (lab.root / "guest-interactive.jsonl").read_text().splitlines())}
                g = rows.get(seq)
                if not g or g["token"] != last_tok or pix_ns is None:
                    missing += 1
                else:
                    s2r.append((g["read_ns"] - send_ns) / 1000.0)
                    e2p.append((pix_ns - g["echoed_ns"]) / 1000.0)
                    s2p.append((pix_ns - send_ns) / 1000.0)
                time.sleep(0.05)
            elapsed = time.monotonic() - t0
            cap_ui = json.loads(lab.rozi(*ep, "capture-ui", "--format", "json"))["data"]["text"]
            return {
                "scenario": "desktop_input_to_frame", "status": "ok", "ok": missing == 0 and last_tok in cap_ui,
                "boundary": "compositor_pixel_presentation (headless sway HEADLESS-1 crop via grim -t ppm)",
                "probes": n_probes, "missing": missing, "grim_capture_overhead_us": percentiles(grim_us),
                "send_to_guest_read_us": percentiles(s2r), "guest_echo_to_compositor_pixel_us": percentiles(e2p),
                "send_to_compositor_pixel_us": percentiles(s2p),
                "cpu_percent": {"client": cpu_pct(d0, cpu_ticks(desk_proc.pid), elapsed), "server": cpu_pct(s0, cpu_ticks(lab.server_pid), elapsed)},
                "metrics": compact_metrics(lab.metrics(sock)),
                "limitations": [
                    "send_to_guest_read_us includes wtype subprocess startup per key",
                    "guest_echo_to_compositor_pixel_us is quantized by grim -t ppm capture overhead",
                    "headless wlroots HEADLESS-1 exercises Wayland commit/present without physical GPU scanout",
                    "rozi-desktop/tui-lipan-desktop does not emit host TTY bytes or populate terminal_graphics.frames_written",
                ],
            }
        finally:
            for p in reversed(procs):
                if p.poll() is None:
                    p.terminate()
                    try:
                        p.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        p.kill()


def main():
    if sys.argv[1:2] == ["--guest"]:
        run_guest(sys.argv[2], sys.argv[3], sys.argv[4:]); return 0
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("binary", help="built rozi binary to measure")
    p.add_argument("--desktop", help="built rozi-desktop binary for isolated headless sway run")
    p.add_argument("--scenario", action="append", choices=ALL_SCENARIOS, help="scenario (repeatable; default: all)")
    p.add_argument("--probes", type=int, default=30, help="probes per scenario (default: 30)")
    args = p.parse_args()
    if sys.platform != "linux":
        p.error("requires Linux PTYs and /proc")
    runners = {
        "idle_terminal": lambda: scenario_idle_terminal(args.binary, args.probes),
        "cross_pane_flood": lambda: scenario_cross_pane_flood(args.binary, args.probes),
        "paste_nonreading_raw": lambda: scenario_paste_nonreading_raw(args.binary, args.probes),
        "continuous_resize": lambda: scenario_continuous_resize(args.binary, args.probes),
        "deep_history_attach": lambda: scenario_deep_history_attach(args.binary, args.probes),
        "desktop_input_to_frame": lambda: scenario_desktop_input_to_frame(args.binary, args.desktop, args.probes),
    }
    results = [runners[name]() for name in (args.scenario or list(ALL_SCENARIOS))]
    ver = subprocess.check_output([str(Path(args.binary).resolve(strict=True)), "--version"], text=True).strip()
    print(json.dumps({"binary": str(Path(args.binary).resolve()), "version": ver, "results": results}, indent=2), flush=True)
    return 0 if all(r.get("ok") for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
