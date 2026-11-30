// Antigravity approval routing — antigravityApprovalRequest (src/core/antigravity-approval.ts): which PreToolUse
// calls reach the phone and as what card, under the user's own allow/ask/deny rules (deny/ask LOOSE through
// wrappers and chains, allow STRICT, regex rules compiled) and Nomo's protected dirs. Security-critical: every
// command and path from antigravity-approval.test.ts's routing tests is a row. Rows mirror that file.

import { antigravityApprovalRequest, type AntigravityPermissionRules } from "../../src/core/antigravity-approval";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const WS = "/Users/x/proj";
/** Every row passes protectedDirs explicitly (the default is this checkout + the real state dir). */
const DIRS = ["/opt/nomo/plugin", "/Users/x/.config/cc-status"];
const payload = (name: string, args: Record<string, unknown>) => ({
  conversationId: CONV, workspacePaths: [WS], modelName: "gemini-3.8-flash-high", stepIdx: 2,
  transcriptPath: "/nowhere/transcript_full.jsonl", toolCall: { name, args },
});
const RUN = payload("run_command", { CommandLine: "rm -rf build", WaitMsBeforeAsync: 5000, toolSummary: "Clean the build dir" });
const cmd = (c: string) => payload("run_command", { CommandLine: c });
const w = (p: string) => payload("write_file", { Path: p });
const r = (allow: string[], ask: string[] = [], deny: string[] = []): AntigravityPermissionRules => ({ allow, ask, deny });
const NO_RULES = r([]);
const DENY_RM = r([], [], ["command(rm)"]);

