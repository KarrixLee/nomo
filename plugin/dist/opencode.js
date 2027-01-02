// src/opencode/plugin.ts
import { execFile } from "node:child_process";

// src/opencode/approvals.ts
import { request as httpRequest } from "node:http";
import { request as httpsRequest } from "node:https";
import { homedir } from "node:os";
var OPENCODE_QUESTION_TOOL = "question";
var GRANT_LITERAL_MAX = 80;
var GRANT_MAX = 240;
function grantEntry(kind, literal) {
  if (literal === undefined)
    return kind;
  const clean = literal.replace(/[\u0000-\u001f\u007f]/g, " ");
  if (clean.length === 0)
    return "similar";
  return `${kind}:${clean.length <= GRANT_LITERAL_MAX ? clean : `${clean.slice(0, GRANT_LITERAL_MAX - 1)}…`}`;
}
function joinGrant(entries) {
  const uniq = [...new Set(entries.filter((e) => e.length > 0))];
  if (uniq.includes("similar"))
    return "similar";
  const out = uniq.join(`
`);
  return out.length <= GRANT_MAX ? out : "similar";
}
function tildePath(path, home) {
  return home && (path === home || path.startsWith(`${home}/`)) ? `~${path.slice(home.length)}` : path;
}
function foldersGrant(dirs, home = homedir()) {
  if (dirs.length === 0)
    return "";
  return dirs.length === 1 ? grantEntry("dir", tildePath(dirs[0], home)) : grantEntry("dirs", String(dirs.length));
}
function asRecord(value) {
  return typeof value === "object" && value !== null ? value : undefined;
}
function asString(value) {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}
var PERMISSION_TOOL = {
  bash: { name: "shell", input: (p) => ({ command: asString(p.metadata.command) ?? p.patterns.join(" ") }) },
  edit: { name: "Edit", input: (p) => ({ file_path: asString(p.metadata.filepath) ?? p.patterns[0] }) },
  read: { name: "Read", input: (p) => ({ file_path: asString(p.metadata.uri) ?? p.patterns[0] }) },
  webfetch: { name: "WebFetch", input: (p) => ({ url: asString(p.metadata.url) ?? p.patterns[0] }) },
  websearch: { name: "WebSearch", input: (p) => ({ query: asString(p.metadata.query) ?? p.patterns[0] }) }
};
function ocDecisionRequest(event) {
  const e = asRecord(event);
  const type = asString(e?.type);
  const properties = asRecord(e?.properties);
  if (!type || !properties)
    return null;
  const id = asString(properties.id);
  const sessionID = asString(properties.sessionID);
  if (!id || !sessionID)
    return null;
  if (type === "permission.asked") {
    const permission = asString(properties.permission) ?? "permission";
    const patterns = Array.isArray(properties.patterns) ? properties.patterns.filter((p) => typeof p === "string") : [];
    const metadata = asRecord(properties.metadata) ?? {};
    const mapped = PERMISSION_TOOL[permission];
    const detail = mapped ? undefined : asString(patterns.join(" ").trim());
    const always = Array.isArray(properties.always) ? properties.always.filter((p) => typeof p === "string" && p.length > 0) : [];
    const save = Array.isArray(properties.save) ? properties.save.filter((p) => typeof p === "string" && p.length > 0) : undefined;
    return {
      kind: "permission",
      id,
      sessionID,
      toolName: mapped?.name ?? permission,
      toolInput: mapped ? mapped.input({ metadata, patterns }) : {},
      ...detail ? { detail } : {},
      grant: ocGrantText(permission, always),
      ...save ? { projectGrant: ocGrantText(permission, save), v2: true } : {}
    };
  }
  if (type === "question.asked") {
    const questions = Array.isArray(properties.questions) ? properties.questions : [];
    if (questions.length === 0)
      return null;
    return {
      kind: "question",
      id,
      sessionID,
      toolName: OPENCODE_QUESTION_TOOL,
      toolInput: { questions: questions.map(cardQuestion) },
      questions,
      ...properties.onComputer === true ? { onComputer: true } : {}
    };
  }
  return null;
}
function labelsOf(question) {
  return (Array.isArray(question?.options) ? question.options : []).map((o) => asString(asRecord(o)?.label)).filter((l) => l !== undefined);
}
var takesText = (question) => question?.custom !== false;
function cardQuestion(raw) {
  const question = asRecord(raw);
  if (!question)
    return raw;
  const multiSelect = question.multiple === true && !labelsOf(question).some((label) => label.includes(","));
  return {
    ...question,
    ...multiSelect ? { multiSelect } : {},
    ...takesText(question) ? { isOther: true } : {}
  };
}
var OC_ALL = {
  edit: "edits",
  read: "reads",
  webfetch: "fetches",
  websearch: "searches",
  bash: "commands"
};
function ocGrantText(permission, always, home) {
  if (always.length === 0)
    return "";
  if (always.includes("*"))
    return OC_ALL[permission] ?? grantEntry("tool", permission);
  if (permission === "bash")
    return joinGrant(always.map((p) => grantEntry("cmd", p.replace(/ \*$/, ""))));
  if (permission === "external_directory")
    return foldersGrant(always.map((p) => p.replace(/\/\*+$/, "")), home);
  return "similar";
}
function ocResolvedRequestId(event) {
  const e = asRecord(event);
  const type = asString(e?.type);
  if (type !== "permission.replied" && type !== "question.replied" && type !== "question.rejected")
    return null;
  return asString(asRecord(e?.properties)?.requestID) ?? null;
}
function ocAnswers(questions, map, typed = {}) {
  const answers = [];
  for (const raw of questions) {
    const question = asRecord(raw);
    const text = asString(question?.question);
    const picked = text !== undefined && Object.hasOwn(map, text) ? asString(map[text]) : undefined;
    const labels = labelsOf(question);
    const picks = !picked ? [] : labels.includes(picked) ? [picked] : picked.split(", ");
    if (!picks.every((pick) => labels.includes(pick)))
      return null;
    const own = text !== undefined && Object.hasOwn(typed, text) ? asString(typed[text]) : undefined;
    if (own) {
      if (!takesText(question))
        return null;
      if (!picks.includes(own))
        picks.push(own);
    }
    if (new Set(picks).size !== picks.length)
      return null;
    if (picks.length > 1 && question?.multiple !== true)
      return null;
    answers.push(picks);
  }
  return answers;
}
var OC_PLAIN_DENY_MESSAGE = "Denied from phone";
function ocReplyFor(request, line) {
  if (line === undefined)
    return null;
  let decision;
  try {
    const parsed = asRecord(JSON.parse(line));
    decision = asRecord(asRecord(parsed?.hookSpecificOutput)?.decision);
  } catch {
    return null;
  }
  if (!decision)
    return null;
  if (request.kind === "question") {
    if (decision.behavior === "deny")
      return { path: `question/${request.id}/reject` };
    const answers = asRecord(asRecord(decision.updatedInput)?.answers);
    if (decision.behavior === "allow" && answers) {
      const picks = ocAnswers(request.questions ?? [], answers, asRecord(asRecord(decision.updatedInput)?.typed));
      return picks && { path: `question/${request.id}/reply`, body: { answers: picks } };
    }
    return null;
  }
  if (decision.behavior === "deny") {
    const note = typeof decision.message === "string" ? decision.message.trim() : "";
    return request.v2 && note.length > 0 && note !== OC_PLAIN_DENY_MESSAGE ? { path: `permission/${request.id}/reply`, body: { reply: "reject", message: note } } : { path: `permission/${request.id}/reply`, body: { reply: "reject" } };
  }
  if (decision.behavior !== "allow")
    return null;
  const always = Array.isArray(decision.updatedPermissions) && decision.updatedPermissions.length > 0;
  return { path: `permission/${request.id}/reply`, body: { reply: always ? "always" : "once" } };
}
var postUrl = (url, body) => new Promise((resolve, reject) => {
  const data = body === undefined ? undefined : JSON.stringify(body);
  const req = (url.protocol === "https:" ? httpsRequest : httpRequest)(url, {
    method: "POST",
    headers: data === undefined ? {} : { "content-type": "application/json", "content-length": Buffer.byteLength(data) }
  }, (res) => {
    res.resume();
    resolve(res.statusCode ?? 0);
  });
  const timer = setTimeout(() => req.destroy(Object.assign(new Error("timed out"), { name: "TimeoutError" })), 2000);
  req.on("close", () => clearTimeout(timer));
  req.on("error", reject);
  req.end(data);
});
function ocPost(client, serverUrl, postFn = postUrl) {
  const post = client?._client?.post;
  if (typeof post === "function") {
    return Object.assign(async (reply) => {
      const res = await post({
        url: `/${reply.path}`,
        ...reply.body === undefined ? {} : { body: reply.body }
      });
      const status = res?.response?.status;
      if (typeof status !== "number")
        throw new Error("opencode client returned no response");
      return { via: "client", status };
    }, { via: "client" });
  }
  if (!serverUrl)
    return;
  return Object.assign(async (reply) => {
    const status = await postFn(new URL(reply.path, serverUrl), reply.body);
    return { via: "url", status };
  }, { via: "url" });
}
function ocCardExtra(request, extra) {
  const out = { ...request.projectGrant ? { permissionProjectGrant: request.projectGrant } : {}, ...extra };
  return Object.keys(out).length > 0 ? out : undefined;
}
async function runOcApproval(request, o) {
  const trace = (event) => o.bridge.trace(event);
  const input = JSON.stringify({
    session_id: request.sessionID,
    ...o.cwd ? { cwd: o.cwd } : {},
    hook_event_name: "PermissionRequest",
    tool_name: request.toolName,
    tool_input: request.toolInput
  });
  const cardExtra = ocCardExtra(request, o.cardExtra);
  const held = await o.bridge.hold({
    requestId: o.requestId,
    input,
    ...request.detail !== undefined ? { detail: request.detail } : {},
    ...request.grant !== undefined ? { grant: request.grant } : {},
    ...cardExtra ? { cardExtra } : {}
  });
  if (!held)
    return { answered: false, granted: false, delegated: false };
  const { granted, delegated } = held;
  const line = held.line ?? undefined;
  const reply = ocReplyFor(request, line);
  if (!reply) {
    trace({ event: "oc-no-reply", kind: request.kind, id: request.id });
    return { answered: line !== undefined, granted, delegated, ...line !== undefined ? { lost: true } : {} };
  }
  const post = ocPost(o.client, o.serverUrl, o.postFn);
  if (!post) {
    trace({ event: "oc-replied", kind: request.kind, id: request.id, path: reply.path, status: 0, via: "none", error: "NoTransport" });
    return { answered: true, granted, delegated, lost: true };
  }
  try {
    const { status } = await post(reply);
    trace({ event: "oc-replied", kind: request.kind, id: request.id, path: reply.path, via: post.via, status });
    if (status >= 400)
      return { answered: true, granted, delegated, lost: true };
  } catch (e) {
    trace({
      event: "oc-replied",
      kind: request.kind,
      id: request.id,
      path: reply.path,
      status: 0,
      via: post.via,
      error: e?.name ?? "Error",
      ...request.kind === "question" ? {} : { message: String(e?.message ?? "").slice(0, 200) }
    });
    return { answered: true, granted, delegated, lost: true };
  }
  return { answered: true, granted, delegated };
}

