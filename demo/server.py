#!/usr/bin/env python3
"""Graphicle's hosted demo: ask a large repository a question, or point at a pixel of a screenshot.

A thin, read-only web server that runs the `graphicle` binary for each request, `graphicle ask --pack` and
`graphicle pixel`, with fixed arguments and never a shell. Graphicle's own local server (`graphicle serve`,
`graphicle open`) is never exposed: it has write APIs.

Safety and cost:
- a rate limit per client address, kept in memory;
- at most `max_concurrent` model requests at once;
- a daily dollar cap: the spend log's total for the day (UTC) from `graphicle usage`, over every data folder;
  the profiles' own `max_cost_per_day` in the models file stays the hard stop;
- at the cap, or with no model key, the curated questions' stored answers are shown, with their recorded cost;
- nothing a visitor sends is logged or kept: a question goes to the binary only, a screenshot is a temporary
  file deleted after the call, and the request log has no addresses, questions or answers. The spend log keeps
  only its own fields: when, which command and model, the project, tokens, cost and status.

Configuration: the JSON file in DEMO_CONFIG (see demo.example.json). The model key comes from the environment
variable the models file names (MODEL_API_KEY for the Meta Model API), never from the configuration.
"""
import base64
import ipaddress
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
from collections import OrderedDict, deque
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer as _StdThreadingHTTPServer
from urllib.parse import urlparse

