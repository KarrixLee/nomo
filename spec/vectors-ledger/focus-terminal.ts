// Ledger vectors: src/core/terminal-focus.ts — tty validation, the AppleScript builders, the owning-app walk
// over an argv chain, and the herdr pane correlation (mirrors src/core/terminal-focus.test.ts).
import {
  activateScript, correlateHerdrPane, isTtyDevicePath, iterm2Script, owningTerminalApp, terminalAppScript, ttyDevicePath,
} from "../../src/core/terminal-focus";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const tryStr = (f: () => string) => { try { return f(); } catch (e) { return { throws: (e as Error).message }; } };

const ITERM_ARGV = "/Applications/iTerm.app/Contents/MacOS/iTerm2";
const GHOSTTY_ARGV = "/Applications/Ghostty.app/Contents/MacOS/ghostty";
const CLAUDE_DESKTOP_APP_ARGV = "/Applications/Claude.app/Contents/MacOS/Claude";
const CODEX_DESKTOP_APP_ARGV = "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT";
const CODEX_DESKTOP_SERVER_ARGV =
  "/Applications/ChatGPT.app/Contents/Resources/codex -c features.code_mode_host=true app-server --analytics-default-enabled";
const VSCODE_HELPER_ARGV =
  "/Applications/Visual Studio Code.app/Contents/Frameworks/Code Helper.app/Contents/MacOS/Code Helper";

/** owningTerminalApp over a fixed chain: `chain` is the ancestor list (nearest first), `argv` pid → argv. */
function owner(name: string, pid: number, chain: number[], argv: Record<string, string>): LedgerRow {
  const app = owningTerminalApp(pid, () => chain, (p) => argv[String(p)]);
  return { name, input: { pid, ancestors: chain, argv }, expected: app ? { id: app.id, bundleId: app.bundleId } : null };
}

const LIVE = "abbf78fa-47d0-4bb4-bb97-e98981e20c60";
const OTHER = "b275a98b-901e-48c8-aef2-fa92fd1bb977";
const CWD = "/Users/karrix/api-status";
const TITLE = "Review and clean up test cases for NOM-42";
const REAL_PANES = [
  { agent: "codex", agent_status: "idle", cwd: CWD, focused: false, pane_id: "w2:pB", tab_id: "w2:tB", terminal_id: "term_657d",
    terminal_title: "api-status", terminal_title_stripped: "api-status", workspace_id: "w2" },
  { agent: "claude", agent_status: "working", cwd: CWD, focused: true, pane_id: "w2:p8", tab_id: "w2:t8",
    terminal_title: `⠂ ${TITLE}`, terminal_title_stripped: TITLE, workspace_id: "w2" },
];
const claudePane = (over: Record<string, unknown> = {}) => ({
  agent: "claude", agent_session: { agent: "claude", kind: "id", source: "herdr:claude", value: LIVE },
  agent_status: "idle", cwd: CWD, tab_id: "w2:tR", terminal_title: "✳ Claude Code", terminal_title_stripped: "Claude Code", ...over,
});

/** correlateHerdrPane: context {agent, record:{title, origin.cwd}, sessionId} + the pane list → the chosen pane's tab_id, or null. */
function herdr(name: string, c: { agent?: string; title?: string; sessionId?: string; panes?: unknown[] }): LedgerRow {
  const record = { pid: 100, machine: "Mac", label: "api-status", ts: 1, title: c.title ?? TITLE,
    origin: { hook_event_name: "SessionStart", ppid: 100, cwd: CWD } };
  const context = { agent: c.agent ?? "claude", record, sessionId: c.sessionId ?? "no-such-session" };
  const panes = c.panes ?? REAL_PANES;
  const pane = correlateHerdrPane(context as any, panes as any);
  return { name, input: { context, panes }, expected: pane ? pane.tab_id : null };
}

