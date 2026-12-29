#!/usr/bin/env python3
"""browser_driver.py --url URL [options]: the browser that `graphicle see` drives with a model's computer use.

Graphicle starts this program and speaks to it in JSON, one object per line: a request on its standard input,
one reply on its standard output. Requests:
- {"op":"screenshot"}: the viewport as a PNG;
- {"op":"act","actions":[...]}: computer-use actions as the Meta Model API's `computer_call` gives them
  (click, double_click, drag, keypress, move, scroll, type, screenshot, wait), run in order and stopped at the
  first that fails, then the viewport as a PNG;
- {"op":"find","selector":"CSS"}: the box of the first element the selector matches (for scripted runs and
  tests; never sent on a model's behalf);
- {"op":"close"}.
A reply is {"ok":true,"done":N,"error":null|"...","url":"...","blocked":N,"width":W,"height":H,"png":"<base64>"};
a request it cannot read gets {"ok":false,"error":"..."}.

Safety: the browser runs headless with a fresh profile and loads only the --url's origin and the --allow ones;
every other request is aborted, and a WebSocket to any other origin is closed, each counted in "blocked". Service
workers are blocked, so no request bypasses that check. Pop-ups are closed and downloads refused. Points outside
the viewport are refused.

Needs Playwright for Python and its Chromium headless shell (PLAYWRIGHT_BROWSERS_PATH).
"""
import argparse
import base64
import json
import math
import sys
import time
from urllib.parse import urljoin, urlsplit

MAX_ACTIONS = 50
MAX_DRAG_PATH = 100
MAX_KEYS = 10
MAX_TYPE_LEN = 4096
MAX_WAIT_SECONDS = 30.0
MAX_SCROLL_DELTA = 100_000.0

KEYS = {
    "ctrl": "Control", "control": "Control", "cmd": "Meta", "command": "Meta", "meta": "Meta", "super": "Meta",
    "win": "Meta", "alt": "Alt", "option": "Alt", "shift": "Shift", "enter": "Enter", "return": "Enter",
    "esc": "Escape", "escape": "Escape", "tab": "Tab", "space": "Space", "backspace": "Backspace",
    "delete": "Delete", "del": "Delete", "insert": "Insert", "home": "Home", "end": "End", "pageup": "PageUp",
    "pagedown": "PageDown", "up": "ArrowUp", "down": "ArrowDown", "left": "ArrowLeft", "right": "ArrowRight",
    "arrowup": "ArrowUp", "arrowdown": "ArrowDown", "arrowleft": "ArrowLeft", "arrowright": "ArrowRight",
    "capslock": "CapsLock",
}
BUTTONS = {"left": "left", "right": "right", "wheel": "middle", "middle": "middle"}


def _format_origin(scheme, parts):
    if parts.username is not None or parts.password is not None:
        raise ValueError("URL credentials are not allowed")
    host = parts.hostname
    if not host:
        raise ValueError("URL is missing a host")
    port = parts.port
    default_port = 80 if scheme == "http" else 443
    host_fmt = f"[{host}]" if ":" in host else host
    if port is None or port == default_port:
        return f"{scheme}://{host_fmt}".lower()
    return f"{scheme}://{host_fmt}:{port}".lower()


def origin(url):
    parts = urlsplit(str(url))
    scheme = parts.scheme.lower()
    if scheme not in ("http", "https"):
        raise ValueError(f"unsupported URL scheme {parts.scheme!r}")
    return _format_origin(scheme, parts)


def try_origin(url):
    try:
        return origin(url)
    except ValueError:
        return None


def socket_origin(url):
    """A WebSocket's origin as its page's scheme would name it: ws -> http, wss -> https."""
    parts = urlsplit(str(url))
    raw_scheme = parts.scheme.lower()
    if raw_scheme not in ("ws", "wss", "http", "https"):
        raise ValueError(f"unsupported WebSocket scheme {parts.scheme!r}")
    scheme = {"ws": "http", "wss": "https"}.get(raw_scheme, raw_scheme)
    return _format_origin(scheme, parts)


def try_socket_origin(url):
    try:
        return socket_origin(url)
    except ValueError:
        return None


def _normalize_redirect_location(location):
    text = str(location).translate({9: None, 10: None, 13: None})
    while text and (ord(text[0]) <= 0x20 or ord(text[0]) == 0x7F):
        text = text[1:]
    while text and (ord(text[-1]) <= 0x20 or ord(text[-1]) == 0x7F):
        text = text[:-1]
    return text.replace("\\", "/")


