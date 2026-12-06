// The fake relay (plan §6.2): a Bun.serve on 127.0.0.1 that answers like the real worker
// (api-status server/src: cc.ts, decision.ts, presence.ts, fulltext.ts, pairing.ts), records every
// request, and can be scripted per route.
//
// The command socket (NOM-294, server/src/pairing-window.ts): `commandSocket = "on"` serves GET
// /v1/cc/commands/ws like the worker (PC auth, suspended → 403, one push of everything queued on open, one
// push per queueCommand, `{"t":"ack","ids"}` drops rows, `{"t":"ping"}` → `{"t":"pong"}`, at most 2
// sockets, the oldest closed 4409). Off (the default) it answers 404 like a worker deployed before the
// route, which parks the helper's socket, so cases about other things see the piggyback as before.
// `socketPong = true` models the worker that also parks socket pongs: `{"t":"hello","pong":1}` first on every
// socket, and `{"t":"pong","blob"}` frames land in `socketPongs` (the worker stores them as POST /v1/cc/pong does).
// `socketDecided` models the worker that wakes a waiting hold: `answer()` also sends a decided frame down
// every open socket. "blob" (NOM-297, the current worker) is `{"t":"decided","requestId","blob"}`, the
// phone's still-sealed answer; "id" is the worker before it, `{"t":"decided","requestId"}` (no answer
// content), which the helper follows with one decision GET.
//
// Contract checks: a request the real worker would refuse as malformed (bad envelope, null blob, extra
// presence key, missing auth, url-safe blob, junk telemetry header) is answered as the worker would
// (400/401) AND written to `violations`. `spec()` fails a case that leaves violations behind, so every
// case also proves the engine speaks the wire contract.

import { fromB64Strict, sha256Hex } from "./crypto";

export interface RelayRequest {
  /** 1-based arrival order across all routes. */
  n: number;
  method: string;
  path: string;
  /** "POST /v1/cc/event" */
  route: string;
  query: Record<string, string>;
  /** Lower-cased header names. */
  headers: Record<string, string>;
  text: string;
  /** Parsed body, or undefined when it is not JSON. */
  json: any;
  /** Epoch ms when the request arrived / when the client gave up on it (if it did). */
  at: number;
  abortedAt?: number;
  /** The relay dropped the connection without answering (a `{ drop: true }` reply). */
  dropped?: true;
  /** Epoch ms when the relay answered (or dropped) it; unset while it is still being answered or hangs.
   *  `status`, `reply` and `dropped` are final only once this is set (see `answered`). */
  answeredAt?: number;
  status?: number;
  reply?: unknown;
  violation?: string;
}

/** A scripted answer. `hang` never answers (until the relay stops); `delayMs` answers late; `drop` resets
 *  the connection without an answer (a transport failure: the client's request throws). */
export interface Reply { status?: number; json?: unknown; text?: string; delayMs?: number; hang?: boolean; drop?: boolean }
/** A function may return undefined to fall through to the worker's normal answer. */
export type Responder = Reply | ((req: RelayRequest) => Reply | undefined | Promise<Reply | undefined>);

interface Pairing { authHash: string; state: "pending" | "claimed"; acked: boolean; suspended: boolean; claim?: Record<string, unknown>; start?: Record<string, unknown> }
interface Decision { sessionId: string; status: "pending" | "answered" | "expired" | "superseded"; answerBlob?: string }

const MAX_BLOB = 3072;
const ID_RE = /^[A-Za-z0-9_-]{1,128}$/;
const PRESENCE_KEYS = new Set(["coding", "waiting", "agent", "pluginVersion"]);
const isSessionId = (v: unknown): v is string => typeof v === "string" && v.length > 0 && v.length <= 128;
const PC_ROUTES = /^\/v1\/cc\/(event|decision|full|presence|pair\/status|pair\/ack|pair\/revoke|debug|pong|commands)/;
const PENDING_OK = /^\/v1\/cc\/pair\/(status|ack|revoke)$/;

/** The worker's answer "accept this command socket" (see `handle`). */
const UPGRADE: Reply = Object.freeze({ status: 101 });

function routeRegex(pattern: string): RegExp {
  const [method, path] = pattern.split(" ");
  const body = path!.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\/:[^/]+/g, "/[^/]+").replace(/\*/g, ".*");
  return new RegExp(`^${method} ${body}$`);
}

