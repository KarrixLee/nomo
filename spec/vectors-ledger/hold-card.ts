// The approval card's text builders (src/core/permission.ts): buildPermissionSummary + buildPermissionDetail
// per tool (Claude, Codex shell/apply_patch, MCP, questions), and claudeGrantText / grantEntry / joinGrant,
// the structured `permissionGrant`. Mirrors permission.test.ts › buildPermissionSummary*, buildPermissionDetail*,
// the AskUserQuestion summary/detail block, and claudeGrantText. Also exports the text-spec helpers the other
// hold-* families share.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { buildPermissionDetail, buildPermissionSummary, claudeGrantText, grantEntry, joinGrant } from "../../src/core/permission";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

/** Text specs keep big inputs small. Anywhere in an input: {"$rep": s, "n": k} = s repeated k times;
 *  {"$lines": p, "from": a, "to": b, "suffix"?: x} = p+i+x+"\n" for i in a..b; {"$cat": [spec…]} = the parts joined. */
export function expand(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(expand);
  if (v && typeof v === "object") {
    const o = v as Record<string, unknown>;
    if ("$rep" in o) return (o.$rep as string).repeat(o.n as number);
    if ("$lines" in o) {
      let s = "";
      for (let i = o.from as number; i < (o.to as number); i++) s += `${o.$lines}${i}${(o.suffix as string | undefined) ?? ""}\n`;
      return s;
    }
    if ("$cat" in o) return (o.$cat as unknown[]).map(expand).join("");
    return Object.fromEntries(Object.entries(o).map(([k, x]) => [k, expand(x)]));
  }
  return v;
}
export const rep = (s: string, n: number) => ({ $rep: s, n });
export const sha256 = (s: string) => new Bun.CryptoHasher("sha256").update(s).digest("hex");
export function check(ok: boolean, msg: string): void { if (!ok) throw new Error(`hold vectors: ${msg}`); }

export const PATCH_FIXTURE_COMMAND = (JSON.parse(readFileSync(join(import.meta.dir, "../../src/core/fixtures/codex-0.167-apply-patch-permission-request.json"), "utf8")) as {
  hook_stdin: { tool_input: { command: string } };
}).hook_stdin.tool_input.command;

const CC_QUESTIONS = [{
  question: "Which testing approach should I use for the new parser?", header: "Testing", multiSelect: false,
  options: [
    { label: "Unit tests only", description: "Fast and isolated; misses wiring bugs." },
    { label: "Integration tests", description: "Slower but exercises the real pipeline." },
  ],
}];

const HOME = "/Users/me";

