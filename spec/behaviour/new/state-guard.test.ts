// NEW: the Rust engine's whole-state-folder guard and the helper's bounded scan work (NOM-236, plan D93-D95,
// D18). TypeScript guards only the outbox, follows links in the activity listing, decodes a .zst rollout
// whole and sleeps through a signal in the hold's re-ask wait; 2.5.5 deletes it, so these are rust only.
import { expect } from "bun:test";
import { chmodSync, cpSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import * as zlib from "node:zlib";
import { type Proc, type Sandbox, spec } from "../../harness";

const rust = { engines: ["rust" as const] };

const prompt = (sid: string) => ({ session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" });
const bashInput = (sb: Sandbox) => ({
  session_id: "h1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
});

/** Every entry under `dir`, never through a link: `<path>` for a folder, `<path> -> <target>` for a link,
 *  `<path>=<content>` for a file. Two equal snapshots mean nothing was created, changed or removed. */
const tree = (dir: string, rel = ""): string[] => readdirSync(join(dir, rel)).sort().flatMap((name) => {
  const path = rel ? `${rel}/${name}` : name;
  const st = lstatSync(join(dir, path));
  if (st.isSymbolicLink()) return [`${path} -> link`];
  if (st.isDirectory()) return [path, ...tree(dir, path)];
  return [`${path}=${readFileSync(join(dir, path), "utf8")}`];
});

spec("BS-NEW-124", "D93: a state folder that is a link, belongs to another user, or holds a linked sessions/ folder is used by no entry: hooks and holds exit 0 silently and send nothing, the helper does nothing, nothing is written through the link, and a command says why", { ...rust, entries: ["cc-status", "cc-permission", "cc-watchdog", "status-cmd"] }, async (sb) => {
  const cc = sb.path("");
  const events = (sid: string) => sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === sid);
  const untouched = async (what: string, folder: string, env: Record<string, string> = {}) => {
    const before = tree(folder);
    const requests = sb.relay.requests.length;
    const hook = await sb.run("cc-status", { stdin: prompt(`${what}-hook`), env: { NOMO_OUTBOX: "0", ...env } });
    expect({ what, exit: hook.exitCode, stdout: hook.stdout }).toEqual({ what, exit: 0, stdout: "" });
    const hold = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "100", ...env } });
    expect({ what, exit: hold.exitCode, stdout: hold.stdout }).toEqual({ what, exit: 0, stdout: "" });
    const sweep = await sb.helper.sweepOnce({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", ...env } });
    expect({ what, exit: sweep.exitCode }).toEqual({ what, exit: 0 });
    // Not a request of any kind (no event, no card, no sweep), and not a byte written, read-modified or removed.
    expect({ what, requests: sb.relay.requests.slice(requests).map((q) => `${q.method} ${q.path}`) }).toEqual({ what, requests: [] });
    expect({ what, tree: tree(folder) }).toEqual({ what, tree: before });
    const status = await sb.run("status-cmd", { args: ["claude"], env });
    expect({ what, exit: status.exitCode }).toEqual({ what, exit: 1 });
    return status.stdout;
  };

  // (a) The state folder is a link to a real, paired folder: nothing reads or writes through it.
  const real = join(sb.root, "real-cc");
  renameSync(cc, real);
  symlinkSync(real, cc);
  expect(await untouched("root-link", real)).toBe(`Nomo can't use ${cc}: it is a symbolic link, and Nomo never follows one there. Nothing was changed.\n`);
  rmSync(cc);
  renameSync(real, cc);

  // (b) The folder belongs to another user (an agent run under sudo that keeps HOME).
  expect(await untouched("owner", cc, { NOMO_TEST_UID: String(process.getuid!() + 1) })).toContain("it belongs to another user");

  // (c) sessions/ is a link: no record is written into the folder it points at.
  const elsewhere = join(sb.root, "elsewhere");
  mkdirSync(elsewhere);
  rmSync(sb.path("sessions"), { recursive: true, force: true });
  symlinkSync(elsewhere, sb.path("sessions"));
  expect(await untouched("sessions-link", cc)).toContain(`Nomo can't use ${join(cc, "sessions")}: it is a symbolic link`);
  expect(readdirSync(elsewhere)).toEqual([]);

  // Control: a real sessions/ again, and the same hook is delivered and recorded.
  rmSync(sb.path("sessions"));
  const ok = await sb.run("cc-status", { stdin: prompt("ctl"), env: { NOMO_OUTBOX: "0" } });
  expect(ok.exitCode).toBe(0);
  expect(events("ctl")).toHaveLength(1);
  expect(sb.file("sessions/ctl.json").exists).toBe(true);
  expect(sb.file("last-hook-claude").exists).toBe(true);
});

spec("BS-NEW-128", "D93: a running helper whose state folder is swapped under it (a copy renamed into place, its own pidfile included) stops within one sweep instead of adopting the new folder", { ...rust, entries: ["cc-watchdog"] }, async (sb) => {
  const helper = await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" } });
  const cc = sb.path("");
  const copy = join(sb.root, "copy-cc");
  cpSync(cc, copy, { recursive: true }); // watchdog.pid included: the copy still names this helper
  renameSync(cc, join(sb.root, "started-in"));
  renameSync(copy, cc);
  // 100 ms sweeps: 5 s is fifty of them. A helper that adopted the copy would linger for its idle grace.
  const exited = await Promise.race([helper.done.then(() => true), Bun.sleep(5000).then(() => false)]);
  expect(exited).toBe(true);
});

spec("BS-NEW-125", "D94: a group- or world-accessible state folder (umask 002) is tightened to 0700 with its sessions/ and cursor-ignored/ before anything is read, and the hook carries on", { ...rust, entries: ["cc-status"] }, async (sb) => {
  mkdirSync(sb.path("cursor-ignored"), { recursive: true });
  chmodSync(sb.path(""), 0o775);
  chmodSync(sb.path("sessions"), 0o777);
  chmodSync(sb.path("cursor-ignored"), 0o770);
  const r = await sb.run("cc-status", { stdin: prompt("s1"), env: { NOMO_OUTBOX: "0" } });
  expect(r.exitCode).toBe(0);
  expect(sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === "s1")).toHaveLength(1);
  // The staff group can no longer enter the folder, so it cannot swap a single entry in it.
  expect(["", "sessions", "cursor-ignored"].map((f) => [f, sb.file(f).mode])).toEqual([["", "0700"], ["sessions", "0700"], ["cursor-ignored", "0700"]]);
  expect(sb.file("sessions/s1.json").mode).toBe("0600");
});

