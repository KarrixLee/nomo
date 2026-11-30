// claudeHeadlessInvocation / claudeDesktopInvocation rows the ledger had no vector for: daemon shapes
// anywhere in the chain, tokenized flags, unknown invokers, the desktop allow-list's anchors (version-
// and location-agnostic, half matches, entrypoint as fallback not veto) and the spare-ring ordering.
import { claudeDesktopInvocation, claudeHeadlessInvocation } from "../../src/core/adapter";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const bundled = "/Users/karrix/Library/Application Support/Claude/claude-code/2.1.227/claude.app/Contents/MacOS/claude";
const desktopAncestors = [
  `/Applications/Claude.app/Contents/Helpers/disclaimer ${bundled}`,
  "/Applications/Claude.app/Contents/MacOS/Claude",
];
const desktopArgs = (extra = ""): string =>
  `${bundled} --output-format stream-json --verbose --input-format stream-json --effort high` +
  ` --model claude-opus-4-8 --permission-prompt-tool stdio${extra ? ` ${extra}` : ""}` +
  " --allowedTools mcp__computer-use,mcp__web" +
  " --setting-sources=user,project,local --permission-mode auto --include-partial-messages" +
  " --plugin-dir /Users/karrix/.claude/plugins/cache/thedotmack/claude-mem/13.12.4" +
  " --plugin-dir /Users/karrix/.claude/plugins/cache/karrixlee/nomo/2.0.1" +
  " --thinking-display summarized --replay-user-messages --settings {}";
const observerArgs = "/Users/karrix/.local/bin/claude --output-format stream-json --verbose" +
  " --input-format stream-json --model claude-sonnet-4-6 --permission-prompt-tool stdio" +
  " --permission-mode dontAsk --no-session-persistence";
const observerAncestors = [
  "/Users/karrix/.bun/bin/bun /Users/karrix/.claude/plugins/cache/thedotmack/claude-mem/13.12.4/scripts/worker-service.cjs --daemon",
];
const hook = "bun /Users/karrix/.claude/plugins/cache/karrixlee/nomo/2.3.0/plugin/dist/cc-status.mjs";
const ring = [
  "claude bg-spare --bg-spare /tmp/cc-daemon-501/55d18213/spare/0d5a9b0d.claim.sock",
  "claude bg-pty-host --bg-pty-host /tmp/cc-daemon-501/55d18213/spare/0d5a9b0d.pty.sock 200 50 -- /Users/karrix/.local/share/claude/versions/2.1.296 --bg-spare /tmp/cc-daemon-501/55d18213/spare/0d5a9b0d.claim.sock",
  '/Users/karrix/.local/bin/claude daemon run --origin transient --spawned-by {"label":"claude","cwd":"/Users/karrix/api-status/nomo","pid":18723}',
];
const bundled296 = "/Users/karrix/Library/Application Support/Claude/claude-code/2.1.296/claude.app/Contents/MacOS/claude";

type Case = [name: string, selfArgs: string | undefined, ancestorArgs: (string | undefined)[], entrypoint?: string];

