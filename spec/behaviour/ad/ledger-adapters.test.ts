// AD (ledger GAP fill): terminal focus, "Open on Mac" TUI locate, Codex title / discovery / ghost rows.
// Black box like terminal-focus.test.ts and open-on-mac-tui-locate.test.ts: every process is real (perl
// $0 rewrites, script(1) ptys), scoped to this sandbox by NOMO_TEST_PROC_TAG; only `osascript` and
// `herdr`, which the engine runs by name, are fakes.
import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { mkdirSync, readdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { type Sandbox, spec } from "../../harness";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };
const direct = { env: { NOMO_OUTBOX: "0" } };

let n = 0;
/** Deliver one sealed focus-terminal command for `sessionId` on a sweep POST (a dead trigger record's end
 *  carries it back) and return the helper's trace line for it. */
async function focus(sb: Sandbox, sessionId: string): Promise<Record<string, any>> {
  const id = `f${++n}`;
  sb.relay.queueCommand(await sb.phone.command({ kind: "focus-terminal", sessionId }), id);
  sb.record(`trigger-${id}`, { pid: await sb.deadPid() });
  await sb.helper.sweepOnce({ env: quiet });
  const line = sb.trace("focus-terminal").find((t) => t.id === id);
  expect(line).toBeDefined();
  return line!;
}

const scripts = (sb: Sandbox) => sb.fakeCalls("osascript").map((argv) => argv[1]!);
const activate = (bundleId: string) => `tell application id "${bundleId}" to activate`;
const GHOSTTY = "/Applications/Ghostty.app/Contents/MacOS/ghostty";
const ITERM = "/Applications/iTerm.app/Contents/MacOS/iTerm2";

// ── Terminal focus ─────────────────────────────────────────────────────────────────────────────

spec("BS-AD-58", "an iTerm2-owned tty gets the exact session AppleScript and is reported via iterm2", { platforms: ["darwin"], entries: ["cc-watchdog"] }, async (sb) => {
  const tui = await sb.tty("codex", { parents: [ITERM] });
  sb.record("s1", { pid: tui.pid });
  sb.fakeBin("osascript", "echo ok");
  const dev = `/dev/${tui.tty}`;

  expect(await focus(sb, "s1")).toMatchObject({ result: "focused", via: "iterm2", pid: tui.pid });
  expect(scripts(sb)).toEqual([[
    `tell application "iTerm"`,
    `\trepeat with w in windows`,
    `\t\trepeat with t in tabs of w`,
    `\t\t\trepeat with s in sessions of t`,
    `\t\t\t\tif tty of s is "${dev}" then`,
    `\t\t\t\t\tselect s`,
    `\t\t\t\t\tselect t`,
    `\t\t\t\t\tselect w`,
    `\t\t\t\t\tactivate`,
    `\t\t\t\t\treturn "ok"`,
    `\t\t\t\tend if`,
    `\t\t\tend repeat`,
    `\t\tend repeat`,
    `\tend repeat`,
    `end tell`,
    `return "none"`,
  ].join("\n")]);
});

spec("BS-AD-59", "a tty whose ancestry names no known app is unsupported and runs no osascript", { entries: ["cc-watchdog"] }, async (sb) => {
  const tui = await sb.tty("codex", { parents: ["sshd: karrix [priv]"] });
  sb.record("s1", { pid: tui.pid });
  sb.fakeBin("osascript", "echo ok");

  expect(await focus(sb, "s1")).toMatchObject({ result: "unsupported", pid: tui.pid });
  expect(sb.fakeCalls("osascript")).toEqual([]);
});

