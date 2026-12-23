export type Json = null | boolean | number | string | Json[] | {[key: string]: Json};
export type Arguments = {[key: string]: Json | undefined};
export type Result = Record<string, any>;
export interface RequestOptions {signal?: AbortSignal; timeoutMs?: number}
export interface ClientOptions {
  url: string; workspace: string; capability: string;
  timeoutMs?: number; fetch?: typeof globalThis.fetch; insecureHttp?: boolean;
}
export interface Evidence extends Result {id: string; sha256?: string; text?: string; quote?: string}
export interface Context extends Result {evidence: Evidence[]; memories: Result[]}
export class GraphicleError extends Error {
  status: number; body?: unknown; retryAfterSeconds?: number;
  constructor(message: string, options?: {status?: number; body?: unknown; retryAfterSeconds?: number; cause?: unknown});
}
export class Graphicle {
  constructor(options: ClientOptions);
  readonly workspace: string; readonly url: string;
  request<T = Result>(method: "GET" | "POST", path: string, body?: unknown, options?: RequestOptions): Promise<T>;
  project(id: string): Project;
  health(options?: RequestOptions): Promise<Result>;
  projects(options?: RequestOptions): Promise<Result[]>;
  register(key: string, name?: string, options?: RequestOptions): Promise<Project>;
  usage(options?: RequestOptions): Promise<Result>;
  setBudget(monthlyRequests: number | null, options?: RequestOptions): Promise<Result>;
}
export class Project {
  constructor(client: Graphicle, id: string);
  readonly id: string;
  command<T = Result>(operation: string, args?: Arguments, options?: RequestOptions): Promise<T>;
  overview(options?: RequestOptions): Promise<Result>;
  status(options?: RequestOptions): Promise<Result>;
  context(question: string, args?: Arguments, options?: RequestOptions): Promise<Context>;
  read(sourceId: string, args?: Arguments, options?: RequestOptions): Promise<Result>;
  graphSource(episode: string, path: string, args?: Arguments, options?: RequestOptions): Promise<Result>;
  projectGraph(options?: RequestOptions): Promise<Result>;
  episodes(options?: RequestOptions): Promise<Result>;
  graph(args?: Arguments, options?: RequestOptions): Promise<Result>;
  impact(base: string, head: string, args?: Arguments, options?: RequestOptions): Promise<Result>;
  memories(args?: Arguments, options?: RequestOptions): Promise<Result[]>;
  history(memoryId: string, args?: Arguments, options?: RequestOptions): Promise<Result>;
  enqueue(kind: string, args?: Arguments, options?: RequestOptions): Promise<Result>;
  job(jobId: string, options?: RequestOptions): Promise<Result>;
  cancel(jobId: string, options?: RequestOptions): Promise<Result>;
  export(args?: Arguments, options?: RequestOptions): Promise<Result>;
}

