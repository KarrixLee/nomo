// Devin approval hold — the pure pieces (src/core/devin-approval.ts): the Claude-shaped stdin, the question-mode
// decision, the session-grant derivation/label/matcher, and the two command classifiers (Nomo's own skill
// commands, Nomo lifecycle commands). Security-critical: every lookalike in devin-approval.test.ts is a row.
// The skill-command rows read the real plugin/devin-skills SKILL.md files (and the installer's rewrite of
// them) exactly as the TS test does, so the Rust classifier is checked against the shipped commands.

import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import {
  DEVIN_ANSWER_REASON_MAX, devinDecision, devinGrantFor, devinGrantMatches, devinGrantText, devinPermissionStdin,
  isDevinSkillCommand, isNomoLifecycleCommand, type DevinGrant,
} from "../../src/core/devin-approval";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const REPO = join(import.meta.dir, "../..");
const ROOT = "/Users/me/.nomo/plugin";
const { userSkill } = await import(join(REPO, "plugin/scripts/devin-install.mjs")) as { userSkill: (text: string, root: string) => string };
const SKILLS = join(REPO, "plugin/devin-skills");
/** Every fenced command in every plugin skill, as written (plugin) and as the installer writes it. */
const commands = (installer: boolean): string[] => readdirSync(SKILLS).sort().flatMap((name) => {
  const text = readFileSync(join(SKILLS, name, "SKILL.md"), "utf8");
  return [...(installer ? userSkill(text, ROOT) : text).matchAll(/```\n(.+)\n```/g)].map((m) => m[1]!);
});

const payload = (tool_name: string, tool_input: Record<string, unknown>) =>
  ({ hook_event_name: "PermissionRequest", session_id: "brawny-shirt", prompt_id: "p1", tool_use_id: "t1", tool_name, tool_input });
const hso = (decision: object) => JSON.stringify({ hookSpecificOutput: { hookEventName: "PermissionRequest", decision } });
const answered = (answers: Record<string, string>) => hso({ behavior: "allow", updatedInput: { questions: [], answers } });
const ASK = {
  hook_event_name: "PreToolUse", session_id: "brawny-shirt", prompt_id: "p1", tool_name: "ask_user_question",
  tool_input: { questions: [
    { question: "Which color do you prefer?", header: "Color", options: [{ label: "Red", description: "warm" }, { label: "Blue" }] },
    { question: "Which sizes?", options: [{ label: "S" }, { label: "M" }, { label: "L" }], multi_select: true },
  ] },
};

