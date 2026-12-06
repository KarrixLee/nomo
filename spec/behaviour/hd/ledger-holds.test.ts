// HD (ledger fill): the hold state machine — rollout trust, the hold:false re-ask, what a hold that was
// never granted leaves alone, the settle rule, POST retry / did-it-land probe, definitive poll strikes and
// the answered-hold trace. Cases written against the TypeScript engine for the Rust port to inherit.
import { expect } from "bun:test";
import { symlinkSync, watch } from "node:fs";
import { dirname } from "node:path";
import { spec, type RelayRequest, type Sandbox } from "../../harness";

const FAST = { NOMO_HOLD_POLL_MS: "100" };
const ALLOW_LINE = '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n';

const bashInput = (sb: Sandbox, over: Record<string, unknown> = {}) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"), ...over,
});
/** The row a needsAttention left (op update, prio 1): the one a hold's exit may settle. */
const attentionRecord = (sb: Sandbox, id = "s1", ageMs = 10 * 60_000) =>
  sb.record(id, { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - ageMs });

const trace = (sb: Sandbox, event?: string) => sb.trace(event, "permission-trace.log");
const requestIdOf = (r: RelayRequest) => r.path.split("/").pop()!;
const postsFor = (sb: Sandbox, sid: string) => sb.relay.find("POST /v1/cc/decision").filter((p) => p.json?.sessionId === sid);
const pollsOf = (sb: Sandbox, requestId: string) => sb.relay.find(`GET /v1/cc/decision/${requestId}`);

spec("BS-HD-67", "the rollout loader rejects a rollout symlinked out of $CODEX_HOME/sessions, and still reads a 70 KB session_meta row", async (sb) => {
  sb.relay.holds = false;
  sb.record("c1", { ts: Date.now() - 10 * 60_000 });
  const codexInput = (transcript_path: string) => ({
    session_id: "c1", turn_id: "t1", cwd: "/tmp/p", hook_event_name: "PermissionRequest", permission_mode: "default",
    tool_name: "Bash", tool_input: { command: "rm -rf build" }, transcript_path,
  });

  // A 70 KB session_meta row (Codex inlines base_instructions there): still read, so the auto reviewer wins.
  const big = sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: "c1", base_instructions: "x".repeat(70 * 1024) } },
    { type: "turn_context", payload: { turn_id: "t1", approval_policy: "on-request", approvals_reviewer: "auto_review" } },
  ]);
  let r = await sb.run("codex-permission", { stdin: codexInput(big), env: FAST });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.trace("exit", "permission-trace.log").at(-1)).toMatchObject({ reason: "codex-auto-review" });

  // A rollout-named link INSIDE sessions/ whose target lies outside it: the realpath check refuses it,
  // even though the target would otherwise name a person as reviewer.
  const outside = sb.write("~/elsewhere/rollout-2026-11-09T20-43-11-c1.jsonl", [
    JSON.stringify({ type: "session_meta", payload: { id: "c1" } }),
    JSON.stringify({ type: "turn_context", payload: { turn_id: "t1", approval_policy: "untrusted" } }),
  ].join("\n"));
  const link = `${dirname(big)}/rollout-2026-11-09T20-43-12-c1.jsonl`;
  symlinkSync(outside, link);
  r = await sb.run("codex-permission", { stdin: codexInput(link), env: FAST });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.trace("exit", "permission-trace.log").at(-1)).toMatchObject({ reason: "codex-context-unknown" });
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(0);
});

spec("BS-HD-68", "a fresh session (no record, or one 5 s old) re-asks once on hold:false: 2 POSTs, no polls; hold:true first is a single POST", async (sb) => {
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "no-activity" } }); // every ask, the re-ask too
  sb.record("young", { op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - 5_000 });
  for (const sid of ["none", "young"]) {
    const r = await sb.run("cc-permission", { stdin: bashInput(sb, { session_id: sid }), env: FAST });
    expect({ sid, exit: r.exitCode, stdout: r.stdout }).toEqual({ sid, exit: 0, stdout: "" });
    const posts = postsFor(sb, sid);
    expect({ sid, posts: posts.length }).toEqual({ sid, posts: 2 });
    expect({ sid, polls: pollsOf(sb, posts[0]!.json.requestId).length }).toEqual({ sid, polls: 0 });
  }

  sb.relay.on("POST /v1/cc/decision", () => undefined); // the worker's own answer: held
  const hold = sb.start("cc-permission", { stdin: bashInput(sb, { session_id: "granted" }), env: FAST });
  await sb.phone.answerNextDecision({ decision: "allow" }, { count: 5 });
  expect((await hold.done).stdout).toBe(ALLOW_LINE);
  expect(postsFor(sb, "granted")).toHaveLength(1);
});

