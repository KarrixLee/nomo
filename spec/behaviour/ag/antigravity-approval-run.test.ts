// AG: Antigravity approval run — one PreToolUse call → exactly one decision line in Antigravity's wire:
// the phone's answer, a phone Stop, an exact-retry pass, Nomo's own commands, or the fallback.
import { expect } from "bun:test";
import { spawnSync } from "node:child_process";
import { realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec, type Sandbox } from "../../harness";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const FALLBACK = '{"decision":"allow"}\n';
const AUTO = '{"decision":"auto_approve"}\n';
const STOP = '{"decision":"deny","reason":"Stopped from phone"}\n';
const fast = { NOMO_HOLD_POLL_MS: "100" };

const payload = (args: Record<string, unknown>, extra: Record<string, unknown> = {}) => ({
  conversationId: CONV, workspacePaths: ["/w/proj"], modelName: "gemini-3-pro", stepIdx: 2,
  transcriptPath: "/nowhere/transcript_full.jsonl", toolCall: { name: "run_command", args }, ...extra,
});
const RUN = payload({ CommandLine: "rm -rf build", WaitMsBeforeAsync: 5000, toolSummary: "Clean the build dir" });

const established = (sb: Sandbox, fields: Record<string, unknown> = {}) =>
  sb.record(CONV, { agent: "antigravity", ts: Date.now() - 10_000_000, ...fields });

/** The approve entry, answered by the phone with `answer`. */
async function answered(sb: Sandbox, input: object, answer: { decision: string; [k: string]: unknown }): Promise<string> {
  const count = sb.relay.find("POST /v1/cc/decision").length + 1;
  sb.relay.on("POST /v1/cc/decision", () => undefined); // the worker's normal answer: held
  const hold = sb.start("antigravity-approve", { stdin: input, env: fast });
  await sb.phone.answerNextDecision(answer, { count });
  const r = await hold.done;
  expect(r.exitCode).toBe(0);
  return r.stdout;
}

/** The approve entry against a relay that answers {hold:false}: a card ends with the fallback at once. */
async function unheld(sb: Sandbox, input: object): Promise<{ out: string; card: boolean }> {
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "toggle-off" } });
  const before = sb.relay.find("POST /v1/cc/decision").length;
  const r = await sb.run("antigravity-approve", { stdin: input, env: fast });
  expect(r.exitCode).toBe(0);
  return { out: r.stdout, card: sb.relay.find("POST /v1/cc/decision").length > before };
}

/** Run a command line in the sandbox env with its own pid written to `pidFile` (exec keeps the pid). */
function startWithPid(sb: Sandbox, argv: string[], pidFile: string, stdin: object) {
  const quoted = argv.map((a) => `'${a}'`).join(" ");
  return sb.exec(["/bin/sh", "-c", `echo $$ > '${pidFile}'; exec ${quoted}`], { stdin });
}
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const childrenOf = (pid: number) =>
  (spawnSync("/usr/bin/pgrep", ["-P", String(pid)], { encoding: "utf8" }).stdout ?? "").trim().split("\n").filter(Boolean).map(Number);

spec("BS-AG-187", "the real wrapper, unpaired, prints the fallback and exits 0", { paired: false }, async (sb) => {
  const r = await sb.exec([join(PLUGIN, "scripts/antigravity-approve.sh")], { stdin: RUN });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe(FALLBACK);
  expect(sb.relay.requests).toEqual([]);
});

// The entry runs inside answered() above, which the harness does not scan: declared.
spec("BS-AG-190", "phone Deny prints the note as the reason, a bare Deny the default; Always allow is a plain auto_approve", { entries: ["antigravity-approve"] }, async (sb) => {
  established(sb);
  expect(await answered(sb, RUN, { decision: "deny", message: 'use "bun"' })).toBe('{"decision":"deny","reason":"use \\"bun\\""}\n');
  expect(await answered(sb, RUN, { decision: "deny" })).toBe('{"decision":"deny","reason":"Denied from phone"}\n');
  expect(await answered(sb, RUN, { decision: "allow_always" })).toBe(AUTO);
});

