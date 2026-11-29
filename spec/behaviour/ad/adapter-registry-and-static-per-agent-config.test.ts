// AD: Adapter registry and static per-agent config — agent literals on the wire, per-agent health hints.
import { expect } from "bun:test";
import { spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-AD-54", "a helper corrective keeps an unknown agent literal; an empty agent is a Claude row (no agent key)", async (sb) => {
  // Both rows owe the phone a done (donePending, past the 4 s grace): the sweep re-pays it with a REBUILT blob.
  const owed = { lastEvent: "done", sentDone: true, op: "done", donePending: true, ts: Date.now() - 60_000 };
  sb.record("z1", { agent: "zed", ...owed, title: "Z" });
  sb.record("e1", { agent: "", ...owed, title: "E" });
  await sb.helper.sweepOnce({ env: quiet });

  const blobOf = async (sid: string) => {
    const evs = sb.relay.events().filter((e) => e.sessionId === sid);
    expect(evs.map((e) => e.op)).toEqual(["done"]);
    return sb.phone.open(evs[0].blob);
  };
  expect(await blobOf("z1")).toMatchObject({ status: "done", title: "Z", agent: "zed" });
  const claude = await blobOf("e1");
  expect(claude).toMatchObject({ status: "done", title: "E" });
  expect(claude).not.toHaveProperty("agent");
});

spec("BS-AD-55", "status flags Codex hooks as not firing when a rollout is newer than last-hook-codex (or there is none), with the Codex hint", async (sb) => {
  // The status command prints the adapter's hint trimmed, after an arrow.
  const hint = "→ run /hooks in Codex to re-trust, or reinstall the plugin — known upstream bugs #16430/#30835";
  const status = async () => (await sb.run("status-cmd", { args: ["codex"] })).stdout;
  sb.codexRollout("x", [{ type: "session_meta", payload: { id: "x" } }]);

  // No stamp at all.
  expect(await status()).toContain(`\n              ${hint}\n`);
  // A stamp that lags the rollout by more than 10 minutes.
  sb.write("last-hook-codex", String(Date.now() - 60 * 60_000), { mode: 0o644 });
  expect(await status()).toContain(hint);
  // A fresh stamp: firing, no hint.
  sb.write("last-hook-codex", String(Date.now()), { mode: 0o644 });
  const firing = await status();
  expect(firing).not.toContain(hint);
  expect(firing).toMatch(/Hooks\s+firing · last/);
});
