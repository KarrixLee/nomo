// AG: Devin approval: lifecycle guard (src/core/devin-approval.ts) — nothing that pairs, unpairs, resets,
// uninstalls or touches Nomo's state is ever approved by a session grant.
import { expect } from "bun:test";
import { spec } from "../../harness";

const S0 = { env: { DEVIN_PROJECT_DIR: "/tmp/proj/api", NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100" } };
const ID = "brawny-shirt";
const APPROVE = '{"decision":"approve"}\n';
const exec = (tool_input: Record<string, unknown>) => ({ hook_event_name: "PermissionRequest", session_id: ID, prompt_id: "p1", tool_name: "exec", tool_input });

spec("BS-AG-256", "an exact or name grant never approves a Nomo lifecycle command: each one reaches the phone", { ...S0, entries: ["devin-approve"] }, async (sb) => {
  const lifecycle = [
    "nomo pair", "bunx nomo-ai@latest pair", "nomo 'pair'", "NOMO p\\air", "nomo-ai --uninstall",
    "rm ~/.config/cc-status/config.json", "touch ~/.config/cc-status/no-hold", "devin plugins remove KarrixLee/nomo",
    "cat ~/.nomo/plugin/x", "sh hook-shim.sh reset", "node pair.mjs",
  ];
  sb.write(`sessions/${ID}.devin-allow`, [
    ...lifecycle.map((exact) => ({ tool: "shell", exact })),
    { tool: "shell", prefix: "touch" }, { tool: "shell", prefix: "cat" }, { tool: "shell", prefix: "nomo" },
  ]);
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "expired" } });
  for (const command of lifecycle) {
    const r = await sb.run("devin-approve", { stdin: exec({ command }) });
    expect([command, r.stdout]).toEqual([command, ""]);
  }
  expect(sb.relay.find("POST /v1/cc/decision").map((p) => p.json.sessionId)).toEqual(lifecycle.map(() => ID));
});

spec("BS-AG-257", "a name grant covers only a plain command with command/workdir keys and no glob or workdir; an exact grant honours workdir", S0, async (sb) => {
  sb.write(`sessions/${ID}.devin-allow`, [
    { tool: "shell", prefix: "touch" }, { tool: "shell", prefix: "cat" }, { tool: "shell", prefix: "ls" }, { tool: "shell", exact: "touch no-hold" },
  ]);
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "expired" } });
  const asks = [
    { command: "cat ~/.config/cc-*/config.json" },
    { command: "touch no-hold", workdir: "~/.config/cc-status" },
    { command: "touch b.txt", env: { HOME: "/tmp" } },
  ];
  for (const input of asks) {
    const r = await sb.run("devin-approve", { stdin: exec(input) });
    expect([input, r.stdout]).toEqual([input, ""]);
  }
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(asks.length);

  const before = sb.relay.requests.length;
  for (const input of [{ command: "touch b.txt" }, { command: "touch no-hold", workdir: "/w/api" }]) {
    const r = await sb.run("devin-approve", { stdin: exec(input) });
    expect([input, r.stdout]).toEqual([input, APPROVE]);
  }
  expect(sb.relay.requests).toHaveLength(before);
});