export class FakeRelay {
  readonly requests: RelayRequest[] = [];
  readonly violations: string[] = [];
  readonly pairings = new Map<string, Pairing>();
  readonly sessions = new Map<string, { lastTs: number; ended: boolean }>();
  readonly decisions = new Map<string, Decision>();
  readonly full = new Map<string, string>();
  /** Answer to the decision POST: `{hold: holds}`. */
  holds = true;
  /** Channel returned by /pair/start (absent → no one-time code, which skips the 600k-round PBKDF2). */
  channel: number | undefined;
  private commandQueue: { id: string; blob: string }[] = [];
  /** Serve the command socket ("on") or answer 404 like a worker without it ("off", the default). */
  commandSocket: "on" | "off" = "off";
  /** Every frame on the command sockets, both ways, in order. */
  readonly socketFrames: { dir: "in" | "out"; text: string; at: number }[] = [];
  /** Sockets accepted so far. */
  socketOpens = 0;
  /** Say hello with `pong:1` and accept `{"t":"pong","blob"}` frames (a worker with the socket pong). */
  socketPong = false;
  /** On `answer()`, send `{"t":"decided","requestId","blob"}` ("blob") or `{"t":"decided","requestId"}`
   *  ("id", a worker before NOM-297's blob) on every open socket. */
  socketDecided: "off" | "id" | "blob" = "off";
  /** Blobs of the `{"t":"pong"}` frames received, in order. */
  readonly socketPongs: { blob: string; at: number }[] = [];
  private sockets: import("bun").ServerWebSocket<unknown>[] = [];
  private scripts: { re: RegExp; route: string; replies: Responder[] }[] = [];
  private hung = new Set<() => void>();
  private server: ReturnType<typeof Bun.serve>;
  private stopped = false;

  constructor() {
    this.server = Bun.serve({
      hostname: "127.0.0.1", port: 0, idleTimeout: 0,
      fetch: (req, server) => this.handle(req, server),
      websocket: {
        open: (ws) => {
          this.socketOpens++;
          const open = this.sockets.filter((s) => s.readyState === 1);
          for (const old of open.slice(0, Math.max(0, open.length - 1))) old.close(4409, "replaced");
          this.sockets = [...open.slice(-1), ws];
          if (this.socketPong) this.send(ws, '{"t":"hello","pong":1}');
          this.push(ws, this.commandQueue);
        },
        message: (ws, msg) => {
          const text = String(msg);
          this.socketFrames.push({ dir: "in", text, at: Date.now() });
          if (text === '{"t":"ping"}') { this.send(ws, '{"t":"pong"}'); return; }
          let frame: any;
          try { frame = JSON.parse(text); } catch { return; }
          if (this.socketPong && frame?.t === "pong" && typeof frame.blob === "string" && frame.blob.length > 0 && frame.blob.length <= 1024) {
            this.socketPongs.push({ blob: frame.blob, at: Date.now() });
            return;
          }
          if (frame?.t === "ack" && Array.isArray(frame.ids)) {
            const ids = new Set(frame.ids);
            this.commandQueue = this.commandQueue.filter((c) => !ids.has(c.id));
          }
        },
        close: (ws) => { this.sockets = this.sockets.filter((s) => s !== ws); },
      },
    });
  }

  get url(): string { return `http://127.0.0.1:${this.server.port}`; }
  get port(): number { return this.server.port!; }

