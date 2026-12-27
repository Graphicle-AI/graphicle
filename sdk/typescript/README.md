# Graphicle for TypeScript and JavaScript

Node 18+, ESM, no runtime dependencies. This is a **source package**; @graphicle/sdk
is not published to a registry. From the root of a Graphicle checkout:

~~~sh
npm install ./sdk/typescript
~~~

~~~ts
import { Graphicle } from "@graphicle/sdk";

const client = new Graphicle({
  url: process.env.GRAPHICLE_URL!,
  workspace: process.env.GRAPHICLE_WORKSPACE!,
  capability: process.env.GRAPHICLE_KEY!
});
const project = client.project(process.env.GRAPHICLE_PROJECT!); // existing ID
const packet = await project.context("Where is authentication checked?", {max_tokens: 3000});
console.log(packet.evidence);
~~~

register(key, name) explicitly creates/reuses a project; without a name, the
name is the key cut to 150 UTF-8 bytes. project(id) never creates
one. The Python client's project(key) registers; use find_project for read-only
discovery.

`Memory` stores conversations per user, agent or run, with the rules of the Python
SDK's class (the notes in `sdk/python/graphicle_sdk/memory.py` describe them):

~~~ts
import { Memory } from "@graphicle/sdk";

const memory = new Memory(client);
const added = await memory.add(
  [{role: "user", content: "I'm vegetarian and allergic to peanuts."}],
  {user_id: "alice", timestamp: "2024-05-01"});
await memory.append(added.results[0].id, [{role: "user", content: "And to sesame."}]);
const hits = await memory.search("Is Alice allergic to peanuts?", {user_id: "alice"});
const system = await memory.prompt("What can Alice eat?", {user_id: "alice"});
await memory.delete(added.results[0].id);  // certified forgetting, with a receipt
~~~

Methods are camelCase (`getAll`, `deleteAll`); options and results keep the service's
names (`user_id`, `top_k`, `expiration_date`). Both SDKs give the same session the
same id, so they can share a store.

The client exposes read, graphSource, projectGraph, episodes, graph, impact,
memories, history, enqueue, job, cancel, export, and a generic command.
client.usage() and client.setBudget() require an owner credential.
The service's /docs and /v1/openapi.json describe the versioned transport.

All calls accept a final {signal, timeoutMs} request option. Requests never follow
redirects and are never automatically retried. A timeout can occur after a
mutation commits: inspect current state before retrying. GraphicleError provides
status, parsed body, and retryAfterSeconds when the server sends it. If reading an HTTP error
body fails, the error still carries the status and any retry delay. The body
is undefined and `cause` records the read failure. HTTP is restricted to loopback unless insecureHttp: true is explicitly chosen.
Capabilities remain private client fields; never ship them in public browser code.

Run npm test. TypeScript declarations are shipped alongside the JavaScript
runtime; no build step or package downloads are needed to run the client.
