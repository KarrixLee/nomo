// HD: approvalsCommand — `off | on | status`, the local switch that pauses remote approvals.
import { expect } from "bun:test";
import { rustBinary, spec } from "../../harness";

const NOMO = process.platform === "win32" ? "npx nomo-ai" : "nomo"; // as a person types it

spec("BS-HD-02", "off / status / on / status toggle the no-hold flag with the exact sentences", { paired: false }, async (sb) => {
  for (const entry of ["cc-permission", "codex-permission"]) {
    const off = await sb.run(entry, { args: ["off"] });
    expect(off.stdout).toBe("Remote approvals are OFF for this computer — permission prompts will appear in the terminal as usual (your phone is not asked). The Nomo app shows the change within seconds while a session is working, otherwise with the next activity.\n");
    expect(sb.file("no-hold")).toMatchObject({ mode: "0600", size: 0 });
    expect((await sb.run(entry, { args: ["status"] })).stdout).toBe(`Remote approvals: OFF (paused locally) — permission prompts appear in the terminal. Run \`${NOMO} approvals on\` to resume.\n`);

    const on = await sb.run(entry, { args: ["on"] });
    expect(on.stdout).toBe("Remote approvals are ON for this computer — when a session is on your phone's Live Activity, its permission prompts are sent to the phone to Allow or Deny. The Nomo app shows the change within seconds while a session is working, otherwise with the next activity.\n");
    expect(sb.file("no-hold").exists).toBe(false);
    expect((await sb.run(entry, { args: ["status"] })).stdout).toBe(`Remote approvals: ON — permission prompts for phone-attached sessions are sent to your phone. Run \`${NOMO} approvals off\` to pause them here.\n`);
  }
  // `on` when already on is fine too.
  expect((await sb.run("cc-permission", { args: ["on"] })).exitCode).toBe(0);
  expect(sb.runs.every((r) => r.exitCode === 0)).toBe(true);
  // `approvals` typed at the engine itself: the same switch, and a typo is refused instead of waiting for a hook.
  const typed = (...args: string[]) => sb.exec([rustBinary()!, "approvals", ...args]);
  expect((await typed("off")).stdout).toContain("Remote approvals are OFF");
  expect(sb.file("no-hold").exists).toBe(true);
  expect((await typed()).stdout).toContain("Remote approvals: OFF");
  expect((await typed("on")).stdout).toContain("Remote approvals are ON");
  expect(sb.file("no-hold").exists).toBe(false);
  const typo = await typed("of");
  expect([typo.exitCode, typo.stdout]).toEqual([2, ""]);
  expect(typo.stderr).toStartWith("usage: nomo approvals [on|off|status]");
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-NEW-3128", "a running helper tells the relay of a flip once, with a working session's own beat; a finished one sends nothing", { env: { NOMO_OUTBOX: "0" }, timeoutMs: 60_000 }, async (sb) => {
  sb.record("s1", { agent: "claude", title: "T", turnStartedAt: 1_700_000_000, blob: await sb.phone.seal({ status: "working", title: "T" }) });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence,usage", NOMO_POLL_MS: "100" } });
  const posts = () => sb.relay.find("POST /v1/cc/event");
  await sb.waitFor(() => posts().length === 1, { what: "the greet", timeoutMs: 20_000 });
  for (const [n, word] of [[2, "off"], [3, "on"]] as const) {
    await sb.run("cc-permission", { args: [word] });
    await sb.waitFor(() => posts().length >= n, { what: `${word} at the relay`, timeoutMs: 10_000 });
    await Bun.sleep(500);
    expect(posts()).toHaveLength(n);
    expect(posts().at(-1)!.headers["x-cc-approvals"]).toBe(word);
    expect(posts().at(-1)!.json).toMatchObject({ sessionId: "s1", op: "update", prio: 0, blob: posts()[0]!.json.blob });
  }
  sb.record("s1", { agent: "claude", title: "T", op: "done", lastEvent: "done", sentDone: true });
  await sb.run("cc-permission", { args: ["off"] });
  await Bun.sleep(1000);
  expect(posts()).toHaveLength(3);
});