  // ── scripting ────────────────────────────────────────────────────────────────────────────────
  /** Script a route ("POST /v1/cc/event", "GET /v1/cc/decision/:id"). Replies are used in order; the
   *  last one repeats. A later `on` for the same route replaces the earlier script. */
  on(route: string, ...replies: Responder[]): this {
    if (replies.length === 0) throw new Error("relay.on needs at least one reply");
    this.scripts = this.scripts.filter((s) => s.route !== route);
    this.scripts.unshift({ re: routeRegex(route), route, replies: [...replies] });
    return this;
  }
  /** Register a pairing the engine may authenticate as. */
  async addPairing(pairingId: string, pcSecret: string, state: Pairing["state"] = "claimed"): Promise<void> {
    this.pairings.set(pairingId, { authHash: await sha256Hex(pcSecret), state, acked: state === "claimed", suspended: false });
  }
  /** The phone answered a decision: the next poll for it returns `answered` with this blob. */
  answer(requestId: string, answerBlob: string): void {
    const d = this.decisions.get(requestId) ?? { sessionId: "", status: "pending" as const };
    this.decisions.set(requestId, { ...d, status: "answered", answerBlob });
    if (this.socketDecided === "off") return;
    const frame = JSON.stringify(this.socketDecided === "blob" ? { t: "decided", requestId, blob: answerBlob } : { t: "decided", requestId });
    for (const ws of this.sockets) this.send(ws, frame);
  }
  /** A phone command for the helper: delivered once, on the next `x-cc-role: watchdog` event POST. */
  queueCommand(blob: string, id = `c${this.commandQueue.length + 1}`): void {
    const row = { id, blob };
    this.commandQueue.push(row);
    for (const ws of this.sockets) this.push(ws, [row]);
  }
  /** Commands still queued (not yet acked over a socket nor taken by a piggyback). */
  get queuedCommands(): readonly { id: string; blob: string }[] { return this.commandQueue; }
  /** The worker closes every open socket (4410 revoke, 4403 suspend, or a plain 1000). */
  closeSockets(code = 1000, reason = "closed"): void { for (const ws of this.sockets) ws.close(code, reason); this.sockets = []; }
  /** Frames the relay sent, parsed. */
  pushes(): any[] { return this.socketFrames.filter((f) => f.dir === "out").map((f) => JSON.parse(f.text)); }

  private push(ws: import("bun").ServerWebSocket<unknown>, rows: { id: string; blob: string }[]): void {
    if (rows.length) this.send(ws, JSON.stringify({ t: "cmds", commands: rows.slice(-8).map(({ id, blob }) => ({ id, blob })) }));
  }
  private send(ws: import("bun").ServerWebSocket<unknown>, text: string): void {
    this.socketFrames.push({ dir: "out", text, at: Date.now() });
    ws.send(text);
  }

  // ── reading ──────────────────────────────────────────────────────────────────────────────────
  /** Requests matching a route pattern, in arrival order. */
  find(route: string): RelayRequest[] {
    const re = routeRegex(route);
    return this.requests.filter((r) => re.test(r.route));
  }
  /** Bodies of every POST /v1/cc/event, in arrival order. */
  events(): any[] { return this.find("POST /v1/cc/event").map((r) => r.json); }
  /** Resolve with the `count`-th request matching `route` (1-based), waiting up to `timeoutMs`. It resolves
   *  when the request ARRIVES; pass `answered: true` before reading its `status` / `reply` (see `answered`). */
  async waitFor(route: string, opts: { count?: number; timeoutMs?: number; answered?: boolean } = {}): Promise<RelayRequest> {
    const count = opts.count ?? 1;
    const deadline = Date.now() + (opts.timeoutMs ?? 10_000);
    for (;;) {
      const hits = this.find(route);
      if (hits.length >= count) return opts.answered ? this.answered(hits[count - 1]!, { timeoutMs: Math.max(0, deadline - Date.now()) + 5_000 }) : hits[count - 1]!;
      if (Date.now() > deadline) {
        const seen = this.requests.map((r) => `${r.route} → ${r.status ?? "…"}`).join("\n    ") || "(none)";
        throw new Error(`relay: timed out waiting for ${count}× ${route} (saw ${hits.length}).\n  requests so far:\n    ${seen}`);
      }
      await Bun.sleep(10);
    }
  }

  /** `req` once the relay has answered (or dropped) it: a request is recorded when it ARRIVES, and its
   *  `status` / `reply` are filled in only when the answer goes out (after scripted delays, hangs, the
   *  worker's own checks). Wait with this before reading them. Fails after `timeoutMs` (default 10 s). */
  async answered(req: RelayRequest, opts: { timeoutMs?: number } = {}): Promise<RelayRequest> {
    const deadline = Date.now() + (opts.timeoutMs ?? 10_000);
    while (req.answeredAt === undefined) {
      if (Date.now() > deadline) throw new Error(`relay: #${req.n} ${req.route} was not answered within ${opts.timeoutMs ?? 10_000} ms`);
      await Bun.sleep(5);
    }
    return req;
  }

