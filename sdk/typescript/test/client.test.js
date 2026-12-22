import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import {inspect} from "node:util";
import {Graphicle, GraphicleError} from "../index.js";

async function server(t, handler) {
  const instance = http.createServer(handler);
  await new Promise(resolve => instance.listen(0, "127.0.0.1", resolve));
  t.after(() => { instance.closeAllConnections(); return new Promise(resolve => instance.close(resolve)); });
  return "http://127.0.0.1:" + instance.address().port;
}
const client = (url, more = {}) => new Graphicle({url, workspace: "workspace-1", capability: "fixture-secret", ...more});

test("project workflow sends a bound v1 path and preserves evidence hashes", async t => {
  const calls = [];
  const url = await server(t, async (req, res) => {
    let body = ""; for await (const chunk of req) body += chunk;
    calls.push({path: req.url, auth: req.headers["x-workspace-capability"], body: JSON.parse(body)});
    res.writeHead(200, {"content-type": "application/json"});
    res.end(JSON.stringify({evidence: [{id: "file:auth.py", sha256: "original-hash"}], memories: []}));
  });
  const c = client(url), project = c.project("project-1");
  const packet = await project.context("How does auth work?", {max_tokens: 1200});
  assert.equal(packet.evidence[0].sha256, "original-hash");
  assert.equal(calls[0].path, "/v1/workspaces/workspace-1/repos/project-1/commands");
  assert.equal(calls[0].auth, "fixture-secret");
  assert.deepEqual(calls[0].body, {operation: "context", arguments: {max_tokens: 1200, question: "How does auth work?"}});
  assert.ok(!JSON.stringify(c).includes("fixture-secret"));
  assert.ok(!inspect(project).includes("fixture-secret"));
});

test("redirects never forward the capability to another server", async t => {
  let leaked = false;
  const foreign = await server(t, (_req, res) => { leaked = true; res.end("{}"); });
  const origin = await server(t, (_req, res) => { res.writeHead(307, {location: foreign}); res.end(); });
  await assert.rejects(client(origin).health(), GraphicleError);
  assert.equal(leaked, false);
});

test("quota errors preserve Retry-After and do not retry a write", async t => {
  let calls = 0;
  const url = await server(t, (_req, res) => {
    calls++; res.writeHead(429, {"content-type": "application/json", "retry-after": "3600"});
    res.end('{"error":"Request budget reached"}');
  });
  await assert.rejects(client(url).project("p").enqueue("reflect", {question: "why"}),
    error => error.status === 429 && error.retryAfterSeconds === 3600 && error.message === "Request budget reached");
  assert.equal(calls, 1);
});

test("non-JSON HTTP errors preserve Retry-After and response text while 2xx non-JSON still fails", async t => {
  const futureDate = new Date(Date.now() + 30_000).toUTCString();
  const longText = "x".repeat(2500);
  const url = await server(t, (req, res) => {
    if (req.url === "/health") {
      res.writeHead(429, {"content-type": "text/plain", "retry-after": "60"});
      res.end("Rate limit exceeded\n");
    } else if (req.url === "/v1/workspaces/workspace-1/usage") {
      res.writeHead(503, {"content-type": "text/html", "retry-after": futureDate});
      res.end(longText);
    } else if (req.url === "/api/workspaces/workspace-1/repositories") {
      res.writeHead(502, {"content-type": "text/plain", "retry-after": "15"});
      res.end("   \n");
    } else {
      res.writeHead(200, {"content-type": "text/html"});
      res.end("<html>not json</html>");
    }
  });
  const c = client(url);
  await assert.rejects(c.health(), error =>
    error instanceof GraphicleError
    && error.status === 429
    && error.retryAfterSeconds === 60
    && error.body === "Rate limit exceeded"
    && error.message === "Rate limit exceeded");
  await assert.rejects(c.usage(), error =>
    error instanceof GraphicleError
    && error.status === 503
    && error.retryAfterSeconds >= 25 && error.retryAfterSeconds <= 35
    && error.body === longText
    && error.message.length === 2000);
  await assert.rejects(c.projects(), error =>
    error instanceof GraphicleError
    && error.status === 502
    && error.retryAfterSeconds === 15
    && error.body === null
    && error.message === "Graphicle request failed");
  await assert.rejects(c.request("GET", "/ok-html"), error =>
    error instanceof GraphicleError
    && error.status === 200
    && error.message === "The service returned a non-JSON response"
    && error.retryAfterSeconds === undefined);
});