spec("BS-HD-69", "a hold the worker never granted creates no .hold marker and leaves the session record byte-identical", async (sb) => {
  attentionRecord(sb);
  const before = sb.file("sessions/s1.json").text;
  const seen: string[] = [];
  const watcher = watch(sb.path("sessions"), (_e, name) => { if (name) seen.push(String(name)); });
  try {
    sb.relay.holds = false;
    const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST });
    expect([r.exitCode, r.stdout]).toEqual([0, ""]);
    expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(1);
    expect(sb.file("sessions/s1.json").text).toBe(before);
    expect(sb.ls("sessions")).toEqual(["s1.json"]);

    // The instrument works: a granted hold's marker shows up in the same watch.
    sb.relay.holds = true;
    const hold = sb.start("cc-permission", { stdin: bashInput(sb, { session_id: "s2" }), env: FAST });
    await sb.phone.answerNextDecision({ decision: "allow" }, { count: 2 });
    await hold.done;
    await sb.waitFor(() => seen.includes("s2.hold") || null, { what: "the watcher to see the granted marker" });
  } finally {
    watcher.close();
  }
  expect(seen).not.toContain("s1.hold");
});

spec("BS-HD-70", "a Claude hold never settles a prio:0 working row; an Antigravity working settle claims one the hold predates", async (sb) => {
  sb.record("s1", { op: "update", prio: 0, lastEvent: "working", ts: Date.now() - 10 * 60_000 });
  const before = sb.file("sessions/s1.json").text;
  const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
  await sb.phone.answerNextDecision({ decision: "allow" });
  expect((await hold.done).stdout).toBe(ALLOW_LINE);
  expect(sb.file("sessions/s1.json").text).toBe(before);

  const conv = "c0ffee00-0000-4000-8000-000000000001";
  const preHoldTs = Date.now() - 10 * 60_000;
  sb.record(conv, { agent: "antigravity", op: "update", prio: 0, lastEvent: "working", ts: preHoldTs });
  const t0 = Date.now();
  const agy = sb.start("antigravity-approve", {
    stdin: { conversationId: conv, workspacePaths: ["/w/proj"], toolCall: { name: "run_command", args: { CommandLine: "rm -rf build" } } },
    env: FAST,
  });
  await sb.phone.answerNextDecision({ decision: "allow" }, { count: 2 });
  expect((await agy.done).stdout).toBe('{"decision":"auto_approve"}\n');
  const settled = sb.file(`sessions/${conv}.json`).json();
  expect(settled).toMatchObject({ op: "update", prio: 0, lastEvent: "working" });
  expect(settled.ts).toBeGreaterThanOrEqual(t0);
  expect((await sb.phone.open(settled.blob)).status).toBe("working");
});

spec("BS-HD-71", "a fresh-session re-ask that dies at the transport marks the row reconnecting and traces exit hold-false stalled", async (sb) => {
  attentionRecord(sb, "s1", 5_000); // young: hold:false is re-asked
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false } }, { drop: true });
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  const posts = sb.relay.find("POST /v1/cc/decision");
  expect(posts.map((p) => p.dropped === true)).toEqual([false, true]);
  expect(sb.relay.find("GET /v1/cc/decision/:id")).toHaveLength(0);
  expect(trace(sb, "exit").at(-1)).toMatchObject({ reason: "hold-false", stalled: true });
  const record = sb.file("sessions/s1.json").json();
  expect(record.attentionStalledAt).toEqual(expect.any(Number));
  const blob = await sb.phone.open(record.blob);
  expect(blob.status).toBe("needsAttention");
  expect(blob.reconnecting).toBe(Math.floor(record.attentionStalledAt / 1000));
});

spec("BS-HD-72", "both held frames carry the folder's live git branch right after folderKey, never the absolute folder path", async (sb) => {
  const repo = sb.path("~/repo");
  sb.write(`${repo}/.git/HEAD`, "ref: refs/heads/feat/hybrid-lan\n");
  sb.relay.holds = false;
  sb.record("s1", { label: "repo", folderKey: "0123456789ab", cwd: repo, gitDir: `${repo}/.git`, ts: Date.now() - 10 * 60_000 });
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);

  const post = sb.relay.find("POST /v1/cc/decision")[0]!.json;
  const blob = await sb.phone.open(post.blob);
  const fallback = await sb.phone.open(post.fallbackBlob);
  expect(blob.branch).toBe("feat/hybrid-lan");
  expect(fallback.branch).toBe("feat/hybrid-lan");
  const keys = Object.keys(blob);
  expect(keys.slice(keys.indexOf("permissionSummary") - 5, keys.indexOf("permissionSummary"))).toEqual(["at", "folderKey", "branch", "sid", "pluginVersion"]);
  expect(Object.keys(fallback).slice(-5)).toEqual(["at", "folderKey", "branch", "sid", "pluginVersion"]);
  expect(JSON.stringify(blob)).not.toContain(repo);
  expect(JSON.stringify(fallback)).not.toContain(repo);
});

