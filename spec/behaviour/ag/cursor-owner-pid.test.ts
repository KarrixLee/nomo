// AG: Owner pid (Cursor) — the CLI or app process that owns the chat, else the always-alive pid 1.
import { expect } from "bun:test";
import { mkdirSync, symlinkSync } from "node:fs";
import { dirname } from "node:path";
import { spec, type Sandbox } from "../../harness";

const C = "c0ffee00-aaaa-4bbb-8ccc-000000000001";
const base = { cursor_version: "2026.08.11", conversation_id: C, generation_id: "G1", model: "claude-4.5-sonnet", workspace_roots: ["/tmp/x/api"], user_email: "someone@example.com" };
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ ...base, hook_event_name, ...extra });
const rec = (sb: Sandbox, id = C) => sb.file(`sessions/${id}.json`).json();

/** 14 plain shells above the hook: deeper than the 12-step ancestor walk, so whatever launched the test
 *  runner (a Cursor terminal included) can never be seen. */
const PLAIN_SHELLS = Array.from({ length: 14 }, () => "-zsh");

spec("BS-AG-131", "no Cursor ancestor → pid 1 with ownerCheckedAt; a prompt retries only after 10 min; tool and stop never do", async (sb) => {
  const prompt = (extra: Record<string, unknown> = {}) => sb.run("cursor-status", { stdin: ev("beforeSubmitPrompt", { prompt: "go", ...extra }), parentArgv: PLAIN_SHELLS });
  const t0 = Date.now();
  await prompt();
  const first = rec(sb);
  expect(first.pid).toBe(1);
  expect(first.ownerCheckedAt).toBeGreaterThanOrEqual(t0);
  expect(first.ownerCheckedAt).toBeLessThanOrEqual(Date.now());

  await prompt({ generation_id: "G2" });
  expect(rec(sb).ownerCheckedAt).toBe(first.ownerCheckedAt);

  const stale = Date.now() - 600_001;
  sb.write(`sessions/${C}.json`, { ...rec(sb), ownerCheckedAt: stale });
  const t1 = Date.now();
  await prompt({ generation_id: "G3" });
  const retried = rec(sb).ownerCheckedAt;
  expect(retried).toBeGreaterThanOrEqual(t1);

  sb.write(`sessions/${C}.json`, { ...rec(sb), ts: Date.now() - 16_000 });
  await sb.run("cursor-status", { stdin: ev("postToolUse", { generation_id: "G3", tool_name: "Shell" }), parentArgv: PLAIN_SHELLS });
  await sb.run("cursor-status", { stdin: ev("stop", { generation_id: "G3", status: "completed" }), parentArgv: PLAIN_SHELLS });
  expect(sb.relay.events().map((e) => e.op)).toEqual(["start", "update", "update", "update", "done"]);
  expect(rec(sb)).toMatchObject({ pid: 1, ownerCheckedAt: retried });
});

spec("BS-AG-132", "the nearest cursor-agent executable owns the row (by basename, versions path, or an `agent` resolving under cursor-agent)", async (sb) => {
  // A real `agent` file under a cursor-agent install, reached through a symlink.
  const real = sb.path("~/.local/share/cursor-agent/versions/2026.08.11/agent");
  sb.write(real, "#!/bin/sh\n", { mode: 0o755 });
  const link = sb.path("~/.local/bin/agent");
  mkdirSync(dirname(link), { recursive: true });
  symlinkSync(real, link);

  const owners: [string, string][] = [
    ["cli", `${sb.path("~/.local/bin")}/cursor-agent --print`],
    ["versions", "/x/cursor-agent/versions/1/node /x/cursor-agent/versions/1/index.js"],
    ["agent", `${link} chat`],
  ];
  for (const [id, parent] of owners) {
    const r = await sb.run("cursor-status", { stdin: ev("beforeSubmitPrompt", { conversation_id: id, prompt: "go" }), parentArgv: parent });
    const row = rec(sb, id);
    expect([id, row.pid]).toEqual([id, r.pid]); // r.pid is the parent process the entry ran under
    expect(row).not.toHaveProperty("ownerCheckedAt");
  }

  await sb.run("cursor-status", { stdin: ev("beforeSubmitPrompt", { conversation_id: "vim", prompt: "go" }), parentArgv: [...PLAIN_SHELLS, "vim notes.txt"] });
  expect(rec(sb, "vim").pid).toBe(1);
});
