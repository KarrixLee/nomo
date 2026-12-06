// AG: Legacy notify wrapper: plugin/scripts/notify-chain.sh (≤1.7.8 Codex configs). Engine-independent shell.
import { expect } from "bun:test";
import { join } from "node:path";
import { PLUGIN, spec } from "../../harness";
import { recorder } from "./launch-kit";

spec("BS-AG-30", "the legacy wrapper runs the bundle on PATH bun with the payload (no fence flags) and still runs the chained program", async (sb) => {
  const bun = recorder(sb, "rt", "bun");
  const prev = recorder(sb, "rt", "prev-notify");
  const mjs = join(sb.root, "old", "dist", "codex-notify.mjs");
  const payload = '{"type":"agent-turn-complete"}';
  const r = await sb.exec([join(PLUGIN, "scripts", "notify-chain.sh"), mjs, "--", "prev-notify", payload], { env: { PATH: `${bun.dir}:/usr/bin:/bin` } });

  expect([r.exitCode, r.stdout, r.stderr]).toEqual([0, "", ""]);
  expect(prev.calls().map((c) => c.argv)).toEqual([[payload]]);
  const calls = await sb.waitFor(() => (bun.calls().length ? bun.calls() : null), { what: "the background bun run" });
  expect(calls.map((c) => c.argv)).toEqual([[mjs, payload]]);
});
