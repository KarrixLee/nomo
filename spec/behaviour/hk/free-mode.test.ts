// HK: Free mode (tier marker) — a fresh `free-mode` stamp keeps sessions local; only an "entitlement
// suspended" 403 sets it and only a 2xx clears it.
import { expect } from "bun:test";
import { expectRecentMs, spec } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };
const hook = (session_id: string, hook_event_name: string) => ({ session_id, hook_event_name, prompt: "hi", cwd: "/tmp/p", transcript_path: "" });

spec("BS-HK-54", "a fresh free-mode marker tracks sessions locally and posts nothing; expired or future-dated means Pro", opts, async (sb) => {
  sb.write("free-mode", String(Date.now() - 1000));
  await sb.run("cc-status", { stdin: hook("s1", "UserPromptSubmit") });
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ op: "update", lastEvent: "working" });
  await sb.run("cc-status", { stdin: hook("s1", "Stop") });
  const done = sb.file("sessions/s1.json").json();
  expect(done).toMatchObject({ op: "done", sentDone: true });
  expect(done).not.toHaveProperty("donePending"); // nothing is owed to a relay that refuses it
  expect(sb.relay.requests).toEqual([]);

  for (const at of [Date.now() - 900_001, Date.now() + 60_000]) {
    sb.write("free-mode", String(at));
    await sb.run("cc-status", { stdin: hook("s2", "UserPromptSubmit") });
  }
  expect(sb.relay.events()).toHaveLength(2);
});

spec("BS-HK-55", "an entitlement-suspended 403 marks free mode (no gone strike); another 403 does not; a 2xx clears it", opts, async (sb) => {
  sb.relay.on("POST /v1/cc/event", { status: 403, json: { error: "forbidden" } });
  await sb.run("cc-status", { stdin: hook("s1", "UserPromptSubmit") });
  expect(sb.file("free-mode").exists).toBe(false);

  const t0 = Date.now();
  sb.relay.on("POST /v1/cc/event", { status: 403, json: { error: "entitlement suspended" } });
  await sb.run("cc-status", { stdin: hook("s1", "UserPromptSubmit") });
  expectRecentMs(Number(sb.file("free-mode").text), t0);
  expect(sb.file("gone-strikes").exists).toBe(false);

  // Once the marker has aged out the hook sends again, and the relay's 2xx removes it.
  sb.write("free-mode", String(Date.now() - 900_001));
  sb.relay.on("POST /v1/cc/event", () => undefined);
  await sb.run("cc-status", { stdin: hook("s1", "UserPromptSubmit") });
  expect(sb.relay.find("POST /v1/cc/event").at(-1)!.status).toBe(200);
  expect(sb.file("free-mode").exists).toBe(false);
});
