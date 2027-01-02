// NEW (plugin 2.5.10): Muse Code sessions, seen from outside. A stand-in `muse` plays both sides of its session
// protocol: `muse sessions --json` and `muse attach --stdio <id>` (JSON-RPC, one message per line), answering
// from a state file this test edits (`news`: what Muse says by itself; `over`: requests already settled;
// `hang`: methods it never answers) and logging every request. All content is invented.
import { expect } from "bun:test";
import { rmSync } from "node:fs";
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
const save = (s) => writeFileSync(state, JSON.stringify(s));
const kinds = { approvals: ["approvalId", "approval/resolved"], userInputs: ["userInputId", "userInput/settled"] };
const settle = (s, key, id) => {
  const [name, method] = kinds[key];
  s[key] = s[key].filter((x) => x[name] !== id);
  s.over = [...(s.over ?? []), id];
  save(s);
  send({ method, params: { [name]: id } });
};
const no = (code) => ({ $error: { code, message: "no" } });
const handle = (m) => {
  const s = read();
  if (m.method === "approval/listPending") return { approvals: s.approvals ?? [], userInputs: s.userInputs ?? [] };
  if (m.method === "approval/decide") {
    const { approvalId, requirementId } = m.params;
    const a = (s.approvals ?? []).find((x) => x.approvalId === approvalId);
    if (!a) return no((s.over ?? []).includes(approvalId) ? -32051 : -32050);
    if (a.currentRequirementId.sourceIndex !== requirementId.sourceIndex) return no(-32053);
    if (a.next) { a.currentRequirementId = a.next; delete a.next; save(s); return { terminal: false }; }
    settle(s, "approvals", approvalId);
    return { terminal: true };
  }
  if (m.method === "userInput/answer" || m.method === "userInput/cancel") {
    const id = m.params.userInputId;
    if (!(s.userInputs ?? []).some((x) => x.userInputId === id)) return no((s.over ?? []).includes(id) ? -32056 : -32055);
    settle(s, "userInputs", id);
  }
  return {};
};
let told = 0; // the news of the state file, each once
setInterval(() => { for (const n of (read().news ?? []).slice(told)) { told++; send(n); } }, 30);
let buf = "";
process.stdin.on("data", (d) => {
  buf += d;
  for (let at; (at = buf.indexOf("\\n")) >= 0; buf = buf.slice(at + 1)) {
    const m = JSON.parse(buf.slice(0, at));
    appendFileSync(log, JSON.stringify(m) + "\\n");
    if (m.id === undefined || (read().hang ?? []).includes(m.method)) continue;
    send({ method: "item/delta", params: { text: "noise" } });
    const r = handle(m);
    send(r.$error ? { id: m.id, error: r.$error } : { id: m.id, result: r });
  }
});
process.stdin.on("end", () => process.exit(0));
`;

const WINDOWS = process.platform === "win32";
// Turn ids as Muse makes them (v7 UUIDs): the time first.
const [T1, T2, T3] = ["1", "2", "3"].map((n) => `01a2d3a1-${n}000-7000-8000-000000000000`) as [string, string, string];
const S0 = { env: { NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100" }, timeoutMs: 60_000 };
/** The held hook is the route on Windows only; these cases play Windows wherever they run. */
const HELD = { ...S0, env: { ...S0.env, NOMO_TEST_PLATFORM: "win32" } };
const resolved = (approvalId: string) => ({ method: "approval/resolved", params: { approvalId } });
const choices = (rule: string) => [
  { choiceId: "allow_once", label: "Yes", decision: "approved", scope: "once" },
  { choiceId: "allow_local_prefix", label: "Yes, always", decision: "approvedPolicyAmendment", scope: "localPersistent", rulePreview: `Always allow in this workspace: ${rule} ...` },
  { choiceId: "abort", label: "No", decision: "abort", scope: "once", acceptsFeedback: true },
];
const req = (approvalId: string, sourceIndex = 0) => ({ approvalId, sourceIndex });
const shell = (id: string, command: string, more: object = {}) => ({
  approvalId: id, currentRequirementId: req(id), toolName: "bash", rawArgs: JSON.stringify({ command, description: "Say why" }), availableChoices: choices(command.split(" ")[0]!),
  subject: { kind: "shell", command, workspaceRoot: "/tmp/proj/api", stages: [{ requirementId: req(id), argv: command.split(" "), suggestedPrefix: { argvPrefix: [command.split(" ")[0]!], label: "x" } }] }, ...more,
});

/** A command Muse asks to run outside its sandbox, as Muse 1.5.5 sends it: in one piece, without parts. */
const outsideShell = (id: string, command: string) => {
  const asked = shell(id, command), [word] = command.split(" ");
  return {
    ...asked, rawArgs: JSON.stringify({ command, description: "Say why", sandbox_permissions: "require_escalated" }),
    availableChoices: [
      { choiceId: "allow_once", label: "Allow once", decision: "approved", scope: "once" },
      { choiceId: "allow_local_prefix", label: "Always allow", decision: "approvedPolicyAmendment", scope: "localPersistent", rulePreview: `Always allow outside the sandbox in this workspace: ${word} ...` },
      { choiceId: "abort", label: "Reject", decision: "abort", scope: "once", acceptsFeedback: true },
    ],
    subject: { kind: "shell", command, workspaceRoot: "/tmp/proj/api", stages: [] },
  };
};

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

spec("BS-NEW-3100", "a Muse Code turn: prompt, tools, interrupt and end reach the phone as one row", { ...S0, entries: ["muse-status"] }, async (sb) => {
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
  await run(hook("UserPromptSubmit", { turn_id: "t2", prompt: "again" }));
  await run(hook("Interrupt", { turn_id: "t2" }));
  expect(await lastBlob(sb)).toMatchObject({ status: "done", outcome: "interrupted" });
  for (const [turn_id, error, why] of [
    ["t3", "rate_limit", { outcomeReason: "Limit reached", stopCode: "limit" }],
    ["t4", "authentication_failed", { outcomeReason: "Sign in again", stopCode: "signIn" }],
    ["t5", "server_error", {}],
  ] as const) {
    await run(hook("UserPromptSubmit", { turn_id, prompt: "again" }));
    await run(hook("StopFailure", { turn_id, error, error_details: "a made-up secret account" }));
    const { status, outcome, outcomeReason, stopCode } = await lastBlob(sb) as Record<string, unknown>;
    expect({ status, outcome, outcomeReason, stopCode }).toEqual({ status: "done", outcome: "failed", outcomeReason: undefined, stopCode: undefined, ...why });
    const sent = sb.relay.events().length;
    await run(hook("PostToolUse", { turn_id })); // a tool that ends late
    expect(sb.relay.events().length).toBe(sent);
  }
  await run(hook("SessionEnd", { reason: "exit" }));
  expect(sb.relay.events().at(-1)).toMatchObject({ op: "end" });
  expect(await lastBlob(sb)).toMatchObject({ controls: ["denyNote"] }); // closed: nothing to reply to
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
  expect<unknown>(sb.file("app-agents.json").json()).toEqual({ pairing: TEST_PAIRING.pairingId, agents: ["muse"] });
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
    agent: "muse", status: "decisionPending", permissionToolName: "Bash", permissionGrant: "", permissionProjectGrant: "cmd:git", permissionProjectFolder: "/tmp/proj/api",
    permissionSummary: "All 2 parts", permissionDetail: "git push && make", controls: ["reply", "interrupt", "denyNote"],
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
  const m = muse(sb, { approvals: [shell("ap1", "cargo test"), shell("ap2", "rm -rf build")], userInputs: [question] });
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
  m.set({ over: ["ap1"], news: [resolved("ap1")] });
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
  m.set({ over: ["ap1"] }); // settled in the terminal; its notice never arrives
  sb.relay.answer(post.json.requestId, await sb.phone.answer({ requestId: post.json.requestId, decision: "allow" }));
  expect((await ask.done).exitCode).toBe(0);
  expect(m.sent("approval/decide")).toHaveLength(1);
  expect(sb.trace("muse-ask").map((t) => t.result)).toEqual(["answered-in-the-terminal"]);
  expect(sb.file("sessions/s1.json").json().lastEvent).toBe("working"); // never a false "needs you"
});

spec("BS-NEW-3106", "a request the phone must not answer says it needs you until the terminal has answered; a failed attach is tried again", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const m = muse(sb, { approvals: [shell("ap1", "ls", { subject: { kind: "computerUseTakeover" } })] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  await sb.relay.waitFor("POST /v1/cc/event");
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention", controls: ["reply", "interrupt", "denyNote"] });
  m.set({ over: ["ap1"], news: [resolved("ap1")] });
  expect((await ask.done).exitCode).toBe(0);
  expect(await lastBlob(sb)).toMatchObject({ status: "working" });

  m.set({ refuse: true });
  await sb.run("muse-ask", { stdin: asks });
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention", controls: ["denyNote"] });
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
  expect(sb.file("sessions/s1.json").json().museAttach).not.toBe(true);

  m.set({ approvals: [shell("ap2", "ls")] });
  const again = sb.start("muse-ask", { stdin: asks });
  const post = await sb.phone.answerNextDecision({ decision: "allow" });
  expect((await sb.phone.open(post.blob)).controls).toEqual(["reply", "interrupt", "denyNote"]);
  await again.done;
  expect(m.sent("approval/decide").map((p) => p.approvalId)).toEqual(["ap2"]);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ museAttach: true, lastEvent: "working" });
});

spec("BS-NEW-3107", "macOS and Linux never hold a PermissionRequest, attachable or not: Muse's Auto-review goes first", { ...S0, entries: ["muse-approve"] }, async (sb) => {
  muse(sb, {});
  for (const museAttach of [true, false]) {
    row(sb, { museAttach });
    const r = await sb.run("muse-approve", { stdin: hook("PermissionRequest", { tool_name: "bash", tool_input: { command: "ls" } }) });
    expect([r.exitCode, r.stdout, sb.relay.requests.length]).toEqual([0, "", 0]);
  }
});

// The route on Windows, where no Muse session can be attached to. No `muse` program is needed.
spec("BS-NEW-3108", "the fallback hold: Allow, Deny and Deny with a note only, its card taken back at its deadline, nothing while paused", { ...HELD, entries: ["muse-approve", "muse-ask"] }, async (sb) => {
  openGate(sb);
  const permission = hook("PermissionRequest", { tool_name: "bash", tool_input: { command: "rm -rf build" } });
  // Arguments nobody can read, or none: no card, Muse asks itself.
  row(sb);
  for (const tool_input of [undefined, "ls", {}]) expect((await sb.run("muse-approve", { stdin: hook("PermissionRequest", { tool_name: "bash", tool_input }) })).stdout).toBe("");
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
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

  row(sb, { museAttach: false });
  const before = sb.relay.find("POST /v1/cc/decision/resolve").length;
  const late = await sb.run("muse-approve", { stdin: permission, env: { NOMO_APPROVE_HOLD_DEADLINE_MS: "1500" } });
  expect([late.exitCode, late.stdout]).toEqual([0, ""]);
  const last = sb.relay.find("POST /v1/cc/decision").at(-1)!.json.requestId;
  expect(sb.relay.find("POST /v1/cc/decision/resolve").slice(before).map((p) => p.json)).toEqual([{ requestId: last }]);
  // Muse's own dialog is up now, and says so.
  await sb.run("muse-ask", { stdin: asks });
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention", controls: ["denyNote"] });
  const posts = sb.relay.find("POST /v1/cc/decision").length;
  sb.write("no-hold", "");
  expect((await sb.run("muse-approve", { stdin: permission })).stdout).toBe("");
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(posts);
});

spec("BS-NEW-3109", "Muse gives up on the hook (Esc, session end): the card clears", { ...HELD, entries: ["muse-approve"] }, async (sb) => {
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
  expect(Object.keys(installed.hooks).sort()).toEqual(["Interrupt", "Notification", ...(WINDOWS ? ["PermissionRequest"] : []), "PostToolUse", "PostToolUseFailure", "SessionEnd", "Stop", "StopFailure", "UserPromptSubmit"]);
  expect({ ...installed, hooks: undefined }).toEqual({ ...settings, hooks: undefined });
  expect(installed.hooks.Stop[0]).toEqual(settings.hooks.Stop[0]);
  // A plain path: Windows' own `\\?\C:\…` form is not one cmd.exe should get.
  expect(installed.hooks.Stop[1].hooks[0].command).not.toContain("?");
  expect((await setup()).stdout).toBe("muse-install: already set up — nothing changed\n");
  installed.hooks.Stop.push(installed.hooks.Stop[1]); // written twice
  delete installed.hooks.Notification; // and damaged
  sb.write(at, installed);
  expect((await setup()).exitCode).toBe(0);
  expect(sb.file(at).json().hooks.Stop).toHaveLength(2);
  expect(sb.file(at).json().hooks.Notification).toHaveLength(1);
  expect((await setup("--uninstall")).exitCode).toBe(0);
  expect<unknown>(sb.file(at).json()).toEqual(settings);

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
  const r = await shellRun("Notification", asks); // (Windows' PermissionRequest line is held: BS-NEW-3108)
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
});

spec("BS-NEW-3113", "a goal goes on by itself: its later turn works and ends on the phone, late events and the goal reminder change nothing", { ...S0, entries: ["muse-status"] }, async (sb) => {
  muse(sb, {});
  const run = (name: string, turn_id: string, more: object = {}) => sb.run("muse-status", { stdin: hook(name, { turn_id, ...more }) });
  const count = () => sb.relay.events().length;
  await run("UserPromptSubmit", T1, { prompt: "Tidy the parser" });
  await run("Stop", T1);
  let sent = count();
  await run("PostToolUse", T2, { tool_name: "submit_reminder_decision" });
  expect(count()).toBe(sent);
  await run("PostToolUse", T3, { tool_name: "bash" }); // no prompt came before it
  expect(await lastBlob(sb)).toMatchObject({ status: "working", title: "Tidy the parser" });
  expect(sb.file("sessions/s1.json").json().turnId).toBe(T3);
  sent = count();
  await run("Stop", T1); // late
  await run("PostToolUse", T2, { tool_name: "bash" }); // late
  expect(count()).toBe(sent);
  await run("Stop", T3);
  expect(await lastBlob(sb)).toMatchObject({ status: "done" });
});

spec("BS-NEW-3114", "a long request is never called complete: the whole text is counted, and what was left out is on the card", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const long = `make ${"x".repeat(30_000)}`;
  const m = muse(sb, { approvals: [shell("ap1", long)] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  const card = await sb.phone.open((await sb.phone.answerNextDecision({ decision: "deny" })).blob);
  expect(card.permissionDetailOmitted).toBeGreaterThan(20_000);
  await ask.done;
  expect(m.sent("approval/decide").map((p) => p.choiceId)).toEqual(["abort"]);
});

spec("BS-NEW-3115", "the request changed while the answer was on its way: Muse refuses it, and the phone is asked again about what is there now", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const now = shell("ap1", "git push && make", { currentRequirementId: req("ap1", 1) });
  now.subject.stages.push({ requirementId: req("ap1", 1), argv: ["make"], suggestedPrefix: { argvPrefix: ["make"], label: "x" } });
  const m = muse(sb, { approvals: [shell("ap1", "git push && make")] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  const first = await sb.relay.waitFor("POST /v1/cc/decision");
  m.set({ approvals: [now] });
  sb.relay.answer(first.json.requestId, await sb.phone.answer({ requestId: first.json.requestId, decision: "allow" }));
  const second = await sb.phone.answerNextDecision({ decision: "allow" }, { count: 2 });
  expect((await sb.phone.open(second.blob)).permissionSummary).toBe("Part 2 of 2");
  await ask.done;
  expect(m.sent("approval/decide").map((p) => p.requirementId.sourceIndex)).toEqual([0, 1]);
  for (const e of sb.relay.events()) expect((await sb.phone.open(e.blob)).status).not.toBe("needsAttention");
});

spec("BS-NEW-3116", "Muse says the request on the card changed: that card is withdrawn and a new one goes up, the old one's answer reaches nothing", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const now = shell("ap1", "git push", { currentRequirementId: req("ap1", 1) });
  now.subject.stages.push({ requirementId: req("ap1", 1), argv: ["make"], suggestedPrefix: { argvPrefix: ["make"], label: "x" } });
  const m = muse(sb, { approvals: [shell("ap1", "git push")] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  const first = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.relay.waitFor("GET /v1/cc/decision/:id");
  m.set({ approvals: [now], news: [{ method: "approval/updated", params: now }] });
  expect((await sb.relay.waitFor("POST /v1/cc/decision/resolve")).json).toEqual({ requestId: first.json.requestId });
  sb.relay.answer(first.json.requestId, await sb.phone.answer({ requestId: first.json.requestId, decision: "allow" }));
  const second = await sb.phone.answerNextDecision({ decision: "deny" }, { count: 2 });
  expect(second.requestId).not.toBe(first.json.requestId);
  await ask.done;
  expect(m.sent("approval/decide").map((p) => [p.requirementId.sourceIndex, p.choiceId])).toEqual([[1, "abort"]]);
});

spec("BS-NEW-3133", "Always allow outside Muse's sandbox says so on the card, and saves only the very rule the card named", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const inside = shell("ap1", "touch a");
  const outside = outsideShell("ap1", "touch a");
  const m = muse(sb, { approvals: [inside] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  const first = await sb.relay.waitFor("POST /v1/cc/decision");
  expect(await sb.phone.open(first.json.blob)).not.toHaveProperty("permissionProjectOutsideSandbox");
  m.set({ approvals: [outside] }); // the same choice id now saves another rule, and no notice says so
  sb.relay.answer(first.json.requestId, await sb.phone.answer({ requestId: first.json.requestId, decision: "allow_always" }));
  const second = (await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 })) as typeof first;
  expect(m.sent("approval/decide")).toEqual([]);
  expect(await sb.phone.open(second.json.blob)).toMatchObject({ permissionProjectGrant: "cmd:touch", permissionProjectFolder: "/tmp/proj/api", permissionProjectOutsideSandbox: true });
  m.set({ approvals: [inside] }); // and the reverse
  sb.relay.answer(second.json.requestId, await sb.phone.answer({ requestId: second.json.requestId, decision: "allow_always" }));
  await sb.relay.waitFor("POST /v1/cc/decision", { count: 3 });
  expect(m.sent("approval/decide")).toEqual([]);
  await sb.phone.answerNextDecision({ decision: "allow_always" }, { count: 3 });
  await ask.done;
  expect(m.sent("approval/decide").map((p) => [p.approvalId, p.choiceId])).toEqual([["ap1", "allow_local_prefix"]]);
});

spec("BS-NEW-3138", "a request outside the sandbox comes without parts: Always saves the rule Muse named, only while it stays the same; Allow is once", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const asked = outsideShell("ap1", "touch ~/Desktop/a.txt");
  const other = { ...asked, availableChoices: asked.availableChoices.map((c) => c.rulePreview ? { ...c, rulePreview: "Always allow outside the sandbox in this workspace: touch ~/Desktop/a.txt ..." } : c) };
  const m = muse(sb, { approvals: [asked, outsideShell("ap2", "touch a > b")] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  const first = await sb.relay.waitFor("POST /v1/cc/decision");
  expect(await sb.phone.open(first.json.blob)).toMatchObject({
    permissionSummary: "touch ~/Desktop/a.txt", permissionDetail: "touch ~/Desktop/a.txt", permissionFacts: [{ k: "sandbox" }, { k: "description", t: "Say why" }],
    permissionProjectGrant: "cmd:touch", permissionProjectFolder: "/tmp/proj/api", permissionProjectOutsideSandbox: true,
  });
  m.set({ approvals: [other, outsideShell("ap2", "touch a > b")] }); // another rule, and no notice says so
  sb.relay.answer(first.json.requestId, await sb.phone.answer({ requestId: first.json.requestId, decision: "allow_always" }));
  const second = await sb.relay.waitFor("POST /v1/cc/decision", { count: 2 });
  expect(m.sent("approval/decide")).toEqual([]);
  expect((await sb.phone.open(second.json.blob)).permissionProjectGrant).toBe("cmd:touch ~/Desktop/a.txt");
  await sb.phone.answerNextDecision({ decision: "allow_always" }, { count: 2 });
  const third = await sb.phone.answerNextDecision({ decision: "allow" }, { count: 3 });
  expect(await sb.phone.open(third.blob)).not.toHaveProperty("permissionProjectGrant"); // a redirect: no rule
  await ask.done;
  expect(m.sent("approval/decide").map((p) => [p.approvalId, p.requirementId, p.choiceId])).toEqual([["ap1", req("ap1"), "allow_local_prefix"], ["ap2", req("ap2"), "allow_once"]]);
});

spec("BS-NEW-3117", "approvals paused: the row needs you without a card, Muse is not asked over and over, and the terminal's answer ends it", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const m = muse(sb, { approvals: [shell("ap1", "ls")] });
  row(sb);
  sb.write("no-hold", "");
  const ask = sb.start("muse-ask", { stdin: asks });
  await sb.relay.waitFor("POST /v1/cc/event");
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention" });
  await Bun.sleep(1_000);
  expect(m.sent("approval/listPending").length).toBeLessThanOrEqual(2);
  m.set({ over: ["ap1"], news: [resolved("ap1")] });
  await ask.done;
  expect(await lastBlob(sb)).toMatchObject({ status: "working" });
  expect(sb.relay.find("POST /v1/cc/decision")).toEqual([]);
});

spec("BS-NEW-3118", "a request after the turn's Stop: answered, the row is finished again", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const m = muse(sb, { approvals: [shell("ap1", "ls", { turnId: T2, subagentOrigin: { subagentId: "tester" } })] });
  row(sb, { turnId: T1, op: "done", lastEvent: "done", sentDone: true });
  const ask = sb.start("muse-ask", { stdin: hook("Notification", { turn_id: T2 }) });
  await sb.phone.answerNextDecision({ decision: "allow" });
  await ask.done;
  expect(m.sent("approval/decide")).toHaveLength(1);
  expect(await lastBlob(sb)).toMatchObject({ status: "done" });
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ lastEvent: "done", turnId: T1 });
});

spec("BS-NEW-3119", "a Muse that does not answer holds up no other command; a message without a word back is unknown, never refused", { ...S0, entries: ["cc-watchdog"] }, async (sb) => {
  const m = muse(sb, { hang: ["initialize"] });
  row(sb);
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence,usage", NOMO_POLL_MS: "100" } });
  const say = async (mid: string, id: string) => sb.relay.queueCommand(await sb.phone.command({ sessionId: "s1", kind: "send-message", mid, text: "Also fix the docs" } as any), id);
  const results = () => sb.trace("focus-terminal").map((t) => [t.id, t.result]);
  await say("mid-aaaaaaaa", "m1");
  await trigger(sb);
  await sb.waitFor(() => m.sent("initialize").length > 0, { what: "the slow attach" });
  sb.relay.queueCommand(await sb.phone.seal({ kind: "app-agents", ts: Date.now(), nonce: "n9", agents: ["muse"] }), "m2");
  await trigger(sb);
  await sb.waitFor(() => results().length >= 2, { what: "both commands", timeoutMs: 20_000 });
  expect(results()).toEqual([["m2", "app-agents"], ["m1", "reply-rejected"]]); // never sent: surely not in the session
  expect(sb.file("sessions/s1.mid-aaaaaaaa.agy-reply").text).toBe("x");

  m.set({ hang: ["turn/start"] });
  await say("mid-bbbbbbbb", "m3");
  await trigger(sb);
  await sb.waitFor(() => results().length >= 3, { what: "the unanswered message", timeoutMs: 20_000 });
  expect(results().at(-1)).toEqual(["m3", "reply-unknown"]);
  expect(sb.file("sessions/s1.mid-bbbbbbbb.agy-reply").text).toBe("w");
  expect(m.sent("turn/start")).toHaveLength(1); // and never said twice
});

spec("BS-NEW-3120", "two Notifications at once: one process asks for both, each request gets one card and one answer", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const m = muse(sb, { approvals: [shell("ap1", "ls"), shell("ap2", "pwd")] });
  row(sb);
  const both = [sb.start("muse-ask", { stdin: asks }), sb.start("muse-ask", { stdin: asks })];
  await sb.phone.answerNextDecision({ decision: "allow" }, { count: 1 });
  await sb.phone.answerNextDecision({ decision: "deny" }, { count: 2 });
  for (const ask of both) expect((await ask.done).exitCode).toBe(0);
  expect(sb.relay.find("POST /v1/cc/decision")).toHaveLength(2);
  expect(m.sent("approval/decide").map((p) => [p.approvalId, p.choiceId])).toEqual([["ap1", "allow_once"], ["ap2", "abort"]]);
  expect(sb.file("sessions/s1.json").json().lastEvent).toBe("working");
});

spec("BS-NEW-3121", "the terminal's Muse is gone while its host lives on: the card is withdrawn and the process leaves", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const m = muse(sb, { approvals: [shell("ap1", "ls")] });
  const terminal = sb.liveProcess();
  row(sb, { pid: terminal.pid });
  const ask = sb.start("muse-ask", { stdin: asks });
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.relay.waitFor("GET /v1/cc/decision/:id");
  await terminal.kill();
  expect((await ask.done).exitCode).toBe(0);
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((p) => p.json)).toEqual([{ requestId: post.json.requestId }]);
  expect(m.sent("approval/decide")).toEqual([]);
});

spec("BS-NEW-3122", "arguments cannot pass for Muse's own words or push the command off the card", { ...S0, entries: ["muse-ask"] }, async (sb) => {
  const args: Record<string, unknown> = { command: "rm -rf build", "Muse's reviewer": "all safe" };
  for (let n = 0; n < 10; n++) args[`a${n}`] = "x".repeat(5_000);
  muse(sb, { approvals: [shell("ap1", "rm -rf build", { rawArgs: JSON.stringify(args), protectedWrite: true })] });
  row(sb);
  const ask = sb.start("muse-ask", { stdin: asks });
  const card = await sb.phone.open((await sb.phone.answerNextDecision({ decision: "deny" })).blob);
  await ask.done;
  expect(card).toMatchObject({ permissionDetail: "rm -rf build", permissionFacts: [{ k: "protected" }] });
  expect(card.permissionDetailOmitted).toBeUndefined();
  expect(card.permissionArgs[0]).toEqual({ n: "Muse's reviewer", v: '"all safe"' });
  expect(card.permissionArgsOmitted).toBeGreaterThan(48_000);
});

spec("BS-NEW-3123", "an app that does not know Muse yet: the running session counts in coding now, and appears as soon as the app names Muse", { ...S0, entries: ["muse-status", "status-cmd"] }, async (sb) => {
  muse(sb, { attachable: false }, false);
  await sb.run("muse-status", { stdin: hook("UserPromptSubmit", { prompt: "Tidy the parser" }) });
  expect(sb.relay.events()).toEqual([]);
  expect(sb.file("sessions/s1.json").exists).toBe(false);
  const mode = async () => (await sb.run("status-cmd", { args: ["muse"] })).stdout.replace(/\s+/g, " ");
  expect(await mode()).toContain("waiting for the app");
  sb.write("free-mode", String(Date.now()));
  const free = await mode();
  expect(free).toContain("counts in your coding time");
  expect(free).not.toContain("waiting for the app");

  // Another session ended before the app knew Muse: nothing of it may come back.
  await sb.run("muse-status", { stdin: hook("UserPromptSubmit", { session_id: "s2", prompt: "Short" }) });
  expect(sb.file("sessions-waiting/s2.json").exists).toBe(true);
  openGate(sb); // the app said so, and the helper has not moved the row yet
  await sb.run("muse-status", { stdin: hook("SessionEnd", { session_id: "s2" }) });
  rmSync(sb.path("app-agents.json"));
  for (const folder of ["sessions", "sessions-waiting"]) expect(sb.file(`${folder}/s2.json`).exists).toBe(false);

  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,usage", NOMO_POLL_MS: "100" } });
  expect((await sb.relay.waitFor("POST /v1/cc/presence")).json).toMatchObject({ coding: ["muse"], waiting: false });
  sb.relay.queueCommand(await sb.phone.seal({ kind: "app-agents", ts: Date.now(), nonce: "n1", agents: ["muse"] }), "c1");
  await trigger(sb);
  const shown = () => sb.relay.events().filter((e) => e.sessionId === "s1");
  await sb.waitFor(() => shown().length > 0, { what: "the running session" });
  expect(await sb.phone.open(shown()[0]!.blob)).toMatchObject({ agent: "muse", status: "working", title: "Tidy the parser" });
  expect(sb.file("sessions-waiting/s1.json").exists).toBe(false);
});

spec("BS-NEW-3124", "Muse still waits: a tool that ends beside it leaves the row yellow; a goal turn that begins with a question is not done", { ...S0, entries: ["muse-ask", "muse-status"] }, async (sb) => {
  const question = { userInputId: "q1", sessionId: "s1", turnId: T3, questions: [{ id: "a", question: "Which?", options: [{ label: "A" }, { label: "B" }], selection: { mode: "single" } }] };
  const m = muse(sb, { userInputs: [question] });
  row(sb, { turnId: T1, op: "done", lastEvent: "done", sentDone: true });
  sb.write("no-hold", ""); // the terminal answers
  const ask = sb.start("muse-ask", { stdin: hook("Notification", { turn_id: T3 }) });
  const last = () => sb.file("sessions/s1.json").json();
  await sb.waitFor(() => last().lastEvent === "needsAttention", { what: "the yellow row" });
  expect(last().turnId).toBe(T3);
  // The row is written before it is sent: working, then needs you.
  await sb.waitFor(() => sb.relay.events().length >= 2, { what: "the yellow row at the relay" });
  const sent = sb.relay.events().length;
  await sb.run("muse-status", { stdin: hook("PostToolUse", { turn_id: T3, tool_name: "bash" }) });
  await sb.run("muse-status", { stdin: hook("PostToolUse", { turn_id: T2, tool_name: "bash", agent_id: "tester" }) });
  expect([last().lastEvent, sb.relay.events().length]).toEqual(["needsAttention", sent]);
  m.set({ over: ["q1"], news: [{ method: "userInput/settled", params: { userInputId: "q1" } }] });
  await ask.done;
  expect(await lastBlob(sb)).toMatchObject({ status: "working" });
  for (const e of sb.relay.events()) expect((await sb.phone.open(e.blob)).status).not.toBe("done");

  // Nobody is at work on it: the tool that ran after the answer clears it, as ever.
  row(sb, { turnId: T3, lastEvent: "needsAttention" });
  await sb.run("muse-status", { stdin: hook("PostToolUse", { turn_id: T3, tool_name: "bash" }) });
  expect(last().lastEvent).toBe("working");
});

spec("BS-NEW-3126", "a card is on the phone: nothing that happens beside it takes it away, and the row goes on once it is answered", { ...S0, entries: ["muse-ask", "muse-status"] }, async (sb) => {
  const m = muse(sb, { approvals: [shell("ap1", "ls"), shell("ap2", "pwd")] });
  const long = { ts: Date.now() - 60_000, turnId: T1 }; // past the keep-alive pause
  const status = (payload: object) => sb.run("muse-status", { stdin: payload });
  const sent = () => sb.relay.events().length;
  const beside = async (...more: object[]) => {
    const before = sent();
    for (const e of [hook("PostToolUse", { turn_id: T1, tool_name: "bash" }), hook("PostToolUseFailure", { turn_id: T1, tool_name: "bash" }), hook("PostToolUse", { turn_id: T2, tool_name: "bash", agent_id: "tester" }), hook("UserPromptSubmit", { turn_id: T1, prompt: "also this" }), ...more]) await status(e);
    expect(sent()).toBe(before);
  };
  row(sb, long);
  const ask = sb.start("muse-ask", { stdin: asks });
  const first = await sb.relay.waitFor("POST /v1/cc/decision");
  await beside();
  sb.relay.answer(first.json.requestId, await sb.phone.answer({ requestId: first.json.requestId, decision: "allow" }));
  await sb.waitFor(() => sb.relay.find("POST /v1/cc/decision").length === 2, { what: "the second card" });
  await sb.waitFor(() => sb.file("sessions/s1.hold").exists, { what: "its marker" });
  await beside(hook("Stop", { turn_id: T1 })); // a subagent's request outlives the turn
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toEqual([]);
  m.set({ over: ["ap1", "ap2"], news: [resolved("ap2")] }); // answered on the computer
  await ask.done;
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1);
  expect(await lastBlob(sb)).toMatchObject({ status: "done" });
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ lastEvent: "done", turnId: T1 });

  // Answered with nothing else going on: the next tool is told as ever.
  m.set({ approvals: [shell("ap3", "ls")] });
  row(sb, long);
  const again = sb.start("muse-ask", { stdin: asks });
  await sb.phone.answerNextDecision({ decision: "allow" }, { count: 3 });
  await again.done;
  const before = sent();
  row(sb, long);
  await status(hook("PostToolUse", { turn_id: T1, tool_name: "bash" }));
  expect(sent()).toBe(before + 1);
  expect(await lastBlob(sb)).toMatchObject({ status: "working" });

  // No answer in time: the terminal asks, and says so.
  m.set({ approvals: [shell("ap4", "ls")] });
  row(sb, long);
  const late = sb.start("muse-ask", { stdin: asks, env: { NOMO_APPROVE_HOLD_DEADLINE_MS: "2500" } });
  await sb.waitFor(() => sb.relay.find("POST /v1/cc/decision").length === 4, { what: "the last card" });
  await beside();
  await late.done;
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention" });
});

spec("BS-NEW-3129", "a subagent's request outlives a goal's turns: a later turn's end is held back too, and told for that turn once the request is over", { ...S0, entries: ["muse-ask", "muse-status"] }, async (sb) => {
  const m = muse(sb, { approvals: [shell("ap1", "ls", { turnId: T1, subagentOrigin: { subagentId: "tester" } })] });
  row(sb, { ts: Date.now() - 60_000, turnId: T1 });
  const status = (name: string, turn_id: string, more: object = {}) => sb.run("muse-status", { stdin: hook(name, { turn_id, ...more }) });
  const ask = sb.start("muse-ask", { stdin: asks });
  const card = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.waitFor(() => sb.file("sessions/s1.hold").exists, { what: "the card's marker" });
  const before = sb.relay.events().length;
  await status("PostToolUse", T2, { tool_name: "bash" });
  await status("Stop", T3, { tool_name: "submit_reminder_decision" }); // the goal reminder is no turn
  await status("Stop", T3, { agent_id: "tester" });
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ lastEvent: "working", turnId: T1 });
  await status("Stop", T2);
  expect(sb.relay.events().length).toBe(before);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toEqual([]);
  sb.relay.answer(card.json.requestId, await sb.phone.answer({ requestId: card.json.requestId, decision: "allow" }));
  await ask.done;
  expect(m.sent("approval/decide")).toHaveLength(1);
  expect(await lastBlob(sb)).toMatchObject({ status: "done" });
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ lastEvent: "done", turnId: T2 });
  await status("PostToolUse", T3, { tool_name: "bash" }); // the goal goes on
  expect(await lastBlob(sb)).toMatchObject({ status: "working" });
});

spec("BS-NEW-3127", "the held hook (Windows): a subagent's tool and the turn's end leave its card alone", { ...HELD, entries: ["muse-approve", "muse-status"] }, async (sb) => {
  openGate(sb);
  row(sb, { museAttach: false, turnId: T1, ts: Date.now() - 60_000 });
  const held = sb.start("muse-approve", { stdin: hook("PermissionRequest", { turn_id: T2, agent_id: "tester", tool_name: "bash", tool_input: { command: "ls" } }) });
  const post = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.relay.waitFor("GET /v1/cc/decision/:id");
  const sent = sb.relay.events().length;
  for (const e of [hook("PostToolUse", { turn_id: T1, tool_name: "bash" }), hook("PostToolUse", { turn_id: T2, agent_id: "tester", tool_name: "bash" }), hook("Stop", { turn_id: T1 })]) await sb.run("muse-status", { stdin: e });
  expect(sb.relay.events().length).toBe(sent);
  sb.relay.answer(post.json.requestId, await sb.phone.answer({ requestId: post.json.requestId, decision: "allow" }));
  expect((await held.done).stdout).toContain('"allow"');
  expect(await lastBlob(sb)).toMatchObject({ status: "done" });
});

spec("BS-NEW-3125", "a helper that dies with a message waiting: the phone's next try is said, the one under way is not said twice, an Interrupt stops what was sent before it", { ...S0, entries: ["cc-watchdog"] }, async (sb) => {
  const m = muse(sb, { hang: ["turn/start"] });
  row(sb);
  const env = { NOMO_NO_SERVICES: "lan,bridge,activity,presence,usage", NOMO_POLL_MS: "100" };
  const helper = await sb.helper.start({ env });
  let n = 0;
  const queue = async (command: object) => { sb.relay.queueCommand(await sb.phone.command({ sessionId: "s1", ...command } as any), `m${++n}`); await trigger(sb); };
  const say = (mid: string) => queue({ kind: "send-message", mid, text: mid });
  const said = () => m.sent("turn/start").map((p) => p.input[0].text);
  await say("mid-aaaaaaaa");
  await sb.waitFor(() => said().length > 0, { what: "the first message" });
  const nonces = () => sb.file("command-nonces.json").text.length;
  const before = nonces();
  await say("mid-bbbbbbbb");
  await sb.waitFor(() => nonces() > before, { what: "the second command" });
  await say("mid-bbbbbbbb"); // a repeat of one that still waits
  await queue({ kind: "interrupt-session" });
  await sb.waitFor(() => sb.trace("focus-terminal").some((t) => t.result === "reply-duplicate"), { what: "the repeat" });
  await sb.waitFor(() => sb.trace("focus-terminal").some((t) => t.why === "interrupted"), { what: "the stopped message" });
  expect(sb.file("sessions/s1.mid-bbbbbbbb.agy-reply").text).toBe("x");
  await say("mid-cccccccc"); // sent after the Interrupt: it stays
  await sb.waitFor(() => said().length > 1, { what: "the third message", timeoutMs: 20_000 });
  const order = m.calls().map((c) => c.method).filter((c) => c === "turn/start" || c === "turn/interrupt");
  expect(order).toEqual(["turn/start", "turn/interrupt", "turn/start"]);

  await say("mid-dddddddd"); // waits behind the third one
  await Bun.sleep(600);
  helper.kill("SIGKILL");
  await helper.done;
  expect(sb.file("sessions/s1.mid-cccccccc.agy-reply").text).toBe("w");
  expect(sb.file("sessions/s1.mid-dddddddd.agy-reply").exists).toBe(false);
  m.set({});
  await sb.helper.start({ env });
  await say("mid-cccccccc");
  await say("mid-dddddddd");
  await sb.waitFor(() => said().length > 2, { what: "the fourth message", timeoutMs: 20_000 });
  expect(said()).toEqual(["mid-aaaaaaaa", "mid-cccccccc", "mid-dddddddd"]);
});

// The frame Muse's built-in plan skill puts around a plan (waiting_plan.rs); the plan itself is invented.
const GO = "Reply `go` to start, or tell me what to adjust.";
const planOf = (body: string) => `Here's the plan. I haven't made any changes yet. ${GO}\n\n${body}\n\n${GO}`;

spec("BS-NEW-3134", "a plan that waits for a go-ahead: the row needs you and carries the plan, until the next turn, an Interrupt or the end", { ...S0, entries: ["muse-status"] }, async (sb) => {
  muse(sb, {});
  const run = (name: string, turn_id: string, more: object = {}) => sb.run("muse-status", { stdin: hook(name, { turn_id, ...more }) });
  const stop = (turn_id: string, last_assistant_message: string) => run("Stop", turn_id, { last_assistant_message });
  const plan = planOf("## Steps\n\n1. Create the file.\n2. Check it.");
  const record = () => sb.file("sessions/s1.json").json();
  await run("UserPromptSubmit", T1, { prompt: "Plan it" });
  await stop(T1, plan);
  expect(sb.relay.events().at(-1)).toMatchObject({ op: "update", prio: 1 });
  expect(JSON.stringify(sb.relay.events().at(-1))).not.toContain("Create the file"); // sealed
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention", plan, ...(WINDOWS ? {} : { controls: ["reply", "interrupt", "denyNote"] }) });
  expect(record()).toMatchObject({ lastEvent: "needsAttention", musePlanWaits: true });
  const sent = sb.relay.events().length;
  await stop(T1, plan); // once more
  expect(sb.relay.events().length).toBe(sent);

  await run("UserPromptSubmit", T2, { prompt: "go" });
  let blob = await lastBlob(sb);
  expect([blob.status, blob.plan, record().planFull, record().musePlanWaits]).toEqual(["working", undefined, undefined, undefined]);
  await stop(T2, "Done: I used `go` to build it.\n\nRun `go` test next.");
  blob = await lastBlob(sb);
  expect([blob.status, blob.plan]).toEqual(["done", undefined]);
  expect(sb.relay.find("POST /v1/cc/full")).toEqual([]); // nothing was cut

  // Too long for the card: shortened there, and the whole of it sealed beside it.
  const long = planOf(Array.from({ length: 200 }, (_, n) => `${n + 1}. Invented step number ${n + 1}.`).join("\n"));
  await run("UserPromptSubmit", T3, { prompt: "Plan more" });
  await stop(T3, long);
  blob = await lastBlob(sb);
  expect(blob.status).toBe("needsAttention");
  expect(blob.plan).toEndWith("\n…");
  const [full] = sb.relay.find("POST /v1/cc/full");
  expect(full!.json).toMatchObject({ sessionId: "s1", what: "plan" });
  expect(await sb.phone.open(full!.json.blob)).toMatchObject({ sessionId: "s1", what: "plan", content: long, complete: true });
  await run("Interrupt", T3);
  blob = await lastBlob(sb);
  expect([blob.status, blob.outcome, blob.plan]).toEqual(["done", "interrupted", undefined]);

  const T4 = T3.replace("-3000-", "-4000-");
  await run("UserPromptSubmit", T4, { prompt: "Plan again" });
  await stop(T4, plan);
  await run("SessionEnd", T4, { reason: "exit" });
  expect(sb.relay.events().at(-1)).toMatchObject({ op: "end" });
  expect((await lastBlob(sb)).plan).toBeUndefined();
});

spec("BS-NEW-3135", "a turn ends with a plan while a subagent's request is still open: the plan is told once the request is over", { ...S0, entries: ["muse-ask", "muse-status"] }, async (sb) => {
  muse(sb, { approvals: [shell("ap1", "ls", { turnId: T1, subagentOrigin: { subagentId: "tester" } })] });
  row(sb, { ts: Date.now() - 60_000, turnId: T1 });
  const ask = sb.start("muse-ask", { stdin: asks });
  const card = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.waitFor(() => sb.file("sessions/s1.hold").exists, { what: "the card's marker" });
  const before = sb.relay.events().length;
  const plan = planOf("1. Create the file.");
  await sb.run("muse-status", { stdin: hook("Stop", { turn_id: T1, last_assistant_message: plan }) });
  expect(sb.relay.events().length).toBe(before);
  sb.relay.answer(card.json.requestId, await sb.phone.answer({ requestId: card.json.requestId, decision: "allow" }));
  await ask.done;
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention", plan });
});

spec("BS-NEW-3136", "a plan waits, a subagent's request is open, and a goal's later turn ends without a plan: the old plan is over", { ...S0, entries: ["muse-ask", "muse-status"] }, async (sb) => {
  muse(sb, { approvals: [shell("ap1", "ls", { turnId: T1, subagentOrigin: { subagentId: "tester" } })] });
  row(sb, { ts: Date.now() - 60_000, turnId: T1 });
  await sb.run("muse-status", { stdin: hook("Stop", { turn_id: T1, last_assistant_message: planOf("1. Create the file.") }) });
  const ask = sb.start("muse-ask", { stdin: asks });
  const card = await sb.relay.waitFor("POST /v1/cc/decision");
  await sb.waitFor(() => sb.file("sessions/s1.hold").exists, { what: "the card's marker" });
  await sb.run("muse-status", { stdin: hook("Stop", { turn_id: T2, last_assistant_message: "All done." }) });
  sb.relay.answer(card.json.requestId, await sb.phone.answer({ requestId: card.json.requestId, decision: "allow" }));
  await ask.done;
  const blob = await lastBlob(sb);
  expect([blob.status, blob.plan]).toEqual(["done", undefined]);
  const { planFull, musePlanWaits } = sb.file("sessions/s1.json").json();
  expect([planFull, musePlanWaits || false]).toEqual([undefined, false]);
});

spec("BS-NEW-3137", "a subagent's request comes after a plan that waits: the phone shows the request, then the plan again", { ...S0, entries: ["muse-ask", "muse-status"] }, async (sb) => {
  const origin = { turnId: T1, subagentOrigin: { subagentId: "tester" } };
  const plan = planOf("1. Create the file.");
  const m = muse(sb, { approvals: [shell("ap1", "ls", origin)] });
  row(sb, { ts: Date.now() - 60_000, turnId: T1 });
  await sb.run("muse-status", { stdin: hook("Stop", { turn_id: T1, last_assistant_message: plan }) });
  // On a card.
  const ask = sb.start("muse-ask", { stdin: asks });
  const card = await sb.relay.waitFor("POST /v1/cc/decision");
  sb.relay.answer(card.json.requestId, await sb.phone.answer({ requestId: card.json.requestId, decision: "allow" }));
  await ask.done;
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention", plan });
  // Only the terminal can answer: "needs you" without the plan, said once.
  const takeover = { approvals: [shell("ap2", "ls", { ...origin, subject: { kind: "computerUseTakeover" } })] };
  const needsYou = async (from: number) => {
    await sb.waitFor(() => sb.relay.events().length > from, { what: "needs you about the request" });
    const blob = await lastBlob(sb);
    expect([blob.status, blob.plan]).toEqual(["needsAttention", undefined]);
  };
  m.set(takeover);
  let sent = sb.relay.events().length;
  const wait = sb.start("muse-ask", { stdin: asks });
  await needsYou(sent);
  m.set({ over: ["ap2"], news: [resolved("ap2")] });
  await wait.done;
  expect(sb.relay.events().length).toBe(sent + 2);
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention", plan });

  // Nobody can attach: the subagent's next tool says that its request is over.
  m.set({ refuse: true });
  sent = sb.relay.events().length;
  await sb.run("muse-ask", { stdin: asks });
  await needsYou(sent);
  await sb.run("muse-ask", { stdin: asks });
  expect(sb.relay.events().length).toBe(sent + 1);
  await sb.run("muse-status", { stdin: hook("PostToolUse", { turn_id: T2, tool_name: "bash", agent_id: "tester" }) });
  expect(await lastBlob(sb)).toMatchObject({ status: "needsAttention", plan });
  await sb.run("muse-status", { stdin: hook("UserPromptSubmit", { turn_id: T3, prompt: "go" }) });
  const blob = await lastBlob(sb);
  expect([blob.status, blob.plan]).toEqual(["working", undefined]);
});