const family: LedgerFamily = {
  source: "src/core/permission.ts buildPermissionSummary, buildPermissionDetail, claudeGrantText, grantEntry, joinGrant",
  note: "card rows: expected = {summary: buildPermissionSummary(toolName, toolInput), detail: buildPermissionDetail(toolName, toolInput)} (no precomputed diff). grant rows: claudeGrantText(toolName, suggestions, home), or grantEntry(kind, literal) / joinGrant(entries) when input.fn says so. Inputs use the text specs: {\"$rep\":s,\"n\":k} = s repeated k times, {\"$lines\":p,\"from\":a,\"to\":b,\"suffix\"?:x} = p+i+x+\"\\n\" for i in a..b (suffix default \"\"), {\"$cat\":[…]} = parts joined.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const card = (name: string, toolName: string, toolInput: Record<string, unknown>) => {
      const ti = expand(toolInput) as Record<string, unknown>;
      rows.push({ name: `card ${name}`, input: { toolName, toolInput }, expected: { summary: buildPermissionSummary(toolName, ti), detail: buildPermissionDetail(toolName, ti) } });
    };
    // Claude shell
    card("Bash multi-line command", "Bash", { command: "rm -rf build\necho done" });
    card("Bash three-line command", "Bash", { command: "cd proj\nbun test\necho done" });
    card("Bash description wins", "Bash", { command: "exec \"$NOMOR/scripts/run.sh\"", description: "Run nomo-cc reset to clear stale sessions and stop watchdog" });
    card("Bash blank description", "Bash", { command: "rm -rf build", description: "" });
    card("Bash long command", "Bash", { command: { $cat: ["echo ", rep("x", 200)] } });
    card("Bash 1000-char command", "Bash", { command: rep("x", 1000) });
    card("Bash description capped in code points", "Bash", { command: "ls", description: rep("😀", 200) });
    card("Bash missing command", "Bash", {});
    // Codex shell / apply_patch
    card("shell multi-line no description", "shell", { command: "ls -la\necho hi" });
    card("local_shell multi-line no description", "local_shell", { command: "ls -la\necho hi" });
    card("shell one line", "shell", { command: "ls -la" });
    card("shell two lines", "shell", { command: "git status\necho done" });
    card("shell three lines", "shell", { command: "cd proj\nbun test\necho done" });
    card("local_shell two lines", "local_shell", { command: "bun test\necho ok" });
    card("local_shell git add", "local_shell", { command: "git add -p\ngit commit" });
    card("shell long command", "shell", { command: { $cat: ["echo ", rep("x", 200)] } });
    card("shell 1000-char command", "shell", { command: rep("x", 1000) });
    card("shell empty", "shell", {});
    card("local_shell empty", "local_shell", {});
    card("apply_patch description", "apply_patch", { description: "edit main.ts" });
    card("apply_patch long description", "apply_patch", { description: rep("y", 200) });
    card("apply_patch 900-char description", "apply_patch", { description: rep("z", 900) });
    card("apply_patch empty", "apply_patch", {});
    card("apply_patch fixture two files", "apply_patch", { command: PATCH_FIXTURE_COMMAND });
    card("apply_patch one update", "apply_patch", { command: "*** Begin Patch\n*** Update File: src/notes.txt\n@@\n-a\n+b\n*** End Patch" });
    card("apply_patch one delete", "apply_patch", { command: "*** Begin Patch\n*** Delete File: x.txt\n*** End Patch" });
    // file tools, web, plan, unknown, MCP
    for (const t of ["Edit", "Write", "Read", "NotebookEdit"]) card(`${t} file_path only`, t, { file_path: "/Users/x/proj/src/main.ts" });
    card("Edit missing file_path", "Edit", {});
    card("WebFetch url", "WebFetch", { url: "https://example.com/a/b?q=1" });
    card("WebSearch query", "WebSearch", { query: "how to nomo" });
    card("WebSearch long query", "WebSearch", { query: rep("q", 120) });
    card("ExitPlanMode no plan", "ExitPlanMode", {});
    card("ExitPlanMode with plan", "ExitPlanMode", { plan: "# do a bunch of stuff" });
    card("unknown tool", "SomethingElse", {});
    card("unknown tool with command", "SomethingElse", { command: "x" });
    card("mcp github", "mcp__github__create_issue", {});
    card("mcp claude_ai connector", "mcp__claude_ai_Google_Drive__search-files", {});
    card("mcp demo with input", "mcp__demo__delete_note", { id: "n1" });
    // questions
    card("request_user_input", "request_user_input", { questions: [{ id: "choice", header: "Pick", question: "Which deployment should I use?", options: [{ label: "Blue" }] }] });
    card("AskUserQuestion CC payload", "AskUserQuestion", { questions: CC_QUESTIONS });
    card("AskUserQuestion 200-char question", "AskUserQuestion", { questions: [{ question: rep("q", 200), options: [{ label: "A" }] }] });
    card("AskUserQuestion 900-char question", "AskUserQuestion", { questions: [{ question: rep("q", 900), options: [{ label: "A" }] }] });
    card("AskUserQuestion no questions", "AskUserQuestion", {});
    card("AskUserQuestion no usable option", "AskUserQuestion", { questions: [{ question: "Unanswerable?", options: [] }] });

    // permissionGrant
    const grant = (name: string, toolName: string, suggestions: unknown) =>
      rows.push({ name: `grant ${name}`, input: { fn: "claudeGrantText", toolName, suggestions: suggestions ?? null, home: HOME }, expected: { grant: claudeGrantText(toolName, expand(suggestions ?? undefined), HOME) } });
    const rule = (toolName: string, ruleContent?: string) => [{ type: "addRules", behavior: "allow", destination: "localSettings", rules: [{ toolName, ...(ruleContent !== undefined ? { ruleContent } : {}) }] }];
    grant("no suggestions Write", "Write", undefined);
    grant("empty suggestions Write", "Write", []);
    grant("no suggestions ExitPlanMode", "ExitPlanMode", undefined);
    grant("no suggestions mcp", "mcp__github__create_issue", undefined);
    grant("shape cmd prefix", "Bash", rule("Bash", "bun test:*"));
    grant("shape exact", "Bash", rule("Bash", "git status"));
    grant("shape domain", "WebFetch", rule("WebFetch", "domain:example.com"));
    grant("shape edit glob", "Edit", rule("Edit", "src/**"));
    grant("shape Read rule is similar", "Read", rule("Read", "src/**"));
    grant("shape one dir", "Read", [{ type: "addDirectories", directories: ["/Users/me/other"], destination: "session" }]);
    grant("shape two dirs", "Read", [{ type: "addDirectories", directories: ["/a", "/b"], destination: "session" }]);
    grant("shape mode acceptEdits", "Edit", [{ type: "setMode", mode: "acceptEdits", destination: "session" }]);
    grant("shape mode plan", "Edit", [{ type: "setMode", mode: "plan" }]);
    grant("shape mode auto", "Edit", [{ type: "setMode", mode: "auto" }]);
    grant("shape mode unknown", "Edit", [{ type: "setMode", mode: "someNewMode" }]);
    grant("shape ExitPlanMode rule", "ExitPlanMode", rule("ExitPlanMode"));
    const bashRule = (ruleContent: string) => [{ type: "addRules", behavior: "allow", rules: [{ toolName: "Bash", ruleContent }] }];
    grant("star npm run *", "Bash", bashRule("npm run *"));
    grant("star git * --force", "Bash", bashRule("git * --force"));
    grant("star npm run *:*", "Bash", bashRule("npm run *:*"));
    grant("star none is exact", "Bash", bashRule("npm run test"));
    const several = [{ type: "addRules", behavior: "allow", rules: [{ toolName: "Bash", ruleContent: "git add:*" }, { toolName: "Bash", ruleContent: "git commit:*" }, { toolName: "Bash", ruleContent: "git add:*" }] }];
    grant("several deduped", "Bash", [...several, { type: "addDirectories", directories: ["/Users/me/x"] }]);
    grant("several with unknown mode", "Bash", [...several, { type: "setMode", mode: "someNewMode" }]);
    grant("nothing survives the filter", "Bash", [{ type: "setMode", mode: "bypassPermissions" }, { type: "addRules", behavior: "deny", rules: [{ toolName: "Bash" }] }]);
    grant("literal first colon splits", "Bash", bashRule("echo a:b *x* `y` [z]:*"));
    grant("literal capped at 80", "Bash", [{ type: "addRules", behavior: "allow", rules: [{ toolName: "Bash", ruleContent: { $cat: [rep("x", 200), ":*"] } }] }]);
    rows.push({ name: "grant literal control chars", input: { fn: "grantEntry", kind: "cmd", literal: "a\ntool:Bash" }, expected: { grant: grantEntry("cmd", "a\ntool:Bash") } });
    rows.push({ name: "grant literal empty is similar", input: { fn: "grantEntry", kind: "cmd", literal: "" }, expected: { grant: grantEntry("cmd", "") } });
    const tooMany = Array.from({ length: 10 }, (_, i) => grantEntry("cmd", `${i}${"y".repeat(60)}`));
    rows.push({ name: "grant literal over 240 collapses", input: { fn: "joinGrant", entries: tooMany }, expected: { grant: joinGrant(tooMany) } });
    return rows;
  },
};
export default family;