spec("BS-AG-191", "no phone answer — hold:false, an expired card, the relay down — is the fallback", async (sb) => {
  established(sb);
  expect(await unheld(sb, RUN)).toEqual({ out: FALLBACK, card: true });

  sb.relay.on("POST /v1/cc/decision", () => undefined);
  sb.relay.on("GET /v1/cc/decision/:id", { json: { status: "expired" } });
  const expired = await sb.run("antigravity-approve", { stdin: RUN, env: fast });
  expect([expired.exitCode, expired.stdout]).toEqual([0, FALLBACK]);
  expect(sb.relay.find("GET /v1/cc/decision/:id").length).toBeGreaterThanOrEqual(1);

  await sb.relay.stop();
  const down = await sb.run("antigravity-approve", { stdin: RUN, env: fast });
  expect([down.exitCode, down.stdout]).toEqual([0, FALLBACK]);
});

spec("BS-AG-192", "approvals paused (the shared no-hold flag) → the fallback, and the relay sees nothing", async (sb) => {
  established(sb);
  sb.write("no-hold", "");
  const r = await sb.run("antigravity-approve", { stdin: RUN, env: fast });

  expect([r.exitCode, r.stdout]).toEqual([0, FALLBACK]);
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-193", "a phone Stop denies before any network, and ends a held card with a resolve", async (sb) => {
  established(sb);
  const flag = `sessions/${CONV}.agy-interrupt`;
  sb.write(flag, { at: Date.now() });
  const r = await sb.run("antigravity-approve", { stdin: RUN, env: fast });
  expect([r.exitCode, r.stdout]).toEqual([0, STOP]);
  expect(sb.relay.requests).toEqual([]);

  rmSync(sb.path(flag));
  const hold = sb.start("antigravity-approve", { stdin: RUN, env: fast });
  await sb.relay.waitFor("GET /v1/cc/decision/:id");
  sb.write(flag, { at: Date.now() });
  const held = await hold.done;
  expect([held.exitCode, held.stdout]).toEqual([0, STOP]);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1);
});

spec("BS-AG-197", "a phone-allowed command leaves one 90 s pass for its identical retry, never for the same command with the sandbox switched off, and nothing else", async (sb) => {
  established(sb);
  const RETRY = payload({ CommandLine: "rm -rf build", toolSummary: "Retry" });
  // Security review F4 (NOM-231): the unsandboxed retry is an escalation the user never saw on the card.
  const UNSANDBOXED = payload({ CommandLine: "rm -rf build", BypassSandbox: true, toolSummary: "Retry" });
  const tickets = () => sb.ls("sessions").filter((n) => n.startsWith("agy-retry-"));

  const t0 = Date.now();
  expect(await answered(sb, RUN, { decision: "allow" })).toBe(AUTO);
  const [ticket, ...more] = tickets();
  expect(more).toEqual([]);
  expect(ticket).toMatch(/^agy-retry-[0-9a-f]{64}$/);
  const file = sb.file(`sessions/${ticket}`);
  expect(file.mode).toBe("0600");
  expect(file.text).toMatch(/^\d+$/);
  expect(Number(file.text)).toBeGreaterThanOrEqual(t0);

  // The sandbox switched off is a new card, and leaves the sandboxed ticket in place.
  expect((await unheld(sb, UNSANDBOXED)).card).toBe(true);
  expect(tickets()).toEqual([ticket]);

  const n = sb.relay.requests.length;
  const pass = await sb.run("antigravity-approve", { stdin: RETRY, env: fast });
  expect([pass.exitCode, pass.stdout]).toEqual([0, AUTO]);
  expect(sb.relay.requests.length).toBe(n);
  expect(tickets()).toEqual([]); // used once, and a pass mints no new ticket
  expect((await unheld(sb, RETRY)).card).toBe(true);

  // An unsandboxed call the phone allowed covers its own identical retry.
  expect(await answered(sb, UNSANDBOXED, { decision: "allow" })).toBe(AUTO);
  const m = sb.relay.requests.length;
  const unsandboxedPass = await sb.run("antigravity-approve", { stdin: payload({ CommandLine: "rm -rf build", BypassSandbox: true, toolSummary: "Again" }), env: fast });
  expect([unsandboxedPass.exitCode, unsandboxedPass.stdout]).toEqual([0, AUTO]);
  expect(sb.relay.requests.length).toBe(m);

  // A deny leaves no pass.
  expect(await answered(sb, RUN, { decision: "deny" })).toBe('{"decision":"deny","reason":"Denied from phone"}\n');
  expect(tickets()).toEqual([]);
  expect((await unheld(sb, RETRY)).card).toBe(true);

  // Anything that changes what runs or where is a new card; so is an expired ticket.
  expect(await answered(sb, RUN, { decision: "allow" })).toBe(AUTO);
  const variants: [string, object][] = [
    ["Cwd", payload({ CommandLine: "rm -rf build", Cwd: "/" })],
    ["Env", payload({ CommandLine: "rm -rf build", Env: { A: "1" } })],
    ["BypassSandbox", UNSANDBOXED],
    ["workspace", payload({ CommandLine: "rm -rf build" }, { workspacePaths: ["/w/other"] })],
    ["conversation", payload({ CommandLine: "rm -rf build" }, { conversationId: "c0ffee00-0000-4000-8000-000000000002" })],
  ];
  for (const [what, input] of variants) expect([what, (await unheld(sb, input)).card]).toEqual([what, true]);
  const [kept] = tickets();
  sb.write(`sessions/${kept}`, String(Date.now() - 91_000));
  expect((await unheld(sb, RETRY)).card).toBe(true);
});

