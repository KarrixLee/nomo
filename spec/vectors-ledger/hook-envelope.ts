// buildEnvelope / buildBlob / buildPendingStash rows the ledger had no vector for: the exact plain
// needsAttention blob of an Elicitation and of a PreToolUse AskUserQuestion, startedAt on an op:end, the
// mid-pairing stash's model and turnStartedAt, and append-last extras sealed before the plan is fitted.
import { decryptBlob } from "../../src/core/crypto";
import { buildBlob, buildEnvelope, buildPendingStash, planOp } from "../../src/core/hook";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const KEY = new Uint8Array(32).fill(7);
const KEY_HEX = Buffer.from(KEY).toString("hex");
const NOW = 1_800_000_000_000;

type EnvArgs = {
  hook: Record<string, unknown>; machine: string; now: number; title?: string; sentDone: boolean; agent?: string;
  startedAt?: number; turnStartedAt?: number; pinnedFolder?: null; model?: string;
  planOverride?: { op: "update"; prio: 0; status: "working" }; proposedPlan?: string; extraFields?: Record<string, unknown>;
};

/** envelopeText has the sealed blob replaced by "@blob"; blobPlaintextText is the exact sealed JSON. */
async function envelopeRow(name: string, a: EnvArgs): Promise<LedgerRow> {
  let plain: unknown;
  const env = await buildEnvelope(a.hook, a.machine, a.now, a.title, KEY, a.sentDone, (a.agent ?? "claude") as "claude", a.startedAt, a.turnStartedAt,
    a.pinnedFolder, a.model, a.planOverride, undefined, a.proposedPlan, undefined, (p) => { plain = p; }, undefined, a.extraFields);
  if (!env) throw new Error(`hook-envelope ${name}: no envelope`);
  const opened = await decryptBlob(KEY, env.blob as string);
  if (JSON.stringify(opened) !== JSON.stringify(plain)) throw new Error(`hook-envelope ${name}: tee and sealed blob disagree`);
  return {
    name,
    input: { ...a, keyHex: KEY_HEX, pluginVersion: "0.0.0-dev" },
    expected: { envelopeText: JSON.stringify({ ...env, blob: "@blob" }), blobPlaintextText: JSON.stringify(plain), blobChars: (env.blob as string).length },
  };
}