const at = (s: number) => new Date(Date.now() - 3_600_000 + s * 1000).toISOString();
const reply = (id: string, output: number) => JSON.stringify({
  type: "assistant", sessionId: "s", requestId: `r-${id}`, timestamp: at(0),
  message: { id, model: "claude-test-1", usage: { input_tokens: 2, output_tokens: output, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 } },
}) + "\n";

spec("BS-NEW-126", "D95: the activity scan never walks into a link inside an agent's folder (nor round a loop), and a .jsonl.zst rollout that decodes past 256 MiB counts nothing; the real transcript beside them counts as before", { ...rust, entries: ["reset"], timeoutMs: 60_000 }, async (sb) => {
  sb.write("~/.claude/projects/p/real.jsonl", reply("m1", 10));
  sb.write("~/outside/p2/behind.jsonl", reply("m2", 100));
  symlinkSync(sb.path("~/outside"), sb.path("~/.claude/projects/linked"));
  symlinkSync(sb.path("~/.claude/projects"), sb.path("~/.claude/projects/p/loop"));
  // A Codex rollout whose first frame holds a whole counted turn, followed by 300 frames of 1 MiB of
  // newlines each: a few KB on disk, 300 MiB decoded.
  const created = Math.floor(Date.now() / 1000) - 3600;
  const t = (s: number) => new Date(created * 1000 + s * 1000).toISOString();
  const turn = [
    { timestamp: t(0), type: "session_meta", payload: {} },
    { timestamp: t(0), type: "turn_context", payload: { model: "gpt-5" } },
    { timestamp: t(1), type: "event_msg", payload: { type: "task_started", turn_id: "turn-a" } },
    { timestamp: t(2), type: "event_msg", payload: { type: "token_count", info: { total_token_usage: { total_tokens: 70 }, last_token_usage: { input_tokens: 70, cached_input_tokens: 0, output_tokens: 0 } } } },
  ];
  const compress = (zlib as unknown as { zstdCompressSync: (b: Buffer) => Buffer }).zstdCompressSync;
  const head = compress(Buffer.from(turn.map((l) => JSON.stringify(l)).join("\n") + "\n"));
  const padding = compress(Buffer.alloc(1024 * 1024, "\n"));
  const id = "019abcde-0000-7000-8000-000000000126";
  sb.write(`${sb.codexHome}/sessions/2026/01/01/rollout-2026-01-01T00-00-00-${id}.jsonl.zst`, Buffer.concat([head, ...Array<Buffer>(300).fill(padding)]));

  const r = await sb.run("reset", { timeoutMs: 45_000 });
  expect(r.timedOut).toBe(false);
  const full = sb.relay.find("POST /v1/cc/full").at(-1)!;
  expect((await sb.phone.open(full.json.blob)).days.map((d: { a: string; u: unknown }) => [d.a, d.u]))
    .toEqual([["claude", [{ m: "claude-test-1", i: 2, o: 10, cw: 0, cr: 0 }]]]);
});

spec("BS-NEW-127", "D18: a signal in the hold's 4 s re-ask wait ends the hold at once (not when the wait runs out), with no second card and the first one withdrawn", { ...rust, entries: ["cc-permission"] }, async (sb) => {
  // Production cadence (no NOMO_HOLD_POLL_MS): the re-ask wait is the full 4 s.
  sb.record("h1", { op: "update", prio: 0, lastEvent: "working", ts: Date.now() });
  let hold: Proc | undefined;
  let killedAt = 0;
  sb.relay.on("POST /v1/cc/decision", () => {
    if (!killedAt) setTimeout(() => { killedAt = Date.now(); hold!.kill("SIGTERM"); }, 200);
    return { json: { hold: false } };
  });
  hold = sb.start("cc-permission", { stdin: bashInput(sb) });
  const r = await hold.done;
  const afterSignal = Date.now() - killedAt;
  expect(killedAt).toBeGreaterThan(0);
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  // TypeScript sleeps the wait out (~3.8 s more); the Rust hold wakes on the signal itself.
  expect(afterSignal).toBeLessThan(2000);
  const [first, ...again] = sb.relay.find("POST /v1/cc/decision");
  expect(again).toEqual([]);
  expect(sb.relay.find("POST /v1/cc/decision/resolve").map((q) => q.json)).toEqual([{ requestId: first!.json.requestId }]);
});
