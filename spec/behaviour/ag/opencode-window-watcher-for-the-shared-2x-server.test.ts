// AG: OpenCode window watcher for the shared 2.x server, NOM-214 (src/opencode/plugin.ts, src/opencode/v2.ts) —
// the built plugin driven by opencode-driver.mjs with `serve` in its argv. `lsof` is the one program the plugin
// runs by name here, so a PATH stand-in feeds it the socket table. Waits on the real 10 s poll (no seam).
import { expect } from "bun:test";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec, type Env, type Sandbox } from "../../harness";

const DRIVER = join(import.meta.dir, "opencode-driver.mjs");
let seq = 0;
/** Run one OpenCode scenario (see opencode-driver.mjs) and return its exit and the host calls it logged. */
async function oc(sb: Sandbox, scenario: Record<string, unknown>, opts: { env?: Env; argv?: string[] } = {}) {
  const n = ++seq;
  const dir = join(sb.root, "tmp");
  const log = join(dir, `oc-${n}.calls.jsonl`);
  const directory = join(sb.root, "work", "api");
  mkdirSync(directory, { recursive: true });
  sb.write(join(dir, `oc-${n}.json`), { dist: join(PLUGIN, "dist", "opencode.js"), log, directory, ...scenario });
  const r = await sb.exec([process.execPath, DRIVER, join(dir, `oc-${n}.json`), ...(opts.argv ?? [])], { env: { BUN_RUNTIME_TRANSPILER_CACHE_PATH: "0", ...opts.env }, timeoutMs: 60_000 });
  const calls: any[] = existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l)) : [];
  return { r, calls, directory };
}
const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });
const v2ev = (type: string, data: Record<string, unknown>, directory?: string) =>
  ({ ev: { type, data, ...(directory ? { location: { directory } } : {}) } });

const LISTENER = "p1\nf20\nn*:4096\nTST=LISTEN\nf21\nn10.0.0.2:51000->1.2.3.4:443\nTST=ESTABLISHED\n";
const WINDOW = "f22\nn127.0.0.1:4096->127.0.0.1:52000\nTST=ESTABLISHED\n";

spec("BS-AG-325", "a shared server with no window attached closes a row parked on a form after two polls; a window, an unknown count or a held card keeps it", { timeoutMs: 75_000 }, async (sb) => {
  const D = join(sb.root, "work", "api");
  const lsof = (name: string, body: string) => {
    sb.write(join(sb.root, name, "lsof"), body, { mode: 0o755 });
    return { PATH: `${join(sb.root, name)}:${sb.binDir}:/usr/bin:/bin:/usr/sbin:/sbin` };
  };
  const nobody = lsof("lsof-nobody", `#!/bin/sh\nprintf '${LISTENER}'\n`);
  const window = lsof("lsof-window", `#!/bin/sh\nprintf '${LISTENER}${WINDOW}'\n`);
  const broken = lsof("lsof-broken", "#!/bin/sh\nexit 1\n");
  const open = (sid: string) => [v2ev("session.created", { sessionID: sid, title: "T" }, D), v2ev("session.execution.started", { sessionID: sid })];
  const form = (sid: string) => v2ev("form.created", { form: { id: `frm_${sid}`, sessionID: sid, fields: [{ question: "Pick", options: [{ label: "A" }] }] } });
  const card = (sid: string) => v2ev("permission.asked", { id: `per_${sid}`, sessionID: sid, action: "shell", resources: ["ls"], save: [] });
  const wait = { sleep: 23_000 }; // two 10 s polls and change
  await Promise.all([
    oc(sb, { mode: "v2", steps: [...open("ses_gone"), form("ses_gone"), wait, v2ev("session.execution.started", { sessionID: "ses_gone" }), { sleep: 200 }] }, { env: nobody, argv: ["serve"] }),
    oc(sb, { mode: "v2", steps: [...open("ses_window"), form("ses_window"), wait] }, { env: window, argv: ["serve"] }),
    oc(sb, { mode: "v2", steps: [...open("ses_unknown"), form("ses_unknown"), wait] }, { env: broken, argv: ["serve"] }),
    oc(sb, { mode: "v2", steps: [...open("ses_card"), card("ses_card"), wait] }, { env: nobody, argv: ["serve"] }),
  ]);
  const ops = async (sid: string) => Promise.all(sb.relay.events().filter((e) => e.sessionId === sid)
    .map(async (e) => `${e.op} ${e.blob ? (await sb.phone.open(e.blob)).status : "-"}`));
  expect(await ops("ses_gone")).toEqual(["start working", "update needsAttention", "end done", "start working", "end done"]);
  expect(await ops("ses_window")).toEqual(["start working", "update needsAttention", "end done"]); // only dispose's end
  expect(await ops("ses_unknown")).toEqual(["start working", "update needsAttention", "end done"]);
  expect((await ops("ses_card")).filter((o) => o.startsWith("end"))).toEqual(["end done"]); // only dispose's end
});
