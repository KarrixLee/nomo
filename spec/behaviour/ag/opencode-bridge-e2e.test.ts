// AG: the OpenCode plugin end to end through its bridge (plan 3.9, M10) — the real built `dist/opencode.js`
// driven by `sb.opencode` (harness/opencode-driver.mjs) against the real bridge of the engine under test.
//
// THE BASELINE: spec/fixtures/opencode-m1/<id>.json is what the TypeScript build of M1 (the plugin with the
// engine inlined, before the bridge existed) sent the relay and OpenCode for the very same scenario. A case
// compares its run against it: the same relay requests per route (event frames with their sealed blobs
// opened, cards, resolves, full-text uploads, the event headers) and the same OpenCode calls. Timing-bound
// values are normalised (envelope `ts`, the blob's `at`/`turnStartedAt`, request ids, the sandbox's folder
// key); decision polls (`GET`) are left out, their count is a matter of timing.
//
// Re-recording is a deliberate act: NOMO_SPEC_RECORD_OC=1 writes the fixture from the current run instead of
// comparing (only ever against the M1 build: `git stash` the bridge work, `bun build.ts`, record, restore).
// One wanted difference, edited by hand: since 2.5.10 the last frame of a session that ended offers no reply and no
// interrupt (BS-AG-701), because nothing can take them any more.
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, REPO, spec, type Sandbox } from "../../harness";

const FIXTURES = join(REPO, "spec", "fixtures", "opencode-m1");
const FAST = { NOMO_HOLD_POLL_MS: "100" };

const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const v2ev = (type: string, data: Record<string, unknown>, directory?: string) =>
  ({ ev: { type, data, ...(directory ? { location: { directory } } : {}) } });

/** A sealed blob opened, with the clock-bound and sandbox-bound values replaced in place (key order kept). */
async function openNormalised(sb: Sandbox, blob: unknown): Promise<unknown> {
  if (typeof blob !== "string") return blob;
  const opened = await sb.phone.open(blob);
  const SWAP: Record<string, string> = { at: "<s>", turnStartedAt: "<s>", folderKey: "<key>", requestId: "<uuid>", permissionRequestId: "<uuid>", reconnecting: "<s>" };
  for (const k of Object.keys(opened)) if (k in SWAP) opened[k] = SWAP[k];
  if (opened.pluginVersion === PLUGIN_VERSION) opened.pluginVersion = "<plugin version>";
  return opened;
}

/** Every relay request but the polls, per route, normalised; plus the OpenCode calls. */
async function transcript(sb: Sandbox, calls: any[]): Promise<Record<string, unknown>> {
  const routes: Record<string, unknown[]> = {};
  for (const q of sb.relay.requests) {
    if (q.route.startsWith("GET ")) continue;
    const body: Record<string, unknown> = { ...(q.json ?? {}) };
    for (const k of Object.keys(body)) {
      if (k === "ts") body[k] = "<ms>";
      else if (k === "requestId") body[k] = "<uuid>";
      else if (k === "startedAt") body[k] = typeof body[k];
      else if (k === "blob" || k === "fallbackBlob") body[k] = q.route === "POST /v1/cc/full" ? "<sealed>" : await openNormalised(sb, body[k]);
    }
    (routes[q.route] ??= []).push(body);
  }
  const event = sb.relay.find("POST /v1/cc/event")[0];
  const headers = event ? Object.fromEntries(["content-type", "x-cc-pairing", "x-cc-auth", "x-cc-version", "x-cc-approvals", "x-cc-role"]
    .map((h) => [h, h === "x-cc-version" && event.headers[h] === PLUGIN_VERSION ? "<plugin version>" : event.headers[h] ?? null])) : {};
  const opencode = calls.filter((c) => ["post", "reply", "prompt", "interrupt"].includes(c.call));
  return { routes, headers, opencode };
}

async function compareWithM1(sb: Sandbox, id: string, calls: any[]): Promise<void> {
  const got = await transcript(sb, calls);
  const file = join(FIXTURES, `${id}.json`);
  if (process.env.NOMO_SPEC_RECORD_OC === "1") {
    mkdirSync(FIXTURES, { recursive: true });
    writeFileSync(file, `${JSON.stringify(got, null, 2)}\n`);
    return;
  }
  expect(existsSync(file)).toBe(true);
  const want = JSON.parse(readFileSync(file, "utf8"));
  // Text, not deep equality: the key order of every frame and card is part of the contract.
  expect(JSON.stringify(got, null, 2)).toBe(JSON.stringify(want, null, 2));
}