  /** Close the port: later requests are refused (ECONNREFUSED). Hung requests are released with 503. */
  async stop(): Promise<void> {
    if (this.stopped) return;
    this.stopped = true;
    for (const release of this.hung) release();
    this.hung.clear();
    this.closeSockets(1001, "relay stopped");
    await this.server.stop(true);
  }

  // ── the server ───────────────────────────────────────────────────────────────────────────────
  private async handle(req: Request, server: import("bun").Server<undefined>): Promise<Response | undefined> {
    const url = new URL(req.url);
    const text = await req.text().catch(() => "");
    let json: any;
    try { json = text ? JSON.parse(text) : undefined; } catch { json = undefined; }
    const headers: Record<string, string> = {};
    req.headers.forEach((v, k) => { headers[k] = v; });
    const r: RelayRequest = {
      n: this.requests.length + 1, method: req.method, path: url.pathname, route: `${req.method} ${url.pathname}`,
      query: Object.fromEntries(url.searchParams), headers, text, json, at: Date.now(),
    };
    req.signal?.addEventListener?.("abort", () => { r.abortedAt ??= Date.now(); });
    this.requests.push(r);

    const refusal = await this.check(r);
    if (refusal?.violation) { r.violation = refusal.violation; this.violations.push(`#${r.n} ${r.route}: ${refusal.violation}`); }

    let reply: Reply | undefined;
    const script = this.scripts.find((s) => s.re.test(r.route));
    if (script) {
      const next = script.replies.length > 1 ? script.replies.shift()! : script.replies[0]!;
      reply = typeof next === "function" ? await next(r) : next;
    }
    reply ??= refusal?.reply ?? this.worker(r);
    if (reply.delayMs) {
      // At least delayMs of real time: a timer may fire a millisecond early (seen on a CI VM: a 3000 ms
      // delay the engine timed at 2999 ms, BS-WDB-10), and a case's lower bound relies on the full delay.
      const until = performance.now() + reply.delayMs;
      for (let left = reply.delayMs; left > 0; left = until - performance.now()) await Bun.sleep(Math.max(1, left));
    }
    if (reply.hang) {
      await new Promise<void>((resolve) => this.hung.add(resolve));
      reply = { status: 503, json: { error: "relay stopped" } };
    }
    if (reply.drop) {
      r.dropped = true;
      r.answeredAt = Date.now();
      // A body that fails before its first byte: bun resets the connection and sends nothing. (bun logs the
      // error; it cannot be silenced, so it says what it is.)
      return new Response(new ReadableStream({ type: "direct", pull() { throw new Error(`fake relay: ${r.route} #${r.n} dropped on purpose ({ drop: true })`); } } as any));
    }
    if (r.route === "GET /v1/cc/commands/ws" && reply === UPGRADE) {
      r.status = 101;
      r.answeredAt = Date.now();
      return server.upgrade(req) ? undefined : new Response("upgrade failed", { status: 400 });
    }
    r.status = reply.status ?? 200;
    r.reply = reply.json ?? reply.text;
    r.answeredAt = Date.now();
    return reply.text !== undefined
      ? new Response(reply.text, { status: r.status })
      : Response.json(reply.json ?? {}, { status: r.status });
  }