def make_guard(allowed, get_driver):
    def guard(route):
        driver = get_driver()
        url = route.request.url
        scheme = urlsplit(url).scheme.lower()
        if scheme in ("data", "blob", "about"):
            if scheme == "about" and url.lower() not in ("about:blank", "about:srcdoc"):
                if driver is not None:
                    driver.blocked += 1
                route.abort()
                return
            if scheme in ("data", "blob") and route.request.is_navigation_request():
                frame = getattr(route.request, "frame", None)
                if frame is None or getattr(frame, "parent_frame", None) is None:
                    if driver is not None:
                        driver.blocked += 1
                    route.abort()
                    return
            route.continue_()
            return
        req_origin = try_origin(url)
        if req_origin is None or req_origin not in allowed:
            if driver is not None:
                driver.blocked += 1
            route.abort()
            return
        # An event stream has no end, so it cannot be fetched whole and checked first. Chromium follows its
        # redirects itself.
        if getattr(route.request, "resource_type", None) == "eventsource":
            route.continue_()
            return
        try:
            response = route.fetch(max_redirects=0)
        except Exception:
            if driver is not None:
                driver.blocked += 1
            route.abort()
            return
        status = getattr(response, "status", 0)
        if 300 <= status < 400:
            headers = getattr(response, "headers", None) or {}
            location = None
            for k, v in headers.items():
                if str(k).lower() == "location":
                    location = v
                    break
            if location:
                norm_loc = _normalize_redirect_location(location)
                if norm_loc:
                    target = urljoin(url, norm_loc)
                    target_scheme = urlsplit(target).scheme.lower()
                    target_origin = try_origin(target)
                    if target_scheme not in ("http", "https") or target_origin is None or target_origin not in allowed:
                        if driver is not None:
                            driver.blocked += 1
                        route.abort()
                        return
        route.fulfill(response=response)

    return guard


def key_name(key):
    text = str(key)
    folded = text.strip().lower().replace("_", "")
    if folded in KEYS:
        return KEYS[folded]
    if len(folded) >= 2 and folded[0] == "f" and folded[1:].isdigit():
        return folded.upper()
    return text if len(text) == 1 else text[:1].upper() + text[1:]