spec("BS-AD-60", "herdr: an exact pane title is focused and its real-tty client's app raised; bad JSON, a failed tab focus and no client each end right", { platforms: ["darwin"], entries: ["cc-watchdog"] }, async (sb) => {
  const panes = sb.path("~/panes.json");
  const focusExit = sb.path("~/focus-exit");
  sb.write(focusExit, "0");
  sb.fakeBin("herdr", `[ "$1" = pane ] && { cat ${JSON.stringify(panes)}; exit 0; }; exit "$(cat ${JSON.stringify(focusExit)})"`);
  sb.fakeBin("osascript", "exit 0");
  const title = "Review and clean up test cases for NOM-42";
  // A tty-less pid under a herdr process: herdr's daemon owns the pty, the pane is the correlation key.
  sb.record("s1", { pid: sb.liveProcess("claude", { parents: ["/opt/homebrew/bin/herdr server"] }).pid, title });
  sb.write(panes, { result: { type: "pane_list", panes: [
    { agent: "codex", agent_status: "idle", cwd: "/w", tab_id: "w2:tB", terminal_title_stripped: "api-status" },
    { agent: "claude", agent_status: "working", cwd: "/w", tab_id: "w2:t8", terminal_title_stripped: title },
  ] } });
  const tabFocus = () => sb.fakeCalls("herdr").filter((a) => a[0] === "tab");

  // No herdr client on a real terminal: the tab focus stands, nothing else is raised.
  expect(await focus(sb, "s1")).toMatchObject({ result: "focused", via: "herdr", reason: "focused-detached" });
  expect(sb.fakeCalls("herdr")).toEqual([["pane", "list"], ["tab", "focus", "w2:t8"]]);
  expect(sb.fakeCalls("osascript")).toEqual([]);

  // A herdr client attached on a real tty inside Ghostty: after the tab focus, Ghostty is activated.
  await sb.tty("/opt/homebrew/bin/herdr", { parents: [GHOSTTY] });
  expect(await focus(sb, "s1")).toMatchObject({ result: "focused", via: "herdr", reason: "herdr-focused" });
  expect(tabFocus()).toEqual([["tab", "focus", "w2:t8"], ["tab", "focus", "w2:t8"]]);
  expect(scripts(sb)).toEqual([activate("com.mitchellh.ghostty")]);

  // herdr's tab focus exits non-zero: herdr-cli-failed, nothing raised.
  sb.write(focusExit, "1");
  expect(await focus(sb, "s1")).toMatchObject({ result: "no-candidate", why: "herdr-cli-failed" });
  expect(tabFocus()).toHaveLength(3);
  expect(sb.fakeCalls("osascript")).toHaveLength(1);

  // A pane list that is not JSON: herdr-cli-failed before any tab focus.
  sb.write(focusExit, "0");
  sb.write(panes, "{ definitely not json");
  expect(await focus(sb, "s1")).toMatchObject({ why: "herdr-cli-failed" });
  expect(tabFocus()).toHaveLength(3);
  expect(sb.fakeCalls("osascript")).toHaveLength(1);
});

// ── Codex title, discovery, ghost rows ───────────────────────────────────────────────────────────

spec("BS-AD-61", "a Codex hook other than UserPromptSubmit never titles a session from its prompt", direct, async (sb) => {
  // No session_index row; the rollout holds only an injected context message (no real prompt).
  const rollout = sb.codexRollout("c1", [
    { type: "session_meta", payload: { id: "c1" } },
    { type: "event_msg", payload: { type: "user_message", message: "<environment_context>cwd</environment_context>" } },
  ]);
  await sb.run("codex-status", { stdin: { session_id: "c1", hook_event_name: "PreToolUse", turn_id: "t1", tool_name: "Bash", tool_input: { command: "ls" }, prompt: "**Do** it", cwd: "/tmp/p", transcript_path: rollout } });

  const events = sb.relay.events().filter((e) => e.sessionId === "c1");
  expect(events).toHaveLength(1);
  expect((await sb.phone.open(events[0].blob)).title).toBe("");
});

spec("BS-AD-62", "Codex discovery skips a live TUI whose pid a record (real or provisional) already holds", async (sb) => {
  const real = await sb.tty("/opt/bin/codex", { cwd: sb.path("~") });
  const provisional = await sb.tty("/opt/bin/codex", { cwd: sb.path("~") });
  const free = await sb.tty("/opt/bin/codex", { cwd: sb.path("~") });
  sb.record("019a0000-0000-7000-8000-000000000001", { agent: "codex", pid: real.pid });
  sb.record("held-2", { agent: "codex", pid: provisional.pid, provisional: true });
  await sb.helper.sweepOnce({ env: quiet });

  const posted = new Set(sb.relay.events().map((e) => e.sessionId));
  for (const pid of [real.pid, provisional.pid]) {
    expect(posted.has(`codex-pid-${pid}`)).toBe(false);
    expect(sb.file(`sessions/codex-pid-${pid}.json`).exists).toBe(false);
  }
  expect(posted.has(`codex-pid-${free.pid}`)).toBe(true); // the uncovered TUI is discovered
});