const family: LedgerFamily = {
  source: "src/core/terminal-focus.ts (ttyDevicePath, isTtyDevicePath, terminalAppScript, iterm2Script, activateScript, owningTerminalApp, correlateHerdrPane)",
  note: "Script builders return the exact AppleScript text or {throws}. owningTerminalApp rows give the ancestor chain (nearest first) and each pid's argv; null = no owner. correlateHerdrPane expected is the chosen pane's tab_id (null = herdr-ambiguous).",
  rows: () => [
    ...[`ttys004" & (do shell script "id") & "`, "ttys004\nactivate", "../../etc/passwd", "/dev/../tmp/x", "ttys004", "s004"].map((raw) => ({
      name: `ttyDevicePath ${JSON.stringify(raw)}`, input: { raw }, expected: ttyDevicePath(raw) ?? null,
    })),
    ...["/dev/ttys004", "/dev/tty s004"].map((path) => ({ name: `ttyDevicePath validator isTtyDevicePath ${JSON.stringify(path)}`, input: { path }, expected: isTtyDevicePath(path) })),
    { name: "script iterm2Script /dev/ttys017", input: { devPath: "/dev/ttys017" }, expected: tryStr(() => iterm2Script("/dev/ttys017")) },
    { name: "script refuses iterm2Script /dev/../x", input: { devPath: "/dev/../x" }, expected: tryStr(() => iterm2Script("/dev/../x")) },
    { name: "script refuses terminalAppScript injection-shaped path", input: { devPath: `/dev/ttys004" & beep & "` }, expected: tryStr(() => terminalAppScript(`/dev/ttys004" & beep & "`)) },
    { name: "activateScript com.apple.Terminal", input: { bundleId: "com.apple.Terminal" }, expected: tryStr(() => activateScript("com.apple.Terminal")) },
    { name: "activateScript refuses a junk id", input: { bundleId: `x" to activate\ntell application "Finder` }, expected: tryStr(() => activateScript(`x" to activate\ntell application "Finder`)) },
    owner("owningTerminalApp nearest ancestor wins (shell in tmux in iTerm)", 1, [2, 3, 4, 5], { 1: "codex", 2: "-zsh", 3: "tmux", 4: ITERM_ARGV, 5: "/sbin/launchd" }),
    owner("owningTerminalApp no known emulator in the chain", 1, [2, 3], { 1: "codex", 2: "sshd: karrix", 3: "/sbin/launchd" }),
    owner("owningTerminalApp Claude.app outside /Applications", 1, [2], { 1: "claude", 2: "/Users/karrix/Applications/Claude.app/Contents/MacOS/Claude" }),
    owner("owningTerminalApp codex app-server bundled in ChatGPT.app", 83396, [83329], { 83396: CODEX_DESKTOP_SERVER_ARGV, 83329: CODEX_DESKTOP_APP_ARGV }),
    owner("owningTerminalApp codex TUI under Ghostty under ChatGPT.app", 1, [2, 3, 4], { 1: "codex", 2: "-zsh", 3: GHOSTTY_ARGV, 4: CODEX_DESKTOP_APP_ARGV }),
    owner("owningTerminalApp VS Code's own Code Helper", 1, [], { 1: VSCODE_HELPER_ARGV }),
    owner("owningTerminalApp CLI in a terminal launched from Claude.app", 1, [2, 3, 4], { 1: "claude", 2: "-zsh", 3: GHOSTTY_ARGV, 4: CLAUDE_DESKTOP_APP_ARGV }),
    herdr("correlateHerdrPane ellipsis-truncated record title prefixes the pane title", { title: "Review and clean up test cases…" }),
    herdr("correlateHerdrPane codex by unique exact origin cwd", { agent: "codex", title: "unrelated" }),
    herdr("correlateHerdrPane agent_status working breaks a cwd tie", { agent: "codex", panes: [
      { agent: "codex", agent_status: "idle", cwd: CWD, tab_id: "w2:tIdle" },
      { agent: "codex", agent_status: "working", cwd: CWD, tab_id: "w2:tWorking" },
    ] }),
    herdr("correlateHerdrPane several matches after the tie-break is ambiguous", { agent: "codex", panes: [
      { agent: "codex", agent_status: "idle", cwd: CWD, tab_id: "w2:tB" },
      { agent: "codex", agent_status: "idle", cwd: CWD, tab_id: "w2:tC" },
    ] }),
    herdr("correlateHerdrPane default-titled pane by its session id", { title: "hi", sessionId: LIVE, panes: [claudePane()] }),
    herdr("correlateHerdrPane the same pane is ambiguous when the id is another session's", { title: "hi", sessionId: OTHER, panes: [claudePane()] }),
    herdr("correlateHerdrPane an id match beats a title match on another pane", { title: "Some other session", sessionId: LIVE, panes: [
      claudePane({ tab_id: "w2:tTitle", terminal_title_stripped: "Some other session", agent_session: { agent: "claude", value: OTHER } }),
      claudePane(),
    ] }),
    herdr("correlateHerdrPane an id match needs no agent_status tie-break", { title: "hi", sessionId: LIVE, panes: [
      claudePane({ agent_status: "idle" }),
      claudePane({ tab_id: "w2:tW", agent_status: "working", agent_session: { agent: "claude", value: OTHER } }),
    ] }),
    herdr("correlateHerdrPane no agent_session anywhere keeps the title path", { sessionId: LIVE, panes: [
      claudePane({ agent_session: undefined, tab_id: "w2:t8", terminal_title_stripped: TITLE }),
      claudePane({ agent_session: undefined, tab_id: "w2:tR" }),
    ].map((p) => { const { agent_session, ...rest } = p; return rest; }) }),
    herdr("correlateHerdrPane codex pane without agent_session still by cwd", { agent: "codex", title: "unrelated", sessionId: LIVE, panes: [
      claudePane(),
      { agent: "codex", agent_status: "idle", cwd: CWD, tab_id: "w2:tX", terminal_title_stripped: "api-status" },
    ] }),
    herdr("correlateHerdrPane an id never matches across agents", { agent: "codex", title: "unrelated", sessionId: LIVE, panes: [claudePane()] }),
    herdr("correlateHerdrPane agent_session naming another agent is not an id match", { title: "hi", sessionId: LIVE, panes: [
      claudePane({ agent_session: { agent: "grok", value: LIVE } }),
    ] }),
    herdr("correlateHerdrPane opencode never fuzzy-matches a codex pane by cwd", { agent: "opencode", title: "unrelated", sessionId: LIVE }),
    herdr("correlateHerdrPane the same pane list still finds the codex pane for codex", { agent: "codex", title: "unrelated", sessionId: LIVE }),
    herdr("correlateHerdrPane opencode reachable by its exact herdr session id", { agent: "opencode", title: "hi", sessionId: LIVE, panes: [
      claudePane({ agent: "opencode", tab_id: "w2:tO", agent_session: { agent: "opencode", value: LIVE } }),
    ] }),
    herdr("correlateHerdrPane malformed agent_session (string, null) is no id", { sessionId: LIVE, panes: [
      claudePane({ agent_session: LIVE, tab_id: "w2:t8", terminal_title_stripped: TITLE }),
      claudePane({ agent_session: null }),
    ] }),
  ],
};
export default family;