test("Retry-After trims delay seconds and ignores non-date numeric values", async () => {
  const cases = [
    [" 60 ", 60],
    ["0", 0],
    ["", undefined],
    ["   ", undefined],
    ["-5", undefined],
    ["12.5", undefined],
    ["9".repeat(400), undefined],
    ["Wed, 21 Oct 2015 07:28:00 GMT", 0],
    ["not-a-date", undefined],
  ];
  for (const [header, expected] of cases) {
    const c = client("https://example.com", {
      fetch: async () => ({
        ok: false,
        status: 429,
        headers: {get: name => name.toLowerCase() === "retry-after" ? header : null},
        text: async () => "Too Many Requests"
      })
    });
    await assert.rejects(c.health(), error =>
      error instanceof GraphicleError
      && error.status === 429
      && error.retryAfterSeconds === expected
      && error.body === "Too Many Requests");
  }
});

test("timeouts are explicit about uncertain mutation completion", async t => {
  let calls = 0;
  const url = await server(t, async req => { for await (const _ of req) {} calls++; });
  await assert.rejects(client(url, {timeoutMs: 100}).project("p").command("note", {body: "Hello"}),
    error => error instanceof GraphicleError && /may have completed/.test(error.message));
  assert.equal(calls, 1);
});

test("caller cancellation is preserved", async t => {
  const url = await server(t, () => {});
  const abort = new AbortController(), reason = new Error("Stop this read");
  abort.abort(reason);
  await assert.rejects(client(url).health({signal: abort.signal}), error => error === reason);
});

test("plain http is limited to loopback, including the rest of 127/8 and IPv4-mapped loopback", () => {
  for (const url of ["http://127.0.0.1:8854", "http://127.0.0.2:8854", "http://[::1]:8854", "http://[::ffff:127.0.0.1]:8854", "http://localhost:8854"]) {
    assert.equal(client(url).url, new URL(url).origin);
  }
  assert.throws(() => client("http://192.0.2.1:8854"), /HTTPS|loopback|trusted/i);
});

test("plain http judges the host in the URL parser's normal form, which requests use", () => {
  for (const [url, origin] of [["http://127.1:8854", "http://127.0.0.1:8854"], ["http://0x7f.0.0.1:8854", "http://127.0.0.1:8854"],
    ["http://0177.0.0.1:8854", "http://127.0.0.1:8854"], ["http://2130706433:8854", "http://127.0.0.1:8854"]]) {
    assert.equal(client(url).url, origin);
  }
  for (const url of ["http://localhost.:8854", "http://127.0.0.1.example.com:8854", "http://[::ffff:10.0.0.1]:8854", "http://[::127.0.0.1]:8854", "http://0.0.0.0:8854"]) {
    assert.throws(() => client(url), /HTTPS/);
  }
});

test("credentials and project authority cannot be redirected by arguments", async () => {
  for (const url of ["https://user:pass@example.com", "https://example.com/path", "https://example.com?x=1", "http://example.com", "https://example.com/#x"]) assert.throws(() => client(url));
  const c = client("https://example.com");
  for (const id of ["..", "../other", "p/q", "p?x=1", ""]) assert.throws(() => c.project(id));
  assert.throws(() => c.project("p").command("context", {repository_id: "other"}));
  assert.throws(() => c.project("p").command("context", []));
  await assert.rejects(c.request("GET", "//attacker.invalid"), TypeError);
  await assert.rejects(c.request("GET", "/\\attacker.invalid"), TypeError);
  assert.throws(() => c.setBudget(-1));
  assert.throws(() => c.setBudget(1.5));
});