HERE = os.path.dirname(os.path.abspath(__file__))
MAX_BODY = 12 << 20
MAX_IMAGE = 8 << 20
MAX_IMAGE_B64 = ((MAX_IMAGE + 2) // 3) * 4 + 4
MAX_QUESTION = 600
MAX_XFF_HEADER_BYTES = 4096
STATIC_ALLOWLIST = frozenset({"index.html", "app.js", "style.css"})
STATIC_TYPES = {".html": "text/html; charset=utf-8", ".js": "text/javascript; charset=utf-8",
                ".css": "text/css; charset=utf-8", ".svg": "image/svg+xml", ".png": "image/png"}
KNOWN_PATHS = {"/", "/healthz", "/api/config", "/api/ask", "/api/pixel", "/app.js", "/style.css"}
SECURITY_HEADERS = {
    "Content-Security-Policy": "default-src 'self'; img-src 'self' data: blob:; style-src 'self'; "
                               "script-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'",
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer",
    "X-Frame-Options": "DENY",
    "Cache-Control": "no-store",
}


class ThreadingHTTPServer(_StdThreadingHTTPServer):
    """ThreadingHTTPServer with bounded active worker threads and queue size."""

    daemon_threads = True
    request_queue_size = 64

    def __init__(self, server_address, RequestHandlerClass, bind_and_activate=True, max_workers=64):
        self.max_workers = max(1, int(max_workers))
        self._worker_slots = threading.BoundedSemaphore(self.max_workers)
        super().__init__(server_address, RequestHandlerClass, bind_and_activate=bind_and_activate)

    def process_request(self, request, client_address):
        if not self._worker_slots.acquire(blocking=False):
            body = b'{"error": "Server busy; try again later."}'
            try:
                request.sendall(
                    b"HTTP/1.1 503 Service Unavailable\r\n"
                    b"Content-Type: application/json; charset=utf-8\r\n"
                    b"Content-Length: %d\r\n"
                    b"Connection: close\r\n\r\n%s" % (len(body), body)
                )
            except OSError:
                pass
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except BaseException:
            self._worker_slots.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self._worker_slots.release()


def parse_ip(value):
    if not value or len(value) > 64:
        return None
    try:
        return ipaddress.ip_address(value)
    except ValueError:
        return None


def parse_trusted_proxies(entries):
    nets = []
    for entry in entries or ():
        nets.append(ipaddress.ip_network(str(entry).strip(), strict=False))
    return nets


def load_config(path):
    with open(path) as f:
        return load_config_dict(json.load(f))


def load_config_dict(config):
    config = dict(config)
    config.setdefault("listen", "0.0.0.0")
    config.setdefault("port", 8080)
    config.setdefault("binary", "graphicle")
    config.setdefault("daily_cap_usd", 10.0)
    config.setdefault("max_concurrent", 2)
    config.setdefault("max_http_workers", 64)
    config.setdefault("per_minute", 3)
    config.setdefault("per_day", 30)
    config.setdefault("trust_proxy", False)
    config.setdefault("trusted_proxies", [])
    config.setdefault("timeout_seconds", 300)
    config.setdefault("key_env", "MODEL_API_KEY")
    config.setdefault("state_dir", tempfile.mkdtemp(prefix="graphicle-demo-"))
    for repo in config["repos"]:
        for field in ("id", "github", "commit", "data_dir", "project"):
            if not repo.get(field):
                raise SystemExit(f"repos[].{field} is required")
    return config


class Limiter:
    """At most `per_minute` and `per_day` requests for each key (a client address)."""

    MAX_KEYS = 100_000

    def __init__(self, per_minute, per_day, max_keys=MAX_KEYS):
        self.per_minute, self.per_day = per_minute, per_day
        self.max_keys = max(1, int(max_keys))
        self.seen = OrderedDict()
        self.lock = threading.Lock()

    def _evict_locked(self, now):
        while self.seen:
            _, oldest_times = next(iter(self.seen.items()))
            if not oldest_times or now - oldest_times[-1] > 86400 or len(self.seen) > self.max_keys:
                self.seen.popitem(last=False)
            else:
                break

    def allow(self, key, now=None):
        now = time.time() if now is None else now
        with self.lock:
            times = self.seen.get(key)
            if times is None:
                times = deque()
                self.seen[key] = times
            else:
                self.seen.move_to_end(key)
            while times and now - times[0] > 86400:
                times.popleft()
            last_minute = sum(1 for t in times if now - t < 60)
            if last_minute >= self.per_minute:
                self._evict_locked(now)
                return False, 60
            if len(times) >= self.per_day:
                retry = int(86400 - (now - times[0])) + 1
                self._evict_locked(now)
                return False, retry
            times.append(now)
            self._evict_locked(now)
            return True, 0


def github_link(repo, path, line=None, end=None):
    url = f"https://github.com/{repo['github']}/blob/{repo['commit']}/{path}"
    if line:
        url += f"#L{line}" + (f"-L{end}" if end and end != line else "")
    return url


def image_type(data):
    if data.startswith(b"\x89PNG\r\n\x1a\n"):
        return ".png"
    if data.startswith(b"\xff\xd8"):
        return ".jpg"
    if data.startswith(b"RIFF") and data[8:12] == b"WEBP":
        return ".webp"
    if data.startswith(b"GIF87a") or data.startswith(b"GIF89a"):
        return ".gif"
    return None


def image_dimensions(data):
    """Return (width, height) from a PNG, GIF, JPEG, or WebP header, or None."""
    n = len(data)
    width = height = 0
    if data.startswith(b"\x89PNG\r\n\x1a\n") and data[12:16] == b"IHDR" and n >= 24:
        width = int.from_bytes(data[16:20], "big")
        height = int.from_bytes(data[20:24], "big")
    elif (data.startswith(b"GIF87a") or data.startswith(b"GIF89a")) and n >= 10:
        width = int.from_bytes(data[6:8], "little")
        height = int.from_bytes(data[8:10], "little")
    elif data.startswith(b"\xff\xd8"):
        i = 2
        while i + 1 < n:
            while i + 1 < n and data[i] == 0xFF and data[i + 1] == 0xFF:
                i += 1
            if i + 1 >= n or data[i] != 0xFF:
                return None
            marker = data[i + 1]
            if 0xC0 <= marker <= 0xCF and marker not in (0xC4, 0xC8, 0xCC):
                if i + 9 > n:
                    return None
                height = int.from_bytes(data[i + 5:i + 7], "big")
                width = int.from_bytes(data[i + 7:i + 9], "big")
                return (width, height) if width > 0 and height > 0 else None
            if marker == 0x01 or 0xD0 <= marker <= 0xD9:
                i += 2
                continue
            if i + 4 > n:
                return None
            seg_len = int.from_bytes(data[i + 2:i + 4], "big")
            if seg_len < 2:
                return None
            i += 2 + seg_len
        return None
    elif data.startswith(b"RIFF") and data[8:12] == b"WEBP" and n >= 16:
        chunk = data[12:16]
        if chunk == b"VP8 " and n >= 30:
            width = int.from_bytes(data[26:28], "little") & 0x3FFF
            height = int.from_bytes(data[28:30], "little") & 0x3FFF
        elif chunk == b"VP8L" and n >= 25:
            bits = int.from_bytes(data[21:25], "little")
            width = (bits & 0x3FFF) + 1
            height = ((bits >> 14) & 0x3FFF) + 1
        elif chunk == b"VP8X" and n >= 30:
            width = int.from_bytes(data[24:27], "little") + 1
            height = int.from_bytes(data[27:30], "little") + 1
        else:
            return None
    else:
        return None
    return (width, height) if width > 0 and height > 0 else None


def normalized(question):
    return re.sub(r"\s+", " ", question.strip().lower())


class Demo:
    def __init__(self, config):
        self.config = config
        self.repos = {r["id"]: r for r in config["repos"]}
        self.trusted_proxies = parse_trusted_proxies(config.get("trusted_proxies"))
        self.limiter = Limiter(config["per_minute"], config["per_day"])
        self.running = threading.BoundedSemaphore(config["max_concurrent"])
        self.spend_cache = (0.0, None)
        self.spend_epoch = 0
        self.last_pending_usd = 0.0
        self.in_flight = {}
        self.next_call_id = 0
        self.failed_spend_by_day = {}
        self.spend_lock = threading.RLock()
        self.spend_refresh_lock = threading.Lock()
        self.models_config = self._load_models()
        curated = config.get("curated")
        self.curated = []
        if curated and os.path.exists(curated):
            with open(curated) as f:
                self.curated = json.load(f)
        self.last_failure = None
        self.paused_until = 0.0
        self.home = os.path.join(config["state_dir"], "home")
        self.scratch = os.path.join(config["state_dir"], "scratch")
        os.makedirs(self.home, mode=0o700, exist_ok=True)
        os.makedirs(self.scratch, mode=0o700, exist_ok=True)

    def _load_models(self):
        path = self.config.get("models")
        if not path or not os.path.isfile(path):
            return {}
        try:
            with open(path) as f:
                data = json.load(f)
            return data if isinstance(data, dict) else {}
        except (OSError, ValueError):
            return {}

    def _profile_worst_cost(self, name, ask_budget=None):
        models = self.models_config.get("models") or {}
        profile = models.get(name) if isinstance(models, dict) else None
        if not isinstance(profile, dict):
            return 0.0
        price = profile.get("price") or {}
        if not isinstance(price, dict):
            return 0.0
        input_limit = int(profile.get("input_limit") or 16000)
        if ask_budget:
            input_limit = min(input_limit, int(ask_budget))
        output_limit = int(profile.get("output_limit") or 2048)
        worst = (
            input_limit * float(price.get("input") or 0.0) / 1_000_000.0
            + output_limit * float(price.get("output") or 0.0) / 1_000_000.0
            + float(price.get("per_image") or 0.0)
        )
        cap = profile.get("max_cost_per_call")
        if cap is not None:
            worst = min(worst, float(cap))
        return max(0.0, worst)

    def estimate_call_cost(self, path):
        models = self.models_config.get("models") or {}
        if isinstance(models, dict) and models:
            reader_name = self.config.get("ask_profile") or self.models_config.get("default_model")
            if path == "/api/ask":
                cost = self._profile_worst_cost(reader_name, self.config.get("ask_budget"))
            else:
                sam_name = "sam" if "sam" in models else next((k for k in models if k.startswith("sam-")), None)
                cost = self._profile_worst_cost(sam_name) + self._profile_worst_cost(
                    self.models_config.get("default_model")
                )
            if cost > 0:
                return cost
        return max(0.0, float(self.config.get("default_call_reserve_usd") or 0.0))

    # ---- the binary
    def env(self):
        env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": self.home, "LANG": "C.UTF-8",
               "GRAPHICLE_FRESHNESS": "off", "GRAPHICLE_NO_UPDATE_NOTIFIER": "1",
               "GRAPHICLE_NO_BROWSER": "1"}
        for name in [self.config["key_env"]] + self.config.get("pass_env", []):
            if os.environ.get(name):
                env[name] = os.environ[name]
        return env

    def graphicle(self, repo, args, timeout=None):
        argv = [self.config["binary"], "--data-dir", repo["data_dir"]]
        if self.config.get("models"):
            argv += ["--config", self.config["models"]]
        done = subprocess.run(argv + args, capture_output=True, text=True, env=self.env(),
                              timeout=timeout or self.config["timeout_seconds"], stdin=subprocess.DEVNULL)
        if done.returncode != 0:
            last = [line for line in done.stderr.strip().splitlines() if line.strip()][-1:] or ["failed"]
            self.last_failure = last[0][:500]  # for the operator's tests; never logged or sent
            raise CallFailed(last[0])
        return json.loads(done.stdout)

    def live(self):
        return (bool(self.config.get("live", True)) and bool(os.environ.get(self.config["key_env"]))
                and time.time() >= self.paused_until)

    def _extra_spend_locked(self):
        day = datetime.now(timezone.utc).strftime("%Y-%m-%d")
        for old_day in [d for d in self.failed_spend_by_day if d != day]:
            del self.failed_spend_by_day[old_day]
        in_flight_sum = sum(cost for d, cost in self.in_flight.values() if d == day)
        extra_in_flight = max(0.0, in_flight_sum - self.last_pending_usd)
        return extra_in_flight + self.failed_spend_by_day.get(day, 0.0)

    def spent_today(self, force=False, nonblocking=False):
        """The day's spend (UTC) in US dollars over every data folder, from the spend logs."""
        with self.spend_lock:
            amount, when = self.spend_cache
            if not force and when is not None and time.time() - when < 15:
                return amount + self._extra_spend_locked()
            cached_fallback = amount + self._extra_spend_locked()

        acquired = self.spend_refresh_lock.acquire(blocking=not nonblocking)
        if not acquired:
            return cached_fallback
        try:
            with self.spend_lock:
                amount, when = self.spend_cache
                if not force and when is not None and time.time() - when < 15:
                    return amount + self._extra_spend_locked()
                start_epoch = self.spend_epoch
            day = datetime.now(timezone.utc).strftime("%Y-%m-%d")
            total = 0.0
            pending_total = 0.0
            for data_dir in sorted({r["data_dir"] for r in self.repos.values()}):
                try:
                    report = self.graphicle({"data_dir": data_dir}, ["usage", "--since", day, "--json"], 60)
                    total += float(report.get("total", {}).get("cost_usd") or 0.0)
                    for pending in report.get("pending") or ():
                        pending_total += float(pending.get("worst_cost_usd") or 0.0)
                except (CallFailed, subprocess.TimeoutExpired, ValueError):
                    total = float("inf")  # an unreadable log stops live calls
            total_with_pending = total + pending_total
            with self.spend_lock:
                if self.spend_epoch == start_epoch:
                    self.spend_cache = (total_with_pending, time.time())
                    self.last_pending_usd = pending_total
                else:
                    self.spend_cache = (total_with_pending, None)
                    self.last_pending_usd = 0.0
                return total_with_pending + self._extra_spend_locked()
        finally:
            self.spend_refresh_lock.release()

    def budget_left(self):
        return self.spent_today() < float(self.config["daily_cap_usd"])

    def reserve_live_call(self, path):
        custom_spend_fn = (
            "budget_left" in self.__dict__
            or "spent_today" in self.__dict__
            or type(self).budget_left is not Demo.budget_left
            or type(self).spent_today is not Demo.spent_today
        )
        if custom_spend_fn:
            with self.spend_lock:
                if not self.live() or not self.budget_left():
                    return False, None
                self.next_call_id += 1
                call_id = self.next_call_id
                day = datetime.now(timezone.utc).strftime("%Y-%m-%d")
                self.in_flight[call_id] = (day, self.estimate_call_cost(path))
                return True, call_id
        while True:
            with self.spend_lock:
                epoch = self.spend_epoch
            self.spent_today(force=True)
            with self.spend_lock:
                if self.spend_epoch != epoch or self.spend_cache[1] is None:
                    continue
                if not self.live():
                    return False, None
                amount, _ = self.spend_cache
                if amount + self._extra_spend_locked() >= float(self.config["daily_cap_usd"]):
                    return False, None
                self.next_call_id += 1
                call_id = self.next_call_id
                day = datetime.now(timezone.utc).strftime("%Y-%m-%d")
                self.in_flight[call_id] = (day, self.estimate_call_cost(path))
                return True, call_id

    def finish_live_call(self, call_id, failed_billable=False):
        with self.spend_lock:
            entry = self.in_flight.pop(call_id, None)
            if failed_billable and entry is not None:
                day, reserved = entry
                if reserved > 0.0:
                    self.failed_spend_by_day[day] = self.failed_spend_by_day.get(day, 0.0) + reserved
            self.spend_epoch += 1
            self.spend_cache = (self.spend_cache[0], None)
            self.last_pending_usd = 0.0

    # ---- answers
    def stored(self, repo_id, question):
        for entry in self.curated:
            if entry.get("repo") == repo_id and normalized(entry.get("question", "")) == normalized(question):
                return dict(entry, stored=True)
        return None

    def ask(self, repo, question):
        args = ["ask", "--pack", "--project", repo["project"], "--layout", "cache", "--json"]
        if self.config.get("ask_profile"):
            args += ["--model", self.config["ask_profile"]]
        if self.config.get("ask_budget"):
            args += ["--budget", str(int(self.config["ask_budget"]))]
        report = self.graphicle(repo, args + ["--", question])
        citations = [dict(c, url=github_link(repo, c["path"], c.get("line"), c.get("end_line")))
                     for c in report.get("citations", []) if c.get("valid")]
        usage = report.get("usage") or {}
        input_tokens = usage.get("input_tokens") or 0
        return {"answer": report.get("answer", ""), "citations": citations,
                "invalid_citations": report.get("invalid_citations", 0),
                "model": report.get("model"), "usage": usage,
                "cached_share": round((usage.get("cached_tokens") or 0) / input_tokens, 3) if input_tokens else None,
                "pack": pack_makeup(report.get("pack") or {})}

    def pixel(self, repo, image, x, y):
        suffix = image_type(image)
        handle, path = tempfile.mkstemp(suffix=suffix, dir=self.scratch)
        try:
            with os.fdopen(handle, "wb") as f:
                f.write(image)
            report = self.graphicle(repo, ["pixel", path, "--at", f"{x},{y}", "--project", repo["project"],
                                           "--json"])
        finally:
            os.unlink(path)
        report.pop("screenshot", None)  # it names the temporary file
        for c in report.get("candidates", []):
            c["url"] = github_link(repo, c["path"], c.get("line"))
            for caller in c.get("callers", []):
                caller["url"] = github_link(repo, caller["path"], caller.get("line"))
        return report