// src/opencode/bridge.ts
import { spawn } from "node:child_process";
import { accessSync, constants, existsSync, readFileSync, statSync } from "node:fs";
import { dirname, isAbsolute, join } from "node:path";
import { fileURLToPath } from "node:url";
var PROTO = 1;
var LINE_MAX = 1024 * 1024;
var REVIVE_FIRST_MS = 1000;
var REVIVE_MAX_MS = 60000;
var REQUEST_TIMEOUT_MS = 15000;
function engineName() {
  if (process.platform === "win32")
    return "nomo-windows-x86_64.exe";
  if (existsSync("/System/Library/CoreServices"))
    return "nomo-darwin";
  try {
    const arch = readFileSync("/proc/sys/kernel/arch", "utf8").trim();
    return arch ? `nomo-linux-${arch}` : undefined;
  } catch {
    return;
  }
}
function seamBridge(raw, windows = process.platform === "win32") {
  if (!raw)
    return false;
  return windows ? /^(?:[A-Za-z]:[\\/]|[\\/]{2}[^\\/])/.test(raw) : raw.startsWith("/");
}
function bridgeArgv() {
  const forced = process.env.NOMO_TEST_OPENCODE_BRIDGE;
  if (seamBridge(forced))
    return [forced, "opencode-bridge"];
  const dist = dirname(fileURLToPath(import.meta.url));
  const root = join(dist, "..");
  const name = engineName();
  if (name) {
    const bin = join(root, "bin", name);
    if (process.platform === "win32")
      return [windowsEngine(bin), "opencode-bridge"];
    try {
      accessSync(bin, constants.X_OK);
      if (statSync(bin).isFile())
        return [bin, "opencode-bridge"];
    } catch {}
  }
  return [join(root, "scripts", "run.sh"), join(dist, "opencode-bridge.mjs")];
}
function windowsEngine(bin) {
  const local = process.env.LOCALAPPDATA;
  if (local && isAbsolute(local)) {
    const dir = join(local, "Programs", "Nomo");
    const installed = join(dir, "nomo.exe");
    let stamp;
    try {
      stamp = readFileSync(join(dir, "build-stamp"), "utf8");
    } catch {}
    if (existsSync(installed) && installedIsCurrent(stamp, PLUGIN_VERSION))
      return installed;
  }
  return bin;
}
function versionCore(v) {
  const core = v.trim().split("+")[0].split("-")[0];
  if (!core)
    return;
  const parts = core.split(".");
  return parts.every((p) => /^\d+$/.test(p)) ? parts.map(Number) : undefined;
}
function installedIsCurrent(stamp, mine) {
  const installed = stamp === undefined ? undefined : versionCore(stamp.trim().split(" ")[0] ?? "");
  if (!installed)
    return false;
  const own = versionCore(mine);
  if (!own)
    return true;
  for (let i = 0;i < Math.max(installed.length, own.length); i++) {
    const a = installed[i] ?? 0, b = own[i] ?? 0;
    if (a !== b)
      return a > b;
  }
  return true;
}

