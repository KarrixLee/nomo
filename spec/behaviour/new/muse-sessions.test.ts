// NEW (plugin 2.5.10): Muse Code sessions, seen from outside. A stand-in `muse` plays both sides of its session
// protocol: `muse sessions --json` and `muse attach --stdio <id>` (JSON-RPC, one message per line), answering
// from a state file this test edits and logging every request. All content is invented.
import { expect } from "bun:test";
import { join } from "node:path";
import { entryArgv, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const FAKE = `
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
const [state, log, cmd, , id] = process.argv.slice(2);
const read = () => JSON.parse(readFileSync(state, "utf8"));
if (cmd === "sessions") { console.log(JSON.stringify({ sessions: [{ new: "shape" }, { sessionId: "s1", attachable: read().attachable }] })); process.exit(0); }
if (read().refuse) process.exit(1);
appendFileSync(log, JSON.stringify({ method: "$attach", params: { id, update: process.env.MUSE_NO_AUTO_UPDATE } }) + "\\n");
const send = (m) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...m }) + "\\n");
const settle = (s, key, name, id) => { s[key] = s[key].filter((x) => x[name] !== id); writeFileSync(state, JSON.stringify(s)); };
const handle = (m) => {
  const s = read();
  if (m.method === "approval/listPending") return { approvals: s.approvals ?? [], userInputs: s.userInputs ?? [] };
  if (m.method === "approval/decide") {
    const a = (s.approvals ?? []).find((x) => x.approvalId === m.params.approvalId);
    if (!a) return { $error: { code: -32051, message: "resolved" } };
    if (a.next) { a.currentRequirementId = a.next; delete a.next; writeFileSync(state, JSON.stringify(s)); return { terminal: false }; }
    settle(s, "approvals", "approvalId", a.approvalId);
    return { terminal: true };
  }
  if (m.method === "userInput/answer" || m.method === "userInput/cancel") settle(s, "userInputs", "userInputId", m.params.userInputId);
  return {};
};
let gone = false;
setInterval(() => {
  const s = read();
  if (s.terminal && !gone) { gone = true; settle(s, "approvals", "approvalId", s.terminal); send({ method: "approval/resolved", params: { approvalId: s.terminal } }); }
}, 30);
let buf = "";
process.stdin.on("data", (d) => {
  buf += d;
  for (let at; (at = buf.indexOf("\\n")) >= 0; buf = buf.slice(at + 1)) {
    const m = JSON.parse(buf.slice(0, at));
    appendFileSync(log, JSON.stringify(m) + "\\n");
    if (m.id === undefined) continue;
    send({ method: "item/delta", params: { text: "noise" } });
    const r = handle(m);
    send(r.$error ? { id: m.id, error: r.$error } : { id: m.id, result: r });
  }
});
process.stdin.on("end", () => process.exit(0));
`;

const WINDOWS = process.platform === "win32";
const S0 = { env: { NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100" }, timeoutMs: 60_000 };
const CHOICES = [
  { choiceId: "allow_once", label: "Yes", decision: "approved", scope: "once" },
  { choiceId: "allow_local_prefix", label: "Yes, always", decision: "approvedPolicyAmendment", scope: "localPersistent" },
  { choiceId: "abort", label: "No", decision: "abort", scope: "once", acceptsFeedback: true },
];
const req = (approvalId: string, sourceIndex = 0) => ({ approvalId, sourceIndex });
const shell = (id: string, command: string, more: object = {}) => ({
  approvalId: id, currentRequirementId: req(id), toolName: "bash", rawArgs: JSON.stringify({ command, description: "Say why" }), availableChoices: CHOICES,
  subject: { kind: "shell", command, stages: [{ requirementId: req(id), argv: command.split(" "), suggestedPrefix: { argvPrefix: [command.split(" ")[0]!], label: "x" } }] }, ...more,
});

/** Install the stand-in, open the gate (`gate: false` leaves it shut) and set what Muse is waiting for. */
function muse(sb: Sandbox, state: Record<string, unknown>, gate = true) {
  const script = sb.write("~/fake-muse.mjs", FAKE);
  const path = sb.write("~/muse-state.json", { attachable: true, ...state });
  const log = sb.path("~/muse-log");
  sb.fakeBin("muse", `exec '${process.execPath}' '${script}' '${path}' '${log}' "$@"`);
  if (gate) openGate(sb);
  return {
    set: (next: Record<string, unknown>) => sb.writeAtomic("~/muse-state.json", { attachable: true, ...next }),
    calls: () => sb.file("~/muse-log").text.split("\n").filter(Boolean).map((l) => JSON.parse(l)),
    sent: (method: string) => sb.file("~/muse-log").text.split("\n").filter(Boolean).map((l) => JSON.parse(l)).filter((m) => m.method === method).map((m) => m.params),
  };
}
const openGate = (sb: Sandbox) => sb.write("app-agents.json", { pairing: TEST_PAIRING.pairingId, agents: ["muse"] });
const hook = (hook_event_name: string, more: object = {}) => ({ hook_event_name, session_id: "s1", turn_id: "t1", cwd: "/tmp/proj/api", model: "muse-test", permission_mode: "default", ...more });
const asks = hook("Notification", { notification_type: "permission_prompt", message: "Muse needs you" });
const row = (sb: Sandbox, more: object = {}) => sb.record("s1", { agent: "muse", title: "T", turnId: "t1", turnStartedAt: Math.floor(Date.now() / 1000) - 30, museAttach: true, ...more });
/** The relay hands queued commands to the helper's next POST; a dead row makes that POST. */
let triggers = 0;
const trigger = async (sb: Sandbox) => sb.record(`trigger-${++triggers}`, { pid: await sb.deadPid() });
const lastBlob = async (sb: Sandbox) => sb.phone.open(sb.relay.events().at(-1)!.blob);

spec("BS-NEW-3100", "a Muse Code turn: prompt, tools, goal reminder, interrupt and end reach the phone as one row", { ...S0, entries: ["muse-status"] }, async (sb) => {
  muse(sb, {});
  const run = async (payload: object) => { const r = await sb.run("muse-status", { stdin: payload }); expect([r.exitCode, r.stdout]).toEqual([0, ""]); };
  await run(hook("PostToolUse"));
  expect(sb.relay.events()).toEqual([]); // only a prompt makes a row
  await run(hook("UserPromptSubmit", { prompt: "Tidy the parser" }));
  expect(sb.relay.events()[0]).toMatchObject({ op: "start", sessionId: "s1" });
  expect(await lastBlob(sb)).toMatchObject({ agent: "muse", status: "working", title: "Tidy the parser", model: "muse-test", controls: WINDOWS ? ["denyNote"] : ["reply", "interrupt", "denyNote"] });
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ agent: "muse", turnId: "t1", ...(WINDOWS ? {} : { museAttach: true }) });
  await run(hook("Stop", { last_assistant_message: "a made-up secret reply" }));
  expect(await lastBlob(sb)).toMatchObject({ status: "done" });
  const sent = sb.relay.events().length;
  await run(hook("PostToolUse", { turn_id: "reminder" }));
  await run(hook("Stop", { turn_id: "reminder" }));
  expect(sb.relay.events()).toHaveLength(sent); // Muse's own goal reminder changes nothing
  await run(hook("UserPromptSubmit", { turn_id: "t2", prompt: "again" }));
  await run(hook("Interrupt", { turn_id: "t2" }));
  expect(await lastBlob(sb)).toMatchObject({ status: "done", outcome: "interrupted" });
  await run(hook("SessionEnd", { reason: "exit" }));
  expect(sb.relay.events().at(-1)).toMatchObject({ op: "end" });
  for (const e of sb.relay.events()) expect(JSON.stringify(await sb.phone.open(e.blob))).not.toContain("secret");
});

spec("BS-NEW-3101", "the old-app gate: no Muse frame and no hold until the phone's app names Muse, for this pairing only", { ...S0, entries: ["muse-status", "muse-approve"] }, async (sb) => {
  muse(sb, { attachable: false }, false);
  const prompt = () => sb.run("muse-status", { stdin: hook("UserPromptSubmit", { prompt: "hi" }) });
  const permission = hook("PermissionRequest", { tool_name: "bash", tool_input: { command: "ls" } });
  await prompt();
  sb.write("app-agents.json", { pairing: "0".repeat(32), agents: ["muse"] }); // what another pairing said
  await prompt();
  row(sb, { museAttach: false });
  expect((await sb.run("muse-approve", { stdin: permission })).stdout).toBe("");
  expect(sb.relay.requests).toEqual([]);

  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence,usage", NOMO_POLL_MS: "100" } });
  const told = (agents: unknown, nonce: string) => sb.phone.seal({ kind: "app-agents", ts: Date.now(), nonce, agents });
  const good = await told(["claude", "muse", "later"], "n1");
  sb.relay.queueCommand(await told("muse", "n0"), "c0");
  sb.relay.queueCommand(good, "c1");
  sb.relay.queueCommand(good, "c2"); // replayed
  await trigger(sb);
  await sb.waitFor(() => sb.trace("focus-terminal").length >= 3, { what: "3 command trace lines" });
  expect(sb.trace("focus-terminal").map((t) => [t.id, t.result])).toEqual([["c0", "malformed"], ["c1", "app-agents"], ["c2", "replay"]]);
  expect(sb.file("app-agents.json").json()).toEqual({ pairing: TEST_PAIRING.pairingId, agents: ["muse"] });
  await prompt();
  expect(await lastBlob(sb)).toMatchObject({ agent: "muse" });
});

spec("BS-NEW-3102", "Muse waits: Allow answers exactly the pending request over its session, part by part, then leaves", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const two = shell("ap1", "git push && make", { next: req("ap1", 1) });
  two.subject.stages.push({ requirementId: req("ap1", 1), argv: ["make"], suggestedPrefix: { argvPrefix: ["make"], label: "x" } });
  const m = muse(sb, { approvals: [two] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  expect(await sb.phone.open(post.json.blob)).toMatchObject({
    agent: "muse", status: "decisionPending", permissionToolName: "Bash", permissionGrant: "", permissionProjectGrant: "cmd:git", controls: ["reply", "interrupt", "denyNote"],
  });
  sb.relay.answer(post.json.requestId, await sb.phone.answer({ requestId: post.json.requestId, decision: "allow" }));
  const r = await ask.done;
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  expect(m.sent("approval/decide")).toEqual([0, 1].map((i) => ({ sessionId: "s1", commandId: expect.any(String), approvalId: "ap1", requirementId: req("ap1", i), choiceId: "allow_once" })));
  expect(m.sent("session/resume")[0]).toMatchObject({ sessionId: "s1", excludeItems: true });
  expect(m.sent("$attach")).toEqual([{ id: "s1", update: "1" }]);
});

spec("BS-NEW-3103", "Always allow picks Muse's saved rule; Deny carries the note; a question's answer goes back by its id", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const question = { userInputId: "q1", questions: [{ id: "a", header: "DB", question: "Which?", options: [{ label: "SQLite" }, { label: "Postgres" }], selection: { mode: "single" } }] };
  const m = muse(sb, { approvals: [shell("ap1", "npm test"), shell("ap2", "rm -rf build")], userInputs: [question] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  await sb.phone.answerNextDecision({ decision: "allow_always" }, { count: 1 });
  await sb.phone.answerNextDecision({ decision: "deny", message: "use trash" }, { count: 2 });
  await sb.phone.answerNextDecision({ decision: "answer", answers: ["Postgres"] }, { count: 3 });
  expect((await ask.done).exitCode).toBe(0);
  expect(m.sent("approval/decide").map((p) => [p.approvalId, p.choiceId, p.feedback])).toEqual([["ap1", "allow_local_prefix", undefined], ["ap2", "abort", "use trash"]]);
  expect(m.sent("userInput/answer")).toEqual([{ sessionId: "s1", userInputId: "q1", commandId: expect.any(String), answers: [{ questionId: "a", selectedLabel: "Postgres" }] }]);
});

spec("BS-NEW-3104", "the terminal answers first: the card is withdrawn and the phone's late answer reaches nothing", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const m = muse(sb, { approvals: [shell("ap1", "ls")] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.relay.waitFor("GET /v1/cc/decision/:id");
  m.set({ approvals: [shell("ap1", "ls")], terminal: "ap1" });
  const withdrawn = await sb.relay.waitFor("POST /v1/cc/decision/resolve");
  sb.relay.answer(post.json.requestId, await sb.phone.answer({ requestId: post.json.requestId, decision: "allow" }));
  expect((await ask.done).exitCode).toBe(0);
  expect(withdrawn.json).toEqual({ requestId: post.json.requestId });
  expect(m.sent("approval/decide")).toEqual([]);
});

spec("BS-NEW-3105", "both answer at once: Muse says it is already settled, and that is the end of it", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const m = muse(sb, { approvals: [shell("ap1", "ls")] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  m.set({ approvals: [] }); // settled in the terminal; its notice never arrives
  sb.relay.answer(post.json.requestId, await sb.phone.answer({ requestId: post.json.requestId, decision: "allow" }));
  expect((await ask.done).exitCode).toBe(0);
  expect(m.sent("approval/decide")).toHaveLength(1);
  expect(sb.trace("muse-ask").map((t) => t.result)).toEqual(["answered-in-the-terminal"]);
});

spec("BS-NEW-3106", "no way in, or a request the phone must not answer: the row says it needs you, and the next request is held instead", { ...S0, entries: ["muse-ask", "muse-approve"] }, async (sb) => {
  const m = muse(sb, { approvals: [shell("ap1", "ls", { subject: { kind: "computerUseTakeover" } })] });
  row(sb);
  await sb.run("muse-ask", { stdin: asks });
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention", controls: ["reply", "interrupt", "denyNote"] });
  m.set({ refuse: true });
  await sb.run("muse-ask", { stdin: asks });
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention", controls: ["denyNote"] });
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
  expect(sb.file("sessions/s1.json").json().museAttach).not.toBe(true);
  const held = sb.start("muse-approve", { stdin: hook("PermissionRequest", { tool_name: "bash", tool_input: { command: "ls" } }) });
  await sb.phone.answerNextDecision({ decision: "allow" });
  expect((await held.done).stdout).toContain('"behavior":"allow"');
});

spec("BS-NEW-3107", "an attachable session's PermissionRequest is never held: Muse's Auto-review goes first", { ...S0, entries: ["muse-approve"] }, async (sb) => {
  muse(sb, {});
  row(sb);
  const r = await sb.run("muse-approve", { stdin: hook("PermissionRequest", { tool_name: "bash", tool_input: { command: "ls" } }) });
  expect([r.exitCode, r.stdout, sb.relay.requests.length]).toEqual([0, "", 0]);
});

// The route on Windows, and wherever a Muse session cannot be attached to. No `muse` program is needed.
spec("BS-NEW-3108", "the fallback hold: Allow, Deny and Deny with a note only, no opinion at its deadline, paused or unpaired", { ...S0, entries: ["muse-approve"] }, async (sb) => {
  openGate(sb);
  const permission = hook("PermissionRequest", { tool_name: "bash", tool_input: { command: "rm -rf build" } });
  const once = async (answer: { decision: string; [k: string]: unknown }, count: number) => {
    row(sb, { museAttach: undefined });
    const held = sb.start("muse-approve", { stdin: permission });
    const post = await sb.phone.answerNextDecision(answer, { count });
    return { card: await sb.phone.open(post.blob), decision: JSON.parse((await held.done).stdout).hookSpecificOutput };
  };
  const allow = await once({ decision: "allow" }, 1);
  expect(allow.card).toMatchObject({ agent: "muse", permissionToolName: "Bash", permissionGrant: "", controls: ["denyNote"] });
  expect(allow.card.permissionProjectGrant).toBeUndefined();
  expect(allow.decision).toEqual({ hookEventName: "PermissionRequest", decision: { behavior: "allow" } });
  expect((await once({ decision: "deny", message: "keep it" }, 2)).decision.decision).toEqual({ behavior: "deny", message: "keep it" });

  row(sb);
  row(sb, { museAttach: false });
  const late = await sb.run("muse-approve", { stdin: permission, env: { NOMO_APPROVE_HOLD_DEADLINE_MS: "1500" } });
  expect([late.exitCode, late.stdout]).toEqual([0, ""]);
  const posts = sb.relay.find("POST /v1/cc/decision").length;
  sb.write("no-hold", "");
  expect((await sb.run("muse-approve", { stdin: permission })).stdout).toBe("");
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(posts);
});

spec("BS-NEW-3109", "Muse gives up on the hook (Esc, session end): the card clears", { ...S0, entries: ["muse-approve"] }, async (sb) => {
  openGate(sb);
  row(sb, { museAttach: false });
  const argv = entryArgv("muse-approve").map((a) => `'${a}'`).join(" ");
  const held = sb.startExec(["/bin/sh", "-c", `${argv}; exit 0`], { stdin: hook("PermissionRequest", { tool_name: "bash", tool_input: { command: "ls" } }) });
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.relay.waitFor("GET /v1/cc/decision/:id");
  held.kill("SIGKILL");
  expect((await sb.relay.waitFor("POST /v1/cc/decision/resolve")).json).toEqual({ requestId: post.json.requestId });
});

spec("BS-NEW-3110", "phone messages and Interrupt go over the session once, with a receipt; a session that is gone refuses honestly", { ...S0, entries: ["cc-watchdog"] }, async (sb) => {
  const m = muse(sb, {});
  row(sb);
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence,usage", NOMO_POLL_MS: "100" } });
  let n = 0;
  const run = async (command: object) => {
    const seen = sb.trace("focus-terminal").length;
    sb.relay.queueCommand(await sb.phone.command({ sessionId: "s1", ...command } as any), `m${++n}`);
    await trigger(sb);
    await sb.waitFor(() => sb.trace("focus-terminal").length > seen, { what: `command m${n}` });
    return sb.trace("focus-terminal").at(-1)!.result;
  };
  const message = { kind: "send-message", mid: "mid-aaaaaaaa", text: "Also fix the docs" };
  expect(await run(message)).toBe("reply-resumed");
  expect(await run(message)).toBe("reply-duplicate");
  expect(sb.file("sessions/s1.mid-aaaaaaaa.agy-reply").text).toBe("d");
  expect(await run({ kind: "interrupt-session" })).toBe("interrupt-sent");
  expect(await run({ kind: "cancel-message", mid: "mid-aaaaaaaa" })).toBe("unsupported");
  m.set({ attachable: false });
  expect(await run({ ...message, mid: "mid-bbbbbbbb" })).toBe("reply-rejected");
  expect(sb.file("sessions/s1.mid-bbbbbbbb.agy-reply").text).toBe("x");
  expect(await run({ kind: "interrupt-session" })).toBe("interrupt-failed");
  expect(m.sent("turn/start")).toEqual([{ sessionId: "s1", commandId: expect.any(String), input: [{ type: "text", text: "Also fix the docs" }], ifBusy: "steer" }]);
  expect(m.sent("turn/interrupt")).toEqual([{ sessionId: "s1", commandId: expect.any(String), turnId: "t1" }]);
});

spec("BS-NEW-3111", "setup adds, repairs and removes only Nomo's lines in Muse's settings.json", { ...S0, entries: ["setup"] }, async (sb) => {
  const settings = {
    schema_version: 1, contributor_mode_enabled: false, managed_hooks_path: "/etc/muse.json", tui: { theme: "dark" },
    hooks: { Stop: [{ hooks: [{ type: "command", command: "./mine.sh" }] }] },
  };
  const at = "~/.config/muse/settings.json";
  const text = `${JSON.stringify(settings, null, 2)}\n`;
  sb.write(at, text);
  const setup = (...args: string[]) => sb.exec([...entryArgv("setup"), "muse-install", ...args]);
  const first = await setup();
  expect([first.exitCode, first.stdout]).toEqual([0, "muse-install: Muse Code sessions will now show in Nomo — restart muse\n"]);
  const installed = sb.file(at).json();
  expect(Object.keys(installed.hooks).sort()).toEqual(["Interrupt", "Notification", "PermissionRequest", "PostToolUse", "SessionEnd", "Stop", "StopFailure", "UserPromptSubmit"]);
  expect({ ...installed, hooks: undefined }).toEqual({ ...settings, hooks: undefined });
  expect(installed.hooks.Stop[0]).toEqual(settings.hooks.Stop[0]);
  expect((await setup()).stdout).toBe("muse-install: already set up — nothing changed\n");
  installed.hooks.Stop.push(installed.hooks.Stop[1]); // written twice
  delete installed.hooks.Notification; // and damaged
  sb.write(at, installed);
  expect((await setup()).exitCode).toBe(0);
  expect(sb.file(at).json().hooks.Stop).toHaveLength(2);
  expect(sb.file(at).json().hooks.Notification).toHaveLength(1);
  expect((await setup("--uninstall")).exitCode).toBe(0);
  expect(sb.file(at).json()).toEqual(settings);

  sb.write(at, "{ not json");
  expect((await setup()).exitCode).toBe(1);
  expect(sb.file(at).text).toBe("{ not json");
});

spec("BS-NEW-3112", "the installed lines run: each one starts the engine through the shell Muse uses", { ...S0, entries: ["setup", "muse-status", "muse-ask", "muse-approve"] }, async (sb) => {
  muse(sb, {});
  expect((await sb.exec([...entryArgv("setup"), "muse-install"])).exitCode).toBe(0);
  const hooks = sb.file("~/.config/muse/settings.json").json().hooks;
  // Windows: from a .cmd file, so that only cmd.exe reads the line's quotes.
  const shellRun = (event: string, stdin: object) => {
    const line = hooks[event][0].hooks[0].command;
    return sb.exec(WINDOWS ? ["cmd.exe", "/d", "/c", sb.write(`~/${event}.cmd`, `@${line}\r\n`)] : ["/bin/sh", "-c", line], { stdin });
  };
  expect((await shellRun("UserPromptSubmit", hook("UserPromptSubmit", { prompt: "hi" }))).exitCode).toBe(0);
  expect(await lastBlob(sb)).toMatchObject({ agent: "muse", status: "working" });
  for (const [event, stdin] of [["Notification", asks], ["PermissionRequest", hook("PermissionRequest", { tool_name: "bash", tool_input: { command: "ls" } })]] as const) {
    if (WINDOWS && event === "PermissionRequest") continue; // held there: BS-NEW-3108
    const r = await shellRun(event, stdin);
    expect([event, r.exitCode, r.stdout]).toEqual([event, 0, ""]);
  }
});