def pack_makeup(pack):
    """What the pack held, in a visitor's words: its layout, files and tokens, the repository part that is the
    same for every question (and so cached) and the question part, the budget and the time to pack."""
    rows = {}
    if pack.get("layout"):
        rows["layout"] = pack["layout"]
    if isinstance(pack.get("included"), list):
        rows["files in the pack"] = len(pack["included"])
    tokens, prefix = pack.get("tokens"), pack.get("prefix_tokens")
    if isinstance(tokens, int):
        rows["tokens in the pack"] = tokens
    if isinstance(prefix, int) and prefix > 0:
        rows["repository part (the same for every question)"] = prefix
        if isinstance(tokens, int):
            rows["question part"] = tokens - prefix
    if isinstance(pack.get("budget"), int):
        rows["budget"] = pack["budget"]
    if isinstance(pack.get("seconds"), (int, float)):
        rows["packed in"] = f"{pack['seconds']:.1f} s"
    return rows


class CallFailed(Exception):
    pass


PROVIDER_PREFIX_RE = re.compile(
    r"^(?:graphicle:\s+)?provider (?:returned http|refused \(http) (\d{3})(?:\)|:|\s|$)",
    re.I,
)
CREDIT_PHRASE_RE = re.compile(r"\b(?:insufficient|quota|credits?|billing|payment)\b", re.I)


