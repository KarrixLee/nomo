// TR: Outbox — deliverHookFrame, the upload bookkeeping a hook and the courier share (checklist TR-18…TR-28).
import { expect } from "bun:test";
import { OS_TAG, PLUGIN_VERSION, spec, TEST_PAIRING, type Sandbox } from "../../harness";

const toolUse = (sid = "s1") => ({
  session_id: sid, hook_event_name: "PostToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "",
});
const stop = (sid = "s1") => ({ session_id: sid, hook_event_name: "Stop", cwd: "/tmp/p", transcript_path: "" });
/** A Cursor prompt (Cursor hooks promise silent stdio). */
const cursorPrompt = (id: string) => ({ cursor_version: "1.0", hook_event_name: "beforeSubmitPrompt", conversation_id: id, prompt: "hi" });
const direct = { NOMO_OUTBOX: "0" };
const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

/** A frame file the courier will send, sealed `blob` in its body; returns the file name. */
async function writeFrame(sb: Sandbox, o: { sessionId: string; op?: string; blob: string; n?: number; pairingId?: string }) {
  const at = Date.now();
  const name = `${at}-1-${o.n ?? 0}.json`;
  const op = o.op ?? "update";
  sb.write(`outbox/${name}`, {
    v: 1, sessionId: o.sessionId, op, prio: 0, pairingId: o.pairingId ?? TEST_PAIRING.pairingId, agent: "claude", event: "PostToolUse",
    version: PLUGIN_VERSION, writtenAt: at, body: { v: 2, sessionId: o.sessionId, op, prio: 0, ts: at, blob: o.blob },
  });
  return name;
}

/** A port nothing listens on (bound, read, released). */
async function closedPortUrl(): Promise<string> {
  const s = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response() });
  const url = `http://127.0.0.1:${s.port}`;
  await s.stop(true);
  return url;
}

