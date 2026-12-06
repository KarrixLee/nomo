// AG: OpenCode window watcher for the shared 2.x server, NOM-214 (src/opencode/plugin.ts, src/opencode/v2.ts) —
// the built plugin driven by `sb.opencode` (harness/opencode-driver.mjs) with `serve` in its argv. `lsof` is the one program the plugin
// runs by name here, so a PATH stand-in feeds it the socket table. NOMO_TIME_SCALE (test seam) shortens the 10 s poll.
import { expect } from "bun:test";
import { join } from "node:path";
import { spec } from "../../harness";

const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const busy = (sessionID: string) => ev("session.status", { sessionID, status: { type: "busy" } });
const v2ev = (type: string, data: Record<string, unknown>, directory?: string) =>
  ({ ev: { type, data, ...(directory ? { location: { directory } } : {}) } });

const LISTENER = "p1\nf20\nn*:4096\nTST=LISTEN\nf21\nn10.0.0.2:51000->1.2.3.4:443\nTST=ESTABLISHED\n";
const WINDOW = "f22\nn127.0.0.1:4096->127.0.0.1:52000\nTST=ESTABLISHED\n";

spec("BS-AG-325", "a shared server with no window attached closes a row parked on a form after two polls; a window, an unknown count or a held card keeps it", async (sb) => {
  const D = join(sb.root, "work", "api");
  const scale = 0.05; // the 10 s poll → 500 ms
  const lsof = (name: string, body: string) => {
    sb.write(join(sb.root, name, "lsof"), body, { mode: 0o755 });
    return { PATH: `${join(sb.root, name)}:${sb.binDir}:/usr/bin:/bin:/usr/sbin:/sbin`, NOMO_TIME_SCALE: String(scale) };
  };
  const nobody = lsof("lsof-nobody", `#!/bin/sh\nprintf '${LISTENER}'\n`);
  const window = lsof("lsof-window", `#!/bin/sh\nprintf '${LISTENER}${WINDOW}'\n`);
  const broken = lsof("lsof-broken", "#!/bin/sh\nexit 1\n");
  const open = (sid: string) => [v2ev("session.created", { sessionID: sid, title: "T" }, D), v2ev("session.execution.started", { sessionID: sid })];
  const form = (sid: string) => v2ev("form.created", { form: { id: `frm_${sid}`, sessionID: sid, fields: [{ question: "Pick", options: [{ label: "A" }] }] } });
  const card = (sid: string) => v2ev("permission.asked", { id: `per_${sid}`, sessionID: sid, action: "shell", resources: ["ls"], save: [] });
  const wait = { sleep: 40_000 * scale }; // two polls and more: a closed row is closed once, a kept row stays kept
  await Promise.all([
    sb.opencode({ mode: "v2", steps: [...open("ses_gone"), form("ses_gone"), wait, v2ev("session.execution.started", { sessionID: "ses_gone" }), { sleep: 200 }] }, { env: nobody, argv: ["serve"] }),
    sb.opencode({ mode: "v2", steps: [...open("ses_window"), form("ses_window"), wait] }, { env: window, argv: ["serve"] }),
    sb.opencode({ mode: "v2", steps: [...open("ses_unknown"), form("ses_unknown"), wait] }, { env: broken, argv: ["serve"] }),
    sb.opencode({ mode: "v2", steps: [...open("ses_card"), card("ses_card"), wait] }, { env: nobody, argv: ["serve"] }),
  ]);
  const ops = async (sid: string) => Promise.all(sb.relay.events().filter((e) => e.sessionId === sid)
    .map(async (e) => `${e.op} ${e.blob ? (await sb.phone.open(e.blob)).status : "-"}`));
  expect(await ops("ses_gone")).toEqual(["start working", "update needsAttention", "end done", "start working", "end done"]);
  expect(await ops("ses_window")).toEqual(["start working", "update needsAttention", "end done"]); // only dispose's end
  expect(await ops("ses_unknown")).toEqual(["start working", "update needsAttention", "end done"]);
  expect((await ops("ses_card")).filter((o) => o.startsWith("end"))).toEqual(["end done"]); // only dispose's end
});
