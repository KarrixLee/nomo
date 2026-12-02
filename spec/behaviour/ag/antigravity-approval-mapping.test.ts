// AG: Antigravity approval request mapping — which PreToolUse calls become a phone card, and what the
// card says. A call the user's own settings.json rules decide never reaches the relay.
import { expect } from "bun:test";
import { join } from "node:path";
import { PLUGIN, spec, type Sandbox } from "../../harness";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const WS = "/w/proj";
const FALLBACK = '{"decision":"allow"}\n';
const fast = { NOMO_HOLD_POLL_MS: "100" };

/** A PreToolUse payload as agy sends it. */
const payload = (name: string, args: Record<string, unknown>, extra: Record<string, unknown> = {}) => ({
  conversationId: CONV, workspacePaths: [WS], modelName: "gemini-3-pro", stepIdx: 2,
  transcriptPath: "/nowhere/transcript_full.jsonl", toolCall: { name, args }, ...extra,
});

/** An established Antigravity row (old enough that a {hold:false} is not re-asked). */
const established = (sb: Sandbox) => sb.record(CONV, { agent: "antigravity", ts: Date.now() - 10_000_000 });

/** Run the approve entry once; returns its stdout and whether a card reached the relay. The relay
 *  answers {hold:false}, so a card ends at once with the fallback. */
async function decide(sb: Sandbox, input: object): Promise<{ out: string; card: boolean }> {
  sb.relay.holds = false;
  const before = sb.relay.find("POST /v1/cc/decision").length;
  const r = await sb.run("antigravity-approve", { stdin: input, env: fast });
  expect(r.exitCode).toBe(0);
  return { out: r.stdout, card: sb.relay.find("POST /v1/cc/decision").length > before };
}

spec("BS-AG-188", "harmless tools are never held: the fallback, and the relay sees nothing", async (sb) => {
  established(sb);
  for (const tool of ["read_file", "view_file", "list_dir", "grep_search", "search_web"]) {
    const r = await sb.run("antigravity-approve", { stdin: payload(tool, { Path: "/w/proj/a.ts", CommandLine: "ls" }), env: fast });
    expect([tool, r.exitCode, r.stdout]).toEqual([tool, 0, FALLBACK]);
  }
  expect(sb.relay.requests).toEqual([]);
});

spec("BS-AG-189", "run_command becomes the phone's shell card; a phone Allow answers auto_approve", async (sb) => {
  established(sb);
  const hold = sb.start("antigravity-approve", {
    stdin: payload("run_command", { CommandLine: "rm -rf build", WaitMsBeforeAsync: 5000, toolSummary: "Clean the build dir" }), env: fast,
  });
  const post = await sb.phone.answerNextDecision({ decision: "allow" });
  const r = await hold.done;

  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe('{"decision":"auto_approve"}\n');
  expect(post).toMatchObject({ sessionId: CONV, op: "update", prio: 1, requestId: expect.any(String) });
  expect(await sb.phone.open(post.blob)).toMatchObject({
    status: "decisionPending", agent: "antigravity", permissionToolName: "shell",
    permissionDetail: "rm -rf build", permissionSummary: "Clean the build dir", permissionRequestId: post.requestId,
  });
});

spec("BS-AG-194", "a local deny rule keeps the call local: loose command words, normalized paths, uncompilable regex", { entries: ["antigravity-approve"] }, async (sb) => {
  established(sb);
  const transcriptPath = join(sb.home, ".gemini/antigravity-cli/brain", CONV, "transcript_full.jsonl");
  const rules = (deny: string[]) => sb.write("~/.gemini/antigravity-cli/settings.json", { permissions: { deny } });
  const run = (CommandLine: string) => decide(sb, payload("run_command", { CommandLine }, { transcriptPath }));

  rules(["command(rm)"]);
  for (const cmd of ["sudo rm x", "FOO=1 rm x", "ls && rm x", "sh -c 'rm x'", "echo $(rm x)", "find . -exec rm {} +"]) {
    expect([cmd, await run(cmd)]).toEqual([cmd, { out: FALLBACK, card: false }]);
  }
  expect(sb.relay.requests).toEqual([]);
  expect((await run("ls -la")).card).toBe(true);

  rules(["write_file(/Users/me/.ssh)"]);
  const n = sb.relay.requests.length;
  expect(await decide(sb, payload("write_file", { Path: "/tmp/../Users/me/.ssh/k" }, { transcriptPath }))).toEqual({ out: FALLBACK, card: false });

  rules(["command(regex:([)"]);
  for (const cmd of ["ls", "git status", "echo hi"]) expect([cmd, await run(cmd)]).toEqual([cmd, { out: FALLBACK, card: false }]);
  expect(sb.relay.requests.length).toBe(n);
});

spec("BS-AG-195", "allow rules are strict prefixes; ask wins over allow; regex allow never passes; path rules stop at the folder", { entries: ["antigravity-approve"] }, async (sb) => {
  established(sb);
  const rules = (permissions: Record<string, string[]>) => sb.write("~/.gemini/antigravity-cli/settings.json", { permissions });
  const run = (CommandLine: string) => decide(sb, payload("run_command", { CommandLine }));

  rules({ allow: ["command(git status)"] });
  expect(await run("git status -s")).toEqual({ out: FALLBACK, card: false });
  expect(sb.relay.requests).toEqual([]);
  for (const cmd of ["git status; rm x", "git status 'x'", "sudo git status"]) expect([cmd, (await run(cmd)).card]).toEqual([cmd, true]);

  rules({ allow: ["command(git)"], ask: ["command(git push)"] });
  expect((await run("git push")).card).toBe(true);

  rules({ allow: ["command(regex:.*)"] });
  expect((await run("ls")).card).toBe(true);

  rules({ allow: ["write_file(src/)"] });
  expect(await decide(sb, payload("write_file", { Path: `${WS}/src/a.ts` }))).toEqual({ out: FALLBACK, card: false });
  expect((await decide(sb, payload("write_file", { Path: `${WS}/srcx/a.ts` }))).card).toBe(true);
});

spec("BS-AG-196", "writes into Nomo's own state or plugin root always reach the phone, even under write_file(*)", { entries: ["antigravity-approve"] }, async (sb) => {
  established(sb);
  sb.write("~/.gemini/antigravity-cli/settings.json", { permissions: { allow: ["write_file(*)"] } });

  for (const target of [sb.path("config.json"), join(PLUGIN, "scripts/run.sh")]) {
    const r = await decide(sb, payload("write_to_file", { TargetFile: target }));
    expect([target, r.card]).toEqual([target, true]);
  }
  const card = await sb.phone.open(sb.relay.find("POST /v1/cc/decision")[0]!.json.blob);
  expect(card).toMatchObject({ permissionToolName: "Write" });
  expect(await decide(sb, payload("write_to_file", { TargetFile: `${WS}/a.ts` }))).toEqual({ out: FALLBACK, card: false });
});