spec("BS-AG-700", "1.x end to end: a full turn with a phone-answered permission and one answered at the Mac sends what the M1 TypeScript build sent", { env: FAST, timeoutMs: 60_000 }, async (sb) => {
  const S = "ses_700";
  const ask = (id: string) => ev("permission.asked", { id, sessionID: S, permission: "bash", patterns: ["ls -la"], metadata: { command: "ls -la" }, always: ["ls *"] });
  const todos = [{ content: "read", status: "completed" }, { content: "write", status: "in_progress" }];
  const run = sb.opencode({
    mode: "v1", client: {},
    steps: [
      ev("session.created", { info: { id: S, title: "Fix the bug", time: { created: 1700000000000 } } }),
      ev("message.updated", { info: { role: "assistant", sessionID: S, providerID: "anthropic", modelID: "claude-sonnet-4-5" } }),
      ev("session.status", { sessionID: S, status: { type: "busy" } }),
      ev("todo.updated", { sessionID: S, todos }),
      // The baseline's todo frame went out before the ask (M1 sent in-process). Through the bridge the
      // `start` POST can outlast the driver's 20 ms step (the macOS Intel runner); the todo's working
      // update then waits behind it, the ask's hold puts its card up meanwhile, and the plugin drops that
      // update at send time — the guarded behaviour of BS-AG-308. So the ask waits until the update is
      // past that gate: the bridge writes the plan onto the session record before it POSTs.
      { waitText: [sb.path(`sessions/${S}.json`), "planFull"] },
      ask("per_1"), { waitCall: "post" },
      ev("permission.replied", { sessionID: S, requestID: "per_1", reply: "once" }), { sleep: 300 },
      ask("per_2"), { waitFile: sb.path(`sessions/${S}.hold`) },
      ev("permission.replied", { sessionID: S, requestID: "per_2", reply: "reject" }), { sleep: 600 },
      ev("session.idle", { sessionID: S }), { sleep: 300 },
    ],
  });
  await sb.phone.answerNextDecision({ decision: "allow" });
  const { r, calls } = await run;
  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  await compareWithM1(sb, "BS-AG-700", calls);
});

spec("BS-AG-701", "2.x end to end: a turn with a phone-answered permission, a phone reply and an interrupt sends what the M1 TypeScript build sent", { env: FAST, timeoutMs: 60_000 }, async (sb) => {
  const D = join(sb.root, "work", "api");
  const S = "ses_701";
  const gate = join(sb.root, "tmp", "replied");
  const run = sb.opencode({
    mode: "v2",
    steps: [
      v2ev("session.created", { sessionID: S, title: "Ship it", model: { providerID: "anthropic", id: "claude-sonnet-4-5" } }, D),
      v2ev("session.execution.started", { sessionID: S }),
      v2ev("permission.asked", { id: "per_a", sessionID: S, action: "shell", resources: ["ls -la"], save: ["ls *"], source: { type: "tool", messageID: "m1", id: "c1" } }),
      { waitCall: "reply" }, { sleep: 200 }, { touch: gate },
      { waitCall: "prompt" }, { waitCall: "interrupt" }, { sleep: 300 },
      v2ev("session.tool.success", { sessionID: S, id: "c1", assistantMessageID: "m1" }),
      v2ev("session.execution.interrupted", { sessionID: S }), { sleep: 300 },
    ],
  });
  await sb.phone.answerNextDecision({ decision: "allow" });
  await sb.waitFor(() => existsSync(gate), { what: "the permission reply" });
  sb.write(`sessions/${S}.abcd1234.agy-inbox`, { mid: "abcd1234", text: "also run lint", ts: Date.now() });
  await sb.waitFor(() => sb.file(`sessions/${S}.abcd1234.agy-reply`).exists || null, { what: "the reply receipt" });
  sb.write(`sessions/${S}.oc-interrupt`, { at: Date.now() });
  const { r, calls } = await run;
  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(sb.file(`sessions/${S}.abcd1234.agy-reply`).text).toBe("d");
  await compareWithM1(sb, "BS-AG-701", calls);
});
