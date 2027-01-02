// NEW: a tool that runs beside a prompt waiting on the phone (a parallel call, or a subagent's) leaves the card
// alone, and the row still works again once the prompt is over: Allow, Deny, and the terminal first.
import { expect } from "bun:test";
import { spec, type Sandbox } from "../../harness";

const S0 = { env: { NOMO_OUTBOX: "0", NOMO_HOLD_POLL_MS: "100", DEVIN_PROJECT_DIR: "/tmp/proj/api" } };
const WINDOWS = process.platform === "win32"; // no signals: every kill there is TerminateProcess, nothing of the hook runs after it
const ASKED = { command: "rm -rf build", description: "Clean" };
const claude = (hook_event_name: string, extra: object = {}) => ({ session_id: "s1", hook_event_name, cwd: "/tmp/p", transcript_path: "", permission_mode: "default", ...extra });
const bash = (hook_event_name: string, tool_input: object, extra: object = {}) => claude(hook_event_name, { tool_name: "Bash", tool_input, ...extra });
const row = (sb: Sandbox, id = "s1") => sb.file(`sessions/${id}.json`).json();

/** Start the hold, and wait for its card and marker. */
async function card(sb: Sandbox, entry: string, stdin: object, id: string) {
  const count = sb.relay.find("POST /v1/cc/decision").length + 1;
  const hold = sb.start(entry, { stdin });
  const { requestId } = (await sb.relay.waitFor("POST /v1/cc/decision", { count })).json;
  await sb.waitFor(() => (sb.file(`sessions/${id}.hold`).exists && sb.file(`sessions/${id}.hold`).json().requestId === requestId) || null, { what: "this card's marker" });
  return { hold, requestId, answer: async (a: any) => sb.relay.answer(requestId, await sb.phone.answer({ requestId, ...a })) };
}