  /** The worker's refusals, in its order: auth, then body shape. Returns undefined for a good request. */
  private async check(r: RelayRequest): Promise<{ reply: Reply; violation?: string } | undefined> {
    const bad = (error: string, violation: string, status = 400) => ({ reply: { status, json: { error } }, violation });
    // Telemetry headers: the server ignores junk, but junk switches features off on the phone.
    const v = r.headers["x-cc-version"];
    if (v !== undefined && !/^\d+(\.\d+){0,3}(\+[0-9A-Za-z.-]+)?$/.test(v)) return bad("bad version", `x-cc-version "${v}" is not plain dotted numbers (the phone hides features)`);
    // NOM-318: the worker keeps only a closed list of OS tags; anything else would never be counted.
    const os = r.headers["x-cc-os"];
    if (os !== undefined && !/^(macos|linux|windows)-(x86_64|aarch64)$/.test(os)) return bad("bad os", `x-cc-os "${os}" is not one of the worker's OS tags`);
    const ap = r.headers["x-cc-approvals"];
    if (ap !== undefined && ap !== "on" && ap !== "off") return bad("bad approvals", `x-cc-approvals "${ap}" is not on|off`);
    const role = r.headers["x-cc-role"];
    if (role !== undefined && role !== "watchdog") return bad("bad role", `x-cc-role "${role}" is not "watchdog"`);
    // NOM-290: Codex's verdict on Nomo's hooks, only on the presence ping, only from a closed vocabulary.
    const ch = r.headers["x-cc-codex-hooks"];
    if (ch !== undefined && (r.route !== "POST /v1/cc/presence" || !["trusted", "needs-retrust", "untrusted", "unknown"].includes(ch))) {
      return bad("bad codex hooks", `x-cc-codex-hooks "${ch}" on ${r.route} (presence only; trusted|needs-retrust|untrusted|unknown)`);
    }

    if (PC_ROUTES.test(r.path)) {
      const id = r.headers["x-cc-pairing"] ?? (r.method === "GET" ? r.query.p : undefined);
      const auth = r.headers["x-cc-auth"];
      if (!id || !auth) return bad("unauthorized", "missing x-cc-pairing / x-cc-auth", 401);
      const p = this.pairings.get(id);
      if (!p) return { reply: { status: 404, json: { error: "not found" } } };
      if ((await sha256Hex(auth)) !== p.authHash) return bad("unauthorized", "x-cc-auth does not match the pairing's secret", 401);
      if (p.state === "pending" && !PENDING_OK.test(r.path)) return { reply: { status: 409, json: { error: "pairing not claimed" } } };
    }

    const b = r.json;
    switch (r.route) {
      case "POST /v1/cc/event": {
        const why = envelopeProblem(b);
        return why ? bad("bad event", why) : undefined;
      }
      case "POST /v1/cc/decision": {
        const why = envelopeProblem(b)
          ?? (b.op !== "update" || b.prio !== 1 ? "decision envelope must be op:update prio:1" : undefined)
          ?? (typeof b.requestId !== "string" || !ID_RE.test(b.requestId) ? "bad requestId" : undefined)
          ?? (typeof b.fallbackBlob !== "string" || b.fallbackBlob.length === 0 || b.fallbackBlob.length > MAX_BLOB ? "bad fallbackBlob" : undefined)
          ?? blobProblem(b.fallbackBlob, "fallbackBlob");
        return why ? bad("bad decision", why) : undefined;
      }
      case "POST /v1/cc/decision/resolve":
        return typeof b?.requestId === "string" && ID_RE.test(b.requestId) ? undefined : bad("bad resolve", "resolve body must be {requestId}");
      case "POST /v1/cc/full": {
        // `usage` (NOM-309): sessionId must be "usage" and the blob at most 32 KB, as the worker's route.
        const ok = b && b.v === 2 && isSessionId(b.sessionId) && ["plan", "permission-detail", "permission-questions", "activity", "usage"].includes(b.what)
          && !(b.what === "activity" && b.sessionId !== "activity") && !(b.what === "usage" && b.sessionId !== "usage")
          && typeof b.blob === "string" && b.blob.length > 0 && b.blob.length <= (b.what === "usage" ? 32_768 : 1_400_000);
        return ok ? (blobProblem(b.blob, "blob") ? bad("bad full-text", blobProblem(b.blob, "blob")!) : undefined) : bad("bad full-text", "full-text body shape");
      }
      case "POST /v1/cc/presence": {
        const opt = (x: unknown) => x === undefined || (typeof x === "string" && x.length <= 64);
        const ok = b && typeof b === "object" && Object.keys(b).every((k) => PRESENCE_KEYS.has(k)) && typeof b.waiting === "boolean"
          && Array.isArray(b.coding) && b.coding.length <= 8 && b.coding.every((a: unknown) => typeof a === "string") && opt(b.agent) && opt(b.pluginVersion);
        return ok ? undefined : bad("bad presence", `presence body ${JSON.stringify(b)} (only coding, waiting, agent?, pluginVersion?; no nulls)`);
      }
      case "POST /v1/cc/pong": {
        // server/src/pong.ts: {blob} only matters; a 1..1024-character string (NOM-293).
        const ok = b && typeof b.blob === "string" && b.blob.length > 0 && b.blob.length <= 1024;
        return ok ? (blobProblem(b.blob, "blob") ? bad("bad pong", blobProblem(b.blob, "blob")!) : undefined) : bad("bad pong", "pong body must be {blob} (1..1024 chars)");
      }
      case "POST /v1/cc/pair/start": {
        // pcKemEk (pairing v4, NOM-243): optional, exactly 1184 bytes as 1579 base64url characters.
        const ok = b && /^[0-9a-f]{32}$/.test(b.pairingId) && /^[0-9a-f]{64}$/.test(b.pcAuthHash)
          && typeof b.pcEphPub === "string" && Buffer.from(b.pcEphPub, "base64url").length === 65
          && (b.pcKemEk === undefined || (typeof b.pcKemEk === "string" && /^[A-Za-z0-9_-]{1579}$/.test(b.pcKemEk)));
        return ok ? undefined : bad("bad body", "pair/start body shape");
      }
    }
    if (r.route === "GET /v1/cc/commands/ws") {
      // The worker's order (command.ts handleCCCommandsSocket): auth above, suspended, Upgrade header.
      if (this.commandSocket === "off") return { reply: { status: 404, json: { error: "not found" } } };
      if (this.pairings.get(r.headers["x-cc-pairing"]!)?.suspended) return { reply: { status: 403, json: { error: "entitlement suspended" } } };
      if (r.headers["upgrade"]?.toLowerCase() !== "websocket") return bad("upgrade required", "command socket GET without Upgrade: websocket", 426);
      return undefined;
    }
    if (r.route.startsWith("GET /v1/cc/decision/") || ["GET /v1/cc/pair/status", "POST /v1/cc/pair/ack", "POST /v1/cc/pair/revoke"].includes(r.route)) return undefined;
    return { reply: { status: 404, json: { error: "not found" } }, violation: "no such route on the worker" };
  }

