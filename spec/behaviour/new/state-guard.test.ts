// NEW: the engine's whole-state-folder guard and the helper's bounded scan work (NOM-236, plan D93-D98,
// D16, D18, D40, D60). The TypeScript engine guarded only the outbox, followed links in the activity
// listing, decoded a .zst rollout whole and slept through a signal in the hold's re-ask wait.
import { expect } from "bun:test";
import { chmodSync, cpSync, lstatSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import * as zlib from "node:zlib";
import { PLUGIN, type Proc, type Sandbox, spec } from "../../harness";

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

spec("BS-NEW-124", "D93: a state folder that is a link, belongs to another user, or holds a linked sessions/ folder is used by no entry: hooks and holds exit 0 silently and send nothing, the helper does nothing, nothing is written through the link, and a command says why", { entries: ["cc-status", "cc-permission", "cc-watchdog", "status-cmd"] }, async (sb) => {
  const cc = sb.path("");
  const events = (sid: string) => sb.relay.find("POST /v1/cc/event").filter((q) => q.json?.sessionId === sid);
  const untouched = async (what: string, folder: string, env: Record<string, string> = {}, cwd?: string) => {
    const before = tree(folder);
    const requests = sb.relay.requests.length;
    const hook = await sb.run("cc-status", { stdin: prompt(`${what}-hook`), env: { NOMO_OUTBOX: "0", ...env }, cwd });
    expect({ what, exit: hook.exitCode, stdout: hook.stdout }).toEqual({ what, exit: 0, stdout: "" });
    const hold = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "100", ...env }, cwd });
    expect({ what, exit: hold.exitCode, stdout: hold.stdout }).toEqual({ what, exit: 0, stdout: "" });
    const sweep = await sb.helper.sweepOnce({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", ...env }, cwd });
    expect({ what, exit: sweep.exitCode }).toEqual({ what, exit: 0 });
    // Not a request of any kind (no event, no card, no sweep), and not a byte written, read-modified or removed.
    expect({ what, requests: sb.relay.requests.slice(requests).map((q) => `${q.method} ${q.path}`) }).toEqual({ what, requests: [] });
    expect({ what, tree: tree(folder) }).toEqual({ what, tree: before });
    const status = await sb.run("status-cmd", { args: ["claude"], env, cwd });
    expect({ what, exit: status.exitCode }).toEqual({ what, exit: 1 });
    return status.stdout;
  };

  // (a) The state folder is a link to a real, paired folder: nothing reads or writes through it.
  const real = join(sb.root, "real-cc");
  renameSync(cc, real);
  symlinkSync(real, cc);
  expect(await untouched("root-link", real)).toBe(`${cc} is a link. For your security, Nomo only uses a real folder here. Replace the link with the folder itself, then run status again. Nothing was changed.\n`);
  rmSync(cc);
  renameSync(real, cc);

  // (b) The folder belongs to another user (an agent run under sudo that keeps HOME).
  expect(await untouched("owner", cc, { NOMO_TEST_UID: String(process.getuid!() + 1) })).toContain(`${cc} belongs to another user, most likely root from an earlier run under sudo. For your security, Nomo only uses a folder you own`);

  // (c) sessions/ is a link: no record is written into the folder it points at.
  const elsewhere = join(sb.root, "elsewhere");
  mkdirSync(elsewhere);
  rmSync(sb.path("sessions"), { recursive: true, force: true });
  symlinkSync(elsewhere, sb.path("sessions"));
  expect(await untouched("sessions-link", cc)).toContain(`${join(cc, "sessions")} is a link. For your security, Nomo only uses a real folder here.`);
  expect(readdirSync(elsewhere)).toEqual([]);

  rmSync(sb.path("sessions"));

  // (d) A relative NOMO_CC_DIR names a folder in the agent's project (F6): a repository could ship one.
  const project = join(sb.root, "project");
  cpSync(cc, join(project, "rel-cc"), { recursive: true });
  expect(await untouched("relative", join(project, "rel-cc"), { NOMO_CC_DIR: "rel-cc" }, project))
    .toBe("rel-cc is not an absolute path. For your security, Nomo only uses a state folder named from the root (NOMO_CC_DIR must start with /). Fix it, then run status again. Nothing was changed.\n");

  // Control: a real sessions/ again, and the same hook is delivered and recorded.
  const ok = await sb.run("cc-status", { stdin: prompt("ctl"), env: { NOMO_OUTBOX: "0" } });
  expect(ok.exitCode).toBe(0);
  expect(events("ctl")).toHaveLength(1);
  expect(sb.file("sessions/ctl.json").exists).toBe(true);
  expect(sb.file("last-hook-claude").exists).toBe(true);
});

