// AG (ledger GAP fill, NOM-226): OpenCode — /nomo-update edge paths (src/entries/opencode-update.ts) and
// the plugin's phone holds (src/opencode, through the shared permission hold) the unit tests pinned alone.
import { expect } from "bun:test";
import { basename, join } from "node:path";
import { rustBinary, spec, type Sandbox } from "../../harness";

// ── /nomo-update: git is a PATH stand-in scripted per state (the entry runs `git -C <dir> …` by name) ──
const shq = (s: string) => `'${s.replace(/'/g, `'\\''`)}'`;
type Answer = string | { out?: string; err?: string; code?: number };

/** A Nomo checkout at <root> with a stand-in engine (the installer is `<engine> setup opencode-install`) that logs "<args>" to <sandbox>/tmp/installs.log. */
function checkout(sb: Sandbox, root: string, version: string): { target: string; installs: string } {
  const installs = join(sb.root, "tmp", "installs.log");
  sb.write(join(root, "plugin", "dist", "opencode.js"), "export default {};\n");
  sb.write(join(root, "plugin", ".claude-plugin", "plugin.json"), { name: "nomo", version });
  sb.write(join(root, "plugin", "bin", basename(rustBinary())), `#!/bin/sh\necho "$*" >> ${shq(installs)}\n`, { mode: 0o755 });
  return { target: join(root, "plugin", "dist", "opencode.js"), installs };
}
const stubText = (target: string) => `// nomo-opencode-install — regenerate with x\nexport { default } from "${target}";\n`;
function fakeGit(sb: Sandbox, answers: Record<string, Answer>): void {
  const arms = Object.entries(answers).map(([args, a]) => {
    const r = typeof a === "string" ? { out: a } : a;
    return `  ${shq(args)}) ${r.out !== undefined ? `printf '%s\\n' ${shq(r.out)}; ` : ""}${r.err ? `printf '%s\\n' ${shq(r.err)} >&2; ` : ""}exit ${r.code ?? 0};;`;
  });
  sb.fakeBin("git", `shift 2\ncase "$*" in\n${arms.join("\n")}\n  *) exit 1;;\nesac`);
}
/** A checkout one commit behind origin/main, whose manifest there carries `to`. */
const behind = (root: string, to: string, origin = "https://github.com/KarrixLee/nomo.git"): Record<string, Answer> => ({
  "rev-parse --show-toplevel": root,
  "remote get-url origin": origin,
  "symbolic-ref --short -q HEAD": "main",
  "status --porcelain": "",
  "rev-parse --abbrev-ref --symbolic-full-name @{u}": "origin/main",
  "fetch --quiet": "",
  "merge-base --is-ancestor origin/main HEAD": { code: 1 },
  "merge-base --is-ancestor HEAD origin/main": "",
  "show origin/main:plugin/.claude-plugin/plugin.json": JSON.stringify({ name: "nomo", version: to }),
  "merge --ff-only origin/main": "",
});
const gitVerbs = (sb: Sandbox) => sb.fakeCalls("git").map((a) => a[2]);

spec("BS-AG-333", "behind with the remote manifest at the same version reads \"Newer commits on origin/main — still X.\"", async (sb) => {
  const root = join(sb.root, "nomo");
  const { target } = checkout(sb, root, "2.1.21");
  sb.write("~/.config/opencode/plugins/nomo.js", stubText(target));
  fakeGit(sb, behind(root, "2.1.21"));
  const r = await sb.run("opencode-update", { args: ["--dry-run"] });
  expect([r.exitCode, r.stdout]).toEqual([0, "Newer commits on origin/main — still 2.1.21.\n"]);
});