  /** The worker's normal answer for a request that passed `check`. */
  private worker(r: RelayRequest): Reply {
    const b = r.json;
    if (r.route === "POST /v1/cc/event") return this.event(b, r.headers["x-cc-role"] === "watchdog");
    if (r.route === "POST /v1/cc/decision") {
      const prior = this.decisions.get(b.requestId);
      if (prior && prior.sessionId && prior.sessionId !== b.sessionId) return { status: 409, json: { error: "requestId in use" } };
      if (!prior) this.decisions.set(b.requestId, { sessionId: b.sessionId, status: "pending" });
      else prior.sessionId ||= b.sessionId;
      return { json: this.holds || prior ? { hold: true } : { hold: false, reason: "toggle-off" } };
    }
    if (r.route.startsWith("GET /v1/cc/decision/")) {
      const d = this.decisions.get(decodeURIComponent(r.path.slice("/v1/cc/decision/".length)));
      if (!d) return { status: 404, json: { error: "unknown" } };
      return { json: d.status === "answered" ? { status: "answered", answerBlob: d.answerBlob } : { status: d.status } };
    }
    if (r.route === "POST /v1/cc/decision/resolve") {
      const d = this.decisions.get(b.requestId);
      if (!d) return { status: 404, json: { error: "unknown" } };
      if (d.status === "pending") d.status = "superseded";
      return { json: { ok: true, status: d.status } };
    }
    if (r.route === "POST /v1/cc/full") { this.full.set(`${b.sessionId}:${b.what}`, b.blob); return { json: { ok: true } }; }
    if (r.route === "POST /v1/cc/pong") return { json: { ok: true } };
    if (r.route === "GET /v1/cc/commands/ws") return UPGRADE;
    if (r.route === "POST /v1/cc/presence") {
      const p = this.pairings.get(r.headers["x-cc-pairing"]!);
      return { json: { ok: true, tier: p?.suspended ? "free" : "pro" } };
    }
    if (r.route === "POST /v1/cc/pair/start") {
      this.pairings.set(b.pairingId, { authHash: b.pcAuthHash, state: "pending", acked: false, suspended: false, start: b });
      return { status: 201, json: { ok: true, ...(this.channel !== undefined ? { channel: this.channel } : {}) } };
    }
    const id = r.headers["x-cc-pairing"] ?? r.query.p ?? "";
    const p = this.pairings.get(id)!;
    if (r.route === "GET /v1/cc/pair/status") {
      if (!p.claim) return { json: { state: "pending" } };
      // The worker drops the nonce, the name blob and the ML-KEM ciphertext at ack.
      const { phoneNonce, deviceNameEnc, phoneKemCt, ...rest } = p.claim;
      return { json: { state: "claimed", ...(p.acked ? {} : { phoneNonce, deviceNameEnc, ...(phoneKemCt ? { phoneKemCt } : {}) }), ...rest, suspended: p.suspended } };
    }
    if (r.route === "POST /v1/cc/pair/ack") { p.acked = true; return { json: { ok: true } }; }
    if (r.route === "POST /v1/cc/pair/revoke") { this.pairings.delete(id); return { json: { ok: true } }; }
    return { status: 404, json: { error: "not found" } };
  }