spec("BS-HD-73", "two consecutive 401, 404 or 410 polls release at once; two timed-out polls are never a definitive strike", { timeoutMs: 40_000 }, async (sb) => {
  for (const status of [401, 404, 410]) {
    sb.write("permission-trace.log", "");
    sb.relay.on("GET /v1/cc/decision/:id", { status, json: { error: "x" } });
    const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST });
    const post = sb.relay.find("POST /v1/cc/decision").at(-1)!.json;
    expect({ status, stdout: r.stdout, polls: pollsOf(sb, post.requestId).length }).toEqual({ status, stdout: "", polls: 2 });
    expect(trace(sb, "giveup")).toEqual([expect.objectContaining({ reason: "definitive", status, strikes: 2 })]);
    expect(trace(sb, "exit").at(-1)).toMatchObject({ reason: "definitive" });
  }

  // Two polls that time out (the relay never answers them), then the answer: still printed.
  sb.write("permission-trace.log", "");
  const seen = new Map<string, number>();
  sb.relay.on("GET /v1/cc/decision/:id", async (g) => {
    const id = requestIdOf(g);
    const n = (seen.get(id) ?? 0) + 1;
    seen.set(id, n);
    if (n <= 2) return { hang: true };
    return { json: { status: "answered", answerBlob: await sb.phone.answer({ requestId: id, decision: "allow" }) } };
  });
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST, timeoutMs: 30_000 });
  expect(r.stdout).toBe(ALLOW_LINE);
  const post = sb.relay.find("POST /v1/cc/decision").at(-1)!.json;
  const polls = pollsOf(sb, post.requestId);
  expect(polls).toHaveLength(3);
  expect(polls.slice(0, 2).every((p) => p.abortedAt !== undefined)).toBe(true);
  expect(trace(sb, "giveup")).toEqual([]);
});

spec("BS-HD-74", "the did-it-land probe (poll seq 0) gets the 4 s first-contact budget", async (sb) => {
  sb.relay.on("POST /v1/cc/decision", { drop: true }); // both attempts fail at the transport: the probe decides
  let gets = 0;
  sb.relay.on("GET /v1/cc/decision/:id", async (g) => {
    gets += 1;
    if (gets === 1) return { json: { status: "pending" } }; // it landed after all
    return { json: { status: "answered", answerBlob: await sb.phone.answer({ requestId: requestIdOf(g), decision: "allow" }) } };
  });
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST });

  expect(r.stdout).toBe(ALLOW_LINE);
  expect(sb.relay.find("POST /v1/cc/decision").map((p) => p.dropped)).toEqual([true, true]);
  expect(trace(sb, "post-timeout-landed")).toEqual([expect.objectContaining({ status: "pending" })]);
  expect(trace(sb, "poll-begin").find((t) => t.seq === 0)).toMatchObject({ budgetMs: 4_000 });
});

spec("BS-HD-75", "a POST that fails fast once is retried, and the retry holds and is answered normally", async (sb) => {
  sb.relay.on("POST /v1/cc/decision", { drop: true }, () => undefined);
  const hold = sb.start("cc-permission", { stdin: bashInput(sb), env: FAST });
  await sb.phone.answerNextDecision({ decision: "allow" }, { count: 2 });
  const r = await hold.done;

  expect([r.exitCode, r.stdout]).toEqual([0, ALLOW_LINE]);
  const posts = sb.relay.find("POST /v1/cc/decision");
  expect(posts.map((p) => p.dropped === true)).toEqual([true, false]);
  expect(posts[1]!.json.requestId).toBe(posts[0]!.json.requestId);
  expect(trace(sb, "posted").map((p) => [p.round, p.attempt])).toEqual([[1, 1], [1, 2]]);
});