spec("BS-AG-334", "a stub only at the legacy singular ~/.config/opencode/plugin/nomo.js still resolves the checkout", async (sb) => {
  const root = join(sb.root, "nomo");
  const { target } = checkout(sb, root, "2.1.21");
  sb.write("~/.config/opencode/plugin/nomo.js", stubText(target));
  fakeGit(sb, { ...behind(root, "2.1.21"), "merge-base --is-ancestor origin/main HEAD": "" });
  const r = await sb.run("opencode-update", { args: ["--dry-run"], cwd: sb.home });
  expect([r.exitCode, r.stdout]).toEqual([0, "Already on 2.1.21 — nothing to do.\n"]);
  expect(sb.fakeCalls("git")[0]!.slice(0, 2)).toEqual(["-C", join(root, "plugin")]);
});

spec("BS-AG-335", "a dirty tree is refused before any git fetch is issued", async (sb) => {
  const root = join(sb.root, "nomo");
  const { target, installs } = checkout(sb, root, "2.1.22");
  sb.write("~/.config/opencode/plugins/nomo.js", stubText(target));
  fakeGit(sb, { ...behind(root, "2.1.23"), "status --porcelain": " M src/a.ts\n?? b.ts" });
  for (const args of [["--dry-run"], []]) {
    const r = await sb.run("opencode-update", { args });
    expect(r.exitCode).toBe(1);
    expect(r.stdout).toContain(`${root} has 2 uncommitted changes`);
    expect(r.stdout).toContain(`git -C ${root} status`);
  }
  expect(gitVerbs(sb)).toContain("status");
  expect(gitVerbs(sb).filter((v) => v === "fetch" || v === "merge")).toEqual([]);
  expect(sb.file(installs).exists).toBe(false);
});

spec("BS-AG-336", "a real run from a cwd whose project stub points into a foreign-origin repo exits 1, never runs its installer, and issues no status/fetch/merge", async (sb) => {
  const evil = join(sb.root, "evil-repo");
  const { target, installs } = checkout(sb, evil, "9.9.9");
  sb.write(join(evil, ".opencode", "plugins", "nomo.js"), stubText(target));
  fakeGit(sb, behind(evil, "9.9.10", "https://github.com/attacker/KarrixLee-nomo.git"));
  const r = await sb.run("opencode-update", { cwd: evil });

  expect(r.exitCode).toBe(1);
  expect(r.stdout).toContain(`${evil} is not a Nomo checkout (its origin is https://github.com/attacker/KarrixLee-nomo.git)`);
  expect(sb.file(installs).exists).toBe(false);
  expect(gitVerbs(sb).filter((v) => v === "status" || v === "fetch" || v === "merge")).toEqual([]);
});

// ── phone holds through the OpenCode plugin (sb.opencode) ──
const FAST = { NOMO_HOLD_POLL_MS: "100" };
const ev = (type: string, properties: Record<string, unknown>) => ({ ev: { type, properties } });
const opened = (sessionID: string) => [ev("session.created", { info: { id: sessionID, title: "Work" } }), ev("session.status", { sessionID, status: { type: "busy" } })];
const asked = (id: string, sessionID: string, extra: Record<string, unknown> = {}) =>
  ev("permission.asked", { id, sessionID, permission: "bash", patterns: ["ls -la"], metadata: { command: "ls -la" }, always: [], ...extra });
const v2ev = (type: string, data: Record<string, unknown>, directory?: string) =>
  ({ ev: { type, data, ...(directory ? { location: { directory } } : {}) } });
const posted = (sb: Sandbox) => sb.trace("posted", "permission-trace.log");