const family: LedgerFamily = {
  source: "src/core/adapter.ts claudeHeadlessInvocation(selfArgs, ancestorArgs, entrypoint?), claudeDesktopInvocation(selfArgs, ancestorArgs, entrypoint?)",
  note: "selfArgs/ancestorArgs null = an unreadable argv (ps failed for that pid). entrypoint is CLAUDE_CODE_ENTRYPOINT; omitted = unset.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const input = (selfArgs: string | undefined, ancestorArgs: (string | undefined)[], entrypoint?: string) =>
      ({ selfArgs: selfArgs ?? null, ancestorArgs: ancestorArgs.map((a) => a ?? null), ...(entrypoint !== undefined ? { entrypoint } : {}) });
    const headless: Case[] = [
      ["daemon shape: claude-mem run as self", "claude-mem run", []],
      ["daemon shape: transient daemon ancestor", "claude", ["daemon run --origin transient"]],
      ["daemon shape: bg-pty-host ancestor", "claude", ["bg-pty-host --socket x"]],
      ["daemon shape: bg-spare ancestor", "claude", ["bg-spare"]],
      ["tokenized flags: a path containing -p", "/opt/my-project/bin/claude", []],
      ["tokenized flags: --model opus-p", "claude --model opus-p", []],
      ["unknown invoker", undefined, [undefined]],
      ["desktop: future claude-code version", desktopArgs().replace("claude-code/2.1.227/", "claude-code/9.9.999/"), desktopAncestors],
      ["desktop: relocated Claude.app", desktopArgs(), desktopAncestors.map((a) => a.replace("/Applications/", "/Users/karrix/Applications/"))],
      ["desktop: user folder named claude-mem stays mirrored", desktopArgs(`--add-dir "/Users/karrix/Downloads/some claude-mem folder"`), desktopAncestors],
      ["desktop ring: --bg-spare self", `${bundled} --bg-spare 3`, desktopAncestors],
      ["desktop ring: --bg-pty-host ancestor", desktopArgs(), [...desktopAncestors, `${bundled} --bg-pty-host`]],
      ["desktop ring: daemon ancestor", desktopArgs(), [...desktopAncestors, "claude daemon run --origin transient"]],
      ["desktop ring: fork-reply replay", `${bundled} --fork-session --resume old.jsonl --reply-on-resume`, desktopAncestors],
      ["fork-reply replay pair", "claude --fork-session --resume old.jsonl --reply-on-resume", []],
      ["an interactive fork without --reply-on-resume", "claude --fork-session --resume old.jsonl", []],
      ["terminal: bare --print", "claude --print", []],
      ["empty entrypoint: desktop anchors stand alone", desktopArgs(), desktopAncestors, ""],
      ["observer under claude-mem worker", observerArgs, observerAncestors],
      ["observer with the desktop app as an ancestor", observerArgs, [...observerAncestors, ...desktopAncestors]],
      ["half match: bundled binary without disclaimer", desktopArgs(), ["/bin/zsh -l"]],
      ["half match: disclaimer over a PATH claude", observerArgs, desktopAncestors],
      ["terminal: herdr and ghostty ancestry", "claude", ["/bin/zsh -l", "/opt/homebrew/bin/herdr", "ghostty"]],
      ["terminal: --resume uuid", "claude --resume ef0bb7c5-d12e-4763-82a5-0d03999ed407", ["/bin/zsh -l"]],
      ["terminal: -p", "claude -p 'x'", ["/bin/zsh -l"]],
      ["terminal: --print", "claude --print", ["/bin/zsh -l"]],
      ["cli entrypoint: observer", observerArgs, observerAncestors, "cli"],
      ["cli entrypoint: -p", "claude -p 'x'", ["/bin/zsh -l"], "cli"],
      ["cli entrypoint: bare claude", "claude", ["/bin/zsh -l"], "cli"],
      ["cli entrypoint on the bundled binary stays desktop", desktopArgs(), desktopAncestors, "cli"],
      ["desktop entrypoint: --bg-spare self", `${bundled} --bg-spare 3`, desktopAncestors, "claude-desktop"],
      ["desktop entrypoint: bare --bg-spare", "claude --bg-spare 3", [], "claude-desktop"],
      ["desktop entrypoint: --bg-pty-host ancestor", desktopArgs(), [...desktopAncestors, `${bundled} --bg-pty-host`], "claude-desktop"],
      ["desktop entrypoint: daemon ancestor", desktopArgs(), [...desktopAncestors, "claude daemon run --origin transient"], "claude-desktop"],
      ["desktop entrypoint: fork-reply replay", `${bundled} --fork-session --resume old.jsonl --reply-on-resume`, desktopAncestors, "claude-desktop"],
      ["ring: nothing above the daemon but a shell", hook, [...ring, "-zsh"], "cli"],
      ["ring: launchd above the daemon", hook, [...ring, "/sbin/launchd"], "cli"],
      ["ring: chain ends at the daemon", hook, ring, "cli"],
      ["ring: claude-mem worker above the daemon", hook, [...ring, "node /Users/x/.claude-mem/worker-service.js", "claude"], "cli"],
      ["ring: under a desktop conversation window", hook, [...ring, `${bundled296} --output-format stream-json --verbose --input-format stream-json`,
        `/Applications/Claude.app/Contents/Helpers/disclaimer ${bundled296}`, "/Applications/Claude.app/Contents/MacOS/Claude"], "claude-desktop"],
    ];
    for (const [name, s, a, e] of headless) rows.push({ name: `claudeHeadlessInvocation ${name}`, input: input(s, a, e), expected: { headless: claudeHeadlessInvocation(s, a, e) } });
    const desktop: Case[] = [
      ["future claude-code version", desktopArgs().replace("claude-code/2.1.227/", "claude-code/9.9.999/"), desktopAncestors],
      ["relocated Claude.app", desktopArgs(), desktopAncestors.map((a) => a.replace("/Applications/", "/Users/karrix/Applications/"))],
      ["half match: bundled binary without disclaimer", desktopArgs(), ["/bin/zsh -l"]],
      ["half match: disclaimer over a PATH claude", observerArgs, desktopAncestors],
      ["full anchor match", desktopArgs(), desktopAncestors],
      ["empty entrypoint: anchors stand alone", desktopArgs(), desktopAncestors, ""],
      ["unknown invoker", undefined, [undefined]],
      ["cli entrypoint on an ordinary invoker", "claude", ["/bin/zsh -l"], "cli"],
      ["cli entrypoint on the bundled binary (anchors are a fallback, not a veto)", desktopArgs(), desktopAncestors, "cli"],
    ];
    for (const [name, s, a, e] of desktop) rows.push({ name: `claudeDesktopInvocation ${name}`, input: input(s, a, e), expected: { desktop: claudeDesktopInvocation(s, a, e) } });
    return rows;
  },
};
export default family;