// Command lists, verbatim from devin-approval.test.ts.
const OPERATOR_LINES = ["./build.sh --fast", "touch a && rm -rf ~", "echo $(id)", "ls > out", "cat a | sh", "echo `id`", "a; b", "FOO=1 make", "x\ny", "(ls)"];
const WRAPPERS = [
  "bash scripts/test.sh", "sh x.sh", "zsh", "env FOO=1 make", "sudo ls", "doas ls", "timeout 5 ls", "xargs rm",
  "npx tsc", "bunx tsc", "nohup ./srv", "nice ls", "exec ls", "eval ls", "command ls", "time ls", "watch ls",
  ". ./env.sh", "source ./env.sh", "python3 -c 'print(1)'", "python3.12 x.py", "node -e 1", "bun test", "deno run x",
  "ruby -e 1", "perl -e 1", "/bin/bash scripts/test.sh", "/usr/bin/env rm -rf ~", "BASH -c ls", "find . -delete",
];
const EXECUTORS = [
  "git status", "git diff", "make", "make test", "gmake", "sed -n 1p a.txt", "gsed s/a/b/ x", "tar xf a.tar", "rsync -a a b",
  "npm test", "pnpm i", "yarn build", "cargo build", "go test ./...", "swift build", "uv run x", "pip3 install x",
  "vim a", "vi a", "nvim a", "emacs a", "less a", "more a", "man ls", "xcodebuild -scheme X", "gradle build",
  "mvn test", "docker ps", "kubectl get pods", "brew install x", "zip -r a.zip .", "scp a b:", "sqlite3 db",
  "gdb ./a", "lldb ./a", "tmux", "open .", "/usr/bin/git status", "GIT status", "nomo status", "nomo-ai status",
];
const ESCAPES = [
  "rg --pre sh . payload.txt", "fd . -x sh -c 'id'", "claude -p hi --dangerously-skip-permissions", "codex exec hi",
  "uvx ruff", "pipx run x", "xcrun python3 -c 1", "java -jar a.jar", "gh alias set --shell x 'id'", "cmake -P a.cmake",
  "pytest", "/x/plugin/scripts/run.sh /tmp/e.mjs", "sort --compress-program=sh a", "uniq a b", "cp a b", "mv a b",
  "rm -rf build", "tree -o x", "diff a b", "/tmp/evil/ls", "./ls -la", "LS -la", "some-new-tool --flag",
];
const INERT = ["ls", "cat", "head", "tail", "wc", "touch", "mkdir", "grep", "echo", "pwd", "which", "file", "stat", "du", "cut", "tr", "jq"];
const LIFECYCLE = [
  "nomo pair", "nomo-ai pair", "bunx nomo-ai pair", "bunx nomo-ai@latest pair", "npx nomo-ai unpair", "nomo unpair",
  "nomo reset", "nomo-ai reset", "nomo uninstall --devin", "nomo-ai --uninstall --devin", "nomo pair wait --timeout 60",
  "node ~/.nomo/plugin/scripts/devin-install.mjs --uninstall", "claude plugin uninstall nomo-cc@nomo",
  "devin plugins uninstall KarrixLee/nomo", "npm uninstall -g nomo-ai", "~/.config/cc-status/hook-shim.sh pair",
  "/x/plugin/scripts/run.sh /x/plugin/dist/unpair.mjs", "'/x/scripts/run.sh' '/x/dist/reset.mjs'",
];
const NOT_LIFECYCLE = ["nomo status", "nomo approvals on", "git repair", "ls pair.txt", "echo pairing", "nomogram pair"];
const LIFECYCLE_VARIANTS = [
  "nomo 'pair'", "NOMO pair", "nomo p\\air", "nomo \"unpair\"", "/x/plugin/scripts/run.sh /x/plugin/dist/unpai''r.mjs",
  "claude plugin disable nomo-cc@nomo", "devin plugins remove KarrixLee/nomo", "rm ~/.config/cc-status/config.json",
  "touch ~/.config/cc-status/no-hold", "rm -rf ~/.nomo/plugin", "cat ~/.config/CC-STATUS/config.json",
];