def out_of_credits(message):
    """A provider's refusal that says the account cannot pay for more calls."""
    for line in (message or "").splitlines():
        stripped = line.strip()
        match = PROVIDER_PREFIX_RE.search(stripped)
        if not match:
            continue
        if match.group(1) == "402" or CREDIT_PHRASE_RE.search(stripped[match.end():]):
            return True
    return False


def public_error(message):
    """A binary's error as a visitor may read it: the cap's refusal in plain words, else a generic line."""
    if "Refused before sending" in message or "max_cost_per_day" in message:
        return "The demo's budget for today is used up."
    if "max_cost_per_call" in message:
        return "This request would cost more than the demo allows for one call."
    return "The request failed. Please try again later."


def make_handler(demo):
    static_root = os.path.realpath(os.path.join(HERE, "static"))

    class Handler(BaseHTTPRequestHandler):
        server_version = "graphicle-demo"
        sys_version = ""
        timeout = 15

        def log_message(self, *args):  # no addresses, no paths with user text
            pass

        def log(self, status, started):
            path = urlparse(self.path).path
            shown = path if path in KNOWN_PATHS else "(other)"  # a typed path is visitor text
            print(f"{datetime.now(timezone.utc).strftime('%H:%M:%SZ')} {self.command} {shown} {status} "
                  f"{time.time() - started:.1f}s", flush=True)

        def client(self):
            peer_ip = parse_ip(self.client_address[0])
            peer = str(peer_ip) if peer_ip is not None else str(self.client_address[0])
            if not demo.config.get("trust_proxy"):
                return peer
            trusted = getattr(demo, "trusted_proxies", ())
            if trusted and (peer_ip is None or not any(peer_ip in net for net in trusted)):
                return peer
            headers = self.headers.get_all("X-Forwarded-For") or []
            if not headers or sum(len(h) for h in headers) > MAX_XFF_HEADER_BYTES:
                return peer
            raw_hops = [part.strip() for h in headers for part in h.split(",") if part.strip()]
            if not raw_hops:
                return peer
            for raw in reversed(raw_hops):
                ip = parse_ip(raw)
                if ip is None:
                    return peer
                if not trusted or not any(ip in net for net in trusted):
                    return str(ip)
            first_ip = parse_ip(raw_hops[0])
            return str(first_ip) if first_ip is not None else peer

        def send(self, status, body, content_type="application/json; charset=utf-8", extra=None):
            data = body if isinstance(body, bytes) else json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            for k, v in {**SECURITY_HEADERS, **(extra or {})}.items():
                self.send_header(k, v)
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            started = time.time()
            path = urlparse(self.path).path
            status = 200
            if path == "/healthz":
                self.send(200, {"ok": True})
            elif path == "/api/config":
                spent = (demo.spent_today(nonblocking=True)
                         if "spent_today" not in demo.__dict__ and type(demo).spent_today is Demo.spent_today
                         else demo.spent_today())
                self.send(200, {
                    "repos": [{"id": r["id"], "github": r["github"], "commit": r["commit"],
                               "pixel": bool(r.get("pixel"))} for r in demo.repos.values()],
                    "live": demo.live(), "daily_cap_usd": demo.config["daily_cap_usd"],
                    "spent_today_usd": round(min(spent, 1e9), 4),
                    "curated": [{"repo": c["repo"], "question": c["question"], "mode": c.get("mode")}
                                for c in demo.curated]})
            else:
                name = "index.html" if path == "/" else path.lstrip("/")
                if name not in STATIC_ALLOWLIST:
                    status = 404
                    self.send(404, {"error": "not found"})
                else:
                    full = os.path.realpath(os.path.join(static_root, name))
                    if not full.startswith(static_root + os.sep) or not os.path.isfile(full):
                        status = 404
                        self.send(404, {"error": "not found"})
                    else:
                        with open(full, "rb") as f:
                            self.send(200, f.read(), STATIC_TYPES.get(os.path.splitext(full)[1], "text/plain"))
            self.log(status, started)

        def do_POST(self):
            started = time.time()
            status, body = self.post()
            self.send(status, body, extra={"Retry-After": str(body.get("retry_after"))}
                      if body.get("retry_after") else None)
            self.log(status, started)

        def post(self):
            path = urlparse(self.path).path
            if path not in ("/api/ask", "/api/pixel"):
                return 404, {"error": "not found"}
            raw_len = self.headers.get("Content-Length")
            if raw_len is None:
                return 413, {"error": "The request is too large."}
            try:
                length = int(raw_len)
            except ValueError:
                return 400, {"error": "Invalid Content-Length."}
            if length <= 0 or length > MAX_BODY:
                return 413, {"error": "The request is too large."}
            allowed, retry = demo.limiter.allow(self.client())
            if not allowed:
                return 429, {"error": "Too many requests from your address; try again later.",
                             "retry_after": retry}
            raw_body = self.rfile.read(length)
            if len(raw_body) != length:
                return 400, {"error": "Incomplete request body."}
            try:
                request = json.loads(raw_body)
            except ValueError:
                return 400, {"error": "The request is not JSON."}
            if not isinstance(request, dict):
                return 400, {"error": "The request is not a JSON object."}
            repo_id = request.get("repo")
            repo = demo.repos.get(repo_id) if isinstance(repo_id, str) else None
            if not repo:
                return 400, {"error": "Unknown repository."}
            stored = None
            if path == "/api/ask":
                question = str(request.get("question") or "").strip()
                if not 3 <= len(question) <= MAX_QUESTION:
                    return 400, {"error": f"Ask a question of 3 to {MAX_QUESTION} characters."}
                stored = demo.stored(repo["id"], question)
                if not demo.live() or not demo.budget_left():
                    if stored:
                        return 200, stored
                    return 503, {"error": "Live answers are paused (no budget left today). The curated "
                                          "questions below have recorded answers.", "paused": True}
            else:
                if not repo.get("pixel"):
                    return 400, {"error": "Pixel to code is set up for the vscode repository only."}
                try:
                    raw_x, raw_y = request.get("x"), request.get("y")
                    if isinstance(raw_x, bool) or isinstance(raw_y, bool):
                        raise TypeError
                    x, y = int(raw_x), int(raw_y)
                    data = request.get("image") or ""
                    if not isinstance(data, str):
                        raise TypeError
                    b64_payload = data.split(",", 1)[-1]
                    if len(b64_payload) > MAX_IMAGE_B64:
                        return 400, {"error": "Send a PNG, JPEG, GIF or WebP screenshot of at most 8 MB."}
                    image = base64.b64decode(b64_payload, validate=True)
                except (TypeError, ValueError, OverflowError):
                    return 400, {"error": "Send a PNG, JPEG, GIF or WebP screenshot and the point."}
                if not image_type(image) or len(image) > MAX_IMAGE or x < 0 or y < 0:
                    return 400, {"error": "Send a PNG, JPEG, GIF or WebP screenshot of at most 8 MB."}
                dims = image_dimensions(image)
                if not dims:
                    return 400, {"error": "Send a valid PNG, JPEG, GIF or WebP screenshot."}
                width, height = dims
                if x >= width or y >= height:
                    return 400, {"error": "The selected point is outside the screenshot."}
                if not demo.live() or not demo.budget_left():
                    return 503, {"error": "Live calls are paused (no budget left today).", "paused": True}
            if not demo.running.acquire(timeout=30):
                return 503, {"error": "The demo is busy; try again in a minute.", "retry_after": 60}
            call_id = None
            failed_billable = False
            try:
                ok, call_id = demo.reserve_live_call(path)
                if not ok:
                    if path == "/api/ask":
                        if stored:
                            return 200, stored
                        return 503, {"error": "Live answers are paused (no budget left today). The curated "
                                              "questions below have recorded answers.", "paused": True}
                    return 503, {"error": "Live calls are paused (no budget left today).", "paused": True}
                if path == "/api/ask":
                    return 200, demo.ask(repo, question)
                return 200, demo.pixel(repo, image, x, y)
            except CallFailed as failure:
                msg = str(failure)
                if "Refused before sending" not in msg:
                    failed_billable = True
                if out_of_credits(msg):
                    demo.paused_until = time.time() + 600  # stored answers only for ten minutes
                if path == "/api/ask" and stored:
                    return 200, stored
                return 502, {"error": public_error(msg), "paused": not demo.live()}
            except subprocess.TimeoutExpired:
                failed_billable = True
                return 504, {"error": "The request took too long."}
            finally:
                demo.finish_live_call(call_id, failed_billable=failed_billable)
                demo.running.release()

    return Handler


def main():
    config = load_config(os.environ.get("DEMO_CONFIG", os.path.join(HERE, "demo.json")))
    demo = Demo(config)
    server = ThreadingHTTPServer(
        (config["listen"], int(config["port"])),
        make_handler(demo),
        max_workers=config.get("max_http_workers", 64),
    )
    server.daemon_threads = True
    print(f"graphicle demo on {config['listen']}:{config['port']}, live={demo.live()}, "
          f"{len(demo.repos)} repositories, {len(demo.curated)} curated answers", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    sys.exit(main())