class BridgeProcess {
  helloRequest;
  child;
  alive = false;
  refused = false;
  nextId = 1;
  pending = new Map;
  handlers = [];
  users = 0;
  buffer = "";
  dropping = false;
  reviveMs = REVIVE_FIRST_MS;
  hello = Promise.resolve(null);
  helloTimedOut = false;
  constructor(helloRequest) {
    this.helloRequest = helloRequest;
  }
  start() {
    this.alive = false;
    this.buffer = "";
    this.dropping = false;
    this.helloTimedOut = false;
    try {
      const [cmd, ...args] = bridgeArgv();
      const child = spawn(cmd, args, { stdio: ["pipe", "pipe", "ignore"], windowsHide: true });
      this.child = child;
      this.alive = true;
      child.on("error", () => this.died(child));
      child.on("exit", () => this.died(child));
      child.stdin?.on("error", () => {});
      child.stdout?.setEncoding("utf8");
      child.stdout?.on("data", (chunk) => this.read(chunk));
      child.unref();
      child.stdout?.unref?.();
      child.stdin?.unref?.();
    } catch {
      this.alive = false;
      return this.hello = Promise.resolve(null);
    }
    this.hello = this.request("hello", { proto: PROTO, ...this.helloRequest }).then((r) => {
      if (!r || typeof r.error === "string" && r.error !== "proto")
        return null;
      if (r.error === "proto" || r.proto !== PROTO) {
        if (r.error !== "proto")
          this.trace({ event: "oc-proto", plugin: PROTO, bridge: typeof r.proto === "number" ? r.proto : null });
        this.refused = true;
        protoRefused = true;
        try {
          this.child?.stdin?.end();
        } catch {}
        return null;
      }
      if (r.paired === true)
        this.reviveMs = REVIVE_FIRST_MS;
      return {
        paired: r.paired === true,
        ...typeof r.machine === "string" ? { machine: r.machine } : {},
        ...typeof r.version === "string" ? { version: r.version } : {}
      };
    });
    return this.hello;
  }
  died(child) {
    if (this.child !== child || !this.alive)
      return;
    this.alive = false;
    for (const [, p] of this.pending) {
      if (p.timer)
        clearTimeout(p.timer);
      p.resolve(null);
    }
    this.pending.clear();
    if (this.users === 0 || this.refused)
      return;
    const timer = setTimeout(() => this.revive(), this.reviveMs);
    timer.unref?.();
    this.reviveMs = Math.min(this.reviveMs * 2, REVIVE_MAX_MS);
  }
  read(chunk) {
    let rest = chunk;
    for (;; ) {
      const nl = rest.indexOf(`
`);
      if (nl < 0) {
        if (!this.dropping)
          this.buffer += rest;
        if (this.buffer.length > LINE_MAX)
          this.kill();
        return;
      }
      const line = this.buffer + rest.slice(0, nl);
      rest = rest.slice(nl + 1);
      this.buffer = "";
      if (line.length > 0)
        this.message(line);
    }
  }
  message(line) {
    let m;
    try {
      const parsed = JSON.parse(line);
      if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed))
        return;
      m = parsed;
    } catch {
      return;
    }
    if (typeof m.id === "number") {
      const p = this.pending.get(m.id);
      if (!p)
        return;
      this.pending.delete(m.id);
      if (p.timer)
        clearTimeout(p.timer);
      p.resolve(m);
      return;
    }
    const event = toEvent(m);
    if (!event)
      return;
    for (const handler of [...this.handlers]) {
      try {
        if (handler(event))
          return;
      } catch {}
    }
  }
  kill() {
    try {
      this.child?.kill("SIGKILL");
    } catch {}
    if (this.child)
      this.died(this.child);
  }
  write(message) {
    if (!this.alive || !this.child?.stdin)
      return false;
    const line = JSON.stringify(message);
    if (Buffer.byteLength(line, "utf8") > LINE_MAX)
      return false;
    try {
      this.child.stdin.write(`${line}
`);
      return true;
    } catch {
      return false;
    }
  }
  async ask(type, body, timeout = true) {
    const r = await this.request(type, body, timeout);
    return r && typeof r.error !== "string" ? r : null;
  }
  request(type, body, timeout = true) {
    const id = this.nextId++;
    return new Promise((resolve) => {
      const p = { resolve };
      this.pending.set(id, p);
      if (!this.write({ type, id, ...body })) {
        this.pending.delete(id);
        resolve(null);
        return;
      }
      if (timeout) {
        p.timer = setTimeout(() => {
          this.pending.delete(id);
          if (type === "hello")
            this.helloTimedOut = true;
          resolve(null);
          this.kill();
        }, REQUEST_TIMEOUT_MS);
        p.timer.unref?.();
      }
    });
  }
  async send(dir, frame, extra) {
    await this.hello;
    const r = await this.ask("send", { ...dir !== undefined ? { dir } : {}, frame, ...extra ? { extra } : {} });
    return r ? { delivered: r.delivered === true, sealed: r.sealed === true } : null;
  }
  async hold(request) {
    await this.hello;
    const r = await this.ask("hold", { ...request }, false);
    return r ? { line: typeof r.line === "string" ? r.line : null, granted: r.granted === true, delegated: r.delegated === true } : null;
  }
  cancel(requestId) {
    this.write({ type: "cancel", requestId });
  }
  async resolve(requestId) {
    await this.hello;
    return (await this.ask("resolve", { requestId }))?.ok === true;
  }
  async receipt(sessionId, mid, state) {
    await this.hello;
    return (await this.ask("receipt", { sessionId, mid, state }))?.ok === true;
  }
  async take(sessionId) {
    await this.hello;
    const r = await this.ask("take", { sessionId });
    if (!r || !Array.isArray(r.replies))
      return null;
    const replies = r.replies.flatMap((m) => {
      const x = m;
      return typeof x?.mid === "string" && x.mid.length > 0 && typeof x.text === "string" ? [{ mid: x.mid, text: x.text }] : [];
    });
    return { interrupt: r.interrupt === true, replies };
  }
  trace(event) {
    this.write({ type: "trace", event });
  }
  subscribe(handler) {
    this.handlers.push(handler);
    return () => {
      const i = this.handlers.indexOf(handler);
      if (i >= 0)
        this.handlers.splice(i, 1);
    };
  }
  revive() {
    if (!this.alive && !this.refused && this.users > 0)
      this.start();
  }
  retain() {
    this.users += 1;
  }
  release() {
    this.users = Math.max(0, this.users - 1);
    if (this.users > 0)
      return;
    if (shared === this)
      shared = undefined;
    try {
      this.child?.stdin?.end();
    } catch {}
  }
}
function toEvent(m) {
  const s = (v) => typeof v === "string" && v.length > 0;
  if (m.type === "pending" && s(m.sessionId))
    return { type: "pending", sessionId: m.sessionId };
  if (m.type === "helper" && typeof m.ok === "boolean")
    return { type: "helper", ok: m.ok };
  return;
}
var shared;
var protoRefused = false;
async function connect(hello) {
  if (protoRefused)
    return null;
  try {
    const bridge = shared ?? new BridgeProcess({
      pid: process.pid,
      ppid: process.ppid,
      version: PLUGIN_VERSION,
      ...hello.controls ? { controls: hello.controls } : {}
    });
    if (!shared) {
      shared = bridge;
      bridge.start();
    }
    bridge.retain();
    const reply = await bridge.hello;
    if (reply?.paired || reply === null && bridge.helloTimedOut && !protoRefused)
      return { bridge };
    bridge.release();
    return null;
  } catch {
    return null;
  }
}
var PLUGIN_VERSION = "2.5.10";

// src/opencode/remote.ts
var ocMessageId = (mid) => `msg_nomo_${mid}`;
function ocRemoteEvent(event, d, run) {
  if (event.type !== "pending" || !d.owns(event.sessionId))
    return false;
  const sessionID = event.sessionId;
  run(async () => {
    const taken = await d.bridge.take(sessionID);
    if (!taken)
      return;
    if (taken.interrupt)
      await interruptSession(sessionID, d);
    for (const { mid, text } of taken.replies)
      await deliverReply(sessionID, mid, text, d);
  });
  return true;
}
async function interruptSession(sessionID, d) {
  if (!d.interrupt) {
    d.bridge.trace({ event: "oc-interrupt", sessionId: sessionID, result: "unsupported" });
    return;
  }
  try {
    const out = await d.interrupt({ sessionID });
    d.bridge.trace({ event: "oc-interrupt", sessionId: sessionID, result: out?.interrupted === true ? "interrupted" : "not-running" });
  } catch (e) {
    d.bridge.trace({ event: "oc-interrupt", sessionId: sessionID, result: "failed", error: e?.name ?? "Error" });
  }
}
async function deliverReply(sessionID, mid, text, d) {
  let receipt = "x";
  if (d.prompt) {
    try {
      await d.prompt({ sessionID, text, delivery: "steer", id: ocMessageId(mid) });
      receipt = "d";
    } catch (e) {
      const name = String(e?._tag ?? e?.name ?? "");
      if (/Conflict/.test(name))
        receipt = "d";
      d.bridge.trace({ event: "reply", sessionId: sessionID, agent: "opencode", result: receipt === "d" ? "duplicate" : "failed", error: name || "Error" });
    }
  }
  await d.bridge.receipt(sessionID, mid, receipt);
  if (receipt === "d")
    d.bridge.trace({ event: "reply", sessionId: sessionID, agent: "opencode", result: "delivered", mid });
  d.published(sessionID);
}

