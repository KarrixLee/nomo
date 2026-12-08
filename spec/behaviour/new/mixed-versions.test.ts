// NEW: rows the plan adds — mixed versions and downgrade (plan §5.5). 2.5.3 is the vendored release in
// spec/fixtures/2.5.3 (sb.legacy): the TypeScript side of every pair. "The current" hook, helper or
// `pair` is the Rust engine, so these are the cross-engine cases.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { statSync } from "node:fs";
import { crypto, expectJson, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const toolUse = (id: string) => ({ session_id: id, hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "" });
const esc = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/** `watchdog.pid` as {pid, version, build}, or null when absent. */
function pidfile(sb: Sandbox): { pid: number; version: string; build?: string } | null {
  const [pid, version, build] = sb.file("watchdog.pid").text.split(" ");
  return pid && version ? { pid: Number(pid), version, build } : null;
}
/** `ps -o args=` of a pid ("" when gone). */
const argsOf = (pid: number) => spawnSync("/bin/ps", ["-o", "args=", "-p", String(pid)], { encoding: "utf8" }).stdout.trim();
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };

spec("BS-NEW-02", "a 2.5.3 hook leaves a newer running helper alone", { helper: true }, async (sb) => {
  const helper = await sb.helper.start({ env: quiet });
  expect(sb.file("watchdog.pid").text).toMatch(new RegExp(`^${helper.pid} ${esc(PLUGIN_VERSION)}\\b`));

  const old = sb.legacy("2.5.3");
  const r = await old.run("cc-status", { stdin: toolUse("s1") });

  expect(r.exitCode).toBe(0);
  expect(sb.relay.events().map((e) => e.sessionId)).toContain("s1"); // the old hook still delivered
  expect(sb.file("watchdog.pid").text.split(" ")[0]).toBe(String(helper.pid));
  expect(() => process.kill(helper.pid, 0)).not.toThrow();
  expect(sb.helperProcesses().map((p) => p.pid)).toEqual([helper.pid]);
});

spec("BS-NEW-03", "a current hook retires a live 2.5.3 helper and starts its own in its place", { helper: true, env: quiet }, async (sb) => {
  const old = sb.legacy("2.5.3").start("cc-watchdog", { timeoutMs: 60_000 });
  await sb.waitFor(() => pidfile(sb)?.pid === old.pid, { what: "the 2.5.3 helper to claim watchdog.pid" });
  expect(pidfile(sb)?.version).toBe("2.5.3");

  const r = await sb.run("cc-status", { stdin: toolUse("s1") });
  expect(r.exitCode).toBe(0);

  // SIGTERM ends it at once through its own shutdown path (exit 0). Without the signal it would only
  // notice the lost pidfile at its next 5 s cycle, so a prompt exit is the signal's footprint.
  const gone = await Promise.race([old.done, Bun.sleep(3000).then(() => null)]);
  expect(gone).not.toBeNull();
  expect(gone!.exitCode).toBe(0);

  const now = await sb.waitFor(() => { const p = pidfile(sb); return p && p.pid !== old.pid && p.version === PLUGIN_VERSION ? p : null; }, { what: "the new helper to claim watchdog.pid" });
  expect(alive(now.pid)).toBe(true);
  expect(argsOf(now.pid)).toContain("cc-watchdog");
  expect(sb.helperProcesses().map((p) => p.pid)).toEqual([now.pid]);
});

spec("BS-NEW-3530", "2.5.3 reads a cursor the current engine wrote as the same files: `ino` stays the number it compares, `inoExact` rides along", async (sb) => {
  const reply = JSON.stringify({
    type: "assistant", sessionId: "s", requestId: "r-m1", timestamp: new Date(Date.now() - 3_600_000).toISOString(),
    message: { id: "m1", model: "claude-test-1", usage: { input_tokens: 2, output_tokens: 10, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 } },
  }) + "\n";
  const path = sb.write("~/.claude/projects/p/s.jsonl", reply);
  const entry = () => Object.entries(sb.file("activity-cursor.json").json<Record<string, object>>()).find(([p]) => p.endsWith("/p/s.jsonl"))![1];
  const exact = { inoExact: statSync(path, { bigint: true }).ino.toString(), offset: statSync(path).size };

  expect((await sb.run("reset")).exitCode).toBe(0);
  expect(entry()).toMatchObject(exact);
  expect((await sb.legacy("2.5.3").run("reset")).exitCode).toBe(0);
  // 2.5.3 keeps the entry it read when `prev.ino === st.ino` (inoExact and all); a file it took for new would
  // be written back as a fresh {ino, offset}, read again from 0 (NOM-353: a rollback must not re-count).
  expect(entry()).toMatchObject(exact);
});