test("project helpers reject non-object args before spreading or sending requests", async () => {
  const sent = [];
  const c = client("https://example.com", {
    fetch: async (_url, init) => {
      sent.push(JSON.parse(init.body));
      return {ok: true, status: 200, headers: {get: () => "application/json"}, text: async () => "{}"};
    }
  });
  const project = c.project("p");
  const wrappers = [
    args => project.command("context", args),
    args => project.context("Where is auth?", args),
    args => project.read("file:auth.py", args),
    args => project.graphSource("ep-1", "auth.py", args),
    args => project.graph(args),
    args => project.impact("base", "head", args),
    args => project.memories(args),
    args => project.history("mem-1", args),
    args => project.enqueue("reflect", args),
    args => project.export(args),
  ];
  for (const invoke of wrappers) {
    for (const bad of [null, [], ["x"], "abc", 42, true, false]) {
      assert.throws(() => invoke(bad), {name: "TypeError", message: "Arguments must be an object"});
    }
    assert.throws(() => invoke({repository_id: "other"}), {name: "TypeError", message: "The project is bound by the client"});
    assert.throws(() => invoke({workspace_id: "other"}), {name: "TypeError", message: "The project is bound by the client"});
  }
  assert.equal(sent.length, 0);

  const nullProto = Object.assign(Object.create(null), {max_tokens: 512});
  await project.context("Where is auth?", nullProto);
  await project.context("Where is auth?", undefined, {timeoutMs: 1000});
  assert.deepEqual(sent, [
    {operation: "context", arguments: {max_tokens: 512, question: "Where is auth?"}},
    {operation: "context", arguments: {question: "Where is auth?"}},
  ]);
});

test("registration is explicit while project selection performs no I/O", async t => {
  let calls = 0;
  const url = await server(t, (_req, res) => { calls++; res.end('{"id":"registered"}'); });
  const c = client(url);
  assert.equal(c.project("existing").id, "existing"); assert.equal(calls, 0);
  assert.equal((await c.register("my-project", "My project")).id, "registered"); assert.equal(calls, 1);
});

test("register without a name sends the whole key and a name of at most 150 bytes", async t => {
  const sent = [];
  const url = await server(t, async (req, res) => {
    req.setEncoding("utf8");
    let body = ""; for await (const chunk of req) body += chunk;
    sent.push(JSON.parse(body).arguments); res.end('{"id":"registered"}');
  });
  const c = client(url);
  const bytes = text => Buffer.byteLength(text, "utf8");
  const wide = "\u9879".repeat(51), ascii = "k".repeat(200), short = "my-project";
  for (const key of [wide, ascii, short]) await c.register(key);
  await c.register(wide, "Short");
  assert.deepEqual(sent.map(args => args.project_key), [wide, ascii, short, wide]);
  assert.deepEqual(sent.map(args => args.name), ["\u9879".repeat(50), "k".repeat(150), short, "Short"]);
  assert.ok(sent.every(args => bytes(args.name) <= 150));
  await c.register("\u{1F600}".repeat(38) + "ab");
  assert.equal(sent.at(-1).name, "\u{1F600}".repeat(37));
});

test("an interrupted HTTP error keeps the status and delay without retrying the write", async t => {
  let posts = 0;
  const url = await server(t, async (req, res) => {
    for await (const _ of req) { /* drain the request body */ }
    posts++;
    res.writeHead(429, {"content-length": "300", "retry-after": "37", "connection": "close"});
    res.end('{"error":"only a prefix"}');
  });
  await assert.rejects(client(url).register("project"), error => {
    assert.ok(error instanceof GraphicleError);
    assert.equal(error.status, 429);
    assert.equal(error.retryAfterSeconds, 37);
    assert.equal(error.body, undefined);
    assert.ok(error.cause instanceof Error);
    return true;
  });
  assert.equal(posts, 1);
});

test("caller cancellation while reading an error body keeps the caller's reason", async () => {
  const controller = new AbortController();
  const reason = new Error("cancelled by caller");
  const c = client("https://example.test", {fetch: async () => ({
    status: 503, ok: false, headers: new Headers({"retry-after": "11"}),
    async text() { controller.abort(reason); throw new Error("body interrupted"); }
  })});
  await assert.rejects(c.health({signal: controller.signal}), error => error === reason);
});
