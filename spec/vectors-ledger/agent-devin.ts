// Devin hook — the pure pieces (src/core/devin.ts): the event map, the owner pid out of an ancestor chain, and
// the lock.json reader the status command uses to see the Devin plugin. Rows mirror src/core/devin.test.ts.

import { devinEventKind, devinInstallerActive, devinOwnerPid, devinPluginInstalled, planDevin } from "../../src/core/devin";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

type Chain = { pid: number; command: string | null }[];
const ev = (hook_event_name: string, extra: Record<string, unknown> = {}) => ({ hook_event_name, session_id: "brawny-shirt", prompt_id: "p1", ...extra });

function rows(): LedgerRow[] {
  const out: LedgerRow[] = [];
  const kind = (name: string, input: Record<string, unknown>) =>
    out.push({ name: `devinEventKind/${name}`, input, expected: devinEventKind(input) ?? null });
  kind("UserPromptSubmit → prompt", ev("UserPromptSubmit", { prompt: "x" }));
  kind("PostToolUse → tool", ev("PostToolUse", { tool_name: "exec" }));
  kind("PermissionRequest → permission", ev("PermissionRequest", { tool_name: "write" }));
  kind("Stop → stop", ev("Stop"));
  kind("SessionEnd → end", ev("SessionEnd", { reason: "other" }));
  kind("PreToolUse exec → none", { hook_event_name: "PreToolUse", tool_name: "exec" });
  kind("PreToolUse ask_user_question → ask", { hook_event_name: "PreToolUse", tool_name: "ask_user_question" });
  kind("SessionStart → none", ev("SessionStart"));
  kind("no event name → none", {});

  const owner = (name: string, chain: Chain) => out.push({
    name: `devinOwnerPid/${name}`, input: chain,
    expected: devinOwnerPid(chain.map((p) => ({ pid: p.pid, command: p.command ?? undefined }))) ?? null,
  });
  owner("nearest of several devin ancestors", [{ pid: 9, command: "/bin/sh -c x" }, { pid: 8, command: "/Users/u/.local/bin/devin acp" }, { pid: 7, command: "/Users/u/.local/bin/devin -p hi" }]);
  owner("devin as an argument is not the owner", [{ pid: 9, command: "vim /Users/u/.local/bin/devin" }]);
  owner("bare devin counts", [{ pid: 9, command: "devin" }]);
  owner("unknown command and /opt/devinx do not count", [{ pid: 9, command: null }, { pid: 8, command: "/opt/devinx" }]);

  const lock = (name: string, text: string) => out.push({ name: `devinPluginInstalled/${name}`, input: text, expected: devinPluginInstalled(text) });
  lock("resolved names nomo", JSON.stringify({ resolved: [{ name: "devin-playbooks" }, { name: "nomo" }] }));
  lock("resolved without nomo", JSON.stringify({ resolved: [{ name: "devin-playbooks" }] }));
  lock("nomo only in requirements", JSON.stringify({ requirements: [{ name: "nomo" }] }));
  lock("empty text", "");
  lock("garbage text", "{ not json");

  // planDevin with no record: only a prompt creates a row, its turn anchor floor(now / 1000) epoch seconds.
  const NOW = 1_751_900_000_750;
  for (const kind of ["tool", "stop", "permission", "prompt"] as const) {
    out.push({ name: `planDevin/no record + ${kind}`, input: { kind, input: { prompt_id: "p1" }, record: null, now: NOW }, expected: planDevin(kind, { prompt_id: "p1" }, null, NOW) ?? null });
  }

  // devinInstallerActive: our run.sh command naming a checkout whose scripts/run.sh exists (liveCheckouts).
  const ROOT = "/Users/u/.nomo/plugin/";
  const cmd = (b: string, tail = "") => `'${ROOT}scripts/run.sh' '${ROOT}dist/${b}'${tail}`;
  const installer = JSON.stringify({ version: 1, hooks: { UserPromptSubmit: [{ hooks: [{ type: "command", command: cmd("devin-status.mjs") }] }], PermissionRequest: [{ hooks: [{ type: "command", command: cmd("devin-approve.mjs", "; exit 0") }] }] } }, null, 2);
  const active = (name: string, text: string, live: string[]) => out.push({
    name: `devinInstallerActive/${name}`, input: { text, liveCheckouts: live }, expected: devinInstallerActive(text, (p) => live.includes(p)),
  });
  active("our command, live checkout", installer, [`${ROOT}scripts/run.sh`]);
  active("inside JSONC (comment + trailing comma), live checkout", `// mine\n${installer.replace(/\n}$/, ",\n}")}`, [`${ROOT}scripts/run.sh`]);
  active("our command, checkout deleted", installer, []);
  active("a stranger's hook", JSON.stringify({ hooks: { Stop: [{ hooks: [{ command: "./audit.sh" }] }] } }), [`${ROOT}scripts/run.sh`]);
  active("empty text", "", [`${ROOT}scripts/run.sh`]);
  active("garbage text", "{ not json", [`${ROOT}scripts/run.sh`]);
  active("version only, no hooks", JSON.stringify({ version: 1 }), [`${ROOT}scripts/run.sh`]);
  return out;
}

export default {
  source: "src/core/devin.ts (devinEventKind, devinOwnerPid, devinPluginInstalled, planDevin, devinInstallerActive)",
  note: "devinOwnerPid input is the ancestor chain nearest first; command null = the process's command could not be read (undefined in TS). null expected = undefined. planDevin record null = no record. devinInstallerActive: the exists probe answers true exactly for the paths in liveCheckouts.",
  rows,
} satisfies LedgerFamily;