spec("BS-NEW-09", "a pairing started by one version is completed by the other's helper, both ways", { paired: false }, async (sb) => {
  /** config.json is complete, its key is the phone's (it opens a blob the phone sealed), and `acks` acks went out. */
  const expectCompleted = async (acks: number) => {
    const config = sb.file("config.json");
    expect(config.mode).toBe("0600");
    expect(config.json()).toMatchObject({ url: sb.relay.url, pairingId: sb.phone.pairingId, e2eKeyB64: expect.any(String) });
    expect(config.json()).not.toHaveProperty("pcEphPrivB64");
    const blob = await sb.phone.seal({ hello: "from the phone" });
    expect(await crypto.openText(crypto.fromB64url(config.json().e2eKeyB64), blob)).toBe('{"hello":"from the phone"}');
    expect(sb.relay.find("POST /v1/cc/pair/ack")).toHaveLength(acks);
  };
  const old = sb.legacy("2.5.3");

  // 2.5.3 `pair` writes the pending config (PKCS#8 key inside); one sweep of the current helper completes it.
  expect((await old.run("pair")).exitCode).toBe(0);
  expect(sb.file("config.json").json()).toHaveProperty("pcEphPrivB64");
  await sb.phone.claim({ deviceName: "Phone A" });
  expect((await sb.helper.sweepOnce({ env: quiet })).exitCode).toBe(0);
  await expectCompleted(1);

  // The reverse: the current `pair` re-pairs, and a running 2.5.3 helper completes it (2.5.3 has no
  // --sweep-once, so it runs until the config is complete and is then stopped).
  expect((await sb.run("pair")).exitCode).toBe(0);
  expect(sb.file("config.json").json()).toHaveProperty("pcEphPrivB64");
  await sb.phone.claim({ deviceName: "Phone B" });
  const helper = old.start("cc-watchdog", { timeoutMs: 60_000 });
  await sb.waitFor(() => (sb.file("config.json").json().e2eKeyB64 ? true : null), { what: "the 2.5.3 helper to complete the pairing", timeoutMs: 15_000 });
  helper.kill("SIGTERM");
  await helper.done;
  await expectCompleted(2);
});