// src/opencode/state.ts
function newOcState(v2 = false) {
  return { sessions: new Map, children: new Map, prompts: new Map, running: new Set, v2 };
}
function ocRootSession(state, sessionId) {
  let id = sessionId;
  for (let hops = state.children.size;hops > 0; hops -= 1) {
    const parent = state.children.get(id);
    if (parent === undefined)
      break;
    id = parent;
  }
  return id;
}
function hasPrompt(state, rootId) {
  for (const prompt of state.prompts.values())
    if (ocRootSession(state, prompt.sessionID) === rootId)
      return true;
  return false;
}
function isDefaultOcTitle(title) {
  return /^(New|Child) session - /.test(title);
}
var TODO_CONTENT_MAX_CHARS = 120;
function ocTodoMarkdown(todos) {
  if (!Array.isArray(todos) || todos.length === 0)
    return;
  const lines = [];
  for (const raw of todos) {
    const todo = asRecord2(raw);
    const content = asString2(todo?.content);
    if (!content)
      continue;
    const text = Array.from(content).slice(0, TODO_CONTENT_MAX_CHARS).join("");
    switch (todo?.status) {
      case "completed":
        lines.push(`- [x] ${text}`);
        break;
      case "in_progress":
        lines.push(`- [ ] **${text}**`);
        break;
      case "cancelled":
        lines.push(`- [ ] ~~${text}~~`);
        break;
      default:
        lines.push(`- [ ] ${text}`);
        break;
    }
  }
  return lines.length > 0 ? lines.join(`
`) : undefined;
}
function asRecord2(value) {
  return typeof value === "object" && value !== null ? value : undefined;
}
function asString2(value) {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}
function ocModelFromMessage(info) {
  if (info.role !== "assistant")
    return;
  const providerID = asString2(info.providerID);
  const modelID = asString2(info.modelID);
  if (!providerID || !modelID)
    return;
  return modelID;
}
function statusType(status) {
  if (typeof status === "string")
    return status;
  return asString2(asRecord2(status)?.type);
}
function reduceOcEvent(state, event, now = Date.now()) {
  const e = asRecord2(event);
  const type = asString2(e?.type);
  if (!e || !type)
    return null;
  const properties = asRecord2(e.properties) ?? {};
  const info = asRecord2(properties.info);
  if (info && type.startsWith("session.")) {
    const id = asString2(info.id);
    const parentID = asString2(info.parentID);
    if (id && parentID && parentID !== id)
      state.children.set(id, parentID);
  }
  const sessionId = asString2(properties.sessionID) ?? (type.startsWith("session.") ? asString2(info?.id) : undefined);
  if (sessionId && state.v2 && state.children.has(sessionId) && type === "session.status") {
    const childStatus = statusType(properties.status);
    if (childStatus === "idle")
      state.running.delete(sessionId);
    else if (childStatus === "busy" || childStatus === "retry")
      state.running.add(sessionId);
  }
  if (sessionId && type === "session.deleted")
    state.running.delete(sessionId);
  if (!sessionId || state.children.has(sessionId))
    return null;
  const hints = state.v2 ? asRecord2(properties.nomo) : undefined;
  const entry = state.sessions.get(sessionId);
  switch (type) {
    case "session.created": {
      const startedAt = Number(asRecord2(info?.time)?.created);
      const created = {
        startedAt: Number.isFinite(startedAt) && startedAt > 0 ? startedAt : now,
        announced: false,
        working: false
      };
      applyTitle(created, info);
      applyAgent(created, info, false);
      state.sessions.set(sessionId, created);
      return null;
    }
    case "session.updated": {
      if (!entry)
        return null;
      applyTitle(entry, info);
      applyAgent(entry, info, false);
      return null;
    }
    case "message.updated": {
      if (!entry || !info)
        return null;
      const model = ocModelFromMessage(info);
      if (model)
        entry.model = model;
      if (info.role === "assistant")
        applyAgent(entry, info, true);
      return null;
    }
    case "session.status": {
      const status = statusType(properties.status);
      if (status === "idle")
        return finishTurn(state, sessionId, entry, now, hints);
      if (status !== "busy" && status !== "retry")
        return null;
      const live = entry ?? adopt(state, sessionId, now);
      if (live.announced && hasPrompt(state, sessionId))
        return null;
      const detail = status === "retry" ? "retrying" : undefined;
      const planned = frame(sessionId, live, live.announced ? "update" : "start", "working", now, detail);
      if (hints?.phase === "compacting" && status === "busy")
        planned.phase = "compacting";
      if (status === "retry" && typeof hints?.retryAt === "number" && Number.isFinite(hints.retryAt)) {
        planned.retryAt = hints.retryAt;
        if (hints.retryReason === "rateLimited")
          planned.retryReason = "rateLimited";
      }
      live.announced = true;
      live.closed = undefined;
      const key = statusKey(planned);
      if (live.lastStatusFrame === key)
        return null;
      live.lastStatusFrame = key;
      return planned;
    }
    case "todo.updated": {
      if (!entry)
        return null;
      const plan = ocTodoMarkdown(properties.todos);
      if (plan === entry.plan)
        return null;
      entry.plan = plan;
      if (!entry.announced)
        return null;
      if (hasPrompt(state, sessionId))
        return null;
      return frame(sessionId, entry, "update", "working", now);
    }
    case "session.idle":
      return finishTurn(state, sessionId, entry, now, hints);
    case "session.deleted": {
      if (!entry)
        return null;
      state.sessions.delete(sessionId);
      return entry.announced ? frame(sessionId, entry, "end", "done", now) : null;
    }
    default:
      return null;
  }
}
function finishTurn(state, sessionId, entry, now, hints) {
  if (!entry?.announced)
    return null;
  if (entry.lastStatusFrame === DONE_KEY && !entry.working)
    return null;
  entry.working = false;
  entry.lastStatusFrame = DONE_KEY;
  const done = frame(sessionId, entry, "done", "done", now);
  if (hints?.outcome === "failed" || hints?.outcome === "interrupted")
    done.outcome = hints.outcome;
  if (done.outcome === "failed" && typeof hints?.reason === "string" && hints.reason)
    done.outcomeReason = hints.reason;
  if (done.outcome === "failed" && (hints?.stopCode === "limit" || hints?.stopCode === "signIn"))
    done.stopCode = hints.stopCode;
  if (done.stopCode === "limit" && typeof hints?.resetAt === "number")
    done.resetAt = hints.resetAt;
  if (state.v2) {
    let bg = 0;
    for (const child of state.running)
      if (ocRootSession(state, child) === sessionId)
        bg += 1;
    if (bg > 0)
      done.bgAgents = bg;
  }
  entry.turnStartedAt = undefined;
  return done;
}
var DONE_KEY = "done";
function statusKey(planned) {
  return JSON.stringify([
    planned.status,
    planned.detail,
    planned.title,
    planned.model,
    planned.plan,
    ...planned.phase || planned.retryAt ? [planned.phase, planned.retryAt] : []
  ]);
}
function ocEndFrames(state, now = Date.now()) {
  const frames = [...state.sessions].filter(([, entry]) => entry.announced).map(([sessionId, entry]) => frame(sessionId, entry, "end", "done", now));
  state.sessions.clear();
  return frames;
}
function ocForgetStatusFrame(state, sessionId) {
  const entry = state.sessions.get(sessionId);
  if (entry)
    entry.lastStatusFrame = undefined;
}
function ocAttentionFrame(state, sessionId, detail, now = Date.now()) {
  const rootId = ocRootSession(state, sessionId);
  const entry = state.sessions.get(rootId);
  if (!entry)
    return null;
  entry.announced = true;
  entry.lastStatusFrame = undefined;
  const op = entry.closed ? "start" : "update";
  entry.closed = undefined;
  return frame(rootId, entry, op, "needsAttention", now, detail, 1);
}
function ocUnattendedRoots(state) {
  const roots = new Set;
  for (const prompt of state.prompts.values()) {
    const root = ocRootSession(state, prompt.sessionID);
    if (state.sessions.get(root)?.announced && !ocRowHeld(state, root))
      roots.add(root);
  }
  return [...roots];
}
function ocCloseUnattended(state, now = Date.now()) {
  return ocUnattendedRoots(state).map((root) => {
    const entry = state.sessions.get(root);
    const closing = frame(root, entry, "end", "done", now);
    entry.announced = false;
    entry.closed = true;
    entry.working = false;
    entry.lastStatusFrame = undefined;
    entry.turnStartedAt = undefined;
    return closing;
  });
}
function ocPromptAsked(state, event) {
  const properties = asRecord2(asRecord2(event)?.properties);
  const id = asString2(properties?.id);
  const sessionID = asString2(properties?.sessionID);
  if (!id || !sessionID || state.prompts.has(id))
    return;
  const tool = asRecord2(properties?.tool);
  const messageID = asString2(tool?.messageID);
  const callID = asString2(tool?.callID);
  state.prompts.set(id, { sessionID, ...messageID ? { messageID } : {}, ...callID ? { callID } : {} });
}
function ocPromptHeld(state, id, held) {
  const prompt = state.prompts.get(id);
  if (prompt)
    prompt.held = held;
}
function ocRowHeld(state, rootId) {
  for (const prompt of state.prompts.values()) {
    if (prompt.held && ocRootSession(state, prompt.sessionID) === rootId)
      return true;
  }
  return false;
}
function ocPromptResolved(state, id) {
  const prompt = state.prompts.get(id);
  if (!prompt)
    return;
  state.prompts.delete(id);
  return ocRootSession(state, prompt.sessionID);
}
function ocPromptsEndedBy(state, event) {
  const e = asRecord2(event);
  const type = asString2(e?.type);
  const properties = asRecord2(e?.properties);
  if (!type || !properties || state.prompts.size === 0)
    return [];
  const ended = [];
  if (type === "message.part.updated") {
    const part = asRecord2(properties.part);
    const partStatus = asRecord2(part?.state)?.status;
    const callID = asString2(part?.callID);
    if (part?.type !== "tool" || !callID || partStatus !== "completed" && partStatus !== "error")
      return [];
    const sessionID = asString2(part.sessionID) ?? asString2(properties.sessionID);
    const messageID = asString2(part.messageID);
    for (const [id, prompt] of state.prompts) {
      if (prompt.sessionID !== sessionID || prompt.callID !== callID)
        continue;
      if (prompt.messageID && messageID && prompt.messageID !== messageID)
        continue;
      ended.push({ id, byTool: true });
    }
    return ended;
  }
  const over = type === "session.idle" || type === "session.deleted" || type === "session.status" && statusType(properties.status) === "idle";
  const sessionID = asString2(properties.sessionID) ?? asString2(asRecord2(properties.info)?.id);
  if (!over || !sessionID)
    return [];
  for (const [id, prompt] of state.prompts) {
    for (let at = prompt.sessionID, hops = state.children.size + 1;at !== undefined && hops > 0; hops -= 1) {
      if (at === sessionID) {
        ended.push({ id, byTool: false });
        break;
      }
      at = state.children.get(at);
    }
  }
  return ended;
}
function ocPromptFrame(state, sessionId, now = Date.now()) {
  const rootId = ocRootSession(state, sessionId);
  if (ocRowHeld(state, rootId))
    return null;
  if (hasPrompt(state, rootId))
    return ocAttentionFrame(state, rootId, undefined, now);
  const entry = state.sessions.get(rootId);
  if (!entry?.announced || !entry.working)
    return null;
  const planned = frame(rootId, entry, "update", "working", now);
  entry.lastStatusFrame = statusKey(planned);
  return planned;
}
function adopt(state, sessionId, now) {
  const entry = { startedAt: now, announced: true, working: false };
  state.sessions.set(sessionId, entry);
  return entry;
}
function applyAgent(entry, info, fromMessage) {
  const agent = asString2(info?.agent);
  if (!agent || entry.agentFromMessage && !fromMessage)
    return;
  entry.agent = agent;
  if (fromMessage)
    entry.agentFromMessage = true;
}
function applyTitle(entry, info) {
  const title = asString2(info?.title);
  if (title && !isDefaultOcTitle(title))
    entry.title = title;
}
function frame(sessionId, entry, op, status, now, detail, prio = 0) {
  if (status === "working") {
    if (!entry.working || entry.turnStartedAt === undefined)
      entry.turnStartedAt = Math.floor(now / 1000);
    entry.working = true;
  }
  const sub = detail ?? (status === "working" && entry.agent === "plan" ? "planning" : undefined);
  return {
    sessionId,
    op,
    prio,
    status,
    ...sub ? { detail: sub } : {},
    ...entry.title ? { title: entry.title } : {},
    ...entry.model ? { model: entry.model } : {},
    ...entry.plan ? { plan: entry.plan } : {},
    startedAt: entry.startedAt,
    ...entry.turnStartedAt !== undefined ? { turnStartedAt: entry.turnStartedAt } : {}
  };
}

