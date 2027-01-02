// NEW (plugin 2.5.10): Muse Code's session logs in the activity summary, seen through the uploaded blob.
// Every line here is invented; only the field names are Muse Code's.
import { expect } from "bun:test";
import { appendFileSync, mkdirSync } from "node:fs";
import { dirname } from "node:path";
import { anHourAgo, spec } from "../../harness";

const T = anHourAgo() * 1000; // epoch microseconds, as Muse writes them

spec("BS-NEW-3091", "Muse Code: each request counts once, a subagent for its parent, a fork's copied prompts not at all; the rows travel in `more`", { entries: ["reset"] }, async (sb) => {
  let n = 0;
  const line = (payload_type: string, payload: object) => ({ schema_version: 1, id: `rec-${++n}`, recorded_at: T + n, payload_type, payload });
  const run = (event: object) => line("runtime.session", { kind: "run", run_id: "r", event });
  const started = () => line("session.started", {});
  const prompt = () => line("runtime.user_intent.accepted", { text: "a made-up secret prompt" });
  const counts = (i: number, o: number, c: number, r: number) => ({ input_tokens: i, output_tokens: o, cached_tokens: c, reasoning_tokens: r });
  const completed = (i: number, o: number, c: number, r: number) => run({ kind: "model_completed", model: "muse-test-1", usage: counts(i, o, c, r) });
  const attributed = (usage_id: string, requester_kind: string, usage_family = "provider") =>
    run({ kind: "goal_usage_attribution", record: { usage_id, usage_family, quantity: counts(50, 8, 20, 3), owner: { requester_kind } } });
  const log = (session: string, lines: object[], tail = "") => {
    const path = sb.path(`~/.local/share/muse/sessions/2027/01/01/${session}/session.jsonl`);
    mkdirSync(dirname(path), { recursive: true });
    appendFileSync(path, lines.map((l) => `${JSON.stringify(l)}\n`).join("") + tail);
  };
  const upload = async () => {
    expect((await sb.run("reset")).stdout).toContain("Sent your activity summary");
    return await sb.phone.open(sb.relay.find("POST /v1/cc/full").at(-1)!.json.blob);
  };

  log("s1", [
    started(), prompt(), completed(100, 30, 60, 10),
    attributed("u1", "main"), attributed("u2", "workflow"), // repeats of requests counted elsewhere
    attributed("u3", "reminder"), // Muse's own observer: nowhere else
    attributed("u4", "main", "compaction"), // `/compact`: nowhere else either, but for the next line
    run({ kind: "context_compaction_installed", summarizer_usage: counts(50, 8, 20, 3) }),
    run({ kind: "workflow_child_lifecycle", status: "usage", usage: counts(10, 2, 0, 0) }),
  ], '{"half a line');
  log("s1/subagent/c1", [prompt(), completed(10, 2, 0, 0)]);
  log("s2", [{ kind: "session.fork.turn" }, prompt(), started(), prompt(), completed(5, 1, 0, 0)]);
  const first = await upload();
  expect(first.days).toEqual([]); // an app before 2.5.10 reads `days` only: it shows nothing for Muse Code
  // Every token also has its quarter hour: they add up to the day, model by model.
  const quarters = (r: any) => r.u.map((_: unknown, at: number) => r.q.filter((q: number[]) => q[1] === at).reduce((sum: number[], q: number[]) => sum.map((n, i) => n + q[i + 2]!), [0, 0, 0, 0, 0]));
  const sums = (r: any) => r.u.map((u: any) => [u.i, u.o, u.cw, u.cr, u.r ?? 0]);
  expect(quarters(first.more[0])).toEqual(sums(first.more[0]));
  expect(first.more.map(({ q, ...row }: any) => row)).toEqual([{
    d: expect.any(String), a: "muse", s: 2, t: 2, b: expect.any(String),
    u: [{ m: "muse-test-1", i: 55, o: 23, cw: 0, cr: 60, r: 10 }, { m: "unknown", i: 60, o: 10, cw: 0, cr: 40, r: 6 }],
  }]);
  expect(JSON.stringify(first)).not.toContain("secret");

  // A resumed session: one more `session.started` in the same log, read from where the last scan stopped.
  log("s2", [prompt(), started(), prompt(), completed(1, 1, 0, 0)]);
  const [row] = (await upload()).more;
  expect(quarters(row)).toEqual(sums(row));
  expect([row.s, row.t, row.u[0].i, row.u[0].o]).toEqual([2, 4, 56, 24]);
});