spec("BS-NEW-10", "outbox frames a TypeScript 2.5.4 hook left are sent byte for byte under their own version", async (sb) => {
  // Frames exactly as the 2.5.4 hook writes them (outbox.ts:562): one update, one done.
  const now = Date.now();
  const bodies: string[] = [];
  for (const [i, [sessionId, op, event, status]] of [["s1", "update", "PostToolUse", "working"], ["s2", "done", "Stop", "done"]].entries()) {
    const ts = now - 2000 + i * 1000;
    const blob = await sb.phone.seal({ status, title: "T", machine: TEST_PAIRING.machineName, label: "proj", sid: sessionId, pluginVersion: "2.5.4" });
    const body = { v: 2, sessionId, op, prio: 0, ts, blob };
    bodies.push(JSON.stringify(body));
    sb.write(`outbox/${ts}-4242-${i}.json`, { v: 1, sessionId, op, prio: 0, pairingId: TEST_PAIRING.pairingId, agent: "claude", event, version: "2.5.4", writtenAt: ts, body });
  }

  const r = await sb.helper.sweepOnce({ env: quiet });

  expect(r.exitCode).toBe(0);
  const posts = sb.relay.find("POST /v1/cc/event");
  expect(posts.map((p) => p.text).sort()).toEqual(bodies.sort());
  for (const p of posts) {
    expect(p.headers).toMatchObject({ "x-cc-version": "2.5.4", "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret });
    expect(p.headers).not.toHaveProperty("x-cc-role");
  }
  expect(sb.ls("outbox")).toEqual([]);
});

spec("BS-NEW-11", "2.5.3 session records: unknown keys keep their slot, a delivered done drops its debt key", async (sb) => {
  const old = sb.legacy("2.5.3");
  // Two sessions whose done POST failed under 2.5.3: each record carries the `donePending` debt.
  sb.relay.on("POST /v1/cc/event", { status: 500, json: { error: "down" } });
  for (const id of ["s1", "s2"]) {
    await old.run("cc-status", { stdin: { session_id: id, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" } });
    await old.run("cc-status", { stdin: { session_id: id, hook_event_name: "Stop", cwd: "/tmp/p", transcript_path: "" } });
    expect(sb.file(`sessions/${id}.json`).json()).toMatchObject({ pluginVersion: "2.5.3", op: "done", donePending: true });
  }
  sb.relay.on("POST /v1/cc/event", () => undefined); // the relay is back
  // s1 also carries a key this engine has never heard of, in the middle of the record, and is a minute
  // old (younger debts are left to the hook's own POST, WDB-21).
  const s1: [string, unknown][] = Object.entries(sb.file("sessions/s1.json").json()).map(([k, v]) => [k, k === "ts" ? Date.now() - 60_000 : v]);
  s1.splice(3, 0, ["fromAnotherVersion", { kept: [1, "two"] }]);
  sb.write("sessions/s1.json", Object.fromEntries(s1));

  // A current hook delivers s2's done again; one sweep pays s1's debt.
  expect((await sb.run("cc-status", { stdin: { session_id: "s2", hook_event_name: "Stop", cwd: "/tmp/p", transcript_path: "" } })).exitCode).toBe(0);
  expect((await sb.helper.sweepOnce({ env: quiet })).exitCode).toBe(0);

  const delivered = sb.relay.find("POST /v1/cc/event").filter((q) => q.status === 200 && q.json.op === "done").map((q) => q.json.sessionId);
  expect(delivered).toEqual(expect.arrayContaining(["s1", "s2"]));
  for (const id of ["s1", "s2"]) {
    const rec = sb.file(`sessions/${id}.json`);
    expect(rec.mode).toBe("0600");
    expect(rec.text).not.toContain("donePending"); // removed, never written as null or false
    expect(rec.json()).toMatchObject({ op: "done", sentDone: true });
  }
  // Every key s1 had, minus the debt, in the same order; anything new only after them.
  const kept = s1.map(([k]) => k).filter((k) => k !== "donePending");
  const after = sb.file("sessions/s1.json").json();
  expect(Object.keys(after).slice(0, kept.length)).toEqual(kept);
  expect(after.fromAnotherVersion).toEqual({ kept: [1, "two"] });
});

spec("BS-NEW-24", "downgrade: 2.5.3 works next to the newer helper, and after its reset runs its own", { helper: true, env: quiet }, async (sb) => {
  const helper = await sb.helper.start();
  const config = sb.file("config.json").text;
  const old = sb.legacy("2.5.3");

  expect((await old.run("cc-status", { stdin: toolUse("s1") })).exitCode).toBe(0);
  const s1 = sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === "s1");
  expect(s1.map((q) => [q.status, q.headers["x-cc-version"]])).toContainEqual([200, "2.5.3"]);
  expect(sb.file("config.json").text).toBe(config);
  expect(alive(helper.pid)).toBe(true);

  expect((await old.run("reset")).exitCode).toBe(0);
  const stopped = await Promise.race([helper.done, Bun.sleep(5000).then(() => null)]);
  expect(stopped).not.toBeNull(); // the newer helper is gone

  expect((await old.run("cc-status", { stdin: toolUse("s2") })).exitCode).toBe(0);
  const mine = await sb.waitFor(() => { const p = pidfile(sb); return p?.version === "2.5.3" ? p : null; }, { what: "a 2.5.3 helper to claim watchdog.pid" });
  expect(argsOf(mine.pid)).toContain(`${old.root}/dist/cc-watchdog.mjs`);
  expect(sb.helperProcesses().map((p) => p.pid)).toEqual([mine.pid]);
  expect(sb.file("config.json").text).toBe(config);
  expectJson(JSON.parse(config), sb.pairing);
});

// The current hold (Rust) reading the phone's answer from a TypeScript helper's LAN
// listener over the loopback: the sealed `answer-poll` wire is the only contract between the two processes.
// `entries` is declared because the 2.5.3 helper is not the current engine's `cc-watchdog`.
spec("BS-NEW-25", "a 2.5.3 helper's LAN listener hands the phone's answer to the current hold over the loopback", { entries: ["cc-permission"], timeoutMs: 60_000 }, async (sb) => {
  const helper = sb.legacy("2.5.3").start("cc-watchdog", { timeoutMs: 55_000 });
  try {
    await sb.waitFor(async () => sb.file("lan.json").exists && (await sb.phone.lan("ping").catch(() => ({ status: 0 }))).status === 200, { what: "the 2.5.3 LAN listener", timeoutMs: 20_000 });
    // The worker never answers: whatever reaches stdout came over the LAN.
    sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "pending" } });
    const hold = sb.start("cc-permission", {
      stdin: { session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" }, permission_mode: "default", transcript_path: sb.path("~/t.jsonl") },
      env: { NOMO_HOLD_POLL_MS: "1000" },
    });
    const post = (await sb.relay.waitFor("POST /v1/cc/decision")).json;
    await sb.relay.waitFor("GET /v1/cc/decision/:id");
    const answerBlob = await sb.phone.answer({ requestId: post.requestId, decision: "allow" });
    expect((await sb.phone.lan("answer", { requestId: post.requestId, answerBlob })).reply?.payload).toEqual({ ok: true });
    const r = await hold.done;

    expect(r.exitCode).toBe(0);
    expect(r.stdout).toBe('{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n');
    expect(sb.trace("answered", "permission-trace.log")).toEqual([expect.objectContaining({ match: true, outcome: "emitted", src: "lan" })]);
  } finally {
    helper.kill("SIGTERM");
    await helper.done;
  }
});
