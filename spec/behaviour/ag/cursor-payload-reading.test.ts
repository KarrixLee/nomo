// AG: Payload reading (Cursor) — event names, ids, cwd/label, machine, transcript.
import { expect } from "bun:test";
import { hostname } from "node:os";
import { spec } from "../../harness";

const C = "c0ffee00-aaaa-4bbb-8ccc-000000000001";
const base = { cursor_version: "2026.08.11", conversation_id: C, generation_id: "G1", model: "claude-4.5-sonnet", workspace_roots: ["/tmp/x/api"], user_email: "someone@example.com" };
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ ...base, hook_event_name, ...extra });

spec("BS-AG-114", "a first prompt creates a 0600 Cursor row and posts one sealed start", async (sb) => {
  const r = await sb.run("cursor-status", { stdin: ev("beforeSubmitPrompt", { prompt: "Fix the flaky retry test" }) });

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  const events = sb.relay.events();
  expect(events).toHaveLength(1);
  const { v, sessionId, op, prio, ts, blob } = events[0];
  expect([v, sessionId, op, prio, typeof ts]).toEqual([2, C, "start", 0, "number"]);
  expect(await sb.phone.open(blob)).toMatchObject({
    status: "working", title: "Fix the flaky retry test", agent: "cursor", label: "api", model: "claude-4.5-sonnet", machine: "Test Mac",
  });
  const rec = sb.file(`sessions/${C}.json`);
  expect(rec.mode).toBe("0600");
  expect(rec.json()).toMatchObject({
    agent: "cursor", turnId: "G1", lastEvent: "sessionStart", title: "Fix the flaky retry test", lastEnvTs: ts,
  });
});

spec("BS-AG-138", "machine from config (else the hostname), label from cwd, transcript and sessionStartedAt on the record", { machineName: "desk" }, async (sb) => {
  const { workspace_roots: _, ...noRoots } = ev("beforeSubmitPrompt", { prompt: "go", cwd: "/tmp/y/proj", transcript_path: "/tmp/t.jsonl" });
  const t0 = Date.now();
  await sb.run("cursor-status", { stdin: noRoots });
  const t1 = Date.now();

  expect(await sb.phone.open(sb.relay.events()[0].blob)).toMatchObject({ machine: "desk", label: "proj" });
  const rec = sb.file(`sessions/${C}.json`).json();
  expect(rec.transcript).toBe("/tmp/t.jsonl");
  expect(rec.sessionStartedAt).toBeGreaterThanOrEqual(t0);
  expect(rec.sessionStartedAt).toBeLessThanOrEqual(t1);

  // No machineName in config.json: the hostname without `.local`.
  const { machineName: __, ...noName } = sb.pairing;
  sb.write("config.json", noName);
  await sb.run("cursor-status", { stdin: { ...noRoots, conversation_id: "other" } });
  expect((await sb.phone.open(sb.relay.events()[1].blob)).machine).toBe(hostname().replace(/\.local$/, ""));
});