function rows(): LedgerRow[] {
  const out: LedgerRow[] = [];
  const req = (name: string, input: Record<string, unknown>, rules: AntigravityPermissionRules = NO_RULES, protectedDirs: string[] = DIRS) =>
    out.push({ name: `antigravityApprovalRequest/${name}`, input: { input, rules, protectedDirs }, expected: antigravityApprovalRequest(input, rules, protectedDirs) });

  // Cards.
  req("card: run_command → shell with summary", RUN);
  req("card: write_file → Write", w(`${WS}/a.txt`));
  for (const [tool, key] of [["replace_file_content", "TargetFile"], ["edit_file", "Path"], ["multi_replace_file_content", "TargetFile"], ["write_to_file", "TargetFile"]]) {
    req(`card: ${tool} → card with file_path`, payload(tool, { [key!]: "/etc/hosts" }));
  }
  // Never held.
  for (const t of ["read_file", "view_file", "list_dir", "grep_search", "search_web", "ask_question"]) req(`not held: ${t}`, payload(t, { Path: "/x" }));
  req("not held: unsafe conversationId", { ...RUN, conversationId: "../../etc" });
  req("not held: run_command with no CommandLine", payload("run_command", {}));
  // Allow rules (strict) and precedence.
  req("allow: git status prefix passes", cmd("git status -s"), r(["command(git status)"]));
  req("allow: command(*) passes everything", cmd("anything"), r(["command(*)"]));
  req("allow: command(git) does not match gitx", cmd("gitx status"), r(["command(git)"]));
  req("allow: compound line never passes", cmd("git status && rm -rf /"), r(["command(git)"]));
  req("allow: ask beats allow", cmd("git push"), r(["command(git)"], ["command(git push)"]));
  req("allow: deny regex:.* beats allow", cmd("git push"), r(["command(git)"], [], ["command(regex:.*)"]));
  req("allow: regex allow never passes", cmd("git push"), r(["command(regex:git.*)"]));
  req("allow: write_file(src/) relative to workspace", w(`${WS}/src/a.ts`), r(["write_file(src/)"]));
  req("allow: write_file(src/) not srcx/", w(`${WS}/srcx/a.ts`), r(["write_file(src/)"]));
  // Deny wins.
  req("deny: plain", cmd("rm -rf build"), DENY_RM);
  req("deny: beats matching allow AND ask", cmd("rm -rf build"), r(["command(rm)"], ["command(rm)"], ["command(rm)"]));
  req("deny: compound line containing it", cmd("ls && rm -rf build"), DENY_RM);
  req("deny: relative write_file(secrets/) resolved against workspace", w(`${WS}/secrets/k`), r([], [], ["write_file(secrets/)"]));
  req("deny: unrelated command → phone", cmd("ls -la"), DENY_RM);
  // Loose deny: every evasion of command(rm).
  for (const c of [
    "rm -rf x", "FOO=1 rm -rf x", "sudo rm x", "sudo -u root rm x", "doas rm x", "env rm x", "env A=1 rm x",
    "command rm x", "exec rm x", "nice -n 5 rm x", "time rm x", "nohup rm x &", "find . | xargs rm", "builtin rm x",
    "/bin/rm x", "\\rm x", "'rm' x", "\"rm\" x", "ls && rm x", "ls || rm x", "ls; rm x", "ls | rm", "ls & rm x",
    "ls\nrm x", "echo $(rm x)", "echo `rm x`", "(rm x)", "{ rm x; }",
  ]) req(`deny loose: ${JSON.stringify(c)}`, cmd(c), DENY_RM);
  req("ask loose: sudo rm under allow sudo → phone", cmd("sudo rm x"), r(["command(sudo)"], ["command(rm)"]));
  for (const c of ["ls -la", "git rm-cache", "echo removing"]) req(`deny loose, unrelated → phone: ${c}`, cmd(c), DENY_RM);
  for (const c of [
    "sh -c 'rm -rf x'", "bash -c \"rm x\"", "zsh -lc 'cd /; rm x'", "/bin/bash -c 'echo hi && rm x'", "eval rm x",
    "eval 'rm x'", "timeout 5 rm x", "timeout -s KILL 10s rm x", "watch -n 1 rm x", "stdbuf -oL rm x",
    "nice -n 5 nohup env A=1 rm x", "find . -exec rm {} +", "if true; then rm x; fi", "! rm x", "su -c 'rm x'",
  ]) req(`deny loose through wrappers: ${JSON.stringify(c)}`, cmd(c), DENY_RM);
  for (const c of ["timeout 5 ls", "bash -c 'ls -la'"]) req(`deny loose through wrappers, unrelated → phone: ${c}`, cmd(c), DENY_RM);
  // Absolute write paths normalised before rules.
  const ssh = r([], [], ["write_file(/Users/me/.ssh)"]);
  for (const p of ["/Users/me/.ssh/authorized_keys", "/tmp/../Users/me/.ssh/authorized_keys", "/Users/me/./proj/../.ssh//x", "/Users/me/proj/a.ts"]) {
    req(`deny path normalised: ${p}`, w(p), ssh);
  }
  // Strict allow.
  const allowGs = r(["command(git status)"]);
  for (const c of ["git status -s", "git status; rm x", "git status && rm x", "git status | sh", "git status $(rm x)", "git status `x`",
    "git status\nrm x", "git status\rrm", "git status 'x'", "git status \\x", "FOO=1 git status", "sudo git status"]) {
    req(`allow strict: ${JSON.stringify(c)}`, cmd(c), allowGs);
  }
  // Regex rules.
  req("regex deny ^rm\\b: rm stays local", cmd("rm -rf x"), r([], [], ["command(regex:^rm\\b)"]));
  req("regex deny ^rm\\b: ls → phone", cmd("ls"), r([], [], ["command(regex:^rm\\b)"]));
  req("regex deny uncompilable → matches everything", cmd("ls"), r([], [], ["command(regex:([)"]));
  req("regex deny write .env$: .env stays local", w(`${WS}/.env`), r([], [], ["write_file(regex:\\.env$)"]));
  req("regex deny write .env$: a.ts → phone", w(`${WS}/a.ts`), r([], [], ["write_file(regex:\\.env$)"]));
  req("regex allow never passes", cmd("git status"), r(["command(regex:.*)"]));
  // Protected dirs.
  const allowAll = r(["write_file(*)", "write_file(/)"]);
  for (const p of ["/opt/nomo/plugin/scripts/run.sh", "/opt/nomo/plugin/../plugin/dist/x.mjs", "/Users/x/.config/cc-status/config.json", `${WS}/src/a.ts`]) {
    req(`protected under allow-all: ${p}`, w(p), allowAll);
  }
  req("protected: a deny still wins", w("/opt/nomo/plugin/x"), r([], [], ["write_file(/opt)"]));
  return out;
}

export default {
  source: "src/core/antigravity-approval.ts (antigravityApprovalRequest)",
  note: "input = {input: the PreToolUse payload, rules: {allow, ask, deny}, protectedDirs}. expected = the phone request (sessionId, cwd?, transcriptPath, agyTool, toolName, toolInput) or null = not held (answer the fallback). regex: rule patterns are JavaScript RegExp source (no flags); one that does not compile matches everything on the deny/ask side.",
  rows,
} satisfies LedgerFamily;