spec("BS-AD-63", "a never-tracked Codex prompt whose transcript_path names a missing file falls through to the rollout filename scan", direct, async (sb) => {
  const id = (k: number) => `019a0000-0000-7000-8000-${String(k).padStart(12, "0")}`;
  const hook = (sid: string) => sb.run("codex-status", {
    parentArgv: "codex",
    stdin: { session_id: sid, hook_event_name: "UserPromptSubmit", turn_id: "t1", prompt: "Real ask", cwd: "/tmp/p", transcript_path: sb.path(`~/gone/rollout-${sid}.jsonl`) },
  });
  const guards = (sid: string) => sb.trace("suppress").filter((t) => t.sessionId === sid).map((t) => [t.guard, t.reason]);
  const rowFor = (sid: string) => sb.file(`sessions/${sid}.json`).exists && sb.relay.events().some((e) => e.sessionId === sid);

  // No file at transcript_path, no rollout-*<id>.jsonl anywhere: an app-server internal job.
  await hook(id(1));
  expect(rowFor(id(1))).toBe(false);
  expect(guards(id(1))).toEqual([["codex-internal-no-rollout", "hook prompt exists but no transcript file or rollout can be found"]]);

  // The same missing transcript_path, but a rollout file for the id exists: the row is created.
  sb.codexRollout(id(2), []);
  await hook(id(2));
  expect(rowFor(id(2))).toBe(true);
  expect(guards(id(2))).toEqual([]);
});

// ── "Open on Mac" TUI locate ─────────────────────────────────────────────────────────────────────

spec("BS-AD-64", "Codex locate exits: record pid, live sentinel, dead sentinel, unique cwd, tied cwd, unmatched cwd, no TUI", { platforms: ["darwin"], entries: ["cc-watchdog"], timeoutMs: 45_000 }, async (sb) => {
  sb.fakeBin("osascript", "exit 0");
  for (const d of ["~/a", "~/b", "~/c"]) mkdirSync(sb.path(d));
  const [a, b, c] = ["~/a", "~/b", "~/c"].map((d) => realpathSync(sb.path(d))); // as the kernel reports it
  const ta = await sb.tty("/opt/bin/codex", { parents: [GHOSTTY], cwd: a });
  const tb = await sb.tty("/opt/bin/codex", { parents: [GHOSTTY], cwd: b });
  const codex = (fields: object) => ({ agent: "codex", pid: sb.livePid(), ...fields });

  // 1. The record's own pid is a live TUI.
  sb.record("own", codex({ pid: tb.pid, origin: { cwd: a } }));
  expect(await focus(sb, "own")).toMatchObject({ result: "focused", pid: tb.pid, reason: "record-pid" });

  // 2. The discovery sentinel names a live TUI. (Another record holds that pid, so the sweep's discovery
  //    never rewrites the sentinel row onto it.)
  sb.record("cover", codex({ pid: ta.pid }));
  sb.record(`codex-pid-${ta.pid}`, codex({ provisional: true }));
  expect(await focus(sb, `codex-pid-${ta.pid}`)).toMatchObject({ result: "focused", pid: ta.pid, reason: "sentinel-pid" });

  // 2b. A sentinel naming a dead pid is no candidate: two TUIs and nothing to correlate on.
  const dead = await sb.deadPid();
  sb.record(`codex-pid-${dead}`, codex({ provisional: true }));
  expect(await focus(sb, `codex-pid-${dead}`)).toMatchObject({ result: "ambiguous", reason: "ambiguous" });

  // 3. Exactly one TUI in the record's origin cwd.
  sb.record("cwd", codex({ origin: { cwd: b } }));
  expect(await focus(sb, "cwd")).toMatchObject({ result: "focused", pid: tb.pid, reason: "cwd-unique" });

  // 3c. A cwd no TUI runs in: the whole machine decides, and it has two.
  sb.record("nowhere", codex({ origin: { cwd: c } }));
  expect(await focus(sb, "nowhere")).toMatchObject({ result: "ambiguous" });

  // 3b. Two TUIs in the same cwd and no session start: no guess.
  const tc = await sb.tty("/opt/bin/codex", { parents: [GHOSTTY], cwd: b });
  sb.record("tied", codex({ origin: { cwd: b } }));
  expect(await focus(sb, "tied")).toMatchObject({ result: "ambiguous" });

  const raised = sb.fakeCalls("osascript").length;
  expect(raised).toBe(3);

  // No live codex TUI at all.
  for (const t of [ta, tb, tc]) await t.kill();
  sb.record("none", codex({ origin: { cwd: a } }));
  expect(await focus(sb, "none")).toMatchObject({ result: "no-candidate", reason: "no-candidate" });
  expect(sb.fakeCalls("osascript")).toHaveLength(raised);
});