// src/opencode/v2.ts
function timeScale() {
  const raw = process.env.NOMO_TIME_SCALE;
  const n = raw === undefined || raw.trim() === "" ? NaN : Number(raw);
  return n > 0 && n <= 1 ? n : 1;
}
var scaled = (ms, factor) => factor === 1 ? ms : Math.max(1, Math.round(ms * factor));
function ocErrorReason(error) {
  const e = asRecord3(error);
  const raw = asString3(e?.message) ?? asString3(e?.type);
  if (!raw)
    return;
  const clean = raw.replace(/[\u0000-\u001f\u007f]+/g, " ").replace(/\s+/g, " ").trim();
  if (!clean)
    return;
  return clean.length <= 160 ? clean : `${clean.slice(0, 159)}…`;
}
var OC_LIMIT_ERRORS = new Set([
  "quota",
  "rate-limit",
  "go-limit",
  "free-limit",
  "budget-limit",
  "model-budget-limit",
  "chatgpt-limit",
  "chatgpt-workspace-limit"
].map((name) => `provider.${name}`));
var RESET_MAX_AHEAD_MS = 60 * 24 * 60 * 60000;
function ocStop(error, created) {
  const e = asRecord3(error);
  const type = asString3(e?.type) ?? "";
  if (type === "provider.auth")
    return { stopCode: "signIn" };
  if (!OC_LIMIT_ERRORS.has(type))
    return {};
  const wait = e?.retryAfterMs;
  const reset = typeof created === "number" && created > 0 && typeof wait === "number" && wait > 0 ? created + wait : NaN;
  const ahead = reset - Date.now();
  return { stopCode: "limit", ...ahead > 0 && ahead <= RESET_MAX_AHEAD_MS ? { resetAt: Math.ceil(reset / 1000) } : {} };
}
var OC_V2_EVENT_TYPES = [
  "session.created",
  "session.renamed",
  "session.agent.selected",
  "session.step.started",
  "session.execution.started",
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
  "session.retry.scheduled",
  "session.deleted",
  "session.tool.success",
  "session.tool.failed",
  "permission.asked",
  "permission.replied",
  "form.created",
  "form.replied",
  "form.cancelled",
  "session.compaction.started"
];
function asRecord3(value) {
  return typeof value === "object" && value !== null ? value : undefined;
}
function asString3(value) {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}
var v1 = (type, properties) => ({ type, properties });
function ocV2Scope(event, directory, known, foreign) {
  const e = asRecord3(event);
  const d = asRecord3(e?.data);
  const sessionID = asString3(d?.sessionID) ?? asString3(asRecord3(d?.form)?.sessionID);
  const at = asString3(asRecord3(e?.location)?.directory);
  const elsewhere = at !== undefined && directory !== undefined && at !== directory;
  if (sessionID === undefined)
    return elsewhere ? "theirs" : "ours";
  if (elsewhere) {
    known.delete(sessionID);
    foreign.add(sessionID);
    return "theirs";
  }
  if (known.has(sessionID)) {
    if (e?.type === "session.deleted")
      known.delete(sessionID);
    return "ours";
  }
  if (e?.type === "session.created" && at !== undefined) {
    known.add(sessionID);
    foreign.delete(sessionID);
    return "ours";
  }
  return foreign.has(sessionID) && at === undefined ? "theirs" : "ask";
}
function ocV1Backfill(sessionID, info) {
  const i = asRecord3(info);
  const created = Number(asRecord3(i?.time)?.created);
  const out = [v1("session.created", {
    sessionID,
    info: {
      id: sessionID,
      parentID: i?.parentID,
      title: i?.title,
      agent: i?.agent,
      ...Number.isFinite(created) && created > 0 ? { time: { created } } : {}
    }
  })];
  if (asRecord3(i?.model))
    out.push(assistantMessage(sessionID, i?.model, undefined));
  return out;
}
function assistantMessage(sessionID, model, agent) {
  const m = asRecord3(model);
  return v1("message.updated", {
    sessionID,
    info: { role: "assistant", sessionID, providerID: m?.providerID, modelID: m?.id, agent }
  });
}
function v1Permission(action) {
  if (action === "shell")
    return "bash";
  if (action === "question")
    return "question_permission";
  return action ?? "permission";
}
function ocV1Events(event) {
  const e = asRecord3(event);
  const type = asString3(e?.type);
  const d = asRecord3(e?.data);
  if (!type || !d)
    return [];
  const sessionID = asString3(d.sessionID);
  switch (type) {
    case "session.created": {
      if (!sessionID)
        return [];
      const created = Number(e?.created);
      const out = [v1("session.created", {
        sessionID,
        info: {
          id: sessionID,
          parentID: d.parentID,
          title: d.title,
          agent: d.agent,
          ...Number.isFinite(created) && created > 0 ? { time: { created } } : {}
        }
      })];
      if (asRecord3(d.model))
        out.push(assistantMessage(sessionID, d.model, undefined));
      return out;
    }
    case "session.renamed":
      return sessionID ? [v1("session.updated", { sessionID, info: { id: sessionID, title: d.title } })] : [];
    case "session.agent.selected":
      return sessionID ? [v1("session.updated", { sessionID, info: { id: sessionID, agent: d.agent } })] : [];
    case "session.step.started":
      return sessionID ? [assistantMessage(sessionID, d.model, d.agent), v1("session.status", { sessionID, status: { type: "busy" } })] : [];
    case "session.execution.started":
      return sessionID ? [v1("session.status", { sessionID, status: { type: "busy" } })] : [];
    case "session.execution.succeeded":
      return sessionID ? [v1("session.status", { sessionID, status: { type: "idle" } })] : [];
    case "session.execution.failed":
    case "session.execution.interrupted": {
      if (!sessionID)
        return [];
      if (type === "session.execution.interrupted") {
        return [v1("session.status", { sessionID, status: { type: "idle" }, nomo: { outcome: "interrupted" } })];
      }
      const reason = ocErrorReason(d.error);
      return [v1("session.status", {
        sessionID,
        status: { type: "idle" },
        nomo: { outcome: "failed", ...reason ? { reason } : {}, ...ocStop(d.error, e?.created) }
      })];
    }
    case "session.retry.scheduled": {
      if (!sessionID)
        return [];
      const at = Number(d.at);
      const error = asRecord3(d.error);
      const rateLimited = error?.status === 429 || /rate.?limit|too.?many.?requests/i.test(asString3(error?.type) ?? "");
      return [v1("session.status", {
        sessionID,
        status: { type: "retry" },
        nomo: {
          ...Number.isFinite(at) && at > 0 ? { retryAt: Math.ceil(at / 1000) } : {},
          ...rateLimited ? { retryReason: "rateLimited" } : {}
        }
      })];
    }
    case "session.compaction.started":
      return sessionID ? [v1("session.status", { sessionID, status: { type: "busy" }, nomo: { phase: "compacting" } })] : [];
    case "session.deleted":
      return sessionID ? [v1("session.deleted", { sessionID, info: { id: sessionID } })] : [];
    case "session.tool.success":
    case "session.tool.failed": {
      const callID = asString3(d.id);
      if (!sessionID || !callID)
        return [];
      const out = [v1("message.part.updated", {
        sessionID,
        part: {
          type: "tool",
          sessionID,
          messageID: d.assistantMessageID,
          callID,
          state: { status: type === "session.tool.success" ? "completed" : "error" }
        }
      })];
      const todos = asRecord3(d.metadata)?.todos;
      if (type === "session.tool.success" && Array.isArray(todos))
        out.push(v1("todo.updated", { sessionID, todos }));
      return out;
    }
    case "permission.asked": {
      const id = asString3(d.id);
      if (!id || !sessionID)
        return [];
      const source = asRecord3(d.source);
      return [v1("permission.asked", {
        id,
        sessionID,
        permission: v1Permission(asString3(d.action)),
        patterns: Array.isArray(d.resources) ? d.resources : [],
        always: [],
        save: Array.isArray(d.save) ? d.save.filter((p) => typeof p === "string") : [],
        metadata: asRecord3(d.metadata) ?? {},
        ...source?.type === "tool" ? { tool: { messageID: source.messageID, callID: source.id } } : {}
      })];
    }
    case "permission.replied":
      return asString3(d.requestID) ? [v1("permission.replied", { sessionID, requestID: d.requestID, reply: d.reply })] : [];
    case "form.created": {
      const form = asRecord3(d.form);
      const id = asString3(form?.id);
      const formSession = asString3(form?.sessionID);
      const fields = Array.isArray(form?.fields) ? form.fields : [];
      if (!id || !formSession || fields.length === 0)
        return [];
      const tool = asRecord3(asRecord3(form?.metadata)?.tool);
      return [v1("question.asked", {
        id,
        sessionID: formSession,
        ...ocForm(form) ? { questions: ocFormQuestions(fields) } : { questions: fields, onComputer: true },
        ...tool ? { tool: { messageID: tool.messageID, callID: tool.id } } : {}
      })];
    }
    case "form.replied":
      return asString3(d.id) ? [v1("question.replied", { sessionID, requestID: d.id })] : [];
    case "form.cancelled":
      return asString3(d.id) ? [v1("question.rejected", { sessionID, requestID: d.id })] : [];
    default:
      return [];
  }
}
var OC_FIELD_KEYS = new Set(["key", "title", "description", "type", "options", "custom", "required"]);
function ocForm(value) {
  const form = asRecord3(value);
  const sessionID = asString3(form?.sessionID);
  const fields = form?.fields;
  if (!sessionID || sessionID === "global" || asRecord3(form?.metadata)?.kind !== "question")
    return;
  if (!Array.isArray(fields) || fields.length === 0)
    return;
  const questions = [];
  const texts = new Set;
  for (const [index, raw] of fields.entries()) {
    const field = asRecord3(raw);
    const text = asString3(field?.description);
    const multi = field?.type === "multiselect";
    if (!field || !text || field.key !== `q${index}` || !multi && field.type !== "string")
      return;
    if (!Object.keys(field).every((key) => OC_FIELD_KEYS.has(key)) || !Array.isArray(field.options))
      return;
    texts.add(text);
    const labels = new Set;
    for (const option of field.options) {
      const label = asString3(asRecord3(option)?.label);
      if (!label || asRecord3(option)?.value !== label || multi && label.includes(","))
        return;
      labels.add(label);
    }
    if (labels.size === 0 || labels.size !== field.options.length)
      return;
    questions.push({ key: field.key, multi, labels, custom: field.custom === true });
  }
  return texts.size === questions.length ? { sessionID, questions } : undefined;
}
function ocFormQuestions(fields) {
  return fields.map((raw) => {
    const field = asRecord3(raw);
    const options = Array.isArray(field?.options) ? field.options.map(asRecord3) : [];
    return {
      question: field?.description,
      ...asString3(field?.title) ? { header: field?.title } : {},
      options: options.map((o) => ({ label: o?.label, description: asString3(o?.description) ?? "" })),
      ...field?.type === "multiselect" ? { multiple: true } : {},
      custom: field?.custom === true
    };
  });
}
function ocFormAnswer(form, answers) {
  if (!Array.isArray(answers) || answers.length !== form.questions.length)
    return;
  const out = {};
  for (const [index, { key, multi, labels, custom }] of form.questions.entries()) {
    const picks = answers[index];
    if (!Array.isArray(picks) || picks.length === 0 || !multi && picks.length > 1)
      return;
    if (!picks.every((p) => typeof p === "string" && p.length > 0) || new Set(picks).size !== picks.length)
      return;
    if (picks.filter((p) => !labels.has(p)).length > (custom ? 1 : 0))
      return;
    out[key] = multi ? picks : picks[0];
  }
  return out;
}
function ocV2Client(reply, sessionOf, forms) {
  return {
    _client: {
      post: async ({ url, body }) => {
        const [, formID, verb] = /^\/question\/([^/]+)\/(reply|reject)$/.exec(url) ?? [];
        if (formID !== undefined) {
          const form = forms?.take(formID);
          if (!forms || !form)
            return { response: { status: 404 } };
          const { sessionID } = form;
          if (verb === "reject") {
            await forms.cancel({ sessionID, formID });
          } else {
            const answer = ocFormAnswer(form, asRecord3(body)?.answers);
            if (!answer)
              return { response: { status: 422 } };
            await forms.reply({ sessionID, formID, answer });
          }
          return { response: { status: 204 } };
        }
        const requestID = /^\/permission\/([^/]+)\/reply$/.exec(url)?.[1];
        const sessionID = requestID === undefined ? undefined : sessionOf(requestID);
        const decision = asString3(asRecord3(body)?.reply);
        const message = asString3(asRecord3(body)?.message);
        if (requestID === undefined || sessionID === undefined || decision === undefined)
          return { response: { status: 404 } };
        await reply({ sessionID, requestID, decision, ...decision === "reject" && message ? { message } : {} });
        return { response: { status: 204 } };
      }
    }
  };
}
function ocClientCount(lsofFields) {
  const sockets = [];
  for (const line of lsofFields.split(`
`)) {
    if (line.startsWith("n"))
      sockets.push({ name: line.slice(1) });
    else if (line.startsWith("TST=") && sockets.length > 0)
      sockets[sockets.length - 1].state = line.slice(4);
  }
  const port = (address) => address.slice(address.lastIndexOf(":") + 1);
  const listening = new Set(sockets.filter((s) => s.state === "LISTEN").map((s) => port(s.name)));
  if (listening.size === 0)
    return;
  return sockets.filter((s) => s.state === "ESTABLISHED" && listening.has(port(s.name.split("->")[0]))).length;
}
function ocWatchClients(o) {
  let misses = 0;
  let polling = false;
  const timer = setInterval(() => {
    if (polling)
      return;
    if (!o.pending()) {
      misses = 0;
      return;
    }
    polling = true;
    o.count().then((n) => {
      misses = n === 0 ? misses + 1 : 0;
      if (misses >= 2) {
        misses = 0;
        o.close();
      }
    }).catch(() => {
      misses = 0;
    }).finally(() => {
      polling = false;
    });
  }, o.intervalMs ?? scaled(1e4, timeScale()));
  timer.unref?.();
  return () => clearInterval(timer);
}

