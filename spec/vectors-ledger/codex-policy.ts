// Codex approval-policy reading (src/core/permission.ts, checklist HD-15/16/17): the rollout parsers
// codexTurnPolicyFromRollout + codexRolloutSessionId, the gate codexPassThroughReason, and the managed
// prompt-user rule matcher codexPromptUserRuleMatches (the generator writes the toml to a temp file).
// `null` = the TS function returned undefined/null; undefined policy fields are omitted.
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  codexPassThroughReason, codexPromptUserRuleMatches, codexRolloutSessionId, codexTurnPolicyFromRollout,
} from "../../src/core/permission";
import type { CodexTurnPolicy } from "../../src/core/permission";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const row = (type: string, payload: Record<string, unknown>) => JSON.stringify({ type, payload });
const RULES = (JSON.parse(readFileSync(join(import.meta.dir, "../../src/core/fixtures/codex-0.167-prompt-user-command.json"), "utf8")) as {
  requirements_toml_example: string;
}).requirements_toml_example;
const GIT_RULE = '[[rules.prefix_rules]]\npattern = [\n  { token = "git" },\n  { any_of = ["push", "reset"] },\n]\ndecision = "prompt-user"\n';

const turn = (name: string, lines: string[], turnId: string): LedgerRow => {
  const rollout = lines.join("\n");
  return { name: `codexTurnPolicyFromRollout ${name}`, input: { rollout, turnId }, expected: codexTurnPolicyFromRollout(rollout, turnId) };
};
const session = (name: string, lines: string[]): LedgerRow => {
  const rollout = lines.join("\n");
  return { name: `codexRolloutSessionId ${name}`, input: { rollout }, expected: codexRolloutSessionId(rollout) ?? null };
};
const reason = (name: string, policy: CodexTurnPolicy | null): LedgerRow =>
  ({ name: `codexPassThroughReason ${name}`, input: { policy }, expected: codexPassThroughReason(policy) ?? null });

async function rules(): Promise<LedgerRow[]> {
  const root = mkdtempSync(join(tmpdir(), "nomo-ledger-req-"));
  try {
    const out: LedgerRow[] = [];
    const check = async (name: string, toml: string | null, command: string) => {
      const path = join(root, `${out.length}.toml`);
      if (toml !== null) writeFileSync(path, toml);
      out.push({
        name: `codexPromptUserRuleMatches ${name}`,
        input: { requirementsToml: toml, command },
        expected: await codexPromptUserRuleMatches(command, path),
      });
    };
    await check("fixture rule matches its token", RULES, "echo checkpoint-ok");
    await check("fixture rule matches a basename at a later offset", RULES, "cd x && /bin/echo hi");
    await check("fixture rule does not match another command", RULES, "ls -la");
    await check("token + any_of matches", GIT_RULE, "git push origin");
    await check("token + any_of needs an any_of word", GIT_RULE, "git status");
    await check("a non prompt-user decision never matches", RULES.replace("prompt-user", "forbidden"), "echo hi");
    await check("a junk file never matches", "not toml [[[", "echo hi");
    await check("an absent file never matches", null, "echo hi");
    return out;
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

const family: LedgerFamily = {
  source: "src/core/permission.ts codexTurnPolicyFromRollout, codexRolloutSessionId, codexPassThroughReason, codexPromptUserRuleMatches",
  note: "codexPromptUserRuleMatches input.requirementsToml is the file's text (null = no file at that path). codexPassThroughReason expected null = hold for the phone.",
  rows: async () => [
    turn("the last matching turn_context wins over an earlier one and a newer unrelated turn", [
      row("turn_context", { turn_id: "wanted", approval_policy: "on-request", approvals_reviewer: "user" }),
      row("turn_context", { turn_id: "wanted", approval_policy: "on-request", approvals_reviewer: "auto_review" }),
      row("turn_context", { turn_id: "other", approval_policy: "on-request", approvals_reviewer: "user" }),
    ], "wanted"),
    turn("skips a malformed row and extracts the Full Access signals", [
      "{sliced",
      row("turn_context", {
        turn_id: "full", approval_policy: "never", sandbox_policy: { type: "danger-full-access" },
        permission_profile: { type: "disabled" },
      }),
    ], "full"),
    turn("an unknown turn is null", ["{sliced", row("turn_context", { turn_id: "full", approval_policy: "never" })], "missing"),
    turn("an object approval_policy rides through", [
      row("turn_context", { turn_id: "g", approval_policy: { granular: { sandbox_approval: true } }, approvals_reviewer: "guardian_subagent" }),
    ], "g"),
    turn("an empty turn id is null", [row("turn_context", { turn_id: "", approval_policy: "never" })], ""),
    session("only a session_meta row supplies the id", [row("event_msg", { id: "wrong" }), row("session_meta", { id: "sess-right" })]),
    session("the first session_meta wins", [row("session_meta", { id: "first" }), row("session_meta", { id: "second" })]),
    session("an empty id is none", [row("session_meta", { id: "" })]),
    session("no session_meta is none", [row("event_msg", { id: "wrong" })]),

    reason("no policy", null),
    reason("approval_policy never", { approvalPolicy: "never" }),
    reason("auto_review on on-request", { approvalPolicy: "on-request", approvalsReviewer: "auto_review" }),
    reason("guardian_subagent on granular", { approvalPolicy: "granular", approvalsReviewer: "guardian_subagent" }),
    reason("auto_review on an object policy", { approvalPolicy: { granular: {} }, approvalsReviewer: "auto_review" }),
    reason("untrusted policy with auto reviewer holds", { approvalPolicy: "untrusted", approvalsReviewer: "auto_review" }),
    reason("danger-full-access with manual untrusted/user holds", {
      approvalPolicy: "untrusted", approvalsReviewer: "user", sandboxType: "danger-full-access", permissionProfileType: "disabled",
    }),
    reason("user reviewer on on-request holds", { approvalPolicy: "on-request", approvalsReviewer: "user" }),
    reason("on-request with no reviewer is unknown", { approvalPolicy: "on-request" }),
    reason("danger-full-access alone is unknown", { sandboxType: "danger-full-access" }),
    ...(await rules()),
  ],
};
export default family;