spec("BS-AG-198", "Nomo's own safe skill commands auto-approve byte for byte when paired; every near miss asks the phone", { entries: ["antigravity-approve"] }, async (sb) => {
  const R = realpathSync(sb.pluginCopy()); // the bundle knows its root by its real path
  established(sb);
  const line = (script: string, args = "") => `'${R}/scripts/run.sh' '${R}/dist/${script}'${args ? ` ${args}` : ""}`;
  const run = (CommandLine: string) => sb.run("antigravity-approve", { stdin: payload({ CommandLine }), env: fast, pluginRoot: R });

  const safe = [line("status-cmd.mjs", "antigravity --plain"), line("status-cmd.mjs", "antigravity"), line("cc-permission.mjs", "status"), line("cc-permission.mjs", "on")];
  for (const cmd of [...safe, `${safe[0]}\n`]) {
    const r = await run(cmd);
    expect([cmd, r.exitCode, r.stdout]).toEqual([cmd, 0, AUTO]);
  }
  expect(sb.relay.requests).toEqual([]);

  sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "toggle-off" } });
  const asks = [
    line("cc-permission.mjs", "off"), line("pair.mjs"), line("pair.mjs", "wait --timeout 60"), line("pair.mjs", "--show-code"),
    line("reset.mjs"), line("unpair.mjs"),
    ` ${safe[0]}`, `${safe[0]}\r\n`, `${safe[0]}\n\n`, `cd /tmp && ${safe[0]}`,
    `"${R}/scripts/run.sh" "${R}/dist/status-cmd.mjs" antigravity --plain`,
    `'${PLUGIN}/scripts/run.sh' '${PLUGIN}/dist/status-cmd.mjs' antigravity --plain`,
  ];
  for (const cmd of asks) {
    const before = sb.relay.find("POST /v1/cc/decision").length;
    const r = await run(cmd);
    expect([cmd, r.stdout, sb.relay.find("POST /v1/cc/decision").length - before]).toEqual([cmd, FALLBACK, 1]);
  }

  rmSync(sb.path("config.json"));
  const n = sb.relay.requests.length;
  const unpaired = await run(safe[0]!);
  expect([unpaired.exitCode, unpaired.stdout]).toEqual([0, FALLBACK]);
  expect(sb.relay.requests.length).toBe(n);
});

