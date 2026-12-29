#!/usr/bin/env python3
"""The demo server's tests: python3 -m unittest test_demo (from this folder).

The unit tests need nothing else. The end-to-end test runs when GRAPHICLE_BIN names a graphicle binary: it
syncs a fixture repository, starts mock_meta.py (a stand-in for the Meta Model API, no key and no model) and
the demo server, and checks /api/ask, /api/pixel, the rate limit, the daily cap with the curated answers, and
that the request log holds no question.
"""
import base64
import contextlib
import io
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import browser_driver  # noqa: E402
import server  # noqa: E402


def png(width, height):
    return b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR" + width.to_bytes(4, "big") + height.to_bytes(4, "big") + bytes(9)


def gif(width, height):
    return b"GIF89a" + width.to_bytes(2, "little") + height.to_bytes(2, "little") + b"\x00\x00\x00"


def jpeg(width, height):
    sof0 = b"\xff\xc0" + (11).to_bytes(2, "big") + b"\x08" + height.to_bytes(2, "big") + width.to_bytes(2, "big") + b"\x01\x01\x11\x00"
    return b"\xff\xd8\xff\xe0\x00\x04\x00\x00" + sof0 + b"\xff\xd9"


def webp_vp8x(width, height):
    return (
        b"RIFF\x00\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x00\x00\x00\x00"
        + (width - 1).to_bytes(3, "little")
        + (height - 1).to_bytes(3, "little")
    )


