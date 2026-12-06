// NEW (NOM-264): a bridge that starts but does not answer the plugin's hello in time (15 s: a cold start on a
// loaded machine) is killed, as every wedged request is. The plugin used to read that as "not paired" and
// return no hooks, so this OpenCode got no Nomo until it was restarted, although the machine is paired. A
// hello that TIMED OUT keeps the instance attached: the bridge is started again and the next events reach
// it. A bridge that answers unpaired, refuses the protocol or dies before answering (no engine here) still
// leaves the instance inert (BS-AG-708, v2.test.ts).
import { expect } from "bun:test";
import { join } from "node:path";
import { spec } from "../../harness";

spec("BS-NEW-2644", "a bridge that misses the hello deadline is restarted and the instance stays attached: the next events are sent through the new bridge", { timeoutMs: 60_000 }, async (sb) => {
  const log = join(sb.root, "tmp", "standin.log");
  const first = join(sb.root, "tmp", "standin.started");
  // First start: reads everything and answers nothing. Every later start: a paired bridge that delivers.
  const script = sb.write(join(sb.root, "tmp", "standin.mjs"), `
    import { appendFileSync, existsSync, writeFileSync } from "node:fs";
    const silent = !existsSync(${JSON.stringify(first)});
    writeFileSync(${JSON.stringify(first)}, "");
    appendFileSync(${JSON.stringify(log)}, silent ? "start silent\\n" : "start\\n");
    let buf = "";
    process.stdin.on("data", (d) => {
      buf += d;
      for (let nl = buf.indexOf("\\n"); nl >= 0; nl = buf.indexOf("\\n")) {
        const m = JSON.parse(buf.slice(0, nl)); buf = buf.slice(nl + 1);
        appendFileSync(${JSON.stringify(log)}, (m.type === "send" ? "send " + m.frame.op : m.type) + "\\n");
        if (silent) continue;
        if (m.type === "hello") process.stdout.write(JSON.stringify({ id: m.id, proto: 1, paired: true, version: "9.9.9" }) + "\\n");
        else if (m.type === "send") process.stdout.write(JSON.stringify({ id: m.id, delivered: true, sealed: true }) + "\\n");
      }
    });
    process.stdin.on("end", () => process.exit(0));
  `);
  const standin = sb.write(join(sb.root, "tmp", "standin"), `#!/bin/sh\nexec "${join(sb.binDir, "bun")}" "${script}"\n`, { mode: 0o755 });
  const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
  const { calls } = await sb.opencode({
    mode: "v1", client: {},
    steps: [
      ev("session.created", { info: { id: "ses_2644", title: "W" } }),
      ev("session.status", { sessionID: "ses_2644", status: { type: "busy" } }),
      { waitText: [log, "send start"] },
    ],
  }, { env: { NOMO_TEST_OPENCODE_BRIDGE: standin } });

  const init = calls.find((c) => c.call === "init");
  expect(init?.hookKeys.length).toBeGreaterThan(0);
  const seen = sb.file(log).text.split("\n").filter(Boolean);
  expect(seen.slice(0, 4)).toEqual(["start silent", "hello", "start", "hello"]);
  expect(seen).toContain("send start");
});