spec("BS-AD-65", "a Claude or OpenCode record whose pid is dead or unusable focuses nothing, even with herdr, Claude.app or OpenCode.app running", async (sb) => {
  sb.fakeBin("osascript", "exit 0");
  sb.fakeBin("herdr", `echo '{"result":{"panes":[]}}'`);
  // Every owner a live pid could have been resurrected onto is running.
  sb.liveProcess("/opt/homebrew/bin/herdr server");
  sb.liveProcess("/Applications/Claude.app/Contents/MacOS/Claude");
  sb.liveProcess("/Applications/OpenCode.app/Contents/MacOS/OpenCode");
  // A sweep would retire a dead-pid record before its command drains, so the commands come over the LAN
  // between two sweeps (the first at start-up, the next an hour away).
  sb.record("keep"); // a live row, so the helper does not idle out
  // The rows below must be written after the first sweep (lan.json and the LAN key both come before it).
  await sb.helper.startPastFirstSweep({ env: { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "3600000" } });
  await sb.lanReady();
  const lanFocus = async (sessionId: string) => {
    const { nonce, reply } = await sb.phone.lan("command", { blob: await sb.phone.command({ kind: "focus-terminal", sessionId }) });
    expect(reply?.payload).toEqual({ ok: true });
    return sb.waitFor(() => sb.trace("focus-terminal").find((t) => t.id === `lan:${nonce}`), { what: `the focus trace for ${sessionId}` });
  };

  for (const agent of ["claude", "opencode"]) {
    sb.record(`${agent}-dead`, { agent, pid: await sb.deadPid() });
    expect(await lanFocus(`${agent}-dead`)).toMatchObject({ result: "no-candidate", reason: "no-candidate" });
    sb.record(`${agent}-nopid`, { agent, pid: 0 });
    expect(await lanFocus(`${agent}-nopid`)).toMatchObject({ result: "no-candidate", reason: "no-candidate" });
  }
  await sb.helper.stop();
  expect(sb.fakeCalls("osascript")).toEqual([]);
  expect(sb.fakeCalls("herdr")).toEqual([]);
});

spec("BS-AD-66", "an OpenCode record whose pid IS the OpenCode app's main process raises that process", { platforms: ["darwin"], entries: ["cc-watchdog"] }, async (sb) => {
  sb.fakeBin("osascript", "exit 0");
  const { pid } = sb.liveProcess("/Applications/OpenCode.app/Contents/MacOS/OpenCode");
  sb.record("oc", { agent: "opencode", pid });

  expect(await focus(sb, "oc")).toMatchObject({ result: "focused", pid, reason: "desktop-app", via: "app-activate" });
  expect(scripts(sb)).toEqual([activate("ai.opencode.desktop")]);
});

// ── Agent database lookups ───────────────────────────────────────────────────────────────────────

spec("BS-AD-79", "Antigravity's title and IDLE status are read from a WAL-mode summaries DB with neither -wal nor -shm, under a HOME with a space", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const id = "0f1e2d3c-4b5a-4968-8776-655443322110";
  const home = sb.path("~/a home");
  const dir = join(home, ".gemini", "antigravity-cli");
  const db = join(dir, "conversation_summaries.db");
  const idleAt = new Date(Date.now() + 5_000).toISOString().replace("T", " ").replace("Z", "+00:00");
  mkdirSync(dir, { recursive: true });
  const w = new Database(db);
  w.exec("pragma journal_mode=wal");
  w.exec("create table conversation_summaries (conversation_id text primary key, title text not null default '', status text not null default '', last_modified_time datetime not null)");
  w.run("insert into conversation_summaries values (?, ?, ?, ?)", [id, "Sum  the parts", "CASCADE_RUN_STATUS_IDLE", idleAt]);
  w.exec("pragma wal_checkpoint(truncate)");
  w.close();
  for (const ext of ["-wal", "-shm"]) rmSync(db + ext, { force: true }); // the CLI's DB between sessions
  expect(readdirSync(dir)).toEqual(["conversation_summaries.db"]);
  expect([...readFileSync(db).subarray(18, 20)]).toEqual([2, 2]); // a WAL-mode file
  const before = readFileSync(db);

  const env = { HOME: home };
  const transcriptPath = join(dir, "brain", id, ".system_generated", "logs", "transcript_full.jsonl");
  await sb.run("antigravity-status", { args: ["PreInvocation"], env, stdin: { conversationId: id, transcriptPath, workspacePaths: ["/tmp/p"] } });
  // The helper's settle: hook-quiet past the 10 s grace (a clock 15 s ahead), the DB says IDLE → done.
  await sb.helper.sweepOnce({ env: { ...quiet, ...env, NOMO_TEST_NOW_MS: String(Date.now() + 15_000) } });

  const [start, settled, ...more] = sb.relay.events();
  expect(more).toEqual([]);
  expect(await sb.phone.open(start.blob)).toMatchObject({ status: "working", title: "Sum the parts", agent: "antigravity" });
  expect(settled).toMatchObject({ sessionId: id, op: "done" });
  expect(await sb.phone.open(settled.blob)).toMatchObject({ status: "done", title: "Sum the parts" });
  expect(readFileSync(db)).toEqual(before);
  expect(readdirSync(dir).filter((f) => f.startsWith("conversation_summaries"))).toEqual(["conversation_summaries.db"]); // nothing written beside it
});
