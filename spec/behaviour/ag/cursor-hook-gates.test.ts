// AG: Hook gates and their order (runCursorHook) — host check, stamp, ids, background agents, pairing, row lookup.
import { expect } from "bun:test";
import { spec } from "../../harness";

const C = "c0ffee00-aaaa-4bbb-8ccc-000000000001";
const base = { cursor_version: "2026.08.11", conversation_id: C, generation_id: "G1", model: "claude-4.5-sonnet", workspace_roots: ["/tmp/x/api"], user_email: "someone@example.com" };
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ ...base, hook_event_name, ...extra });
const PROMPT = ev("beforeSubmitPrompt", { prompt: "Fix the flaky retry test" });

spec("BS-AG-112", "unpaired, the hook still writes its liveness stamp (epoch ms, no newline) and nothing else", { paired: false }, async (sb) => {
  const t0 = Date.now();
  const r = await sb.run("cursor-status", { stdin: PROMPT });
  const t1 = Date.now();

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  const stamp = sb.file("last-hook-cursor").text;
  expect(stamp).toMatch(/^\d+$/);
  expect(Number(stamp)).toBeGreaterThanOrEqual(t0);
  expect(Number(stamp)).toBeLessThanOrEqual(t1);
  expect(sb.ls("sessions")).toEqual([]); // the sandbox pre-creates the dir; nothing goes in it
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-113", "sessionStart is stamp-only: no row, no request", async (sb) => {
  const r = await sb.run("cursor-status", { stdin: ev("sessionStart", { is_background_agent: false }) });

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(sb.file("last-hook-cursor").text).toMatch(/^\d+$/);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-123", "conversation_id keys the row; a differing session_id on later events lands on the same row", async (sb) => {
  await sb.run("cursor-status", { stdin: { ...PROMPT, session_id: "S" } });
  expect(sb.relay.events().map((e) => [e.sessionId, e.op])).toEqual([[C, "start"]]);
  expect(sb.file("sessions/S.json").exists).toBe(false);

  await sb.run("cursor-status", { stdin: ev("stop", { status: "completed" }) });
  await sb.run("cursor-status", { stdin: ev("sessionEnd", { session_id: "other", reason: "user_close" }) });
  expect(sb.relay.events().map((e) => [e.sessionId, e.op])).toEqual([[C, "start"], [C, "done"], [C, "end"]]);
  expect(sb.ls("sessions")).toEqual([]);
});

spec("BS-AG-124", "CURSOR_VERSION in the env (even empty) passes the host check; camelCase ids and a nameless payload work by shape", async (sb) => {
  const prompt = { conversationId: "v1", generationId: "G1", prompt: "Hello there Cursor", model_id: "gpt-x", workspace_roots: ["/tmp/v/app"] };
  await sb.run("cursor-status", { stdin: prompt, env: { CURSOR_VERSION: "2026.08.11" } });
  const [start] = sb.relay.events();
  expect(start).toMatchObject({ sessionId: "v1", op: "start" });
  expect(await sb.phone.open(start.blob)).toMatchObject({ title: "Hello there Cursor", model: "gpt-x", label: "app" });
  expect(sb.file("sessions/v1.json").json().origin.hook_event_name).toBe("prompt");

  await sb.run("cursor-status", { stdin: { sessionId: "v1", status: "completed" }, env: { CURSOR_VERSION: "2026.08.11" } });
  expect(sb.relay.events()[1]).toMatchObject({ sessionId: "v1", op: "done" });

  await sb.run("cursor-status", { stdin: { ...prompt, conversationId: "v2" }, env: { CURSOR_VERSION: "" } });
  expect(sb.relay.events()[2]).toMatchObject({ sessionId: "v2", op: "start" });
});

spec("BS-AG-125", "unsafe ids and unknown events: no request, no file — but the stamp is still written", async (sb) => {
  const payloads = [
    ev("beforeSubmitPrompt", { prompt: "x", conversation_id: "../../etc/passwd" }),
    ev("beforeSubmitPrompt", { prompt: "x", conversation_id: ".hidden" }),
    ev("beforeSubmitPrompt", { prompt: "x", conversation_id: "a".repeat(129) }),
    ev("beforeSubmitPrompt", { prompt: "x", conversation_id: 42 }),
    ev("preToolUse", { tool_name: "Shell" }),
    // The shell gate belongs to `cursor-approve` (the opt-in phone gate, NOM-289): the status hook ignores it.
    ev("beforeShellExecution", { command: "rm -rf build" }),
  ];
  const before = sb.ls();
  for (const stdin of payloads) {
    sb.write("last-hook-cursor", "0");
    const r = await sb.run("cursor-status", { stdin });
    expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
    expect(sb.file("last-hook-cursor").text).toMatch(/^[1-9]\d+$/);
  }
  expect(sb.relay.requests).toEqual([]);
  expect(sb.ls("sessions")).toEqual([]);
  expect(sb.ls()).toEqual([...before, "last-hook-cursor"].sort());
});

spec("BS-AG-126", "a background agent is marked ignored (even unpaired) and its later flagless events never mint a row", { paired: false }, async (sb) => {
  await sb.run("cursor-status", { stdin: ev("sessionStart", { is_background_agent: true }) });
  const marker = sb.file(`cursor-ignored/${C}`);
  expect([marker.exists, marker.size, marker.mode]).toEqual([true, 0, "0600"]);

  sb.write("config.json", sb.pairing);
  await sb.run("cursor-status", { stdin: PROMPT });
  await sb.run("cursor-status", { stdin: ev("stop", { status: "completed" }) });
  expect(sb.relay.requests).toEqual([]);
  expect(sb.ls("sessions")).toEqual([]);

  await sb.run("cursor-status", { stdin: { ...PROMPT, conversation_id: "fg" } });
  expect(sb.relay.events().map((e) => [e.sessionId, e.op])).toEqual([["fg", "start"]]);
});

spec("BS-AG-128", "a record another agent wrote under the same id is left byte-identical", async (sb) => {
  await sb.run("cursor-status", { stdin: PROMPT });
  const path = `sessions/${C}.json`;
  sb.write(path, JSON.stringify({ ...sb.file(path).json(), agent: "codex" }));
  const bytes = sb.file(path).text;

  await sb.run("cursor-status", { stdin: ev("stop", { status: "completed" }) });
  expect(sb.relay.events()).toHaveLength(1);
  expect(sb.file(path).text).toBe(bytes);
});