class Units(unittest.TestCase):
    def test_the_limit_counts_per_minute_and_per_day(self):
        limiter = server.Limiter(per_minute=2, per_day=3)
        self.assertTrue(limiter.allow("a", now=0)[0])
        self.assertTrue(limiter.allow("a", now=1)[0])
        self.assertEqual(limiter.allow("a", now=2), (False, 60))
        self.assertTrue(limiter.allow("b", now=2)[0])
        self.assertTrue(limiter.allow("a", now=70)[0])
        allowed, retry = limiter.allow("a", now=200)
        self.assertFalse(allowed)
        self.assertGreater(retry, 86000)
        self.assertTrue(limiter.allow("a", now=86401)[0])

    def test_links_point_at_the_commit(self):
        repo = {"github": "microsoft/vscode", "commit": "3e8601c5"}
        self.assertEqual(server.github_link(repo, "src/a.ts", 4, 9),
                         "https://github.com/microsoft/vscode/blob/3e8601c5/src/a.ts#L4-L9")
        self.assertEqual(server.github_link(repo, "src/a.ts", 4, 4),
                         "https://github.com/microsoft/vscode/blob/3e8601c5/src/a.ts#L4")

    def test_images_are_checked_by_their_bytes(self):
        self.assertEqual(server.image_type(png(2, 2)), ".png")
        self.assertEqual(server.image_type(b"\xff\xd8\xff\xe0"), ".jpg")
        self.assertIsNone(server.image_type(b"<svg"))
        self.assertEqual(server.image_dimensions(png(320, 240)), (320, 240))
        self.assertEqual(server.image_dimensions(gif(64, 32)), (64, 32))
        self.assertEqual(server.image_dimensions(jpeg(800, 600)), (800, 600))
        self.assertEqual(server.image_dimensions(webp_vp8x(1024, 768)), (1024, 768))
        self.assertIsNone(server.image_dimensions(png(0, 10)))
        self.assertIsNone(server.image_dimensions(b"\x89PNG\r\n\x1a\n"))
        self.assertIsNone(server.image_dimensions(b"\xff\xd8\xff\xe0"))

    def test_a_refusal_for_credits_is_recognized(self):
        self.assertTrue(server.out_of_credits("Provider refused (HTTP 402): insufficient credits"))
        self.assertTrue(server.out_of_credits("Provider returned HTTP 402"))
        self.assertTrue(server.out_of_credits("graphicle: Provider returned HTTP 402: insufficient credits"))
        self.assertTrue(server.out_of_credits("Provider returned HTTP 429: quota exceeded"))
        self.assertFalse(server.out_of_credits("Provider refused (HTTP 400): input exceeds the context window"))
        self.assertFalse(server.out_of_credits("graphicle: The point 402,0 is outside the 1x1 screenshot"))
        self.assertFalse(server.out_of_credits("The point 402,0 is outside the 1x1 screenshot"))
        self.assertFalse(server.out_of_credits("graphicle: Cannot read /tmp/402/billing/quota: denied"))
        self.assertFalse(server.out_of_credits("Provider returned HTTP 400: point 402,0"))

    def test_errors_never_pass_the_binary_text_through(self):
        self.assertEqual(server.public_error("Refused before sending: ... max_cost_per_day of $10.00"),
                         "The demo's budget for today is used up.")
        self.assertEqual(server.public_error("Cannot read /var/lib/secret/path: denied"),
                         "The request failed. Please try again later.")


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def call(port, path, body=None):
    request = urllib.request.Request(f"http://127.0.0.1:{port}{path}",
                                     data=json.dumps(body).encode() if body is not None else None,
                                     headers={"Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=300) as response:
            return response.status, json.loads(response.read())
    except urllib.error.HTTPError as error:
        return error.code, json.loads(error.read())


def request_via_handler(demo, method, path, body=None, headers=None, client_addr=("127.0.0.1", 0), parse_json=True):
    """Drive the real HTTP Handler over an in-memory socketpair (works in sandboxes without TCP loopback)."""
    if body is None:
        payload = b""
    elif isinstance(body, (bytes, bytearray)):
        payload = bytes(body)
    else:
        payload = json.dumps(body).encode()
    hdrs = {"Host": "127.0.0.1", "Connection": "close"}
    if method == "POST":
        hdrs["Content-Type"] = "application/json"
        hdrs["Content-Length"] = str(len(payload))
    if headers:
        hdrs.update(headers)
    head_lines = [f"{method} {path} HTTP/1.1"] + [f"{k}: {v}" for k, v in hdrs.items()]
    raw_req = ("\r\n".join(head_lines) + "\r\n\r\n").encode() + payload
    client_sock, server_sock = socket.socketpair()
    handler_cls = server.make_handler(demo)
    dummy_server = type("DummyServer", (), {"server_name": "127.0.0.1", "server_port": 8080})()

    def serve_one():
        try:
            with contextlib.redirect_stdout(io.StringIO()):
                handler_cls(server_sock, client_addr, dummy_server)
        finally:
            server_sock.close()

    t = threading.Thread(target=serve_one, daemon=True)
    t.start()
    client_sock.sendall(raw_req)
    with contextlib.suppress(OSError):
        client_sock.shutdown(socket.SHUT_WR)
    chunks = []
    while True:
        chunk = client_sock.recv(65536)
        if not chunk:
            break
        chunks.append(chunk)
    client_sock.close()
    t.join(timeout=5)
    head, _, resp_body = b"".join(chunks).partition(b"\r\n\r\n")
    status = int(head.splitlines()[0].split()[1])
    return status, (json.loads(resp_body) if parse_json else resp_body)


def post_via_handler(demo, path, body, headers=None, client_addr=("127.0.0.1", 0)):
    return request_via_handler(demo, "POST", path, body=body, headers=headers, client_addr=client_addr)


class PixelBoundsAndPause(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.prev_key = os.environ.get("MODEL_API_KEY")
        os.environ["MODEL_API_KEY"] = "test-key"
        config = server.load_config_dict({
            "listen": "127.0.0.1",
            "port": 0,
            "daily_cap_usd": 5,
            "per_minute": 20,
            "per_day": 100,
            "state_dir": os.path.join(self.tmp.name, "state"),
            "repos": [{
                "id": "app",
                "github": "example/app",
                "commit": "abc123",
                "data_dir": os.path.join(self.tmp.name, "data"),
                "project": self.tmp.name,
                "pixel": True,
            }],
        })
        self.demo = server.Demo(config)
        self.demo.budget_left = lambda: True

    def tearDown(self):
        self.tmp.cleanup()
        if self.prev_key is None:
            os.environ.pop("MODEL_API_KEY", None)
        else:
            os.environ["MODEL_API_KEY"] = self.prev_key

    def test_out_of_bounds_pixel_402_returns_400_and_does_not_pause(self):
        called = []
        self.demo.pixel = lambda *args: called.append(args) or {}
        shot = base64.b64encode(png(1, 1)).decode()

        status, body = post_via_handler(self.demo, "/api/pixel", {
            "repo": "app",
            "image": f"data:image/png;base64,{shot}",
            "x": 402,
            "y": 0,
        })
        self.assertEqual(status, 400, body)
        self.assertEqual(called, [])
        self.assertEqual(self.demo.paused_until, 0.0)
        self.assertTrue(self.demo.live())

        status, body = post_via_handler(self.demo, "/api/pixel", {
            "repo": "app",
            "image": f"data:image/png;base64,{shot}",
            "x": 0,
            "y": 402,
        })
        self.assertEqual(status, 400, body)
        self.assertEqual(called, [])
        self.assertTrue(self.demo.live())

        bad_png = base64.b64encode(b"\x89PNG\r\n\x1a\n").decode()
        status, body = post_via_handler(self.demo, "/api/pixel", {
            "repo": "app",
            "image": f"data:image/png;base64,{bad_png}",
            "x": 0,
            "y": 0,
        })
        self.assertEqual(status, 400, body)
        self.assertEqual(called, [])
        self.assertTrue(self.demo.live())

    def test_non_provider_402_error_does_not_pause_demo(self):
        def raise_non_provider(*_args):
            raise server.CallFailed("graphicle: The point 402,0 is outside the 1x1 screenshot")

        self.demo.pixel = raise_non_provider
        shot = base64.b64encode(png(1, 1)).decode()
        status, body = post_via_handler(self.demo, "/api/pixel", {
            "repo": "app",
            "image": f"data:image/png;base64,{shot}",
            "x": 0,
            "y": 0,
        })
        self.assertEqual(status, 502, body)
        self.assertFalse(body.get("paused"))
        self.assertEqual(self.demo.paused_until, 0.0)
        self.assertTrue(self.demo.live())

    def test_provider_402_refusal_pauses_demo(self):
        def raise_402(*_args):
            raise server.CallFailed("graphicle: Provider returned HTTP 402: insufficient credits")

        self.demo.pixel = raise_402
        shot = base64.b64encode(png(1, 1)).decode()
        status, body = post_via_handler(self.demo, "/api/pixel", {
            "repo": "app",
            "image": f"data:image/png;base64,{shot}",
            "x": 0,
            "y": 0,
        })
        self.assertEqual(status, 502, body)
        self.assertTrue(body.get("paused"))
        self.assertGreater(self.demo.paused_until, time.time())
        self.assertFalse(self.demo.live())


class ServerHardening(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.prev_key = os.environ.get("MODEL_API_KEY")
        os.environ["MODEL_API_KEY"] = "test-key"
        self.models_path = os.path.join(self.tmp.name, "models.json")
        with open(self.models_path, "w") as f:
            json.dump({
                "default_model": "spark",
                "models": {
                    "spark": {
                        "protocol": "responses",
                        "base_url": "https://api.example.test/v1",
                        "model": "muse-spark-1.3",
                        "key_env": "MODEL_API_KEY",
                        "input_limit": 60000,
                        "output_limit": 4000,
                        "price": {"input": 1.25, "output": 4.25},
                        "max_cost_per_call": 1.5,
                    }
                }
            }, f)
        self.config = server.load_config_dict({
            "listen": "127.0.0.1",
            "port": 0,
            "models": self.models_path,
            "daily_cap_usd": 0.05,
            "max_concurrent": 2,
            "per_minute": 10,
            "per_day": 100,
            "trust_proxy": True,
            "state_dir": os.path.join(self.tmp.name, "state"),
            "repos": [{
                "id": "app",
                "github": "example/app",
                "commit": "abc123",
                "data_dir": os.path.join(self.tmp.name, "data"),
                "project": self.tmp.name,
                "pixel": True,
            }],
        })
        self.demo = server.Demo(self.config)

    def tearDown(self):
        self.tmp.cleanup()
        if self.prev_key is None:
            os.environ.pop("MODEL_API_KEY", None)
        else:
            os.environ["MODEL_API_KEY"] = self.prev_key

    def test_limiter_evicts_oldest_active_keys_at_capacity(self):
        limiter = server.Limiter(per_minute=3, per_day=30, max_keys=10)
        for i in range(25):
            self.assertTrue(limiter.allow(f"198.51.100.{i}", now=100 + i)[0])
        self.assertEqual(len(limiter.seen), 10)
        self.assertNotIn("198.51.100.0", limiter.seen)
        self.assertIn("198.51.100.24", limiter.seen)

        default_limiter = server.Limiter(per_minute=3, per_day=30)
        self.assertEqual(default_limiter.max_keys, 100_000)

    def test_xff_uses_rightmost_valid_ip_and_rejects_spoofing(self):
        demo = server.Demo(server.load_config_dict(dict(self.config, per_minute=1, trust_proxy=True)))
        demo.budget_left = lambda: True
        demo.ask = lambda _repo, _q: {"answer": "ok", "citations": [], "usage": {}, "pack": {}}

        # Leftmost spoofed IPs vary, rightmost proxy-appended IP is constant -> second request hits 429.
        s1, _ = post_via_handler(demo, "/api/ask", {"repo": "app", "question": "first question"},
                                 headers={"X-Forwarded-For": "198.51.100.1, 203.0.113.5"})
        s2, _ = post_via_handler(demo, "/api/ask", {"repo": "app", "question": "second question"},
                                 headers={"X-Forwarded-For": "198.51.100.2, 203.0.113.5"})
        self.assertEqual(s1, 200)
        self.assertEqual(s2, 429)

        # Invalid IP syntax in rightmost XFF falls back to peer client_address[0].
        s3, _ = post_via_handler(demo, "/api/ask", {"repo": "app", "question": "third question"},
                                 headers={"X-Forwarded-For": "198.51.100.99, not-an-ip"},
                                 client_addr=("127.0.0.9", 0))
        s4, _ = post_via_handler(demo, "/api/ask", {"repo": "app", "question": "fourth question"},
                                 headers={"X-Forwarded-For": "198.51.100.100, still-invalid"},
                                 client_addr=("127.0.0.9", 0))
        self.assertEqual(s3, 200)
        self.assertEqual(s4, 429)

        # trusted_proxies verifies peer_ip is trusted and skips rightmost proxy hops to pick client IP.
        demo_proxy = server.Demo(server.load_config_dict(dict(
            self.config, per_minute=1, trust_proxy=True, trusted_proxies=["10.0.0.0/8"]
        )))
        demo_proxy.budget_left = lambda: True
        demo_proxy.ask = lambda _repo, _q: {"answer": "ok", "citations": [], "usage": {}, "pack": {}}
        s5, _ = post_via_handler(demo_proxy, "/api/ask", {"repo": "app", "question": "proxy q1"},
                                 headers={"X-Forwarded-For": "198.51.100.1, 203.0.113.8, 10.1.2.3"},
                                 client_addr=("10.0.0.1", 0))
        s6, _ = post_via_handler(demo_proxy, "/api/ask", {"repo": "app", "question": "proxy q2"},
                                 headers={"X-Forwarded-For": "198.51.100.2, 203.0.113.8, 10.9.9.9"},
                                 client_addr=("10.0.0.2", 0))
        self.assertEqual((s5, s6), (200, 429))

        # Untrusted peer cannot spoof X-Forwarded-For even when trusted_proxies is set.
        s7, _ = post_via_handler(demo_proxy, "/api/ask", {"repo": "app", "question": "untrusted peer 1"},
                                 headers={"X-Forwarded-For": "198.51.100.50, 203.0.113.50"},
                                 client_addr=("192.0.2.50", 0))
        s8, _ = post_via_handler(demo_proxy, "/api/ask", {"repo": "app", "question": "untrusted peer 2"},
                                 headers={"X-Forwarded-For": "198.51.100.51, 203.0.113.51"},
                                 client_addr=("192.0.2.50", 0))
        self.assertEqual((s7, s8), (200, 429))

    def test_pre_ratelimit_and_oversized_content_length_and_base64_guards(self):
        budget_calls = []
        demo = server.Demo(server.load_config_dict(dict(self.config, per_minute=1, trust_proxy=False)))
        demo.spent_today = lambda **_kw: budget_calls.append(1) or 0.0
        demo.ask = lambda _repo, _q: {"answer": "ok", "citations": [], "usage": {}, "pack": {}}

        s1, _ = post_via_handler(demo, "/api/ask", {"repo": "app", "question": "allowed first"})
        self.assertEqual(s1, 200)
        calls_after_first = len(budget_calls)

        # Rate-limited client sending invalid JSON gets 429 BEFORE JSON parse or spent_today().
        s2, body2 = request_via_handler(demo, "POST", "/api/ask", body=b"{not-json")
        self.assertEqual(s2, 429, body2)
        self.assertEqual(len(budget_calls), calls_after_first)

        # Oversized Content-Length > MAX_BODY returns 413 without reading body or rate-limiting.
        s3, body3 = request_via_handler(demo, "POST", "/api/ask", body=b"{}",
                                        headers={"Content-Length": str(server.MAX_BODY + 1)})
        self.assertEqual(s3, 413, body3)

        # Oversized base64 string on fresh client returns 400 before b64decode allocates > MAX_IMAGE.
        demo2 = server.Demo(server.load_config_dict(dict(self.config, per_minute=10, trust_proxy=False)))
        demo2.budget_left = lambda: True
        huge_b64 = "A" * (server.MAX_IMAGE_B64 + 16)
        s4, body4 = post_via_handler(demo2, "/api/pixel", {"repo": "app", "image": huge_b64, "x": 0, "y": 0})
        self.assertEqual(s4, 400, body4)

    def test_static_files_explicitly_allowlisted(self):
        s_index, _ = request_via_handler(self.demo, "GET", "/", parse_json=False)
        s_js, _ = request_via_handler(self.demo, "GET", "/app.js", parse_json=False)
        s_css, _ = request_via_handler(self.demo, "GET", "/style.css", parse_json=False)
        s_py, _ = request_via_handler(self.demo, "GET", "/../server.py")
        s_other, _ = request_via_handler(self.demo, "GET", "/README.md")
        self.assertEqual((s_index, s_js, s_css, s_py, s_other), (200, 200, 200, 404, 404))

    def test_concurrent_budget_reservation_and_failed_spend_and_nonblocking_config(self):
        self.demo.config["daily_cap_usd"] = 0.05
        # Usage reports $0.00 settled and $0.00 pending; profile worst-case cost is ~$0.092 > 0.05.
        entered = threading.Event()
        release = threading.Event()

        def fake_graphicle(_repo, args, timeout=None):
            if args[0] == "usage":
                return {"total": {"cost_usd": 0.0}, "pending": []}
            raise AssertionError(f"unexpected graphicle args: {args}")

        def slow_ask(_repo, _q):
            entered.set()
            release.wait(timeout=5)
            return {"answer": "done", "citations": [], "usage": {}, "pack": {}}

        self.demo.graphicle = fake_graphicle
        self.demo.ask = slow_ask

        results = []

        def worker():
            results.append(post_via_handler(self.demo, "/api/ask", {"repo": "app", "question": "q concurrent"}))

        t1 = threading.Thread(target=worker, daemon=True)
        t1.start()
        self.assertTrue(entered.wait(timeout=5))

        # Second concurrent call arrives while first is in flight and sees in-flight worst-case reservation.
        s2, b2 = post_via_handler(self.demo, "/api/ask", {"repo": "app", "question": "q concurrent 2"})
        self.assertEqual(s2, 503, b2)
        self.assertTrue(b2.get("paused"))

        release.set()
        t1.join(timeout=5)
        self.assertEqual(results[0][0], 200)

        # Failed billable call adds reserved worst-case cost to spent_today(), blocking next call.
        def failing_ask(_repo, _q):
            raise server.CallFailed("upstream timeout after send")

        self.demo.ask = failing_ask
        s3, _ = post_via_handler(self.demo, "/api/ask", {"repo": "app", "question": "q failing"})
        self.assertEqual(s3, 502)
        self.assertGreaterEqual(self.demo.spent_today(), 0.05)
        s4, b4 = post_via_handler(self.demo, "/api/ask", {"repo": "app", "question": "q after failure"})
        self.assertEqual(s4, 503, b4)

        # /api/config must not block while spend_refresh_lock is held by a slow usage call.
        self.demo.spend_refresh_lock.acquire()
        try:
            t0 = time.monotonic()
            sc, cfg_body = request_via_handler(self.demo, "GET", "/api/config")
            elapsed = time.monotonic() - t0
            self.assertEqual(sc, 200, cfg_body)
            self.assertLess(elapsed, 1.0)
        finally:
            self.demo.spend_refresh_lock.release()

        # Usage report pending reservations count toward spent_today().
        self.demo.failed_spend_by_day.clear()
        self.demo.spend_cache = (0.0, None)
        self.demo.graphicle = lambda _r, _a, timeout=None: {
            "total": {"cost_usd": 0.01},
            "pending": [{"worst_cost_usd": 0.045}],
        }
        self.assertAlmostEqual(self.demo.spent_today(force=True), 0.055, places=6)
        self.assertFalse(self.demo.budget_left())

    def test_finish_live_call_race_re_refreshes_spend_and_preserves_last_spend(self):
        self.demo.config["daily_cap_usd"] = 0.05
        calls = [0]
        cid_holder = []

        def racing_usage(_repo, args, timeout=None):
            assert args[0] == "usage"
            calls[0] += 1
            if calls[0] == 1:
                return {"total": {"cost_usd": 0.02}, "pending": []}
            if calls[0] == 2:
                # Simulate finish_live_call running concurrently while spent_today reads a pre-finish snapshot.
                self.demo.finish_live_call(cid_holder[0])
                return {"total": {"cost_usd": 0.02}, "pending": []}
            return {"total": {"cost_usd": 0.06}, "pending": []}

        self.demo.graphicle = racing_usage
        ok1, cid1 = self.demo.reserve_live_call("/api/ask")
        self.assertTrue(ok1)
        cid_holder.append(cid1)
        self.assertEqual(self.demo.spend_cache[0], 0.02)

        # reserve_live_call detects spend_epoch increment from finish_live_call, re-refreshes, and refuses 0.06 >= 0.05.
        ok2, cid2 = self.demo.reserve_live_call("/api/ask")
        self.assertFalse(ok2)
        self.assertIsNone(cid2)
        self.assertGreaterEqual(calls[0], 3)

        # finish_live_call preserves last known spend in spend_cache[0] instead of resetting to 0.0.
        self.demo.finish_live_call(None)
        self.assertEqual(self.demo.spend_cache[0], 0.06)
        self.assertIsNone(self.demo.spend_cache[1])

    def test_http_server_caps_active_workers_with_503(self):
        srv = object.__new__(server.ThreadingHTTPServer)
        srv.max_workers = 1
        srv._worker_slots = threading.BoundedSemaphore(1)
        srv._worker_slots.acquire()
        c_sock, s_sock = socket.socketpair()
        closed = []
        srv.shutdown_request = lambda req: (closed.append(req), req.close())
        srv.process_request(s_sock, ("127.0.0.1", 12345))
        resp = c_sock.recv(4096)
        c_sock.close()
        self.assertIn(b"503 Service Unavailable", resp)
        head, _, body = resp.partition(b"\r\n\r\n")
        self.assertIn(b"Content-Length: %d\r\n" % len(body), head + b"\r\n")
        self.assertEqual(json.loads(body), {"error": "Server busy; try again later."})
        self.assertEqual(len(closed), 1)
        srv._worker_slots.release()


class BrowserDriverHardening(unittest.TestCase):
    def test_origin_and_socket_origin_validation_and_default_ports(self):
        self.assertEqual(browser_driver.origin("HTTP://Example.COM:80/a/b"), "http://example.com")
        self.assertEqual(browser_driver.origin("https://example.com:443/"), "https://example.com")
        self.assertEqual(browser_driver.origin("https://[::1]:8443/x"), "https://[::1]:8443")
        self.assertEqual(browser_driver.origin("http://[::1]:80/x"), "http://[::1]")
        self.assertEqual(browser_driver.socket_origin("ws://127.0.0.1:80/ws"), "http://127.0.0.1")
        self.assertEqual(browser_driver.socket_origin("wss://app.example:443/ws"), "https://app.example")

        for bad in ("file:///etc/passwd", "javascript:alert(1)", "data:text/html,hi", "ftp://x", "http://",
                    "http://user@example.com/"):
            with self.assertRaises(ValueError, msg=bad):
                browser_driver.origin(bad)
        for bad_ws in ("file:///tmp/x", "javascript:alert(1)", "ftp://x"):
            with self.assertRaises(ValueError, msg=bad_ws):
                browser_driver.socket_origin(bad_ws)

    def test_3xx_redirect_to_disallowed_origin_is_aborted(self):
        allowed = {browser_driver.origin("http://127.0.0.1:3101/")}
        driver = browser_driver.Driver(page=type("P", (), {"url": "http://127.0.0.1:3101/"})(),
                                       width=1280, height=800, settle=0.0, allowed=allowed)
        guard = browser_driver.make_guard(allowed, lambda: driver)

        class FakeRoute:
            def __init__(self, url, status=200, headers=None, nav=True):
                self.request = type("Req", (), {
                    "url": url,
                    "is_navigation_request": staticmethod(lambda: nav),
                    "frame": None,
                })()
                self._status = status
                self._headers = headers or {}
                self.aborted = False
                self.fulfilled = False
                self.continued = False

            def fetch(self, max_redirects=None):
                assert max_redirects == 0
                return type("Resp", (), {"status": self._status, "headers": self._headers})()

            def abort(self):
                self.aborted = True

            def fulfill(self, response=None):
                self.fulfilled = True

            def continue_(self):
                self.continued = True

        # Cross-origin 302 redirect to metadata IP is aborted and counted in driver.blocked.
        r1 = FakeRoute("http://127.0.0.1:3101/redir", 302, {"Location": "http://169.254.169.254/latest/meta-data"})
        guard(r1)
        self.assertTrue(r1.aborted)
        self.assertFalse(r1.fulfilled)
        self.assertEqual(driver.blocked, 1)

        # Redirect to file:// is also aborted.
        r2 = FakeRoute("http://127.0.0.1:3101/redir2", 307, {"Location": "file:///etc/passwd"})
        guard(r2)
        self.assertTrue(r2.aborted)
        self.assertEqual(driver.blocked, 2)

        # Same-origin relative redirect is allowed to fulfill.
        r3 = FakeRoute("http://127.0.0.1:3101/old", 302, {"Location": "/new"})
        guard(r3)
        self.assertTrue(r3.fulfilled)
        self.assertFalse(r3.aborted)
        self.assertEqual(driver.blocked, 2)

        # Top-level navigation to data: is blocked.
        r4 = FakeRoute("data:text/html,<h1>x</h1>", nav=True)
        guard(r4)
        self.assertTrue(r4.aborted)
        self.assertEqual(driver.blocked, 3)

        # Backslash/control-char WHATWG redirect differentials (e.g. /\169.254.169.254/) are aborted.
        r5 = FakeRoute("http://127.0.0.1:3101/redir3", 302, {"Location": "/\\169.254.169.254/"})
        guard(r5)
        self.assertTrue(r5.aborted)
        self.assertFalse(r5.fulfilled)
        self.assertEqual(driver.blocked, 4)

        r6 = FakeRoute("http://127.0.0.1:3101/redir4", 302, {"Location": "/\t\\169.254.169.254/\r\n"})
        guard(r6)
        self.assertTrue(r6.aborted)
        self.assertFalse(r6.fulfilled)
        self.assertEqual(driver.blocked, 5)

    def test_an_event_stream_is_passed_through_and_not_awaited(self):
        allowed = {browser_driver.origin("http://127.0.0.1:3101/")}
        driver = type("D", (), {"blocked": 0})()
        guard = browser_driver.make_guard(allowed, lambda: driver)

        class StreamRoute:
            def __init__(self, url):
                self.request = type("Req", (), {
                    "url": url,
                    "resource_type": "eventsource",
                    "is_navigation_request": staticmethod(lambda: False),
                    "frame": None,
                })()
                self.done = []

            def fetch(self, max_redirects=None):
                raise TimeoutError("the stream does not end")

            def abort(self):
                self.done.append("abort")

            def fulfill(self, response=None):
                self.done.append("fulfill")

            def continue_(self):
                self.done.append("continue")

        stream = StreamRoute("http://127.0.0.1:3101/events")
        guard(stream)
        self.assertEqual((stream.done, driver.blocked), (["continue"], 0))

        # Its address is checked as any other.
        elsewhere = StreamRoute("http://169.254.169.254/events")
        guard(elsewhere)
        self.assertEqual((elsewhere.done, driver.blocked), (["abort"], 1))

    def test_driver_reply_refuses_disallowed_page_and_validates_inputs(self):
        class FakeMouse:
            def click(self, *_a, **_k):
                pass

            def move(self, *_a, **_k):
                pass

            def wheel(self, *_a, **_k):
                pass

        class FakeKeyboard:
            def press(self, *_a, **_k):
                pass

            def type(self, *_a, **_k):
                pass

        class FakePage:
            def __init__(self, url):
                self.url = url
                self.mouse = FakeMouse()
                self.keyboard = FakeKeyboard()
                self.screenshot_calls = 0

            def screenshot(self, type="png"):
                self.screenshot_calls += 1
                return b"png"

        allowed = {browser_driver.origin("http://127.0.0.1:3101/")}
        page = FakePage("https://evil.example/landing")
        driver = browser_driver.Driver(page, 1280, 800, 0.0, allowed=allowed)
        res = driver.reply()
        self.assertFalse(res["ok"])
        self.assertEqual(page.screenshot_calls, 0)
        self.assertEqual(driver.blocked, 1)

        page.url = "http://127.0.0.1:3101/"
        # Bool coordinates / scroll deltas rejected.
        res_bool = driver.handle({"op": "act", "actions": [{"type": "click", "x": True, "y": False}]})
        self.assertTrue(res_bool["ok"])
        self.assertEqual(res_bool["done"], 0)
        self.assertIn("needs numbers", res_bool["error"])

        res_scroll = driver.handle({"op": "act", "actions": [
            {"type": "scroll", "x": 10, "y": 10, "scroll_x": float("nan"), "scroll_y": 0}
        ]})
        self.assertEqual(res_scroll["done"], 0)
        self.assertIn("finite", res_scroll["error"])

        res_scroll_bool = driver.handle({"op": "act", "actions": [
            {"type": "scroll", "x": 10, "y": 10, "scroll_x": True, "scroll_y": 0}
        ]})
        self.assertEqual(res_scroll_bool["done"], 0)
        self.assertIn("must be a number", res_scroll_bool["error"])

        # Oversized actions, drag path, and type text rejected.
        too_many = driver.handle({"op": "act", "actions": [{"type": "screenshot"}] * (browser_driver.MAX_ACTIONS + 1)})
        self.assertFalse(too_many["ok"])

        long_drag = driver.handle({"op": "act", "actions": [
            {"type": "drag", "path": [{"x": 1, "y": 1}] * (browser_driver.MAX_DRAG_PATH + 1)}
        ]})
        self.assertEqual(long_drag["done"], 0)
        self.assertIn("exceeds", long_drag["error"])

        long_type = driver.handle({"op": "act", "actions": [
            {"type": "type", "text": "a" * (browser_driver.MAX_TYPE_LEN + 1)}
        ]})
        self.assertEqual(long_type["done"], 0)
        self.assertIn("exceeds", long_type["error"])


@unittest.skipUnless(os.environ.get("GRAPHICLE_BIN"), "GRAPHICLE_BIN names no graphicle binary")
class EndToEnd(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        root = cls.tmp.name
        binary = os.environ["GRAPHICLE_BIN"]
        project = os.path.join(root, "src", "app")
        os.makedirs(os.path.join(project, "src"))
        with open(os.path.join(project, "src", "welcome.ts"), "w") as f:
            f.write("import { localize } from './nls';\n\nexport const label = localize('openFolder', "
                    "\"Open &&Folder...\");\nexport function render() {\n\treturn button(label);\n}\n")
        with open(os.path.join(project, "README.md"), "w") as f:
            f.write("# App\n\nThe welcome page has an Open Folder... button.\n")
        for args in (["init", "-q"], ["add", "."], ["-c", "user.name=t", "-c", "user.email=t@example.com",
                                                     "commit", "-q", "-m", "fixture"]):
            subprocess.run(["git", "-C", project] + args, check=True)
        cls.mock_port = free_port()
        cls.mock = subprocess.Popen([sys.executable, os.path.join(HERE, "mock_meta.py"), "127.0.0.1",
                                     str(cls.mock_port)])
        base = f"http://127.0.0.1:{cls.mock_port}/v1"
        models = os.path.join(root, "models.json")
        with open(models, "w") as f:
            json.dump({"default_model": "spark", "models": {
                "spark": {"protocol": "responses", "base_url": base, "model": "muse-spark-1.3",
                          "key_env": "MODEL_API_KEY", "input_limit": 60000, "output_limit": 4000,
                          "price": {"input": 1.25, "output": 4.25, "cached_input": 0.15}},
                "sam": {"protocol": "responses", "base_url": base, "model": "sam-3.1", "key_env": "MODEL_API_KEY",
                        "price": {"input": 0, "output": 0, "per_image": 0.0025}}}}, f)
        data = os.path.join(root, "data")
        env = dict(os.environ, HOME=os.path.join(root, "home"))
        subprocess.run([binary, "--data-dir", data, "--config", models, "sync", project, "--json"], check=True,
                       env=env, capture_output=True)
        curated = os.path.join(root, "curated.json")
        with open(curated, "w") as f:
            json.dump([{"repo": "app", "question": "Where is the welcome label?", "answer": "A stored answer.",
                        "citations": [], "usage": {"cost_usd": 0.01}, "mode": "mock",
                        "recorded_at": "2026-10-27"}], f)
        cls.config = {"listen": "127.0.0.1", "port": free_port(), "binary": binary, "models": models,
                      "daily_cap_usd": 5, "per_minute": 3, "per_day": 10, "curated": curated,
                      "state_dir": os.path.join(root, "state"), "pass_env": ["LD_PRELOAD", "LOOPSHIM_IP"],
                      "repos": [{"id": "app", "github": "example/app", "commit": "abc123", "data_dir": data,
                                 "project": project, "pixel": True}]}
        os.environ["MODEL_API_KEY"] = "mock-key"
        cls.log = io.StringIO()
        cls.demo = server.Demo(server.load_config_dict(cls.config))
        cls.httpd = server.ThreadingHTTPServer(("127.0.0.1", cls.config["port"]), server.make_handler(cls.demo))
        cls.thread = threading.Thread(target=cls.serve, daemon=True)
        cls.thread.start()
        for _ in range(50):
            try:
                socket.create_connection(("127.0.0.1", cls.mock_port), timeout=1).close()
                break
            except OSError:
                time.sleep(0.1)
        else:
            raise RuntimeError("the mock server did not start")

    @classmethod
    def serve(cls):
        with contextlib.redirect_stdout(cls.log):
            cls.httpd.serve_forever()

    @classmethod
    def tearDownClass(cls):
        cls.httpd.shutdown()
        cls.mock.terminate()
        cls.mock.wait()
        cls.tmp.cleanup()

    def test_ask_pixel_limits_and_the_cap(self):
        port = self.config["port"]
        question = "Which function renders the welcome label xyzzy?"
        status, body = call(port, "/api/ask", {"repo": "app", "question": question})
        self.assertEqual(status, 200, (body, self.demo.last_failure))
        self.assertIn("mock model", body["answer"])
        self.assertTrue(body["citations"], body)
        self.assertTrue(body["citations"][0]["url"].startswith("https://github.com/example/app/blob/abc123/"))
        self.assertGreater(body["usage"]["input_tokens"], 0)
        self.assertEqual(body["pack"]["layout"], "cache")
        self.assertGreater(body["pack"]["files in the pack"], 0)

        shot = base64.b64encode(png(400, 200)).decode()
        status, body = call(port, "/api/pixel", {"repo": "app", "image": f"data:image/png;base64,{shot}",
                                                 "x": 100, "y": 50})
        self.assertEqual(status, 200, (body, self.demo.last_failure))
        self.assertEqual(body["box"]["x1"], 20)
        self.assertEqual(body["candidates"][0]["path"], "src/welcome.ts")
        self.assertEqual(body["candidates"][0]["url"], "https://github.com/example/app/blob/abc123/src/welcome.ts#L3")
        self.assertNotIn("screenshot", body)
        self.assertEqual(os.listdir(self.demo.scratch), [])

        # Three a minute: the next is refused.
        status, body = call(port, "/api/ask", {"repo": "app", "question": question})
        self.assertEqual(status, 200)
        status, body = call(port, "/api/ask", {"repo": "app", "question": question})
        self.assertEqual(status, 429)

        # At the cap: the curated question's stored answer, and a pause for the rest.
        self.demo.config["daily_cap_usd"] = 0
        self.demo.limiter = server.Limiter(10, 10)
        status, body = call(port, "/api/ask", {"repo": "app", "question": "where is the welcome  label?"})
        self.assertEqual((status, body["answer"], body["stored"]), (200, "A stored answer.", True))
        status, body = call(port, "/api/ask", {"repo": "app", "question": question})
        self.assertEqual((status, body.get("paused")), (503, True))

        # record.py stores the curated answers with their cost (here from the mock, marked so).
        config_path = os.path.join(self.tmp.name, "demo.json")
        questions = os.path.join(self.tmp.name, "questions.json")
        stored = os.path.join(self.tmp.name, "recorded.json")
        with open(config_path, "w") as f:
            json.dump(dict(self.config, daily_cap_usd=5), f)
        with open(questions, "w") as f:
            json.dump([{"repo": "app", "question": "Where is the welcome label drawn?"},
                       {"repo": "nope", "question": "Skipped?"}], f)
        done = subprocess.run([sys.executable, os.path.join(HERE, "record.py"), config_path, questions, stored,
                               "--mock"], capture_output=True, text=True, cwd=HERE)
        self.assertEqual(done.returncode, 0, done.stderr)
        recorded = json.load(open(stored))
        self.assertEqual([(r["repo"], r["mode"]) for r in recorded], [("app", "mock")])
        self.assertGreater(recorded[0]["usage"]["cost_usd"], 0)

        # The spend log has the calls and their cost; the request log has no question.
        status, config = call(port, "/api/config")
        self.assertGreater(config["spent_today_usd"], 0)
        self.assertNotIn("xyzzy", self.log.getvalue())
        self.assertIn("POST /api/ask 200", self.log.getvalue())


if __name__ == "__main__":
    unittest.main()