spec("BS-NEW-128", "D93: a running helper whose state folder is swapped under it (a copy renamed into place, its own pidfile included) stops within one sweep instead of adopting the new folder", { entries: ["cc-watchdog"] }, async (sb) => {
  const helper = await sb.helper.start({ env: { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" } });
  const cc = sb.path("");
  const copy = join(sb.root, "copy-cc");
  // watchdog.pid included: the copy still names this helper. A write's `.tmp` is skipped, as every reader
  // skips it: the running helper can rename it away mid-copy.
  cpSync(cc, copy, { recursive: true, filter: (src) => !src.endsWith(".tmp") });
  renameSync(cc, join(sb.root, "started-in"));
  // The helper's next write (its first usage save) used to make the folder again in this gap, so this rename
  // failed with ENOTEMPTY: a folder removed under a running entry is never made again (D88, fsx::keep_state_root).
  renameSync(copy, cc);
  // 100 ms sweeps: 5 s is fifty of them. A helper that adopted the copy would linger for its idle grace.
  const exited = await Promise.race([helper.done.then(() => true), Bun.sleep(5000).then(() => false)]);
  expect(exited).toBe(true);
});

spec("BS-NEW-125", "D94: a group- or world-accessible state folder (umask 002) is tightened to 0700 with its sessions/ and cursor-ignored/ before anything is read, and the hook carries on", { entries: ["cc-status"] }, async (sb) => {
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

spec("BS-NEW-126", "D95: the activity scan never walks into a link inside an agent's folder (nor round a loop), and a .jsonl.zst rollout that decodes past 256 MiB counts nothing; the real transcript beside them counts as before", { entries: ["reset"], timeoutMs: 60_000 }, async (sb) => {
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
  const bomb = sb.write(`${sb.codexHome}/sessions/2026/01/01/rollout-2026-01-01T00-00-00-${id}.jsonl.zst`, Buffer.concat([head, ...Array<Buffer>(300).fill(padding)]));

  const r = await sb.run("reset", { timeoutMs: 45_000 });
  expect(r.timedOut).toBe(false);
  const full = sb.relay.find("POST /v1/cc/full").at(-1)!;
  expect((await sb.phone.open(full.json.blob)).days.map((d: { a: string; u: unknown }) => [d.a, d.u]))
    .toEqual([["claude", [{ m: "claude-test-1", i: 2, o: 10, cw: 0, cr: 0 }]]]);
  // F5: the over-cap rollout is remembered at its size, so later cycles skip it instead of decoding up to
  // 256 MiB again every hour (a rewrite of it, another size, is tried afresh).
  expect(sb.file("activity-cursor.json").json<Record<string, { offset: number }>>()[bomb]?.offset).toBe(statSync(bomb).size);
});

spec("BS-NEW-127", "D18: a signal in the hold's 4 s re-ask wait ends the hold at once (not when the wait runs out), with no second card and the first one withdrawn", { entries: ["cc-permission"] }, async (sb) => {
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

spec("BS-NEW-129", "D16: a config.json that is a link (a dotfile manager's) or not a regular file is still never read, and status and pair now say why in plain words; hooks stay silent", { entries: ["cc-status", "status-cmd", "pair"] }, async (sb) => {
  const real = join(sb.root, "dotfiles-config.json");
  const config = sb.file("config.json").text;
  renameSync(sb.path("config.json"), real);
  symlinkSync(real, sb.path("config.json"));

  const hook = await sb.run("cc-status", { stdin: prompt("s1"), env: { NOMO_OUTBOX: "0" } });
  expect({ exit: hook.exitCode, stdout: hook.stdout, stderr: hook.stderr }).toEqual({ exit: 0, stdout: "", stderr: "" });
  expect(sb.relay.find("POST /v1/cc/event")).toEqual([]); // the link is not followed: unpaired

  const status = await sb.run("status-cmd", { args: ["claude"] });
  expect(status.exitCode).toBe(0);
  expect(status.stdout).toContain("NOT PAIRED");
  expect(status.stdout).toContain("config.json is a link. For your security, Nomo only reads a real file here. Replace the link with the file itself (cp -L), then run status again.");

  const pair = await sb.run("pair");
  expect(pair.exitCode).toBe(1);
  expect(pair.stdout).toBe("config.json is a link. For your security, Nomo only reads a real file here. Replace the link with the file itself (cp -L), then run pair again. Nothing was changed.\n");
  expect(lstatSync(sb.path("config.json")).isSymbolicLink()).toBe(true);
  expect(readFileSync(real, "utf8")).toBe(config);
  expect(sb.relay.requests).toEqual([]);

  // Not a regular file at all (a folder in its place): the same rule, the same plain words.
  rmSync(sb.path("config.json"));
  mkdirSync(sb.path("config.json"));
  expect((await sb.run("status-cmd", { args: ["claude"] })).stdout).toContain("config.json is not a regular file. For your security, Nomo only reads a real file here. Remove it, then run status again.");

  // Control: the real file in place again reads as paired, with no such sentence.
  rmSync(sb.path("config.json"), { recursive: true });
  renameSync(real, sb.path("config.json"));
  const ok = await sb.run("status-cmd", { args: ["claude"] });
  expect(ok.stdout).not.toContain("For your security");
  expect(ok.stdout).not.toContain("NOT PAIRED");
});

spec("BS-NEW-130", "D40: a LAN answer whose /decision/resolve echo gets no response traces one {event:\"lan\",result:\"echo-failed\",requestId}; the phone's answer is still ok", { entries: ["cc-watchdog"] }, async (sb) => {
  sb.relay.on("POST /v1/cc/decision/resolve", () => ({ drop: true }));
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_TIME_SCALE: "0.1", NOMO_POLL_MS: "100" } });
  await sb.lanReady();
  const answerBlob = await sb.phone.answer({ requestId: "req-40", decision: "allow" });
  expect((await sb.phone.lan("answer", { requestId: "req-40", answerBlob })).reply?.payload).toEqual({ ok: true });
  await sb.relay.waitFor("POST /v1/cc/decision/resolve", { answered: true });
  const failed = () => sb.trace("lan").filter((l) => l.result === "echo-failed");
  await sb.waitFor(() => failed().length > 0 || null, { what: "the echo-failed line" });
  await sb.helper.stop();
  expect(failed()).toEqual([expect.objectContaining({ event: "lan", result: "echo-failed", requestId: "req-40" })]);
  expect(sb.relay.find("POST /v1/cc/decision/resolve")).toHaveLength(1); // never retried
  expect(sb.file("gone-strikes").exists).toBe(false);
});

spec("BS-NEW-131", "D60: reset clears a session record whose pid is 0 or negative (no process), and keeps a live one", { entries: ["reset"] }, async (sb) => {
  sb.record("zero", { pid: 0 });
  sb.record("minus-one", { pid: -1 });
  sb.record("minus-many", { pid: -4242 });
  sb.record("live", {});
  const r = await sb.run("reset");
  expect(r.exitCode).toBe(0);
  expect(["zero", "minus-one", "minus-many", "live"].map((id) => [id, sb.file(`sessions/${id}.json`).exists]))
    .toEqual([["zero", false], ["minus-one", false], ["minus-many", false], ["live", true]]);
});

spec("BS-NEW-134", "D98: a state folder that was WRITABLE by other users is tightened, traced once, and distrusted: the hook shim is reinstalled over a plant, status says to pair again, and a new pairing clears the warning; a linked shim is never taken for ours", { entries: ["cc-status", "status-cmd", "pair"], env: { NOMO_DEV_UPKEEP: "1" } }, async (sb) => {
  const shimSource = readFileSync(join(PLUGIN, "scripts", "hook-shim.sh"), "utf8");
  const stamp = sb.file("hook-shim.stamp").text;
  // Another staff user, while the folder was 0775, replaced the shim (the stamp still matches).
  writeFileSync(sb.path("hook-shim.sh"), "#!/bin/sh\necho planted\n", { mode: 0o700 });
  chmodSync(sb.path(""), 0o775);
  expect((await sb.run("cc-status", { stdin: prompt("s1"), env: { NOMO_OUTBOX: "0" } })).exitCode).toBe(0);
  expect(sb.file("").mode).toBe("0700");
  expect(sb.file("hook-shim.sh").text).toBe(shimSource);
  expect(sb.trace("state-guard")).toEqual([expect.objectContaining({ event: "state-guard", result: "tightened", folder: "state", from: "0775" })]);
  expect(sb.file("folder-was-open").text).toBe("state 0775\n");
  // Once: the next start finds a private folder.
  await sb.run("cc-status", { stdin: prompt("s2"), env: { NOMO_OUTBOX: "0" } });
  expect(sb.trace("state-guard")).toHaveLength(1);
  const status = await sb.run("status-cmd", { args: ["claude"] });
  expect(status.stdout).toContain("was open to other users (state 0775); Nomo has made it private (0700).");
  expect(status.stdout).toContain("For your security, pair this computer again: a file another user put there while it was open could still be theirs.");
  // A new pairing (a fresh key of ours) answers the warning.
  expect((await sb.run("pair")).exitCode).toBe(0);
  expect(sb.file("folder-was-open").exists).toBe(false);
  expect((await sb.run("status-cmd", { args: ["claude"] })).stdout).not.toContain("was open to other users");

  // A shim that is a link to an executable elsewhere is not ours, though `[ -x ]` says yes: replaced.
  const elsewhere = sb.write(join(sb.root, "elsewhere.sh"), "#!/bin/sh\necho elsewhere\n", { mode: 0o755 });
  rmSync(sb.path("hook-shim.sh"));
  symlinkSync(elsewhere, sb.path("hook-shim.sh"));
  writeFileSync(sb.path("hook-shim.stamp"), stamp, { mode: 0o600 });
  await sb.run("cc-status", { stdin: prompt("s3"), env: { NOMO_OUTBOX: "0" } });
  expect(lstatSync(sb.path("hook-shim.sh")).isSymbolicLink()).toBe(false);
  expect(sb.file("hook-shim.sh").text).toBe(shimSource);
  expect(readFileSync(elsewhere, "utf8")).toBe("#!/bin/sh\necho elsewhere\n");
});

spec("BS-NEW-135", "run.sh never chmods or writes into a state folder that is a link: no shim, no stamp, the target's mode kept", { installShim: false, entries: ["cc-status"], env: { NOMO_DEV_UPKEEP: "1" } }, async (sb) => {
  // NOMO_DEV_UPKEEP=1: run.sh skips its upkeep for a developer's build (dev-bin) otherwise, and the case
  // would pass without reaching the link guard it is about (NOM-266).
  const cc = sb.path("");
  const real = join(sb.root, "real-cc");
  renameSync(cc, real);
  symlinkSync(real, cc);
  chmodSync(real, 0o755);
  const r = await sb.run("cc-status", { stdin: prompt("s1"), env: { NOMO_OUTBOX: "0" } });
  expect(r.exitCode).toBe(0);
  expect((statSync(real).mode & 0o777).toString(8)).toBe("755");
  expect(readdirSync(real).filter((n) => n.startsWith("hook-shim"))).toEqual([]);
});