spec("BS-NEW-3131", "Claude Code: tools beside a waiting prompt send nothing; the row works again after Allow, Deny and an answer in the terminal", { ...S0, entries: ["cc-permission", "cc-status", "cc-watchdog"] }, async (sb) => {
  const status = (stdin: object) => sb.run("cc-status", { stdin });
  const quiet = async () => {
    const before = [sb.relay.events().length, sb.file("sessions/s1.json").text];
    for (const e of [
      bash("PostToolUse", { command: "ls" }),
      bash("PreToolUse", { command: "pwd" }, { agent_id: "a1", agent_type: "Explore" }),
      bash("PostToolUse", { command: "pwd" }, { agent_id: "a1", agent_type: "Explore" }),
    ]) await status(e);
    expect([sb.relay.events().length, sb.file("sessions/s1.json").text]).toEqual(before);
  };
  const flip = () => status(claude("Notification", { notification_type: "permission_prompt", message: "Claude needs your permission to use Bash" }));
  const lastStatus = async () => (await sb.phone.open(sb.relay.events().at(-1)!.blob)).status;

  // Allow, and Deny: the hold itself settles the row, and owes the relay that.
  for (const decision of ["allow", "deny"]) {
    sb.record("s1", { op: "update", prio: 0, lastEvent: "working", ts: Date.now() - 1000 });
    const c = await card(sb, "cc-permission", bash("PermissionRequest", ASKED), "s1");
    await quiet();
    await flip();
    await quiet();
    await c.answer({ decision });
    expect((await c.hold.done).stdout).toContain(`"${decision}"`);
    expect(row(sb)).toMatchObject({ op: "update", prio: 0, lastEvent: "working", updatePending: true });
    await status(bash("PreToolUse", { command: "date" })); // nothing waits any more: told as ever
    expect(await lastStatus()).toBe("working");
  }

  // The terminal first, and nobody tells the hook (Windows): the asked call's own end takes the card down.
  sb.record("s1", { op: "update", prio: 0, lastEvent: "working", ts: Date.now() - 1000 });
  const c = await card(sb, "cc-permission", bash("PermissionRequest", ASKED), "s1");
  await flip();
  await quiet();
  const before = sb.relay.events().length;
  await status(bash("PostToolUse", { description: "Clean", command: "rm -rf build" }));
  expect(sb.relay.events().length).toBe(before + 1);
  expect(await lastStatus()).toBe("working");
  // The terminal first, and the hook is told (macOS, Linux): it withdraws the card and settles the row.
  await flip();
  c.hold.kill("SIGTERM");
  await c.hold.done;
  const resolved = () => sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json.requestId);
  expect(resolved()).toEqual(WINDOWS ? [] : [c.requestId]);
  if (!WINDOWS) expect(row(sb)).toMatchObject({ prio: 0, lastEvent: "working" });

  // A question answered in the terminal: its own PostToolUse is never held back.
  const questions = [{ question: "Which one?", header: "Pick", multiSelect: false, options: [{ label: "A", description: "" }, { label: "B", description: "" }] }];
  const q = await card(sb, "cc-permission", claude("PermissionRequest", { tool_name: "AskUserQuestion", tool_input: { questions } }), "s1");
  const sent = sb.relay.events().length;
  await status(claude("PostToolUse", { tool_name: "AskUserQuestion", tool_input: { questions, answers: { "Which one?": "A" } } }));
  expect(sb.relay.events().length).toBe(sent + 1);
  q.hold.kill("SIGTERM");
  await q.hold.done;

  // The hook is ended outright (Claude Code on Windows, on a terminal No): its marker stays behind, but holds no
  // tool back any more, so the row works again; the helper takes the card down.
  const k = await card(sb, "cc-permission", bash("PermissionRequest", ASKED), "s1");
  await flip();
  await quiet();
  k.hold.kill("SIGKILL");
  await k.hold.done;
  expect(resolved()).not.toContain(k.requestId);
  expect(sb.file("sessions/s1.hold").exists).toBe(true);
  const last = sb.relay.events().length;
  await status(bash("PostToolUse", { command: "ls" }));
  expect(sb.relay.events().length).toBe(last + 1);
  expect(await lastStatus()).toBe("working");
  expect(row(sb)).toMatchObject({ prio: 0, lastEvent: "working" });
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence,usage", NOMO_POLL_MS: "100" } });
  await sb.waitFor(() => !sb.file("sessions/s1.hold").exists || null, { what: "the helper's prune" });
  expect(resolved()).toContain(k.requestId);
});

spec("BS-NEW-3132", "Devin: a tool beside a waiting prompt sends nothing; the row works again after Allow and Deny, and an Interrupt still stops the turn", { ...S0, entries: ["devin-approve", "devin-status"] }, async (sb) => {
  const ev = (hook_event_name: string, command: string) => ({ hook_event_name, session_id: "d1", prompt_id: "p1", tool_name: "exec", tool_input: { command } });
  const old = { agent: "devin", turnId: "p1", op: "update", prio: 1, lastEvent: "needsAttention", ts: Date.now() - 60_000 };
  for (const decision of ["allow", "deny"]) {
    sb.record("d1", old);
    const c = await card(sb, "devin-approve", ev("PermissionRequest", "rm -rf build"), "d1");
    const before = sb.relay.events().length;
    await sb.run("devin-status", { stdin: ev("PostToolUse", "ls") });
    expect(sb.relay.events().length).toBe(before);
    await c.answer({ decision });
    await c.hold.done;
    expect(row(sb, "d1")).toMatchObject({ op: "update", prio: 0, lastEvent: "working", updatePending: true });
  }
  sb.record("d1", old);
  const c = await card(sb, "devin-approve", ev("PermissionRequest", "rm -rf build"), "d1");
  sb.write("sessions/d1.interrupt", { at: Date.now() });
  expect((await sb.run("devin-status", { stdin: ev("PostToolUse", "ls") })).stdout).toContain('"continue":false');
  expect(sb.relay.events().at(-1)!.op).toBe("done");
  c.hold.kill("SIGTERM");
  await c.hold.done;
});