spec("BS-HD-76", "a POST that times out and whose probe finds the record already terminal fails open after exactly one probe", { timeoutMs: 40_000 }, async (sb) => {
  attentionRecord(sb);
  sb.relay.on("POST /v1/cc/decision", { hang: true });
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "expired" } });
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST, timeoutMs: 30_000 });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(1);
  expect(sb.relay.find("GET /v1/cc/decision/:id")).toHaveLength(1);
  const exit = trace(sb, "exit").at(-1)!;
  expect(exit).toMatchObject({ reason: "post-error" });
  expect(exit).not.toHaveProperty("stalled"); // the worker spoke: nothing to mark reconnecting
  expect(sb.file("sessions/s1.json").json()).not.toHaveProperty("attentionStalledAt");
});

spec("BS-HD-77", "the trace of one answered hold runs stdin-read, start, posted, hold, poll pairs, emit, answered, exit in order", async (sb) => {
  let gets = 0;
  sb.relay.on("GET /v1/cc/decision/:id", async (g) => {
    gets += 1;
    if (gets === 1) return { json: { status: "pending" } };
    return { json: { status: "answered", answerBlob: await sb.phone.answer({ requestId: requestIdOf(g), decision: "allow" }) } };
  });
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST });
  expect(r.stdout).toBe(ALLOW_LINE);

  const LIFECYCLE = new Set(["stdin-read", "start", "posted", "hold", "poll-begin", "poll-end", "emit", "answered", "exit"]);
  const mine = trace(sb).filter((t) => t.pid === r.pid && LIFECYCLE.has(t.event));
  expect(mine.map((t) => t.event)).toEqual([
    "stdin-read", "start", "posted", "hold", "poll-begin", "poll-end", "poll-begin", "poll-end", "emit", "answered", "exit",
  ]);
  expect(mine.find((t) => t.event === "emit")).toMatchObject({ decision: "allow" });
  expect(mine.find((t) => t.event === "answered")).toMatchObject({ match: true });
  expect(mine.at(-1)).toMatchObject({ event: "exit", reason: "answered" });
});

spec("BS-HD-97", "a row stamped reconnecting by an earlier stall is cleared by an answered, superseded, expired or definitive (403 x2) exit", { timeoutMs: 40_000 }, async (sb) => {
  const exits: [string, Parameters<Sandbox["relay"]["on"]>[1]][] = [
    ["answered", async (g: RelayRequest) => ({ json: { status: "answered", answerBlob: await sb.phone.answer({ requestId: requestIdOf(g), decision: "allow" }) } })],
    ["superseded", { json: { status: "superseded" } }],
    ["expired", { json: { status: "expired" } }],
    ["definitive", { status: 403, json: { error: "forbidden" } }],
  ];
  for (const [reason, reply] of exits) {
    const stalledAt = Date.now() - 60_000;
    sb.record("s1", {
      op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - 10 * 60_000, attentionStalledAt: stalledAt,
      blob: await sb.phone.seal({ status: "needsAttention", title: "t", reconnecting: Math.floor(stalledAt / 1000) }),
    });
    sb.relay.on("GET /v1/cc/decision/:id", reply);
    const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST });

    expect({ reason, exit: r.exitCode }).toEqual({ reason, exit: 0 });
    expect({ reason, traced: trace(sb, "exit").at(-1)?.reason }).toEqual({ reason, traced: reason });
    const record = sb.file("sessions/s1.json").json();
    expect({ reason, stalled: "attentionStalledAt" in record }).toEqual({ reason, stalled: false });
    expect({ reason, reconnecting: "reconnecting" in (await sb.phone.open(record.blob)) }).toEqual({ reason, reconnecting: false });
  }
});

spec("BS-HD-98", "an unknown verb read three times releases with exit reason unknown-decision, after the release line, and prints nothing", async (sb) => {
  const blobs = new Map<string, string>();
  sb.relay.on("GET /v1/cc/decision/:id", async (g) => {
    const id = requestIdOf(g);
    if (!blobs.has(id)) blobs.set(id, await sb.phone.answer({ requestId: id, decision: "some_future_verb" }));
    return { json: { status: "answered", answerBlob: blobs.get(id)! } };
  });
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: FAST });

  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  const mine = trace(sb).filter((t) => t.pid === r.pid);
  const release = mine.findIndex((t) => t.event === "release");
  const exit = mine.findIndex((t) => t.event === "exit");
  expect(mine[release]).toMatchObject({ reason: "unknown-decision-terminal", reads: 3 });
  expect(mine.filter((t) => t.event === "exit")).toEqual([expect.objectContaining({ reason: "unknown-decision" })]);
  expect(exit).toBeGreaterThan(release);
  expect(mine.some((t) => t.event === "emit")).toBe(false);
});