/** The ids a session is stored under; at least one is needed. */
export interface MemoryScope {user_id?: string | number; agent_id?: string | number; run_id?: string | number}
export type MemoryContent = string | Array<string | {type: string; text?: string; [key: string]: unknown}>;
export interface MemoryMessage {role: string; content?: MemoryContent | null; name?: string | null; [key: string]: unknown}
export type MemoryMessages = string | MemoryMessage | MemoryMessage[];
export interface MemoryOperators {
  eq?: Json; ne?: Json; in?: Json[]; nin?: Json[]; gt?: number | string; gte?: number | string;
  lt?: number | string; lte?: number | string; contains?: Json; icontains?: string;
}
/** user_id, agent_id and run_id, and metadata keys: a value to match exactly, "*" for "key present", or operators. */
export interface MemoryFilters {
  AND?: MemoryFilters[]; OR?: MemoryFilters[]; NOT?: MemoryFilters | MemoryFilters[];
  [key: string]: Json | MemoryOperators | MemoryFilters | MemoryFilters[] | undefined;
}
export interface MemoryItem {
  id: string; memory: string; hash: string | null; metadata: {[key: string]: Json} | null;
  created_at: string | null; updated_at: string | null;
  /** When the conversation took place, as its timestamp was given; null when that is unknown. */
  conversation_date: string | null;
  user_id?: string; agent_id?: string; run_id?: string;
  /** The last day (UTC) on which search() and getAll() return the session. */
  expiration_date?: string; score?: null;
}
export interface MemoryHit extends MemoryItem {
  rank: number; source_id: string; byte_start: number | null; byte_end: number | null; total_bytes: number | null;
  score_details?: Result;
}
export interface MemoryAdded {
  results: Array<{id: string; memory: string; event: "ADD" | "UPDATE" | "NONE"; metadata: {[key: string]: Json} | null;
    user_id?: string; agent_id?: string; run_id?: string; expiration_date?: string}>;
  forgotten_skipped?: number;
}
export interface MemoryAddOptions extends MemoryScope {
  metadata?: Arguments | null;
  /** A Date, ISO 8601 text, other one-line date text, or Unix time in seconds. */
  timestamp?: Date | string | number | null;
  expiration_date?: Date | string | null;
  /** The messages are the whole conversation so far: grow the stored session they continue. */
  extend?: boolean;
  /** Accepted and without effect: no model is called. */
  infer?: boolean;
}
export interface MemoryReadOptions extends MemoryScope {
  filters?: MemoryFilters; top_k?: number; limit?: number; show_expired?: boolean;
}
export interface MemorySearchOptions extends MemoryReadOptions {
  threshold?: number | null; rerank?: boolean; explain?: boolean;
}
export interface MemoryHistoryEntry extends Result {
  id: string; memory_id: string; old_memory: string | null; new_memory: string | null; event: "ADD" | "UPDATE";
}
/** The exact session text Memory.add() stores for these messages. */
export function renderMessages(messages: MemoryMessages, timestamp?: Date | string | number | null): string;
/** Sessions stored verbatim per user, agent or run, with the rules of the Python SDK's Memory. */
export class Memory {
  constructor(client: Graphicle, options?: {namespace?: string; max_tokens?: number; context_options?: Arguments});
  readonly client: Graphicle; readonly namespace: string; readonly connector_name: string;
  add(messages: MemoryMessages, options: MemoryAddOptions, request?: RequestOptions): Promise<MemoryAdded>;
  append(id: string, messages: MemoryMessages, request?: RequestOptions): Promise<MemoryAdded>;
  search(query: string, options: MemorySearchOptions, request?: RequestOptions): Promise<{results: MemoryHit[]}>;
  prompt(query: string, options: MemorySearchOptions & {instructions?: string}, request?: RequestOptions): Promise<string>;
  context(query: string, options: MemoryReadOptions & {max_tokens?: number; compose?: boolean | Arguments},
    request?: RequestOptions): Promise<{context: string; composition: Result | null}>;
  getAll(options: MemoryReadOptions, request?: RequestOptions): Promise<{results: MemoryItem[]}>;
  get(id: string, request?: RequestOptions): Promise<MemoryItem | null>;
  update(id: string, options: {text?: string; data?: string; metadata?: Arguments | null; expiration_date?: Date | string | null},
    request?: RequestOptions): Promise<{message: string}>;
  delete(id: string, request?: RequestOptions): Promise<{message: string; receipt: Result; receipts: Result[]}>;
  deleteAll(options: MemoryScope, request?: RequestOptions): Promise<{message: string; deleted: number; receipts: Result[]}>;
  history(id: string, request?: RequestOptions): Promise<MemoryHistoryEntry[]>;
  reset(request?: RequestOptions): Promise<{message: string; receipts: Result[]}>;
  projectFor(options: MemoryScope & {create?: boolean}, request?: RequestOptions): Promise<Project | undefined>;
  connectorId(project: Project, request?: RequestOptions): Promise<string | undefined>;
}