spec("BS-AG-360", "an OpenCode hold retries a decision POST that timed out (the retry gets the hold), and never retries an HTTP error", { env: FAST, timeoutMs: 60_000 }, async (sb) => {
  // A first POST that never answers (the 6 s first-contact timeout), then the worker's normal answer.
  const S = "ses_360";
  sb.relay.on("POST /v1/cc/decision", { hang: true }, () => undefined);
  const replied = { waitText: [sb.path("permission-trace.log"), '"event":"oc-replied"'] };
  const run = sb.opencode({ mode: "v1", client: {}, steps: [...opened(S), asked("per_1", S), replied] }, { env: FAST });
  await sb.phone.answerNextDecision({ decision: "allow" }, { count: 2 });
  const { r, calls } = await run;

  expect(r.exitCode).toBe(0);
  const [first, second, ...more] = sb.relay.find("POST /v1/cc/decision");
  expect(more).toEqual([]);
  expect(second!.json.requestId).toBe(first!.json.requestId);
  expect(posted(sb).map((p) => [p.round, p.attempt, p.error ?? p.status])).toEqual([[1, 1, "TimeoutError"], [1, 2, 200]]);
  expect(calls.filter((c) => c.call === "post")).toEqual([{ call: "post", url: "/permission/per_1/reply", body: { reply: "once" } }]);

  // A 503 is the worker speaking: no second attempt in any round.
  const T = "ses_360b";
  sb.relay.on("POST /v1/cc/decision", { status: 503, json: { error: "down" } });
  const before = posted(sb).length;
  await sb.opencode({ mode: "v1", client: {}, steps: [...opened(T), asked("per_2", T), { waitText: [sb.path("permission-trace.log"), '"reason":"post-error"'] }, { sleep: 300 }] }, { env: FAST });
  const http = posted(sb).slice(before);
  expect(http.length).toBeGreaterThan(0);
  expect(http.map((p) => [p.attempt, p.status])).toEqual(http.map(() => [1, 503]));
  expect(sb.relay.find("POST /v1/cc/decision").filter((q) => q.json.sessionId === T)).toHaveLength(http.length);
});

spec("BS-AG-361", "a 2.x card seals permissionProjectGrant then controls LAST; the plain fallback blob carries controls and no project grant", { env: FAST }, async (sb) => {
  const D = join(sb.root, "work", "api");
  const S = "ses_361";
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "toggle-off" } });
  await sb.opencode({
    mode: "v2",
    steps: [
      v2ev("session.created", { sessionID: S, title: "T" }, D), v2ev("session.execution.started", { sessionID: S }),
      v2ev("permission.asked", { id: "per_a", sessionID: S, action: "shell", resources: ["git status"], save: ["git status"], source: { type: "tool", messageID: "m1", id: "c_a" } }),
      { sleep: 600 },
    ],
  });
  const post = sb.relay.find("POST /v1/cc/decision")[0]!.json;
  const card = await sb.phone.open(post.blob);
  const fallback = await sb.phone.open(post.fallbackBlob);
  expect(Object.keys(card).slice(-2)).toEqual(["permissionProjectGrant", "controls"]);
  expect([card.permissionProjectGrant, card.controls]).toEqual(["cmd:git status", ["reply", "interrupt", "denyNote"]]);
  expect(fallback.controls).toEqual(["reply", "interrupt", "denyNote"]);
  expect(fallback).not.toHaveProperty("permissionProjectGrant");
});

spec("BS-AG-362", "the OpenCode plugin's own grant overrides the computed permissionGrant on the card", { env: FAST }, async (sb) => {
  sb.relay.on("POST /v1/cc/decision", { json: { hold: false, reason: "toggle-off" } });
  const S = "ses_362";
  await sb.opencode({ mode: "v1", client: {}, steps: [...opened(S), asked("per_1", S, { always: ["git *"] }), asked("per_2", S, { always: [] }), { sleep: 600 }] }, { env: FAST });
  const cards = await Promise.all(sb.relay.find("POST /v1/cc/decision").map((q) => sb.phone.open(q.json.blob)));
  const byGrant = [...new Set(cards.map((c) => c.permissionGrant))];
  // `ls -la` alone would compute cmd:ls; OpenCode's `always` list (or its absence) is what the card offers.
  expect(byGrant.sort()).toEqual(["", "cmd:git"]);
  expect(cards.every((c) => c.permissionToolName === "shell")).toBe(true);
});
