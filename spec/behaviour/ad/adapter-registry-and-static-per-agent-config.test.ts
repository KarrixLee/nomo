// AD: Adapter registry and static per-agent config — agent literals on the wire, per-agent health hints.
import { expect } from "bun:test";
import { spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

spec("BS-AD-54", "a helper corrective keeps an unknown agent literal; an empty agent is a Claude row (no agent key)", async (sb) => {
  // Both rows owe the phone a done (donePending, past the 4 s grace): the sweep re-pays it with a REBUILT blob.
  const owed = { lastEvent: "done", sentDone: true, op: "done", donePending: true, ts: Date.now() - 60_000 };
  sb.record("z1", { agent: "zed", ...owed, title: "Z" });
  sb.record("e1", { agent: "", ...owed, title: "E" });
  // The relay holds both rows (their starts landed): a row it lacks is re-introduced first (D78, BS-WDB-410).
  for (const id of ["z1", "e1"]) sb.relay.sessions.set(id, { lastTs: owed.ts - 60_000, ended: false });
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

spec("BS-AD-56", "one agent rule everywhere: a missing, empty or non-string agent is claude — presence names claude, and the LAN state frame asks Claude Code's own session file", async (sb) => {
  const blob = await sb.phone.seal({ status: "working", title: "T" });
  const ts = Date.now() - 2000;
  const rows: [string, unknown][] = [["none", undefined], ["empty", ""], ["num", 7]];
  for (const [id, agent] of rows) {
    const pid = sb.liveProcess().pid; // one process per row: Claude Code's file is keyed by pid
    sb.record(id, { pid, ts, blob, lastEvent: "working", op: "update", ...(agent === undefined ? {} : { agent }) });
    sb.write(`~/.claude/sessions/${pid}.json`, { pid, sessionId: id, startedAt: Date.now(), status: "busy", statusUpdatedAt: Date.now() });
  }
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity", NOMO_POLL_MS: "100" } });

  // Presence: every row is one coding claude (the worker refuses an agent it does not know).
  const presence = await sb.relay.waitFor("POST /v1/cc/presence");
  expect(presence.json).toMatchObject({ coding: ["claude"], waiting: false, agent: "claude" });

  // LAN state: each row reads Claude Code's file (why work+cc) and carries no agent key, as a claude row does.
  await sb.waitFor(async () => sb.file("lan.json").exists && (await sb.phone.lan("ping")).status === 200, { what: "the LAN listener" });
  const state = await sb.waitFor(async () => {
    const s = (await sb.phone.lan("state", { sinceSeq: 0, waitMs: 0 })).reply?.payload;
    return s?.sessions?.length === rows.length ? s : null;
  }, { what: "all three rows in the state map" });
  for (const s of state.sessions) expect({ id: s.sessionId, why: s.why, agent: s.agent }).toEqual({ id: s.sessionId, why: "work+cc", agent: undefined });
});