class Driver:
    def __init__(self, page, width, height, settle, allowed=None):
        self.page, self.width, self.height, self.settle = page, width, height, settle
        self.allowed = set(allowed) if allowed is not None else None
        self.blocked = 0

    def _check_allowed_page(self):
        if self.allowed is None:
            return None
        current_url = self.page.url
        current_origin = try_origin(current_url)
        if current_origin is None or current_origin not in self.allowed:
            self.blocked += 1
            return f"page navigated outside allowed origins ({current_origin or current_url})"
        return None

    def point(self, action, x="x", y="y"):
        if not isinstance(action, dict):
            raise ValueError("point must be an object")
        px, py = action.get(x), action.get(y)
        if (isinstance(px, bool) or isinstance(py, bool)
                or not isinstance(px, (int, float)) or not isinstance(py, (int, float))):
            raise ValueError(f"{action.get('type')} needs numbers {x} and {y}")
        if not (math.isfinite(px) and math.isfinite(py)):
            raise ValueError(f"{action.get('type')} coordinates must be finite")
        if not (0 <= px < self.width and 0 <= py < self.height):
            raise ValueError(f"({px}, {py}) is outside the {self.width}x{self.height} screen")
        return float(px), float(py)

    def _scroll_delta(self, value, name):
        if value is None:
            return 0.0
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            raise ValueError(f"{name} must be a number")
        if not math.isfinite(value) or abs(value) > MAX_SCROLL_DELTA:
            raise ValueError(f"{name} must be a finite number within +/-{int(MAX_SCROLL_DELTA)}")
        return float(value)

    def run(self, action):
        page, kind = self.page, action.get("type")
        if kind == "click":
            button = action.get("button", "left")
            if button == "back":
                page.go_back()
            elif button == "forward":
                page.go_forward()
            elif button in BUTTONS:
                page.mouse.click(*self.point(action), button=BUTTONS[button])
            else:
                raise ValueError(f"unknown button {button!r}")
        elif kind == "double_click":
            page.mouse.dblclick(*self.point(action))
        elif kind == "drag":
            path = action.get("path")
            if not isinstance(path, list) or len(path) < 2:
                raise ValueError("drag needs a path of at least two points")
            if len(path) > MAX_DRAG_PATH:
                raise ValueError(f"drag path exceeds {MAX_DRAG_PATH} points")
            points = [self.point(p) for p in path]
            page.mouse.move(*points[0])
            page.mouse.down()
            for p in points[1:]:
                page.mouse.move(*p, steps=5)
            page.mouse.up()
        elif kind == "keypress":
            keys = action.get("keys")
            if not isinstance(keys, list) or not keys:
                raise ValueError("keypress needs keys")
            if len(keys) > MAX_KEYS:
                raise ValueError(f"keypress exceeds {MAX_KEYS} keys")
            page.keyboard.press("+".join(key_name(k) for k in keys))
        elif kind == "move":
            page.mouse.move(*self.point(action))
        elif kind == "scroll":
            page.mouse.move(*self.point(action))
            sx = self._scroll_delta(action.get("scroll_x"), "scroll_x")
            sy = self._scroll_delta(action.get("scroll_y"), "scroll_y")
            page.mouse.wheel(sx, sy)
        elif kind == "type":
            text = action.get("text", "")
            if not isinstance(text, str):
                raise ValueError("type text must be a string")
            if len(text) > MAX_TYPE_LEN:
                raise ValueError(f"type text exceeds {MAX_TYPE_LEN} characters")
            page.keyboard.type(text, delay=10)
        elif kind == "wait":
            raw_wait = action.get("seconds", action.get("duration", 1.0))
            if isinstance(raw_wait, bool) or not isinstance(raw_wait, (int, float)):
                raise ValueError("wait duration must be a number")
            if not math.isfinite(raw_wait) or raw_wait < 0 or raw_wait > MAX_WAIT_SECONDS:
                raise ValueError(f"wait duration must be between 0 and {MAX_WAIT_SECONDS} seconds")
            time.sleep(float(raw_wait))
        elif kind == "screenshot":
            pass
        else:
            raise ValueError(f"unknown action {kind!r}")

    def reply(self, done=0, error=None):
        time.sleep(self.settle)
        origin_err = self._check_allowed_page()
        if origin_err is not None:
            return {"ok": False, "done": done, "error": origin_err, "url": self.page.url,
                    "blocked": self.blocked}
        png = self.page.screenshot(type="png")
        return {"ok": True, "done": done, "error": error, "url": self.page.url, "blocked": self.blocked,
                "width": self.width, "height": self.height, "png": base64.b64encode(png).decode()}

    def handle(self, request):
        op = request.get("op")
        if op == "screenshot":
            return self.reply()
        if op == "act":
            actions = request.get("actions")
            if not isinstance(actions, list):
                return {"ok": False, "error": "act needs a list of actions"}
            if len(actions) > MAX_ACTIONS:
                return {"ok": False, "error": f"too many actions (max {MAX_ACTIONS})"}
            done, error = 0, None
            for action in actions:
                try:
                    if not isinstance(action, dict):
                        raise ValueError("an action is not an object")
                    self.run(action)
                    done += 1
                except Exception as e:  # stop the batch at the first failure, as the docs ask
                    error = f"action {done + 1} ({action.get('type') if isinstance(action, dict) else '?'}): {e}"
                    break
            return self.reply(done, error)
        if op == "find":
            origin_err = self._check_allowed_page()
            if origin_err is not None:
                return {"ok": False, "error": origin_err, "url": self.page.url, "blocked": self.blocked}
            box = self.page.locator(str(request.get("selector", ""))).first.bounding_box(timeout=5000)
            return {"ok": True, "box": box, "url": self.page.url}
        return {"ok": False, "error": f"unknown op {op!r}"}


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--url", required=True)
    parser.add_argument("--width", type=int, default=1280)
    parser.add_argument("--height", type=int, default=800)
    parser.add_argument("--allow", action="append", default=[], help="another origin the page may load")
    parser.add_argument("--settle", type=float, default=0.6, help="seconds to wait before each screenshot")
    parser.add_argument("--dark", action="store_true", help="prefer the dark colour scheme")
    args = parser.parse_args()
    if args.width <= 0 or args.height <= 0:
        raise SystemExit("width and height must be positive")
    if not math.isfinite(args.settle) or not (0.0 <= args.settle <= 10.0):
        raise SystemExit("settle must be between 0 and 10 seconds")
    allowed = {origin(args.url)} | {origin(a) for a in args.allow}

    from playwright.sync_api import sync_playwright

    out = sys.stdout
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        # No service workers: a request one answers would not pass through the route below.
        context = browser.new_context(viewport={"width": args.width, "height": args.height}, device_scale_factor=1,
                                      accept_downloads=False, color_scheme="dark" if args.dark else "light",
                                      service_workers="block")
        driver = None
        guard = make_guard(allowed, lambda: driver)

        def socket_guard(socket):
            if try_socket_origin(socket.url) in allowed:
                socket.connect_to_server()
            else:
                if driver is not None:
                    driver.blocked += 1
                socket.close()

        context.route("**/*", guard)
        context.route_web_socket("**/*", socket_guard)
        page = context.new_page()
        context.on("page", lambda p: p.close() if p is not page else None)
        driver = Driver(page, args.width, args.height, args.settle, allowed=allowed)
        page.goto(args.url, wait_until="load", timeout=60000)
        if try_origin(page.url) not in allowed:
            browser.close()
            raise SystemExit(f"initial navigation landed outside allowed origins: {page.url}")
        # Apps often wire their UI after load (fetching texts, then adding listeners): wait for the network to go
        # quiet and the page to settle before the first request, so the first click finds a ready page.
        try:
            page.wait_for_load_state("networkidle", timeout=15000)
        except Exception:
            pass
        time.sleep(args.settle)
        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            try:
                request = json.loads(line)
                if not isinstance(request, dict):
                    raise ValueError("a request is one JSON object")
            except ValueError as e:
                reply = {"ok": False, "error": f"unreadable request: {e}"}
            else:
                if request.get("op") == "close":
                    break
                try:
                    reply = driver.handle(request)
                except Exception as e:
                    reply = {"ok": False, "error": str(e)}
            out.write(json.dumps(reply) + "\n")
            out.flush()
        browser.close()


if __name__ == "__main__":
    main()