// src/opencode/plugin.ts
function serverClients() {
  return new Promise((resolve) => {
    try {
      execFile("lsof", ["-nP", "-a", "-p", String(process.pid), "-iTCP", "-FnT"], { timeout: 2000 }, (_error, stdout) => resolve(ocClientCount(String(stdout ?? ""))));
    } catch {
      resolve(undefined);
    }
  });
}
function isSharedServer(argv = process.argv) {
  return argv.includes("serve") && !argv.includes("--stdio");
}
function ocExtraFields(ctx, frame) {
  if (!ctx.controls)
    return;
  return {
    ...frame.op === "end" ? { controls: ["denyNote"] } : ctx.controls.length > 0 ? { controls: ctx.controls } : {},
    ...frame.phase ? { phase: frame.phase } : {},
    ...frame.retryAt !== undefined ? { retryAt: frame.retryAt } : {},
    ...frame.retryReason ? { retryReason: frame.retryReason } : {},
    ...frame.outcome ? { outcome: frame.outcome } : {},
    ...frame.outcomeReason ? { outcomeReason: frame.outcomeReason } : {},
    ...frame.stopCode ? { stopCode: frame.stopCode } : {},
    ...frame.resetAt !== undefined ? { resetAt: frame.resetAt } : {},
    ...frame.bgAgents ? { bgAgents: frame.bgAgents } : {}
  };
}
async function send(ctx, frame) {
  const { phase: _p, retryAt: _r, retryReason: _rr, outcome: _o, outcomeReason: _or, stopCode: _s, resetAt: _ra, bgAgents: _b, ...wire } = frame;
  const reply = await ctx.bridge.send(ctx.dir, wire, ocExtraFields(ctx, frame));
  if (!reply?.delivered)
    ocForgetStatusFrame(ctx.state, frame.sessionId);
}
var server = async (input) => {
  try {
    const connected = await connect(input?.controls !== undefined ? { controls: input.controls } : {});
    if (!connected)
      return {};
    const directory = typeof input?.directory === "string" && input.directory.length > 0 ? input.directory : typeof input?.worktree === "string" ? input.worktree : undefined;
    const ctx = {
      bridge: connected.bridge,
      ...directory ? { dir: directory } : {},
      state: newOcState(input?.controls !== undefined),
      ...input?.controls !== undefined ? { controls: input.controls } : {}
    };
    let chain = Promise.resolve();
    const enqueue = (task) => {
      chain = chain.then(task).catch(() => {});
      return chain;
    };
    const serverUrl = input?.serverUrl === undefined || input.serverUrl === null ? undefined : String(input.serverUrl);
    const canReply = ocPost(input?.client, serverUrl) !== undefined;
    const holds = new Map;
    const repaint = (sessionID, workingOnly = false) => enqueue(async () => {
      const frame = ocPromptFrame(ctx.state, sessionID);
      if (frame && !(workingOnly && frame.status !== "working"))
        await send(ctx, frame);
    });
    const sendPlanned = async (frame) => {
      if (frame.op === "update" && frame.status === "working" && ocRowHeld(ctx.state, frame.sessionId)) {
        ocForgetStatusFrame(ctx.state, frame.sessionId);
        return;
      }
      await send(ctx, frame);
    };
    const hold = (request) => {
      if (holds.has(request.id))
        return;
      if (!canReply || request.onComputer || request.kind === "question" && input?.questionsOnComputer === true || ctx.state.children.has(request.sessionID)) {
        repaint(request.sessionID);
        return;
      }
      const requestId = crypto.randomUUID();
      holds.set(request.id, requestId);
      ocPromptHeld(ctx.state, request.id, true);
      runOcApproval(request, {
        bridge: ctx.bridge,
        client: input?.client,
        serverUrl,
        ...directory ? { cwd: directory } : {},
        requestId,
        ...ctx.controls && ctx.controls.length > 0 ? { cardExtra: { controls: ctx.controls } } : {}
      }).catch(() => ({ answered: false, granted: false, delegated: false })).then(async ({ answered, granted, delegated, lost }) => {
        if (delegated) {
          ocPromptHeld(ctx.state, request.id, false);
          await repaint(request.sessionID);
        }
        holds.delete(request.id);
        ocPromptHeld(ctx.state, request.id, false);
        if (answered) {
          if (lost)
            repaint(request.sessionID);
          return;
        }
        repaint(request.sessionID, granted || delegated);
      });
    };
    const settle = (opencodeId) => {
      const root = ocPromptResolved(ctx.state, opencodeId);
      if (root !== undefined)
        repaint(root);
    };
    const retire = (opencodeId) => {
      const requestId = holds.get(opencodeId);
      if (requestId === undefined)
        return;
      holds.delete(opencodeId);
      ctx.bridge.resolve(requestId);
    };
    input?.onRepublish?.((sessionID) => void repaint(sessionID));
    input?.onBridge?.(ctx.bridge);
    const stopWatching = input?.watchClients === true ? ocWatchClients({
      count: serverClients,
      pending: () => ocUnattendedRoots(ctx.state).length > 0,
      close: () => void enqueue(async () => {
        for (const frame of ocCloseUnattended(ctx.state))
          await send(ctx, frame);
      })
    }) : undefined;
    return {
      event: async ({ event }) => {
        try {
          ctx.bridge.revive();
          const request = ocDecisionRequest(event);
          if (request) {
            ocPromptAsked(ctx.state, event);
            hold(request);
            return;
          }
          const resolved = ocResolvedRequestId(event);
          if (resolved) {
            retire(resolved);
            settle(resolved);
            return;
          }
          const frame = reduceOcEvent(ctx.state, event);
          const sent = frame ? enqueue(() => sendPlanned(frame)) : undefined;
          for (const ended of ocPromptsEndedBy(ctx.state, event)) {
            if (ended.byTool)
              retire(ended.id);
            settle(ended.id);
          }
          await sent;
        } catch {}
      },
      dispose: async () => {
        try {
          stopWatching?.();
          for (const opencodeId of [...holds.keys()])
            retire(opencodeId);
          const frames = ocEndFrames(ctx.state);
          await enqueue(async () => {
            for (const frame of frames)
              await send(ctx, frame);
          });
        } catch {}
        ctx.bridge.release();
      }
    };
  } catch {
    return {};
  }
};
var setup = async (ctx) => {
  try {
    const subscribe = ctx?.event?.subscribe;
    const reply = ctx?.permission?.reply;
    if (typeof subscribe !== "function")
      return;
    const directory = typeof ctx.location?.directory === "string" && ctx.location.directory.length > 0 ? ctx.location.directory : undefined;
    const sessions = new Map;
    const known = new Set;
    const foreign = new Set;
    const getSession = ctx.session?.get;
    const prompt = ctx.session?.prompt;
    const interrupt = ctx.session?.interrupt;
    const forms = new Map;
    const form = ctx.session?.form;
    const formReply = form?.reply;
    const formCancel = form?.cancel;
    const formRoute = typeof formReply === "function" && typeof formCancel === "function" ? {
      reply: (i) => formReply.call(form, i),
      cancel: (i) => formCancel.call(form, i),
      take: (id) => {
        const open = forms.get(id);
        forms.delete(id);
        return open;
      }
    } : undefined;
    const controls = [
      ...typeof prompt === "function" ? ["reply"] : [],
      ...typeof interrupt === "function" ? ["interrupt"] : [],
      ...typeof reply === "function" ? ["denyNote"] : []
    ];
    let republish = () => {};
    let bridge;
    const hooks = await server({
      directory,
      client: typeof reply === "function" ? ocV2Client((i) => reply.call(ctx.permission, i), (id) => sessions.get(id), formRoute) : undefined,
      questionsOnComputer: formRoute === undefined,
      watchClients: isSharedServer(),
      controls,
      onRepublish: (fn) => {
        republish = fn;
      },
      onBridge: (b) => {
        bridge = b;
      }
    });
    const onEvent = hooks.event;
    if (!onEvent || !bridge)
      return;
    const engine = bridge;
    const abort = new AbortController;
    const adopt = async (event, sessionID) => {
      let info;
      try {
        const got = typeof getSession === "function" ? await getSession.call(ctx.session, { sessionID }) : undefined;
        const record = got;
        info = record?.id !== undefined ? record : record?.data;
      } catch {}
      const at = info?.location?.directory ?? event.location?.directory;
      if (typeof at !== "string" || directory !== undefined && at !== directory) {
        foreign.add(sessionID);
        return false;
      }
      known.add(sessionID);
      foreign.delete(sessionID);
      if (info && event.type !== "session.deleted") {
        for (const replayed of ocV1Backfill(sessionID, info))
          onEvent({ event: replayed });
      }
      return true;
    };
    const dispatch = async (event) => {
      engine.revive();
      const scope = ocV2Scope(event, directory, known, foreign);
      if (scope === "theirs")
        return;
      const e = event;
      if (scope === "ask") {
        const sessionID = e.data?.sessionID ?? e.data?.form?.sessionID;
        if (typeof sessionID !== "string" || !await adopt(event, sessionID))
          return;
      }
      if (e.type === "permission.asked" && typeof e.data?.id === "string" && typeof e.data.sessionID === "string") {
        sessions.set(e.data.id, e.data.sessionID);
      } else if (e.type === "permission.replied" && typeof e.data?.requestID === "string") {
        sessions.delete(e.data.requestID);
      } else if (e.type === "form.created" && typeof e.data?.form?.id === "string") {
        const open = ocForm(e.data.form);
        if (open)
          forms.set(e.data.form.id, open);
      } else if ((e.type === "form.replied" || e.type === "form.cancelled") && typeof e.data?.id === "string") {
        forms.delete(e.data.id);
      } else if (e.type === "session.deleted") {
        for (const [id, open] of forms)
          if (open.sessionID === e.data?.sessionID)
            forms.delete(id);
      }
      for (const translated of ocV1Events(event))
        onEvent({ event: translated });
    };
    let remoteChain = Promise.resolve();
    const stopRemote = engine.subscribe((event) => ocRemoteEvent(event, {
      owns: (sessionID) => known.has(sessionID),
      ...typeof prompt === "function" ? { prompt: (i) => prompt.call(ctx.session, i) } : {},
      ...typeof interrupt === "function" ? { interrupt: (i) => interrupt.call(ctx.session, i) } : {},
      published: (sessionID) => republish(sessionID),
      bridge: engine
    }, (task) => {
      remoteChain = remoteChain.then(task).catch(() => {});
    }));
    (async () => {
      while (!abort.signal.aborted) {
        try {
          for await (const event of subscribe.call(ctx.event, { types: OC_V2_EVENT_TYPES, signal: abort.signal })) {
            try {
              await dispatch(event);
            } catch {}
          }
        } catch {}
        if (!abort.signal.aborted)
          await new Promise((resolve) => setTimeout(resolve, 1000));
      }
    })();
    return async () => {
      abort.abort();
      stopRemote();
      forms.clear();
      await hooks.dispose?.();
    };
  } catch {
    return;
  }
};
var plugin_default = { id: "nomo", server, setup };
export {
  plugin_default as default
};