  /** planCCEvent + isStaleCCEvent + the watchdog-role rules (cc.ts:245-298, 3209-3285). */
  private event(env: any, watchdog: boolean): Reply {
    const s = this.sessions.get(env.sessionId);
    const terminal = env.op === "done" || env.op === "end";
    if (s && (terminal ? env.ts < s.lastTs : env.ts <= s.lastTs)) return { json: { ok: true, dropped: "stale" } };
    if (watchdog && env.op === "done" && !s) return { json: { ok: true, dropped: "watchdog-restatement" } };
    const commands = watchdog && this.commandQueue.length ? { commands: this.commandQueue.splice(0, 8) } : {};
    if (env.op === "end") {
      if (env.blob === undefined) {
        if (!s) return { json: { ok: true, dropped: "unknown session", ...commands } };
        this.sessions.delete(env.sessionId);
      } else {
        this.sessions.set(env.sessionId, { lastTs: env.ts, ended: true });
      }
      return { json: { ok: true, pushed: true, ended: true, ...commands } };
    }
    if (s?.ended && env.op !== "start") return { json: { ok: true, dropped: "ended", ...commands } };
    // A watchdog frame never advances lastTs, except a terminal transition.
    const lastTs = watchdog && s && !(terminal && !s.ended) ? s.lastTs : env.ts;
    this.sessions.set(env.sessionId, { lastTs, ended: false });
    return { json: { ok: true, pushed: true, ended: false, ...commands } };
  }

  /** The phone claims the pending pairing (used by `phone.claim`). */
  setClaim(pairingId: string, claim: Record<string, unknown>, suspended = false): void {
    const p = this.pairings.get(pairingId);
    if (!p) throw new Error(`relay: no pending pairing ${pairingId} to claim (did the engine POST /v1/cc/pair/start?)`);
    p.claim = claim;
    p.state = "claimed";
    p.suspended = suspended;
  }
}

/** parseCCEnvelope (cc.ts:170-203) plus the phone's blob rules. */
function envelopeProblem(b: any): string | undefined {
  if (typeof b !== "object" || b === null) return "body is not a JSON object";
  if (b.v !== 2) return "v must be 2";
  if (!isSessionId(b.sessionId)) return "sessionId must be a 1-128 char string";
  if (!["start", "update", "done", "end"].includes(b.op)) return `op "${b.op}" is not start|update|done|end`;
  if (b.prio !== 0 && b.prio !== 1) return "prio must be 0 or 1";
  if (typeof b.ts !== "number" || !Number.isFinite(b.ts) || b.ts <= 0) return "ts must be a positive number (epoch ms)";
  if (b.ts > Date.now() + 86_400_000) return "ts is more than 24 h in the future";
  if (b.ts < 1e12) return `ts ${b.ts} looks like seconds, not milliseconds`;
  if ("blob" in b && b.blob === null) return '"blob": null (absent means absent)';
  if (b.blob !== undefined && (typeof b.blob !== "string" || b.blob.length > MAX_BLOB)) return "blob must be a string of at most 3072 chars";
  if (b.op !== "end" && (typeof b.blob !== "string" || b.blob.length === 0)) return `op ${b.op} needs a non-empty blob`;
  return b.blob ? blobProblem(b.blob, "blob") : undefined;
}

function blobProblem(blob: string, field: string): string | undefined {
  try { fromB64Strict(blob); return undefined; } catch { return `${field} is not standard padded base64`; }
}
