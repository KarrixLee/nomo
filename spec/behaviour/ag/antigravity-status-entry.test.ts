// AG: Antigravity status entry (src/entries/antigravity-status.ts) — the hard cap, and what reaches
// Antigravity of the entry's stdout (BS-AG-171 is cited first by the EPIPE-safe write row; it drives the
// wrapper with stub bundles, since the wrapper is the reader that line goes to).
import { expect } from "bun:test";
import { existsSync } from "node:fs";
import { basename, join } from "node:path";
import { rustBinary, spec } from "../../harness";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const TERMINATE = '{"terminationBehavior":"terminate"}';

spec("BS-AG-185", "a relay that never answers cannot keep the entry past its hard cap", { entries: ["antigravity-status"], env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  sb.relay.on("POST /v1/cc/event", { hang: true });
  const r = await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: { conversationId: CONV, workspacePaths: ["/w/proj"] }, timeoutMs: 15_000 });

  expect(r.timedOut).toBe(false);
  expect(r.exitCode).toBe(0);
  expect(r.ms).toBeLessThan(4_000 + 2_000); // the 4 s cap plus a runtime start
});

spec("BS-AG-171", "with a stop pending, the wrapper passes through only the exact terminate line, whatever the bundle does", async (sb) => {
  const root = sb.pluginCopy();
  const hook = join(root, "scripts/antigravity-hook.sh");
  const bin = join(root, "bin", basename(rustBinary(root)));
  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });
  const stubs: [string, string][] = [
    [`printf '%s\\n' '${TERMINATE}'`, `${TERMINATE}\n`],          // (a)
    [":", "{}\n"],                                                // (b) nothing
    ["echo garbage", "{}\n"],                                     // (c)
    [`echo noise; printf '%s\\n' '${TERMINATE}'`, "{}\n"],        // (d) two lines, noise first
    [`printf '%s\\n' '${TERMINATE}'; exit 3`, `${TERMINATE}\n`],  // (e)
    ["kill -9 $$", "{}\n"],                                       // (f)
  ];
  for (const [body, want] of stubs) {
    sb.write(join(root, "scripts/run.sh"), `#!/bin/sh\n${body}\n`, { mode: 0o755 });
    // Under rust the wrapper starts the copy's engine binary instead (plan 4.1): the same stub stands in.
    if (existsSync(bin)) sb.write(bin, `#!/bin/sh\n${body}\n`, { mode: 0o755 });
    const r = await sb.exec([hook, "PostInvocation"], { stdin: { conversationId: CONV } });
    expect([body, r.exitCode, r.stdout]).toEqual([body, 0, want]);
  }
});