spec("BS-TR-02", "a direct upload carries exactly the hook headers, and a 2xx writes last-send, clears gone strikes and confirms the done", { env: direct }, async (sb) => {
  sb.record("s1", { lastEvent: "working" });
  sb.write("gone-strikes", JSON.stringify({ pairingId: TEST_PAIRING.pairingId, n: 1 }));
  const t0 = Date.now();
  await sb.run("cc-status", { stdin: stop() });

  const [post, ...more] = sb.relay.find("POST /v1/cc/event");
  expect(more).toEqual([]);
  expect(post!.json).toMatchObject({ v: 2, sessionId: "s1", op: "done" });
  expect(post!.text).toBe(JSON.stringify(post!.json));
  expect(post!.headers["content-type"]).toBe("application/json");
  const cc = Object.fromEntries(Object.entries(post!.headers).filter(([k]) => k.startsWith("x-cc-")));
  expect(cc).toEqual({ "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret, "x-cc-version": PLUGIN_VERSION, "x-cc-os": OS_TAG, "x-cc-approvals": "on" });

  expect(Number(sb.file("last-send").text)).toBeGreaterThanOrEqual(t0);
  expect(sb.file("gone-strikes").exists).toBe(false);
  const rec = sb.file("sessions/s1.json").json();
  expect(rec).toMatchObject({ op: "done", blob: post!.json.blob });
  expect(rec).not.toHaveProperty("donePending");
});

spec("BS-TR-13", "two 404s in a row tear the pairing down (Claude says so on stderr, Cursor stays silent); the courier drops every frame", { env: direct }, async (sb) => {
  sb.relay.on("POST /v1/cc/event", { status: 404, json: { error: "not found" } });
  const pairing = () => ["config.json", "last-send", "gone-strikes", "free-mode"].filter((f) => sb.file(f).exists);
  const arrange = () => {
    sb.write("config.json", sb.pairing);
    sb.write("last-send", String(Date.now()));
    sb.write("free-mode", "1");
  };

  arrange();
  const first = await sb.run("cc-status", { stdin: toolUse() });
  expect(first.stderr).toBe("");
  expect(sb.file("gone-strikes").text).toBe(JSON.stringify({ pairingId: TEST_PAIRING.pairingId, n: 1 })); // stamped with its pairing (NOM-241)
  expect(pairing()).toEqual(["config.json", "last-send", "gone-strikes", "free-mode"]);
  const second = await sb.run("cc-status", { stdin: toolUse() });
  expect(second.stderr).toBe("[nomo-cc] pairing gone server-side (HTTP 404) — removed local pairing; re-pair with `nomo-cc pair` to reconnect\n");
  expect(second.exitCode).toBe(0);
  expect(pairing()).toEqual([]);

  arrange();
  const cursor = [await sb.run("cursor-status", { stdin: cursorPrompt("c1") }), await sb.run("cursor-status", { stdin: cursorPrompt("c1") })];
  expect(sb.relay.find("POST /v1/cc/event").filter((r) => r.json?.sessionId === "c1")).toHaveLength(2);
  expect(cursor.map((r) => r.stdout + r.stderr)).toEqual(["", ""]);
  expect(pairing()).toEqual([]);

  // The courier: 404, 404 → every name-matching file goes, sent or not.
  arrange();
  const blob = await sb.phone.seal({ status: "working" });
  for (const [n, sessionId] of ["a", "b", "c"].entries()) await writeFrame(sb, { sessionId, blob, n });
  sb.write("outbox/notes.txt", "not a frame");
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.ls("outbox")).toEqual(["notes.txt"]);
  expect(pairing()).toEqual([]);

  // NOM-241: the teardown is for the pairing that collected the strikes. Here the user re-pairs (B) while
  // A's frames are 404ing: B's config survives, the courier does NOT drop every frame, and a frame queued
  // for B meanwhile is still delivered under B.
  arrange();
  const B = { ...sb.pairing, pairingId: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", pcSecret: "pairing-b-secret-000000000000000" };
  await sb.relay.addPairing(B.pairingId, B.pcSecret);
  sb.write("gone-strikes", JSON.stringify({ pairingId: TEST_PAIRING.pairingId, n: 1 }));
  for (const [n, sessionId] of ["a", "b", "c"].entries()) await writeFrame(sb, { sessionId, blob, n });
  let repaired = false;
  sb.relay.on("POST /v1/cc/event", (req) => {
    if (req.headers["x-cc-pairing"] !== TEST_PAIRING.pairingId) return undefined; // B: the worker's normal answer
    if (!repaired) {
      repaired = true;
      sb.write("config.json", B);
      void writeFrame(sb, { sessionId: "d", blob, n: 9, pairingId: B.pairingId });
    }
    return { status: 404, json: { error: "not found" }, delayMs: 200 };
  });
  const seen = sb.relay.requests.length;
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("config.json").json<typeof B>()).toEqual(B);
  expect(sb.file("last-send").exists).toBe(true);
  expect(sb.relay.requests.slice(seen).filter((r) => r.headers["x-cc-pairing"] === B.pairingId).map((r) => [r.json.sessionId, r.status])).toEqual([["d", 200]]);
  expect(sb.ls("outbox")).toEqual(["notes.txt"]);
});

spec("BS-TR-15", "a free pairing sends nothing and settles the done; a 403 'entitlement suspended' marks free mode, a 2xx clears it", { env: { NOMO_OUTBOX: "force" } }, async (sb) => {
  sb.write("free-mode", String(Date.now()));
  sb.record("s1", { lastEvent: "working" });
  await sb.run("cc-status", { stdin: stop() });
  expect(sb.relay.requests).toEqual([]);
  expect(sb.ls("outbox")).toEqual([]);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ op: "done" });
  expect(sb.file("sessions/s1.json").json()).not.toHaveProperty("donePending");

  sb.write("free-mode", "0"); // stale: sending again
  sb.relay.on("POST /v1/cc/event", { status: 403, json: { error: "entitlement suspended" } }, { status: 200, json: { ok: true } });
  const t0 = Date.now();
  await sb.run("cc-status", { stdin: toolUse("s2"), env: direct });
  expect(Number(sb.file("free-mode").text)).toBeGreaterThanOrEqual(t0);
  expect(sb.file("gone-strikes").exists).toBe(false);

  sb.write("free-mode", "0");
  await sb.run("cc-status", { stdin: toolUse("s3"), env: direct });
  expect(sb.file("free-mode").exists).toBe(false);
});