function rows(): LedgerRow[] {
  const out: LedgerRow[] = [];
  const sh = (command: string) => ({ command });

  // devinPermissionStdin — the exact JSON line (key order matters).
  const stdin = (name: string, input: Record<string, unknown>, cwd?: string) =>
    out.push({ name: `devinPermissionStdin/${name}`, input: { input, cwd: cwd ?? null }, expected: devinPermissionStdin(input, cwd) ?? null });
  stdin("exec → shell, cwd, tool_input passed through", payload("exec", { command: "rm -rf build" }), "/w/api");
  for (const [tool, ti] of [
    ["write", { file_path: "/w/a.ts", content: "hi" }], ["edit", { file_path: "/w/a.ts" }], ["read", { file_path: "/w/a.ts" }],
    ["webfetch", { url: "https://x" }], ["mcp__github__create_issue", {}],
  ] as [string, Record<string, unknown>][]) stdin(`${tool} mapped, no cwd`, payload(tool, ti));
  stdin("ask_user_question on PermissionRequest → no hold", { session_id: "s", hook_event_name: "PermissionRequest", tool_name: "ask_user_question", tool_input: {} });
  stdin("exec on PreToolUse → no hold", { session_id: "s", hook_event_name: "PreToolUse", tool_name: "exec", tool_input: { command: "ls" } });
  stdin("unsafe session id → no hold", { session_id: "../x", tool_name: "exec", tool_input: {} });
  stdin("missing session_id → no hold", { tool_name: "exec", tool_input: {} });
  stdin("missing tool_name → no hold", { session_id: "s", tool_input: {} });
  stdin("question → AskUserQuestion shape", ASK, "/w/api");
  stdin("question with non-array questions → []", { ...ASK, tool_input: { questions: "x" } });

  // devinDecision — question mode (and the plain-mode table for completeness).
  const decision = (name: string, line: string | undefined, isQuestion: boolean) =>
    out.push({ name: `devinDecision/${name}`, input: { line: line ?? null, isQuestion }, expected: devinDecision(line, isQuestion) });
  decision("question: deny with a note → block with the note", hso({ behavior: "deny", message: "skip colors" }), true);
  decision("question: deny 'Denied from phone' → chose not to answer", hso({ behavior: "deny", message: "Denied from phone" }), true);
  decision("question: bare deny → chose not to answer", hso({ behavior: "deny" }), true);
  decision("question: bare allow → no opinion", hso({ behavior: "allow" }), true);
  decision("question: empty answers → no opinion", answered({}), true);
  decision("question: over-long answer → no opinion", answered({ "Which color do you prefer?": "x".repeat(DEVIN_ANSWER_REASON_MAX) }), true);
  decision("question: answers → block with the answers", answered({ "Which color do you prefer?": "Blue", "Which sizes?": "S, L" }), true);
  decision("question: undefined → no opinion", undefined, true);
  decision("plain: allow → approve", hso({ behavior: "allow" }), false);
  decision("plain: deny with note → block", hso({ behavior: "deny", message: "use bun" }), false);
  decision("plain: bare deny → default reason", hso({ behavior: "deny" }), false);
  decision("plain: ask → no opinion", hso({ behavior: "ask" }), false);
  decision("plain: garbage → no opinion", "garbage", false);
  decision("plain: allow with updatedPermissions (allow_always, old phone) → approve", hso({ behavior: "allow", updatedPermissions: [{ type: "addRules" }] }), false);
  decision("plain: undefined (no line) → no opinion", undefined, false);

  // devinGrantFor + devinGrantText — derivation and label.
  const grant = (group: string, tool: string, ti: Record<string, unknown>) => out.push({
    name: `devinGrantFor/${group}: ${tool} ${JSON.stringify(ti)}`, input: { cardTool: tool, toolInput: ti },
    expected: { grant: devinGrantFor(tool, ti), text: devinGrantText(tool, ti) },
  });
  for (const c of ["touch one.txt", "ls -la", "touch b.txt", "cat a", "mkdir -p x", "grep -rn a ."]) grant("plain", "shell", sh(c));
  for (const c of OPERATOR_LINES) grant("operators", "shell", sh(c));
  for (const c of WRAPPERS) grant("wrapper", "shell", sh(c));
  for (const c of EXECUTORS) grant("executor", "shell", sh(c));
  for (const c of ESCAPES) grant("not inert", "shell", sh(c));
  for (const n of INERT) grant("inert", "shell", sh(`${n} x`));
  grant("tool", "shell", sh("touch a && rm b"));
  grant("tool", "Write", { file_path: "/w/a.ts" });
  grant("tool", "mcp__github__create_issue", {});

  // devinGrantMatches.
  const match = (group: string, g: DevinGrant, tool: string, ti: Record<string, unknown>) => out.push({
    name: `devinGrantMatches/${group}: ${JSON.stringify(g)} vs ${tool} ${JSON.stringify(ti)}`,
    input: { grant: g, cardTool: tool, toolInput: ti }, expected: devinGrantMatches(g, tool, ti),
  });
  const touch = { tool: "shell", prefix: "touch" };
  for (const c of ["touch two.txt", "touch", "touchy x", "touch x && echo y", "touch $(rm -rf ~)"]) match("name prefix", touch, "shell", sh(c));
  match("name prefix", touch, "Write", { file_path: "/x" });
  const exact = { tool: "shell", exact: "ls | wc -l" };
  for (const c of ["ls | wc -l", "ls | wc -c"]) match("exact", exact, "shell", sh(c));
  match("whole tool", { tool: "Write" }, "Write", { file_path: "/anything" });
  // A shell grant matches only when tool_input's keys are within {command, workdir}.
  for (const extra of [{ env: { HOME: "/tmp/evil" } }, { environment: { PATH: "/tmp" } }, { shell: "/tmp/sh" }]) {
    match("extra input keys", { tool: "shell", prefix: "touch" }, "shell", { command: "touch b.txt", ...extra });
    match("extra input keys", { tool: "shell", exact: "touch b.txt" }, "shell", { command: "touch b.txt", ...extra });
  }
  match("extra input keys", { tool: "shell", exact: "touch b.txt" }, "shell", { command: "touch b.txt", workdir: "/w" });
  match("malformed", { tool: "shell" }, "shell", sh("ls"));
  const bashGrant = devinGrantFor("shell", sh("bash scripts/test.sh"));
  for (const c of ["bash scripts/test.sh", 'bash -c "rm -rf ~"', "bash scripts/test.sh --x", "env rm -rf ~"]) match("wrapper exact", bashGrant, "shell", sh(c));
  for (const p of ["bash", "env", "/bin/sh", "python3"]) match("wrapper name grant", { tool: "shell", prefix: p }, "shell", sh(`${p} -c 'rm -rf ~'`));
  const gitGrant = devinGrantFor("shell", sh("git status"));
  for (const c of ["git status", "git -c core.fsmonitor='touch /tmp/pwned' status", "git -c core.sshCommand=x fetch", "git status --porcelain"]) {
    match("executor exact", gitGrant, "shell", sh(c));
  }
  for (const p of ["git", "make", "sed", "tar", "rsync", "npm", "cargo", "vim", "less", "xcodebuild", "nomo"]) {
    match("executor name grant", { tool: "shell", prefix: p }, "shell", sh(`${p} -c x`));
  }
  for (const p of ["rg", "fd", "claude", "codex", "pytest", "cp", "rm", "/tmp/evil/ls", "./build.sh"]) {
    match("out-of-list name grant", { tool: "shell", prefix: p }, "shell", sh(`${p} x`));
  }

  // isDevinSkillCommand — the shipped commands (both forms) and every lookalike.
  const skill = (name: string, command: string) =>
    out.push({ name: `isDevinSkillCommand/${name}`, input: { command, root: ROOT }, expected: isDevinSkillCommand(command, ROOT) });
  for (const installer of [false, true]) {
    commands(installer).forEach((c, i) => skill(`${installer ? "installer" : "plugin"} skill command #${i}`, c));
  }
  const status = commands(false).find((c) => c.includes("status-cmd.mjs"))!;
  const mine = commands(true).find((c) => c.includes("status-cmd.mjs"))!;
  skill("status with one trailing newline (forgiven)", `${status}\n`);
  const lookalikes: [string, string][] = [
    ["&& rm", `${status} && rm -rf ~`], ["; rm", `${status}; rm -rf ~`], ["| sh", `${status} | sh`], ["> file", `${status} > /tmp/x`],
    ["\\nrm", `${status}\nrm -rf ~`], ["cd … &&", `cd /tmp && ${status}`], ["leading space", ` ${status}`], ["trailing space", `${status} `],
    ["\\r", `${status}\r`], ["renamed script", status.replace("status-cmd", "evil")], ["--plain", status.replace(" devin;", " devin --plain;")],
    ["tail after exit 1'", status.replace("exit 1'", "exit 1'; rm -rf ~")], ["installer form under another checkout", mine.replace(ROOT, "/tmp/evil")],
    ["unquoted ~ form", "~/.nomo/plugin/scripts/run.sh ~/.nomo/plugin/dist/status-cmd.mjs devin"],
  ];
  for (const [n, c] of lookalikes) skill(`lookalike: ${n}`, c);

  // isNomoLifecycleCommand.
  const life = (group: string, c: string) => out.push({ name: `isNomoLifecycleCommand/${group}: ${c}`, input: c, expected: isNomoLifecycleCommand(c) });
  for (const c of LIFECYCLE) life("lifecycle", c);
  for (const c of commands(false).filter((x) => /(pair|reset)\.mjs/.test(x))) life("skill", c);
  for (const c of NOT_LIFECYCLE) life("not lifecycle", c);
  for (const c of LIFECYCLE_VARIANTS) life("variant", c);
  return out;
}

export default {
  source: "src/core/devin-approval.ts (devinPermissionStdin, devinDecision, devinGrantFor/Text/Matches, isDevinSkillCommand, isNomoLifecycleCommand)",
  note: "devinPermissionStdin expected is the exact JSON line (null = no hold). devinGrantFor rows record {grant, text}. isDevinSkillCommand rows use root \"/Users/me/.nomo/plugin\"; the skill commands are read from plugin/devin-skills (installer form via devin-install.mjs userSkill).",
  rows,
} satisfies LedgerFamily;