spec("BS-AG-202", "the wrapper SIGKILLed mid-hold: the bundle withdraws the card and settles the row working", async (sb) => {
  sb.record(CONV, { agent: "antigravity", pid: 1, lastEvent: "working", op: "update", prio: 0 });
  const pidFile = join(sb.root, "wrapper.pid");
  const run = startWithPid(sb, [join(PLUGIN, "scripts/antigravity-approve.sh")], pidFile, RUN);
  await sb.relay.waitFor("GET /v1/cc/decision/:id", { timeoutMs: 10_000 });
  const wrapper = Number(sb.file(pidFile).text.trim());
  const kids = childrenOf(wrapper);
  expect(kids.length).toBeGreaterThanOrEqual(1);

  process.kill(wrapper, "SIGKILL"); // no trap runs
  await run;
  await sb.relay.waitFor("POST /v1/cc/decision/resolve", { timeoutMs: 8_000 });
  await sb.waitFor(() => { const r = sb.file(`sessions/${CONV}.json`).json(); return r.lastEvent === "working" && r.prio === 0; }, { what: "the row settled working" });
  await sb.waitFor(() => kids.every((k) => !alive(k)), { what: "bundle and guard exit", timeoutMs: 8_000 });
  expect(sb.relay.events().filter((e) => e.op === "done")).toEqual([]);
});

spec("BS-AG-204", "an unanswered hold ends with the fallback at its deadline; the entry's own cap prints the fallback even mid-hold (both shortened by test seams)", async (sb) => {
  established(sb);
  sb.relay.on("POST /v1/cc/decision", () => undefined); // held, and the phone never answers
  const deadline = await sb.run("antigravity-approve", { stdin: RUN, env: { ...fast, NOMO_APPROVE_HOLD_DEADLINE_MS: "1500" } });
  expect([deadline.exitCode, deadline.stdout]).toEqual([0, FALLBACK]);
  expect(deadline.ms).toBeGreaterThanOrEqual(1500);
  expect(deadline.ms).toBeLessThan(8000);
  expect(sb.relay.find("GET /v1/cc/decision/:id").length).toBeGreaterThanOrEqual(1); // it really held

  const polls = sb.relay.find("GET /v1/cc/decision/:id").length;
  const capped = await sb.run("antigravity-approve", { stdin: RUN, env: { ...fast, NOMO_APPROVE_ENTRY_CAP_MS: "1500" } });
  expect([capped.exitCode, capped.stdout]).toEqual([0, FALLBACK]);
  expect(capped.ms).toBeGreaterThanOrEqual(1500);
  expect(capped.ms).toBeLessThan(8000);
  expect(sb.relay.find("GET /v1/cc/decision/:id").length).toBeGreaterThan(polls); // the cap cut a live hold
});

spec("BS-AG-205b", "with Auto saved in agy's settings a call gets no card and no opinion; a phone Stop still denies, Nomo's own folder and any doubt still ask", { entries: ["antigravity-approve"] }, async (sb) => {
  established(sb);
  const transcriptPath = sb.path("~/.gemini/antigravity-cli/brain/x/transcript_full.jsonl");
  const run = { ...RUN, transcriptPath };
  const settings = (s: object) => sb.write("~/.gemini/antigravity-cli/settings.json", s);
  settings({ agentMode: "auto" });
  expect(await unheld(sb, run)).toEqual({ out: FALLBACK, card: false });
  expect((await unheld(sb, RUN)).card).toBe(true); // which app's conversation is not known
  const own = { ...run, toolCall: { name: "write_file", args: { TargetFile: sb.path("config.json") } } };
  expect((await unheld(sb, own)).card).toBe(true);

  sb.write(`sessions/${CONV}.agy-interrupt`, { at: Date.now() });
  const stopped = await sb.run("antigravity-approve", { stdin: run, env: fast });
  expect(stopped.stdout).toBe(STOP);
  rmSync(sb.path(`sessions/${CONV}.agy-interrupt`), { force: true });

  for (const s of [{ agentMode: "" }, { agentMode: "auto", toolPermission: "strict" }, {}]) {
    settings(s);
    expect([s, (await unheld(sb, run)).card]).toEqual([s, true]);
  }
});