spec("BS-TR-16", "a failed upload (503, timeout, no relay) marks updatePending only for its own blob, keeps a done owed, and traces ONE post-failed line per streak", { env: direct, timeoutMs: 45_000 }, async (sb) => {
  const failures = () => sb.trace("post-failed");

  // 503 twice: one line; the update is owed.
  sb.relay.on("POST /v1/cc/event", { status: 503, json: { error: "busy" } });
  await sb.run("cc-status", { stdin: toolUse() });
  const failStamp = sb.file("last-send-fail").text;
  expect(Number(failStamp)).toBeGreaterThan(0);
  await sb.run("cc-status", { stdin: toolUse() });
  expect(failures()).toEqual([expect.objectContaining({ event: "post-failed", sessionId: "s1", agent: "claude", hook_event_name: "PostToolUse", op: "update", by: "hook", status: 503, ms: expect.any(Number) })]);
  expect(sb.file("last-send-fail").text).toBe(failStamp);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ updatePending: true });

  // A done that fails keeps its donePending and is never marked updatePending.
  await sb.run("cc-status", { stdin: stop("d1") });
  const done = sb.file("sessions/d1.json").json();
  expect(done).toMatchObject({ op: "done", donePending: true });
  expect(done).not.toHaveProperty("updatePending");

  // A delivery ends the streak; a timeout (2 s budget) then opens a new one.
  sb.relay.on("POST /v1/cc/event", { status: 200, json: { ok: true } });
  await sb.run("cc-status", { stdin: toolUse("ok") });
  sb.relay.on("POST /v1/cc/event", { delayMs: 2500, status: 200, json: { ok: true } });
  await sb.run("cc-status", { stdin: toolUse("slow") });
  expect(failures().at(-1)).toMatchObject({ sessionId: "slow", by: "hook", error: "timeout" });
  expect(sb.file("sessions/slow.json").json()).toMatchObject({ updatePending: true });

  // ...and so does a relay that is not there at all.
  sb.relay.on("POST /v1/cc/event", { status: 200, json: { ok: true } });
  await sb.run("cc-status", { stdin: toolUse("ok") });
  sb.write("config.json", { ...sb.pairing, url: await closedPortUrl() });
  await sb.run("cc-status", { stdin: toolUse("offline") });
  expect(failures().at(-1)).toMatchObject({ sessionId: "offline", by: "hook", error: "network" });
  expect(failures()).toHaveLength(3);
  expect(sb.file("sessions/offline.json").json()).toMatchObject({ updatePending: true });

  // The courier shares the bookkeeping: its failed upload marks only a record that still holds the
  // frame's blob (a hook that moved the record on owns the newer state).
  sb.write("config.json", sb.pairing);
  await sb.run("cc-status", { stdin: toolUse("ok") }); // a delivery: the next failure opens a new streak
  sb.relay.on("POST /v1/cc/event", { status: 503, json: { error: "busy" } });
  const sent = await sb.phone.seal({ status: "working", n: 1 });
  sb.record("same", { blob: sent });
  sb.record("moved", { blob: await sb.phone.seal({ status: "working", n: 2 }) });
  await writeFrame(sb, { sessionId: "same", blob: sent, n: 0 });
  await writeFrame(sb, { sessionId: "moved", blob: sent, n: 1 });
  await sb.helper.sweepOnce({ env: quiet });
  expect(sb.file("sessions/same.json").json()).toMatchObject({ updatePending: true });
  expect(sb.file("sessions/moved.json").json()).not.toHaveProperty("updatePending");
  expect(failures().at(-1)).toMatchObject({ by: "courier", status: 503, queuedMs: expect.any(Number) });
});

spec("BS-TR-401", "a gone answer that lands after the pairing was torn down never brings its strike file back", { env: direct }, async (sb) => {
  const pairing = () => ["config.json", "last-send", "gone-strikes", "free-mode"].filter((f) => sb.file(f).exists);
  sb.write("last-send", String(Date.now()));
  sb.write("gone-strikes", JSON.stringify({ pairingId: TEST_PAIRING.pairingId, n: 1 }));
  // Hook A's POST is held at the relay; hook B's 404 is the second strike and tears the pairing down; only
  // then is A answered 404 — a late gone answer for a pairing whose files are already gone.
  let release!: () => void;
  const held = new Promise<void>((r) => { release = r; });
  sb.relay.on("POST /v1/cc/event", async (req) => {
    if (req.json?.sessionId === "a") await held;
    return { status: 404, json: { error: "not found" } };
  });
  const a = sb.start("cc-status", { stdin: toolUse("a") });
  await sb.relay.waitFor("POST /v1/cc/event", { count: 1 });
  const b = await sb.run("cc-status", { stdin: toolUse("b") });
  expect(b.stderr).toContain("pairing gone server-side (HTTP 404)");
  expect(pairing()).toEqual([]);
  release();
  const r = await a.done;
  expect(r.exitCode).toBe(0);
  expect(pairing()).toEqual([]); // no strike for the torn-down pairing comes back
});