const family: LedgerFamily = {
  source: "src/core/hook.ts buildEnvelope → buildBlob, buildPendingStash",
  note: "pluginVersion is the unbundled sentinel 0.0.0-dev, which a port passes in as the version. cwds do not exist, so no git branch is read. buildEnvelope rows: envelopeText has the sealed blob replaced by \"@blob\", blobChars is the sealed base64 length (deterministic for a plaintext). buildBlob rows record the exact blob JSON text. buildPendingStash rows pass an explicit pid.",
  rows: async () => {
    const rows: LedgerRow[] = [];
    // Elicitation: a plain needsAttention, never an answerable approval.
    const elicitation = { session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "Elicitation", mcp_server_name: "srv", message: "Token?" };
    const elicitationPlan = planOp("Elicitation", elicitation, false)!;
    rows.push({ name: "buildBlob elicitation is a plain attention", input: { input: elicitation, machine: "Mac", title: "t", plan: elicitationPlan }, expected: { blobPlaintextText: JSON.stringify(buildBlob(elicitation, "Mac", "t", elicitationPlan)) } });
    rows.push(await envelopeRow("buildEnvelope elicitation is a plain attention (no attentionKind)", { hook: elicitation, machine: "Mac", now: 1, title: "t", sentDone: false }));
    // PreToolUse AskUserQuestion: the same plain needsAttention, no detail key.
    const ask = { session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "PreToolUse", tool_name: "AskUserQuestion" };
    const askPlan = planOp("PreToolUse", { session_id: "s", cwd: "/x", tool_name: "AskUserQuestion" }, false)!;
    rows.push({ name: "buildBlob AskUserQuestion attention blob has no detail", input: { input: ask, machine: "Mac", title: "t", plan: askPlan }, expected: { blobPlaintextText: JSON.stringify(buildBlob(ask, "Mac", "t", askPlan)) } });
    // attentionKind:userInput is Codex request_user_input's alone: not a permission Notification, not the
    // same tool under Claude, not a Codex PermissionRequest.
    rows.push(await envelopeRow("buildEnvelope permission notification has no attentionKind", { hook: { session_id: "abc", hook_event_name: "Notification", notification_type: "permission_prompt", cwd: "/x" }, machine: "m", now: 5, title: "t", sentDone: false }));
    const userInput = { session_id: "abc", hook_event_name: "PreToolUse", tool_name: "request_user_input", cwd: "/x", tool_input: { questions: [{ header: "Scope", question: "Keep the API?" }] } };
    rows.push(await envelopeRow("buildEnvelope codex request_user_input carries attentionKind userInput", { hook: userInput, machine: "m", now: 5, title: "t", sentDone: false, agent: "codex" }));
    rows.push(await envelopeRow("buildEnvelope request_user_input under claude has no attentionKind", { hook: userInput, machine: "m", now: 5, title: "t", sentDone: false, agent: "claude" }));
    rows.push(await envelopeRow("buildEnvelope codex permission request has no attentionKind", { hook: { session_id: "abc", hook_event_name: "PermissionRequest", tool_name: "apply_patch", cwd: "/x" }, machine: "m", now: 5, title: "t", sentDone: false, agent: "codex" }));
    // startedAt rides on an op:end envelope too.
    rows.push(await envelopeRow("buildEnvelope session end carries startedAt", { hook: { session_id: "abc", hook_event_name: "SessionEnd", cwd: "/x" }, machine: "m", now: 5, title: "t", sentDone: false, agent: "claude", startedAt: 42 }));
    // Mid-pairing stash.
    const stop = { session_id: "s1", hook_event_name: "Stop", cwd: "/x" };
    rows.push({ name: "buildPendingStash with model", input: { input: stop, machine: "Mac", title: "t", now: 1, pid: 7, agent: "claude", model: "claude-fable-5" }, expected: buildPendingStash(stop, "Mac", "t", 1, 7, "claude", "claude-fable-5") });
    rows.push({ name: "buildPendingStash without model omits it", input: { input: stop, machine: "Mac", title: "t", now: 1, pid: 7 }, expected: buildPendingStash(stop, "Mac", "t", 1, 7) });
    const prompt = { session_id: "s3", hook_event_name: "UserPromptSubmit", cwd: "/x" };
    rows.push({ name: "buildPendingStash prompt stamps turnStartedAt", input: { input: prompt, machine: "Mac", title: "t", now: 1_751_900_123_456, pid: 77 }, expected: buildPendingStash(prompt, "Mac", "t", 1_751_900_123_456, 77) });
    const tool = { session_id: "s3", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/x" };
    rows.push({ name: "buildPendingStash tool use omits turnStartedAt", input: { input: tool, machine: "Mac", title: "t", now: 1_751_900_123_456, pid: 77 }, expected: buildPendingStash(tool, "Mac", "t", 1_751_900_123_456, 77) });
    // Nothing to post mid-pairing: an unknown hook, the dropped idle nudge, no session id.
    for (const [name, input] of [
      ["unknown hook", { session_id: "s", hook_event_name: "SubagentStop" }],
      ["idle nudge", { session_id: "s", hook_event_name: "Notification", message: "waiting for your input" }],
      ["no session id", { hook_event_name: "Stop" }],
    ] as const) {
      rows.push({ name: `buildPendingStash ${name} stashes nothing`, input: { input, machine: "m", title: "t", now: 1, pid: 7 }, expected: buildPendingStash({ ...input }, "m", "t", 1, 7) });
    }
    // Extras are sealed before the plan is fitted: a 40-step plan shrinks, the 16 replies stay intact.
    const replies = Object.fromEntries(Array.from({ length: 16 }, (_, i) => [`${"m".repeat(60)}${String(i).padStart(4, "0")}`, "d"]));
    const plan = Array.from({ length: 40 }, (_, i) => `- [ ] step ${i} ${"x".repeat(60)}`).join("\n");
    rows.push(await envelopeRow("buildEnvelope extras then fitted plan", {
      hook: { session_id: "ses_x", cwd: "/w" }, machine: "m", now: NOW, title: "t", sentDone: false, agent: "opencode", startedAt: NOW, turnStartedAt: 1,
      pinnedFolder: null, model: "g", planOverride: { op: "update", prio: 0, status: "working" }, proposedPlan: plan,
      extraFields: { controls: ["reply", "interrupt", "denyNote"], replies },
    }));
    return rows;
  },
};
export default family;
