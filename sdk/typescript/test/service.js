// A small in-memory stand-in for the service: the operations the Memory class uses, with their
// rules (forgotten ids stay skipped, one source per name with `reuse`, expected_sha256, `where`).
// Search is by shared words; the real ranking is tested against the program itself.
import http from "node:http";
import {createHash} from "node:crypto";

const hash = text => createHash("sha256").update(text).digest("hex");
const refuse = (status, error) => Object.assign(new Error(error), {status});
const words = text => new Set(text.toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? []);

/** `older: true` answers as a service before 0.1.29 does: it ignores `where` and expected_sha256. */
export class FakeService {
  constructor({older = false} = {}) { this.older = older; this.projects = new Map(); this.calls = []; this.next = 1; }

  /** A time after every earlier one, as the service's microseconds give. */
  now() { return `2026-12-01T00:00:00.${String(this.next++).padStart(6, "0")}Z`; }

  async listen(t) {
    const server = http.createServer(async (req, res) => {
      let body = "";
      for await (const chunk of req) body += chunk;
      let status = 200, value;
      try { value = this.answer(req.url, body ? JSON.parse(body) : undefined); }
      catch (error) { status = error.status ?? 500; value = {error: error.message}; }
      res.writeHead(status, {"content-type": "application/json"});
      res.end(JSON.stringify(value));
    });
    await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
    t.after(() => { server.closeAllConnections(); return new Promise(resolve => server.close(resolve)); });
    return "http://127.0.0.1:" + server.address().port;
  }
  answer(url, body) {
    if (url.endsWith("/repositories")) return [...this.projects.values()].map(({id, key}) => ({id, project_key: key, snapshot: "s"}));
    if (url.endsWith("/repositories/command")) {
      const known = [...this.projects.values()].find(row => row.key === body.arguments.project_key);
      if (known) return {id: known.id};
      const id = `p${this.next++}`;
      this.projects.set(id, {id, key: body.arguments.project_key, connectors: [], docs: new Map(), versions: new Map(), forgotten: new Set()});
      return {id};
    }
    const project = this.projects.get(/\/repos\/([^/]+)\/commands$/.exec(url)[1]);
    if (!project) throw refuse(400, "Project unavailable");
    this.calls.push([body.operation, body.arguments]);
    return this[body.operation.replace(".", "_")](project, body.arguments);
  }
  connector_list(project) {
    if (this.readOnly) throw refuse(403, "Workspace access denied");
    return {connectors: project.connectors};
  }
  connector_add(project, {name, kind, reuse}) {
    const known = reuse && project.connectors.find(row => row.name === name);
    if (known) return known;
    const row = {id: `c${this.next++}`, name, kind};
    project.connectors.push(row);
    return row;
  }
  connector_import(project, {connector_id, documents}) {
    let skipped = 0;
    for (const doc of documents) {
      const source = `connector:${connector_id}:${doc.id}`, stored = project.docs.get(source);
      if (project.forgotten.has(doc.id)) { skipped++; continue; }
      if (!this.older && doc.expected_sha256 && stored?.sha256 !== doc.expected_sha256) throw refuse(409, "Source changed; read it again");
      this.beforeWrite?.(doc);
      const sha256 = hash(doc.content);
      project.docs.set(source, {id: source, title: doc.title, content: doc.content, sha256, metadata: doc.metadata,
        recorded_at: doc.source_timestamp ?? null, observed_at: this.now()});
      const versions = project.versions.get(source) ?? [];
      if (!versions.some(row => row.sha256 === sha256)) versions.push({sha256, content: doc.content, created_at: this.now()});
      project.versions.set(source, versions);
    }
    return {imported: documents.length - skipped, forgotten_skipped: skipped};
  }
  files(project, {offset}) {
    const all = [...project.docs.values()], page = all.slice(offset, offset + 2);  // small pages: they are followed
    return {files: page.map(({id}) => ({id})), next_offset: offset + 2 < all.length ? offset + 2 : null};
  }
  read(project, {source_id, start_byte = 0, line_count = 60, sha256}) {
    const doc = project.docs.get(source_id);
    if (!doc) throw refuse(400, "Source unavailable");
    if (sha256 && sha256 !== doc.sha256) throw refuse(409, "Source changed; retrieve its current reference");
    const {content, ...record} = doc, bytes = Buffer.from(content);
    const quote = bytes.subarray(start_byte).toString().split(/(?<=\n)/).slice(0, Math.min(line_count, 5)).join("");
    const end = start_byte + Buffer.byteLength(quote);
    return {...record, quote, byte_start: start_byte, byte_end: end, total_bytes: bytes.length, next_byte: end < bytes.length ? end : null};
  }
  holds(where, metadata) {
    if (where.AND) return where.AND.every(part => this.holds(part, metadata));
    if (where.OR) return where.OR.some(part => this.holds(part, metadata));
    if (where.NOT) return !this.holds(where.NOT, metadata);
    const found = where.path.reduce((at, key) => at?.[key], metadata);
    if (found === undefined) return ["ne", "nin"].includes(where.op);
    return {exists: true, eq: found === where.value, ne: found !== where.value, lt: found < where.value, gte: found >= where.value}[where.op];
  }
  context(project, {question, metadata, where, exclude, limit, compose}) {
    const asked = words(question);
    const ranked = [...project.docs.values()]
      .filter(doc => Object.entries(metadata).every(([key, value]) => doc.metadata?.[key] === value))
      .filter(doc => this.older || !where || this.holds(where, doc.metadata))
      .filter(doc => this.older || !exclude?.includes(doc.id))
      .map(doc => [doc, [...words(doc.content)].filter(word => asked.has(word)).length])
      .filter(([, score]) => score).sort((a, b) => b[1] - a[1]).slice(0, limit).map(([doc]) => doc);
    const evidence = ranked.map(({id, sha256, title, recorded_at, content}) =>
      ({id, sha256, title, recorded_at, text: content, byte_start: 0, byte_end: Buffer.byteLength(content), total_bytes: Buffer.byteLength(content)}));
    return {evidence, sources: ranked.map(({id, metadata: stored, observed_at}) => ({id, metadata: stored, observed_at, reason: "words"})),
      markdown: ranked.map(doc => doc.content).join("\n"),
      ...(this.older ? {} : {filter: {metadata, ...(where ? {where} : {}), ...(exclude ? {exclude} : {})}, ...(compose ? {composition: {tokens: 0}} : {})})};
  }
  source_forget(project, {connector_id, document_ids}) {
    const ids = document_ids.filter(id => project.docs.delete(`connector:${connector_id}:${id}`));
    if (!ids.length) throw refuse(400, "None of these documents exist in this connector");
    for (const id of ids) { project.forgotten.add(id); project.versions.delete(`connector:${connector_id}:${id}`); }
    return {receipt: {id: `r${this.next++}`, verified_local: true}};
  }
  document_versions(project, {connector_id, document_id}) {
    return {content_included: true, versions: project.versions.get(`connector:${connector_id}:${document_id}`) ?? []};
  }
  project_delete(project) { this.projects.delete(project.id); return {receipt: {id: `r${this.next++}`, verified_local: true}}; }
}
