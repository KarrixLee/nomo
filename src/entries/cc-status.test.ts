import { randomUUID } from "node:crypto";
import { mkdir, mkdtemp, readdir, readFile, rm, stat, unlink, utimes, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { b64url, decryptBlob } from "../core/crypto";
import {
  BLOB_FIT_CHARS, CC_DIR, DBG_BLOB_TEXT_MAX_CHARS, folderIdentity, folderKeyFromCwd, formatPlanPickerDebug, fullTextForRecord, parseConfig, PendingEventStash, PLAN_BLOB_TEXT_MAX_CHARS, PLAN_BLOB_TRUNCATION_MARKER, postFullText,
  decisionHoldFileName, interruptFlagFileName, PLUGIN_VERSION, readDecisionHoldAt, readGoneStrikes, readRecord, sealedBlobChars, SessionRecord, sessionBranch, writeDecisionHoldAt, writeInterruptFlagAt,
} from "../core/shared";
import {
  aiTitle, buildBlob, buildEnvelope, buildPendingStash, cleanPromptTitle, clearsInterruptFlag, codexIndexTitle, codexSessionTitle,
  codexThreadName, detailForHook, firstUserPrompt, INTERRUPT_STOP_REASON, interruptedEventInput, interruptHookOutput, isPermissionNotification, planOp, sessionTitle,
  markDoneDeliveredAt, markUpdatePendingAt, SESSION_TRACE_PATH, traceSendFailure, sessionHoldIsLive, stashPendingEvent, trackSessionAt, transcriptStartMs, yieldsToLiveHold,
} from "./cc-status";
import { provisionalsCoveredByReal, reconcileProvisionalsSweep } from "./cc-watchdog";
import { hooksAppearStale, parseCodexPluginState, parseLanTrace, renderLanTrace, runtimeFloorWarning, statusCmd } from "./status-cmd";
import { createProcessHygiene, isolatedTestEnv } from "../test/process-hygiene";

// A fixed 32-byte test key; the real one is HKDF-derived, but any 32 bytes exercise the round-trip.
const KEY = new Uint8Array(32).fill(7);
// The grouping key for the fixture cwd most blob assertions below use. Computed, never hard-coded:
// the digest is the contract, and a literal would just be a second (drifting) implementation of it.
const KEY_API_STATUS = folderKeyFromCwd("/Users/x/api-status");
const { spawnTestProcess } = createProcessHygiene();

describe("native Codex hook manifest", () => {
  test("registers all ten lifecycle hooks, including bounded SessionEnd cleanup", async () => {
    const path = join(import.meta.dir, "../../plugin/hooks/codex-hooks.json");
    const manifest = JSON.parse(await readFile(path, "utf8")) as {
      hooks: Record<string, Array<{ hooks?: Array<{ command?: string; timeout?: number }> }>>;
    };
    expect(Object.keys(manifest.hooks)).toHaveLength(10);
    const sessionEnd = manifest.hooks.SessionEnd?.[0]?.hooks?.[0];
    expect(sessionEnd?.command).toContain("dist/codex-status.mjs");
    // WHY 3: Codex hard-caps SessionEnd hook timeouts at 3s (SessionEnd blocks its shutdown) and, since
    // 0.145, prints a "clamping SessionEnd hook timeout to 3s" warning on EVERY load for anything larger
    // — so a bigger declared value buys zero extra budget and costs a per-session warning. History: this
    // was 8 because a SessionEnd run can chain TWO 2s-budget POSTs (reconcileProvisional fires before the
    // op:end event POST, ~4s worst case on a stalled network); that edge now ends the same way under any
    // clamping Codex — hook killed at 3s, dead-pid reaper retires the session ~5s later (fail-safe). Do
    // not raise this above Codex's cap again unless Codex stops clamping. The manifest itself carries no
    // comment: extra JSON keys risk the hook-manifest deserializer rejecting the whole file, which would
    // silently disable EVERY Codex hook.
    expect(sessionEnd?.timeout).toBe(3);
  });

  // NOM-67. Esc used to reach the phone only through the watchdog's rollout scan (20-25 s); Codex's
  // Interrupt hook says so directly. Its timeout is capped by Codex at 3 s (default 1 s — too short for
  // one 2 s-budget POST), the same clamp as SessionEnd; a hook killed mid-POST leaves the done's
  // `donePending` on disk for the watchdog, and the rollout scan stays as the backstop.
  test("registers Interrupt (3 s, Codex's cap) and both compaction hooks on the status entry", async () => {
    const path = join(import.meta.dir, "../../plugin/hooks/codex-hooks.json");
    const manifest = JSON.parse(await readFile(path, "utf8")) as {
      hooks: Record<string, Array<{ matcher?: string; hooks?: Array<{ command?: string; timeout?: number }> }>>;
    };
    for (const event of ["Interrupt", "PreCompact", "PostCompact"]) {
      expect(manifest.hooks[event]).toHaveLength(1);
      expect(manifest.hooks[event][0].matcher).toBeUndefined(); // both compaction triggers; Interrupt ignores it
      expect(manifest.hooks[event][0].hooks?.[0]?.command).toContain("dist/codex-status.mjs");
    }
    expect(manifest.hooks.Interrupt[0].hooks?.[0]?.timeout).toBe(3);
  });

  // ROLLED BACK 2026-08-05 (field): the blocking request_user_input handler HUNG — its trace showed
  // `start` with no `posted`/`exit`, and with a 3600s manifest timeout it blocked Codex's own tool call,
  // so the user saw NO picker in the CLI and nothing answerable on the phone. The app-server bridge
  // (codex-remote-input) remains the answerable path, exactly as on dev. Re-adding this handler requires
  // proving, with instrumentation, that every pre-decision path is bounded and fail-open.
  test("registers NO blocking request_user_input handler (it hung the CLI in the field)", async () => {
    const path = join(import.meta.dir, "../../plugin/hooks/codex-hooks.json");
    const manifest = JSON.parse(await readFile(path, "utf8")) as {
      hooks: Record<string, Array<{ matcher?: string }>>;
    };
    expect(manifest.hooks.PreToolUse.some((entry) => entry.matcher === "request_user_input")).toBe(false);
  });
});

describe("Claude Code hook manifest (NOM-67 coverage)", () => {
  test("every newly mapped event is registered on the status entry — and on nothing that can decide", async () => {
    const path = join(import.meta.dir, "../../plugin/hooks/hooks.json");
    const manifest = JSON.parse(await readFile(path, "utf8")) as {
      hooks: Record<string, Array<{ matcher?: string; hooks?: Array<{ command?: string }> }>>;
    };
    for (const event of ["StopFailure", "PostToolUseFailure", "PreCompact", "PostCompact", "Elicitation", "ElicitationResult"]) {
      expect(manifest.hooks[event]).toHaveLength(1);
      const command = manifest.hooks[event][0].hooks?.[0]?.command ?? "";
      expect(`${event}: ${command}`).toContain("dist/cc-status.mjs");
      // cc-status prints NOTHING, so it can never answer an elicitation or block a compaction.
      expect(`${event}: ${command}`).not.toContain("cc-permission");
    }
    expect(manifest.hooks.PostToolUseFailure[0].matcher).toBe("*");
    // Elicitation and PreCompact run BEFORE something the user is waiting on (the MCP dialog, the
    // compaction), so a wedged hook may only ever cost a bounded, short wait.
    const timeouts = manifest as unknown as { hooks: Record<string, Array<{ hooks?: Array<{ timeout?: number }> }>> };
    for (const event of ["Elicitation", "PreCompact"]) {
      expect(`${event}: ${timeouts.hooks[event][0].hooks?.[0]?.timeout}`).toBe(`${event}: 10`);
    }
    // The permission entry stays wired to PermissionRequest alone.
    const deciders = Object.entries(manifest.hooks)
      .filter(([, groups]) => groups.some((g) => g.hooks?.some((h) => h.command?.includes("cc-permission"))))
      .map(([event]) => event);
    expect(deciders).toEqual(["PermissionRequest"]);
  });

  // NOM-170. Since CC 2.1.314 a hook that meets a Monitor call ONLY through Bash (matcher "Bash") is
  // marked throughFamilyOnly and its allow is dropped (deny/ask only) — a phone Allow that does nothing.
  // A match-all matcher meets "Monitor" by its own name, so the phone's Allow stays real. Narrowing these
  // to a Bash-style list would silently break Monitor approvals.
  test("PermissionRequest and PreToolUse match every tool by its own name (Monitor Allow stays real)", async () => {
    const path = join(import.meta.dir, "../../plugin/hooks/hooks.json");
    const manifest = JSON.parse(await readFile(path, "utf8")) as { hooks: Record<string, Array<{ matcher?: string }>> };
    expect(manifest.hooks.PermissionRequest.map((g) => g.matcher)).toEqual([undefined]);
    expect(manifest.hooks.PreToolUse.map((g) => g.matcher)).toEqual(["*"]);
  });
});

describe("planOp (op mapping table)", () => {
  const i = (over: Record<string, unknown> = {}) => ({ session_id: "s", cwd: "/x", ...over });

  test("SessionStart → start / prio 0 / working (fresh session)", () => {
    expect(planOp("SessionStart", i(), false)).toEqual({ op: "start", prio: 0, status: "working" });
  });
  test("UserPromptSubmit / PreToolUse / PostToolUse → update / prio 0 / working", () => {
    for (const h of ["UserPromptSubmit", "PreToolUse", "PostToolUse"]) {
      expect(planOp(h, i(), false)).toEqual({ op: "update", prio: 0, status: "working" });
    }
  });
  test("PermissionRequest → update / prio 1 / needsAttention", () => {
    expect(planOp("PermissionRequest", i(), false)).toEqual({ op: "update", prio: 1, status: "needsAttention" });
  });
  test("a permission Notification → update / prio 1 / needsAttention; the idle nudge is dropped", () => {
    expect(planOp("Notification", i({ notification_type: "permission_prompt" }), false))
      .toEqual({ op: "update", prio: 1, status: "needsAttention" });
    expect(planOp("Notification", i({ message: "Claude is waiting for your input" }), false)).toBeNull();
  });
  test("Stop → done / prio 0 / done", () => {
    expect(planOp("Stop", i(), false)).toEqual({ op: "done", prio: 0, status: "done" });
  });
  test("SessionEnd → end / prio 0", () => {
    expect(planOp("SessionEnd", i(), false)).toMatchObject({ op: "end", prio: 0 });
  });
  test("unknown hooks are ignored", () => {
    expect(planOp("SubagentStop", i(), false)).toBeNull();
    expect(planOp("", i(), false)).toBeNull();
  });

  // --- NOM-67 hook coverage -------------------------------------------------------------------
  const working = { op: "update", prio: 0, status: "working" } as const;
  const attention = { op: "update", prio: 1, status: "needsAttention" } as const;
  const done = { op: "done", prio: 0, status: "done" } as const;

  test("StopFailure (the turn died on an API error — fired INSTEAD of Stop) → done", () => {
    expect(planOp("StopFailure", i({ error: "rate_limit", error_details: "429 Too Many Requests" }), false)).toEqual(done);
  });
  test("PostToolUseFailure → working like PostToolUse (clears a stale needsAttention); an abort is dropped", () => {
    expect(planOp("PostToolUseFailure", i({ tool_name: "Bash", error: "Exit code 1", is_interrupt: false }), false)).toEqual(working);
    expect(planOp("PostToolUseFailure", i({ tool_name: "Bash", error: "Exit code 1" }), false)).toEqual(working);
    expect(planOp("PostToolUseFailure", i({ tool_name: "Bash", is_interrupt: true }), false)).toBeNull();
    expect(detailForHook("PostToolUseFailure", "Bash")).toBe("thinking");
  });
  test("Elicitation → needsAttention; ElicitationResult → working", () => {
    expect(planOp("Elicitation", i({ mcp_server_name: "srv", message: "Please authenticate", mode: "url" }), false)).toEqual(attention);
    expect(planOp("ElicitationResult", i({ mcp_server_name: "srv", action: "accept" }), false)).toEqual(working);
    expect(planOp("ElicitationResult", i({ mcp_server_name: "srv", action: "cancel" }), false)).toEqual(working);
  });
  test("the elicitation Notification types raise needsAttention too; the others stay dropped", () => {
    expect(planOp("Notification", i({ notification_type: "elicitation_dialog", message: "x" }), false)).toEqual(attention);
    expect(planOp("Notification", i({ notification_type: "elicitation_url_dialog", message: "x" }), false)).toEqual(attention);
    for (const type of ["elicitation_complete", "elicitation_response", "idle_prompt", "auth_success", "agent_completed"]) {
      expect(planOp("Notification", i({ notification_type: type, message: "Please allow permission to approve" }), false)).toBeNull();
    }
  });
  test("an elicitation is NEVER an answerable approval: plain needsAttention blob, no decision keys", async () => {
    const input = { session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "Elicitation", mcp_server_name: "srv", message: "Token?" };
    const blob = buildBlob(input, "Mac", "t", planOp("Elicitation", input, false)!);
    expect(blob).toEqual({ status: "needsAttention", title: "t", machine: "Mac", label: "api-status", folderKey: KEY_API_STATUS, sid: "s", pluginVersion: PLUGIN_VERSION });
    const envelope = await buildEnvelope(input, "Mac", 1, "t", KEY, false);
    expect(envelope?.attentionKind).toBeUndefined();
  });
  test("an AUTO compaction (mid-turn) reads working; a MANUAL one (at the idle prompt) plans no frame at all", () => {
    expect(planOp("PreCompact", i({ trigger: "auto" }), false)).toEqual(working);
    expect(planOp("PostCompact", i({ trigger: "auto", compact_summary: "…" }), false)).toEqual(working);
    // Manual: a cancelled/failed /compact fires no PostCompact to retract a working, and a completed one
    // would read to the worker as a finished turn ("Task finished" for a compact). So neither half speaks.
    expect(planOp("PreCompact", i({ trigger: "manual", custom_instructions: null }), false)).toBeNull();
    expect(planOp("PostCompact", i({ trigger: "manual", compact_summary: "…" }), false)).toBeNull();
    expect(planOp("PreCompact", i({ trigger: "manual" }), true)).toBeNull();
    expect(planOp("PostCompact", i({ trigger: "manual" }), true)).toBeNull();
    // No trigger at all (a payload shape we have not seen) keeps the mid-turn reading.
    expect(planOp("PreCompact", i(), false)).toEqual(working);
  });
  test("an AUTO compaction over a DONE record (Claude Code compacting at the idle prompt) plans no frame", () => {
    expect(planOp("PreCompact", i({ trigger: "auto" }), true)).toBeNull();
    expect(planOp("PostCompact", i({ trigger: "auto", compact_summary: "…" }), true)).toBeNull();
    expect(planOp("SessionStart", i({ source: "compact" }), true)).toBeNull();
    // Mid-turn (no done sent yet) and every other SessionStart source are unchanged.
    expect(planOp("SessionStart", i({ source: "compact" }), false)).toEqual({ op: "start", prio: 0, status: "working" });
    for (const source of ["startup", "resume", "clear", undefined]) {
      expect(planOp("SessionStart", i({ source }), true)).toEqual(working);
    }
  });
  test("Codex Interrupt → done", () => {
    expect(planOp("Interrupt", i({ turn_id: "t1", permission_mode: "default" }), false)).toEqual(done);
  });
  test("Stop with a RUNNING background subagent stays working (delegating); anything else is done", () => {
    const stop = (background_tasks: unknown) => i({ hook_event_name: "Stop", background_tasks, session_crons: [] });
    const running = stop([{ id: "t1", type: "subagent", status: "running", description: "audit", agent_type: "Explore" }]);
    expect(planOp("Stop", running, false)).toEqual(working);
    expect(buildBlob({ ...running, cwd: "/Users/x/api-status" }, "Mac", "t", planOp("Stop", running, false)!))
      .toMatchObject({ status: "working", detail: "delegating" });
    // The subagent reported back and the list emptied → the SAME hook now lands the done.
    expect(planOp("Stop", stop([]), false)).toEqual(done);
    expect(buildBlob({ ...stop([]), cwd: "/x" }, "Mac", "t", done).detail).toBeUndefined();
    // A background shell / monitor can run forever (a dev server) — it must not pin the row working.
    expect(planOp("Stop", stop([{ id: "t2", type: "shell", status: "running", command: "tail -f log" }]), false)).toEqual(done);
    expect(planOp("Stop", stop([{ id: "t3", type: "monitor", status: "running" }]), false)).toEqual(done);
    // `pending` is the other in-flight status Claude Code lists (registered, not started yet).
    expect(planOp("Stop", stop([{ id: "t6", type: "subagent", status: "pending" }]), false)).toEqual(working);
    expect(planOp("Stop", stop([{ id: "t7", type: "shell", status: "pending" }]), false)).toEqual(done);
    // Not in flight, absent, or malformed → the pre-existing done.
    expect(planOp("Stop", stop([{ id: "t4", type: "subagent", status: "completed" }]), false)).toEqual(done);
    expect(planOp("Stop", stop([{ id: "t5", type: "subagent" }]), false)).toEqual(done);
    expect(planOp("Stop", stop("subagent"), false)).toEqual(done);
    expect(planOp("Stop", stop([null, "subagent", 3]), false)).toEqual(done);
    expect(planOp("Stop", i(), false)).toEqual(done);
  });

  // --- PreToolUse for a USER-blocking tool → instant needsAttention --------------------------
  test("PreToolUse for AskUserQuestion / ExitPlanMode → update / prio 1 / needsAttention (blocked on user)", () => {
    expect(planOp("PreToolUse", i({ tool_name: "AskUserQuestion" }), false)).toEqual({ op: "update", prio: 1, status: "needsAttention" });
    expect(planOp("PreToolUse", i({ tool_name: "ExitPlanMode" }), false)).toEqual({ op: "update", prio: 1, status: "needsAttention" });
    // the same after a done still maps to the blocking needsAttention (re-arm doesn't downgrade it)
    expect(planOp("PreToolUse", i({ tool_name: "AskUserQuestion" }), true)).toEqual({ op: "update", prio: 1, status: "needsAttention" });
  });
  test("Codex request_user_input → instant needsAttention; its PostToolUse answer resumes working", () => {
    expect(planOp("PreToolUse", i({ tool_name: "request_user_input" }), false))
      .toEqual({ op: "update", prio: 1, status: "needsAttention" });
    expect(planOp("PreToolUse", i({ tool_name: "request_user_input" }), true))
      .toEqual({ op: "update", prio: 1, status: "needsAttention" });
    expect(planOp("PostToolUse", i({ tool_name: "request_user_input" }), false))
      .toEqual({ op: "update", prio: 0, status: "working" });
  });
  test("PreToolUse for an ordinary tool (or no tool_name) stays a working update (prio 0)", () => {
    expect(planOp("PreToolUse", i({ tool_name: "Bash" }), false)).toEqual({ op: "update", prio: 0, status: "working" });
    expect(planOp("PreToolUse", i({ tool_name: "Edit" }), false)).toEqual({ op: "update", prio: 0, status: "working" });
    expect(planOp("PreToolUse", i(), false)).toEqual({ op: "update", prio: 0, status: "working" });
  });
  test("Stop / SessionEnd still override a blocking-tool PreToolUse turn to done / end", () => {
    expect(planOp("Stop", i({ tool_name: "AskUserQuestion" }), false)).toEqual({ op: "done", prio: 0, status: "done" });
    expect(planOp("SessionEnd", i({ tool_name: "ExitPlanMode" }), false)).toMatchObject({ op: "end", prio: 0 });
  });
  test("the blocking needsAttention flows through buildBlob (same path as PermissionRequest, no divergent blob)", () => {
    const plan = planOp("PreToolUse", { session_id: "s", cwd: "/x", tool_name: "AskUserQuestion" }, false)!;
    expect(plan).toEqual({ op: "update", prio: 1, status: "needsAttention" });
    // AskUserQuestion has no tool→detail mapping, so the blob carries needsAttention with no `detail`.
    expect(buildBlob({ session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "PreToolUse", tool_name: "AskUserQuestion" }, "Mac", "t", plan))
      .toEqual({ status: "needsAttention", title: "t", machine: "Mac", label: "api-status", folderKey: KEY_API_STATUS, sid: "s", pluginVersion: PLUGIN_VERSION });
  });
  test("Codex request_user_input carries needsAttention through blob construction", () => {
    const input = { session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "PreToolUse", tool_name: "request_user_input" };
    const plan = planOp("PreToolUse", input, false)!;
    expect(buildBlob(input, "Mac", "t", plan, "codex"))
      .toMatchObject({ status: "needsAttention", title: "t", machine: "Mac", label: "api-status", agent: "codex", dbg: expect.any(String) });
  });

  // --- re-arm-after-done ---------------------------------------------------------------------
  test("a SessionStart AFTER a done re-arms as a fresh working update (not a start)", () => {
    expect(planOp("SessionStart", i(), true)).toEqual({ op: "update", prio: 0, status: "working" });
  });
  test("update-mapped hooks after a done are already `update` (they clear sentDone regardless)", () => {
    expect(planOp("UserPromptSubmit", i(), true)).toEqual({ op: "update", prio: 0, status: "working" });
    expect(planOp("PreToolUse", i(), true)).toEqual({ op: "update", prio: 0, status: "working" });
  });
  test("a Stop after a done stays done", () => {
    expect(planOp("Stop", i(), true)).toEqual({ op: "done", prio: 0, status: "done" });
  });
});

// --- Codex CLI parity -------------------------------------------------------------------------
//
// Codex sends the SAME hook_event_name strings and field names (session_id/cwd/tool_name/…) as
// Claude Code, plus extras (turn_id/model/permission_mode). planOp/detail must keep working; the
// only new behavior is the `agent:"codex"` key threaded into the blob and the codex title scanner.
describe("planOp / detail — codex payloads (extra turn_id/model/permission_mode must not break)", () => {
  const ci = (over: Record<string, unknown> = {}) =>
    ({ session_id: "s", cwd: "/x", turn_id: "t1", model: "gpt-5-codex", permission_mode: "default", ...over });

  test("PermissionRequest (codex, no tool_use_id) → update / prio 1 / needsAttention", () => {
    expect(planOp("PermissionRequest", ci({ hook_event_name: "PermissionRequest", tool_name: "apply_patch" }), false))
      .toEqual({ op: "update", prio: 1, status: "needsAttention" });
  });
  test("Stop (codex, carries turn_id/last_assistant_message) → done / prio 0 / done", () => {
    expect(planOp("Stop", ci({ hook_event_name: "Stop", turn_id: "t9", last_assistant_message: "done" }), false))
      .toEqual({ op: "done", prio: 0, status: "done" });
  });
  test("UserPromptSubmit (codex, carries prompt/turn_id) → update / prio 0 / working", () => {
    expect(planOp("UserPromptSubmit", ci({ hook_event_name: "UserPromptSubmit", prompt: "hi", turn_id: "t1" }), false))
      .toEqual({ op: "update", prio: 0, status: "working" });
  });
  test("codex native tool_name values map to the shared detail keys (merged map covers both agents)", () => {
    // Verified canonical codex hook tool_names (codex-rs/core/src/tools/hook_names.rs + registry.rs).
    expect(detailForHook("PreToolUse", "apply_patch")).toBe("editing");
    expect(detailForHook("PreToolUse", "update_plan")).toBe("planning");
    expect(detailForHook("PreToolUse", "view_image")).toBe("reading");
    expect(detailForHook("PreToolUse", "web_search")).toBe("web");
    expect(detailForHook("PreToolUse", "spawn_agent")).toBe("delegating");
    expect(detailForHook("PreToolUse", "shell")).toBe("running");
    expect(detailForHook("PreToolUse", "local_shell")).toBe("running");
    // Codex actually serializes its shell tool as the Claude-style "Bash" (HookToolName::bash()).
    expect(detailForHook("PreToolUse", "Bash")).toBe("running");
    // MCP tools serialize as mcp__server__tool on both agents → no detail.
    expect(detailForHook("PreToolUse", "mcp__memory__create_entities")).toBeUndefined();
  });
  test("Codex request_user_input carries the real Plan question as encrypted attention detail", () => {
    const toolInput = {
      questions: [{ id: "scope", header: "Scope", question: "Which API should the plan preserve?", options: [] }],
    };
    expect(detailForHook("PreToolUse", "request_user_input", toolInput))
      .toBe("Scope: Which API should the plan preserve?");
    const input = {
      session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "PreToolUse",
      tool_name: "request_user_input", tool_input: toolInput,
    };
    const plan = planOp("PreToolUse", input, false)!;
    expect(buildBlob(input, "Mac", "Plan audit", plan, "codex"))
      .toMatchObject({
        status: "needsAttention",
        detail: "Scope: Which API should the plan preserve?",
        agent: "codex",
      });
  });
});

describe("agent key threading (codex present as the literal string; claude OMITS it)", () => {
  test("buildBlob stamps agent:'codex' for a codex hook, and has NO agent key for claude", () => {
    const plan = planOp("PreToolUse", { session_id: "s", cwd: "/x" }, false)!;
    expect(buildBlob({ session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "PreToolUse", tool_name: "apply_patch" }, "Mac", "t", plan, "codex"))
      .toMatchObject({ status: "working", detail: "editing", title: "t", machine: "Mac", label: "api-status", agent: "codex", dbg: expect.any(String) });
    expect(buildBlob({ session_id: "s", cwd: "/x", hook_event_name: "PreToolUse", tool_name: "Edit" }, "Mac", "t", plan))
      .not.toHaveProperty("agent");
  });
  test("buildEnvelope's codex blob decrypts with agent:'codex'; the claude blob has no agent key", async () => {
    const codexEnv = (await buildEnvelope({ session_id: "a", hook_event_name: "PreToolUse", tool_name: "apply_patch", cwd: "/x/api-status" }, "Mac", 1, "t", KEY, false, "codex"))!;
    expect(await decryptBlob(KEY, (codexEnv as { blob: string }).blob)).toMatchObject({ status: "working", detail: "editing", agent: "codex" });
    const claudeEnv = (await buildEnvelope({ session_id: "a", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/x/api-status" }, "Mac", 1, "t", KEY, false))!;
    expect(await decryptBlob(KEY, (claudeEnv as { blob: string }).blob)).not.toHaveProperty("agent");
  });
  test("buildPendingStash carries agent:'codex' inside the stashed plaintext blob (flows through flush)", () => {
    const input = { session_id: "s2", hook_event_name: "PreToolUse", tool_name: "apply_patch", cwd: "/x" };
    expect(buildPendingStash(input, "Mac", "t", 9, 77, "codex")).toMatchObject({
      sessionId: "s2", op: "update", pid: 77, blob: { status: "working", detail: "editing", agent: "codex" },
    });
    // Claude stash still omits the agent key.
    expect(buildPendingStash(input, "Mac", "t", 9, 77)!.blob).not.toHaveProperty("agent");
  });
});

describe("codexSessionTitle (codex rollout: first event_msg user_message, with claude-style cleaning)", () => {
  const cl = (o: unknown) => JSON.stringify(o);
  const meta = cl({ timestamp: "t", type: "session_meta", payload: { session_id: "s", cwd: "." } });
  const turnCtx = cl({ timestamp: "t", type: "turn_context", payload: { cwd: ".", model: "gpt-5-codex" } });
  const respItem = cl({ timestamp: "t", type: "response_item", payload: { type: "message", role: "assistant", content: [] } });
  const userMsg = (message: string) => cl({ timestamp: "t", type: "event_msg", payload: { type: "user_message", message, kind: "plain" } });

  test("takes the FIRST user_message, skipping session_meta / turn_context / response_item noise", () => {
    const t = [meta, turnCtx, userMsg("Fix the flaky test   in\nCI"), respItem, userMsg("a later prompt")].join("\n");
    expect(codexSessionTitle(t)).toBe("Fix the flaky test in CI");
  });
  test("skips empty and <-wrapped command/context artifacts, lands on the real first ask", () => {
    const t = [meta, userMsg(""), userMsg("<environment_context>cwd=/x</environment_context>"), userMsg("the real ask")].join("\n");
    expect(codexSessionTitle(t)).toBe("the real ask");
  });
  test("skips [$…] and [@…] skill/plugin invocation artifacts, lands on the real first ask", () => {
    // These slip through codex's plain event_msg pipe and would otherwise become hideous titles.
    const t = [
      meta,
      userMsg("[$nomo:nomo-pair](/Users/x/.codex/plugins/nomo/skills/SKILL.md)"),
      userMsg("[@nomo-cc](plugin://nomo-cc@nomo) pair"),
      userMsg("the real ask"),
    ].join("\n");
    expect(codexSessionTitle(t)).toBe("the real ask");
  });
  test("cleans Markdown exactly like the Claude first-prompt fallback", () => {
    expect(codexSessionTitle(userMsg("**Fix** the `parseConfig` bug in _cc-shared_")))
      .toBe("Fix the parseConfig bug in cc-shared");
  });
  test("undefined for an empty prefix (empty/absent transcript), no user_message, or bad json", () => {
    expect(codexSessionTitle("")).toBeUndefined();                          // empty-file behavior
    expect(codexSessionTitle([meta, turnCtx, respItem].join("\n"))).toBeUndefined();
    expect(codexSessionTitle("not json\n{bad")).toBeUndefined();
  });
  test("ignores a Claude-style {type:'user'} turn — codex needs the event_msg framing", () => {
    expect(codexSessionTitle(cl({ type: "user", message: { role: "user", content: "claude style" } }))).toBeUndefined();
  });
  test("UserPromptSubmit prompt fallback building blocks: undefined title + cleanPromptTitle(prompt)", () => {
    // On codex's very first prompt the rollout may not have flushed the user_message line yet, so
    // runHook falls back to cleanPromptTitle(input.prompt). These are the two composed pieces.
    expect(codexSessionTitle("")).toBeUndefined();
    expect(cleanPromptTitle("**Add** codex support to the bridge")).toBe("Add codex support to the bridge");
  });
});

describe("codexThreadName (session_index.jsonl parser — the PRIMARY codex title)", () => {
  const idA = "019dd560-59b9-7f21-992b-3530ffdb3f7e";
  const idB = "019e1400-0775-7912-9ad3-752ac27c545a";
  const row = (id: string, thread_name: string, updated_at = "2026-04-28T18:36:05Z") =>
    JSON.stringify({ id, thread_name, updated_at });

  test("resolves a session_id to its thread_name", () => {
    const idx = [row(idA, "Add Vite Tailwind admin console"), row(idB, "Play focus playlist")].join("\n");
    expect(codexThreadName(idx, idA)).toBe("Add Vite Tailwind admin console");
    expect(codexThreadName(idx, idB)).toBe("Play focus playlist");
  });
  test("on duplicate ids the LAST matching line wins (freshest)", () => {
    const idx = [row(idA, "old title"), row(idB, "other"), row(idA, "fresh title")].join("\n");
    expect(codexThreadName(idx, idA)).toBe("fresh title");
  });
  test("undefined when the id is absent", () => {
    expect(codexThreadName(row(idB, "other"), idA)).toBeUndefined();
    expect(codexThreadName("", idA)).toBeUndefined();
  });
  test("tolerates malformed lines around a good match", () => {
    const idx = ["not json", `{bad ${idA}`, "", row(idA, "the good one"), "{trailing"].join("\n");
    expect(codexThreadName(idx, idA)).toBe("the good one");
  });
  test("skips a matching id whose thread_name is missing / non-string / empty", () => {
    const noName = JSON.stringify({ id: idA, updated_at: "t" });
    const nonString = JSON.stringify({ id: idA, thread_name: 42, updated_at: "t" });
    const empty = JSON.stringify({ id: idA, thread_name: "   ", updated_at: "t" });
    expect(codexThreadName([noName, nonString, empty].join("\n"), idA)).toBeUndefined();
    // …but a later well-formed line still wins.
    expect(codexThreadName([noName, row(idA, "recovered")].join("\n"), idA)).toBe("recovered");
  });
  test("caps a long thread_name on a word boundary (truncateOnWord)", () => {
    const long = "Refactor the entire authentication subsystem into a reusable module across every service";
    const out = codexThreadName(row(idA, long), idA)!;
    expect(out.length).toBeLessThanOrEqual(81);
    expect(out.endsWith("…")).toBe(true);
    expect(out).not.toContain("  ");
  });
});

describe("codexIndexTitle (reads $CODEX_HOME/session_index.jsonl; missing → undefined)", () => {
  let home: string;
  beforeEach(async () => { home = await mkdtemp(join(tmpdir(), "codex-home-")); });
  afterEach(async () => { await rm(home, { recursive: true, force: true }); });

  test("reads the index file and resolves the thread_name", async () => {
    const id = randomUUID();
    await writeFile(join(home, "session_index.jsonl"),
      [JSON.stringify({ id: "other", thread_name: "nope" }), JSON.stringify({ id, thread_name: "Build stock monitor" })].join("\n"));
    expect(await codexIndexTitle(id, home)).toBe("Build stock monitor");
  });
  test("missing index file → undefined (silent fall-through, no throw)", async () => {
    expect(await codexIndexTitle(randomUUID(), home)).toBeUndefined();
  });
  test("index present but id absent → undefined (fall through to the rollout scan)", async () => {
    await writeFile(join(home, "session_index.jsonl"), JSON.stringify({ id: "other", thread_name: "x" }));
    expect(await codexIndexTitle(randomUUID(), home)).toBeUndefined();
  });
});

describe("codex title resolution — index (primary) over rollout (fallback) + upgrade", () => {
  const cl = (o: unknown) => JSON.stringify(o);
  const userMsg = (message: string) => cl({ timestamp: "t", type: "event_msg", payload: { type: "user_message", message, kind: "plain" } });
  let home: string;
  const id = "019e1d05-4cf4-7751-8c59-b9573047900e";
  beforeEach(async () => { home = await mkdtemp(join(tmpdir(), "codex-home-")); });
  afterEach(async () => { await rm(home, { recursive: true, force: true }); });

  // The readTitle chain in runHook is `(await codexIndexTitle(id)) ?? codexSessionTitle(prefix)`.
  // Modeling it here proves the ordering AND the upgrade (same rollout, title flips once the index
  // gains the entry) without spinning up the full hook.
  const resolve = async (rollout: string) => (await codexIndexTitle(id, home)) ?? codexSessionTitle(rollout);

  test("before the index has the entry, the rollout first user_message names the session", async () => {
    const rollout = userMsg("Wire up the stock monitor");
    expect(await resolve(rollout)).toBe("Wire up the stock monitor");
  });
  test("once codex writes the thread_name (~30s in), it UPGRADES the rollout title", async () => {
    const rollout = userMsg("Wire up the stock monitor");
    await writeFile(join(home, "session_index.jsonl"), JSON.stringify({ id, thread_name: "Stock monitor automation" }));
    expect(await resolve(rollout)).toBe("Stock monitor automation");
  });
});

describe("detailForHook", () => {
  test("PreToolUse maps known tools to a semantic key, unknown tools to no detail", () => {
    expect(detailForHook("PreToolUse", "Edit")).toBe("editing");
    expect(detailForHook("PreToolUse", "Bash")).toBe("running");
    expect(detailForHook("PreToolUse", "Grep")).toBe("searching");
    expect(detailForHook("PreToolUse", "mcp__whatever")).toBeUndefined();
    expect(detailForHook("PreToolUse", undefined)).toBeUndefined();
  });
  test("PostToolUse is always 'thinking'; other hooks have no detail", () => {
    expect(detailForHook("PostToolUse", "Edit")).toBe("thinking");
    expect(detailForHook("Stop")).toBeUndefined();
    expect(detailForHook("UserPromptSubmit")).toBeUndefined();
  });
});

// NOM-67. `notification_type` decides when it is there; the message sniff is a no-type fallback only.
describe("isPermissionNotification (type is authoritative)", () => {
  test("a typed non-permission notification is never a permission prompt, whatever its message says", () => {
    for (const type of ["idle_prompt", "auth_success", "agent_completed", "quota_auto_resume_disabled", "elicitation_dialog"]) {
      expect(isPermissionNotification({ notification_type: type, message: "Allow? Claude needs your permission to approve" })).toBe(false);
    }
    expect(isPermissionNotification({ notification_type: "permission_prompt", message: "" })).toBe(true);
  });
  test("a teammate/worker's permission prompt is a permission prompt too", () => {
    expect(isPermissionNotification({ notification_type: "worker_permission_prompt", message: "researcher needs permission for Bash" })).toBe(true);
    expect(planOp("Notification", { notification_type: "worker_permission_prompt", message: "x" }, false))
      .toEqual({ op: "update", prio: 1, status: "needsAttention" });
  });
  test("agent_needs_input is notify-only needsAttention — never classed as a permission prompt", () => {
    const input = { session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "Notification", notification_type: "agent_needs_input", message: "Teammate setup needs your input" };
    expect(isPermissionNotification(input)).toBe(false);
    expect(planOp("Notification", input, false)).toEqual({ op: "update", prio: 1, status: "needsAttention" });
    expect(yieldsToLiveHold("Notification", input)).toBe(true); // informational: never writes over a live card
  });
});

// NOM-67. The new events must never write over a live approval hold.
describe("yieldsToLiveHold / sessionHoldIsLive", () => {
  test("every newly mapped event yields; the pre-existing ones are untouched", () => {
    for (const h of ["PostToolUseFailure", "PreCompact", "PostCompact", "Elicitation", "ElicitationResult"]) {
      expect(yieldsToLiveHold(h, {})).toBe(true);
    }
    expect(yieldsToLiveHold("Notification", { notification_type: "elicitation_dialog" })).toBe(true);
    expect(yieldsToLiveHold("Stop", { background_tasks: [{ type: "subagent", status: "running" }] })).toBe(true);
    expect(yieldsToLiveHold("Stop", { background_tasks: [] })).toBe(false);
    expect(yieldsToLiveHold("Notification", { notification_type: "permission_prompt" })).toBe(false);
    // A TURN END never yields — StopFailure and Interrupt exactly like Stop. The main thread cannot end
    // its turn while its own prompt is genuinely open, so a hold still "live" at that point is an orphan.
    for (const h of ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest", "SessionEnd", "Stop", "StopFailure", "Interrupt"]) {
      expect(yieldsToLiveHold(h, {})).toBe(false);
    }
  });

  test("live = marker present + holder pid alive + inside the TTL", async () => {
    const dir = await mkdtemp(join(tmpdir(), "cc-hold-"));
    try {
      const now = 10_000_000;
      expect(await sessionHoldIsLive(dir, "s1", now, () => true)).toBe(false); // no marker
      await writeDecisionHoldAt(dir, "s1", { blob: "sealed", at: now - 1_000, pid: 4242 });
      expect(await sessionHoldIsLive(dir, "s1", now, (pid) => pid === 4242)).toBe(true);
      expect(await sessionHoldIsLive(dir, "s1", now, () => false)).toBe(false);          // holder died
      expect(await sessionHoldIsLive(dir, "s1", now + 7 * 86_400_000, () => true)).toBe(false); // TTL lapsed
      expect(await sessionHoldIsLive(dir, "other", now, () => true)).toBe(false);        // another session's hold
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
});

describe("isPermissionNotification (unchanged)", () => {
  test("true for a permission_prompt type or a permission-ish message", () => {
    expect(isPermissionNotification({ notification_type: "permission_prompt" })).toBe(true);
    expect(isPermissionNotification({ message: "Claude needs your permission to use Bash" })).toBe(true);
    expect(isPermissionNotification({ message: "Allow edits to this file?" })).toBe(true);
  });
  test("false for the idle 'waiting for your input' nudge", () => {
    expect(isPermissionNotification({ message: "Claude is waiting for your input" })).toBe(false);
    expect(isPermissionNotification({})).toBe(false);
  });
});

describe("buildBlob (plaintext content of the encrypted blob)", () => {
  test("carries status/title/machine/label and the tool detail", () => {
    const plan = planOp("PreToolUse", { session_id: "s", cwd: "/Users/x/api-status" }, false)!;
    expect(buildBlob({ session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "PreToolUse", tool_name: "Edit" }, "Mac", "add font", plan))
      .toEqual({ status: "working", detail: "editing", title: "add font", machine: "Mac", label: "api-status", folderKey: KEY_API_STATUS, sid: "s", pluginVersion: PLUGIN_VERSION });
  });
  test("no detail field for a hook with no detail; label falls back to 'session'", () => {
    const plan = planOp("Stop", { session_id: "s" }, false)!;
    const blob = buildBlob({ session_id: "s", hook_event_name: "Stop" }, "Mac", undefined, plan);
    expect(blob).toEqual({ status: "done", title: "", machine: "Mac", label: "session", sid: "s", pluginVersion: PLUGIN_VERSION });
    expect(blob).not.toHaveProperty("detail");
  });
  test("needsAttention status rides through for a permission event", () => {
    const plan = planOp("PermissionRequest", { session_id: "s", cwd: "/x" }, false)!;
    expect(buildBlob({ session_id: "s", cwd: "/x", hook_event_name: "PermissionRequest" }, "Mac", "t", plan))
      .toMatchObject({ status: "needsAttention" });
  });

  test("optional plan is appended last only on a caller-proven pending frame and prefix-capped", () => {
    const input = { session_id: "s", cwd: "/x/proj", hook_event_name: "Stop" };
    const attention = { op: "update" as const, prio: 1 as const, status: "needsAttention" as const };
    const pending = buildBlob(input, "Mac", "t", attention, "codex", undefined, undefined, "gpt-5", 123, "p".repeat(5000));
    expect(Object.keys(pending).slice(-2)).toEqual(["plan", "dbg"]);
    expect(pending.plan?.endsWith(PLAN_BLOB_TRUNCATION_MARKER)).toBe(true);
    expect([...(pending.plan ?? "")]).toHaveLength(PLAN_BLOB_TEXT_MAX_CHARS);
    expect(sealedBlobChars(new TextEncoder().encode(JSON.stringify(pending)).length)).toBeLessThanOrEqual(BLOB_FIT_CHARS);

    expect(buildBlob(input, "Mac", "t", { op: "update", prio: 0, status: "working" }, "codex"))
      .not.toHaveProperty("plan");
    expect(buildBlob(input, "Mac", "t", { op: "done", prio: 0, status: "done" }, "codex"))
      .not.toHaveProperty("plan");
  });

  test("budget overflow drops dbg first, then fits plan, while preserving every base key", () => {
    const input = { session_id: "s", cwd: "/x/proj", hook_event_name: "Stop" };
    const attention = { op: "update" as const, prio: 1 as const, status: "needsAttention" as const };
    let title = "";
    for (let n = 1; n < 4000; n++) {
      const candidate = "t".repeat(n);
      const base = buildBlob(input, "Mac", candidate, attention, "codex", 7, "proj", "gpt-5", 9);
      const withMarker = { ...base, plan: PLAN_BLOB_TRUNCATION_MARKER };
      if (
        sealedBlobChars(new TextEncoder().encode(JSON.stringify(base)).length) <= BLOB_FIT_CHARS
        && sealedBlobChars(new TextEncoder().encode(JSON.stringify(withMarker)).length) > BLOB_FIT_CHARS
      ) {
        title = candidate;
        break;
      }
    }
    expect(title.length).toBeGreaterThan(0);
    const base = buildBlob(input, "Mac", title, attention, "codex", 7, "proj", "gpt-5", 9);
    const attempted = buildBlob(input, "Mac", title, attention, "codex", 7, "proj", "gpt-5", 9, "p".repeat(5000));
    expect(base).toHaveProperty("dbg");
    expect(attempted).not.toHaveProperty("dbg");
    expect(attempted).toHaveProperty("plan");
    expect(Object.fromEntries(Object.entries(attempted).filter(([key]) => key !== "plan")))
      .toEqual(Object.fromEntries(Object.entries(base).filter(([key]) => key !== "dbg")));
    expect(sealedBlobChars(new TextEncoder().encode(JSON.stringify(attempted)).length)).toBeLessThanOrEqual(BLOB_FIT_CHARS);
  });

  test("dbg is emitted for Codex, appended last after plan, and capped at 200 characters", () => {
    const input = { session_id: "s", cwd: "/x/proj", hook_event_name: "Stop" };
    const attention = { op: "update" as const, prio: 1 as const, status: "needsAttention" as const };
    const dbg = formatPlanPickerDebug({
      version: "v".repeat(500), event: "stop", classifier: "pending", marker: "p",
      daemon: "idle", daemonDisposition: "ign", ttl: "37m", by: "wd",
    });
    const blob = buildBlob(input, "Mac", "t", attention, "codex", undefined, undefined, undefined, 9, "Plan", dbg);
    expect(blob.dbg).toBe(dbg);
    expect(Array.from(blob.dbg ?? "")).toHaveLength(DBG_BLOB_TEXT_MAX_CHARS);
    expect(Object.keys(blob).slice(-2)).toEqual(["plan", "dbg"]);
  });
});

describe("label pinning (first-seen cwd wins — a mid-session `cd` must not rename the session)", () => {
  const plan = planOp("PreToolUse", { session_id: "s" }, false)!;

  test("the label stays the FIRST-SEEN one across a cwd-changing event sequence", () => {
    // Event 1: no record yet → the label derives from cwd, exactly as before.
    const first = buildBlob({ session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "PreToolUse", tool_name: "Edit" }, "Mac", "t", plan);
    expect(first.label).toBe("api-status");
    // The session's shell then `cd server`s: later hooks carry the NEW cwd, but the record's cached
    // label (what runHook threads as pinnedLabel) must win — the observed "api-status" → "server"
    // silent rename is exactly what this pin prevents.
    const second = buildBlob({ session_id: "s", cwd: "/Users/x/api-status/server", hook_event_name: "PreToolUse", tool_name: "Edit" }, "Mac", "t", plan, "claude", undefined, first.label);
    expect(second.label).toBe("api-status");
    const third = buildBlob({ session_id: "s", cwd: "/somewhere/else", hook_event_name: "Stop" }, "Mac", "t", planOp("Stop", {}, false)!, "claude", undefined, second.label);
    expect(third.label).toBe("api-status");
  });

  test("an empty pinnedLabel falls back to the cwd derivation (a corrupt record can't blank the label)", () => {
    expect(buildBlob({ session_id: "s", cwd: "/x/proj", hook_event_name: "PreToolUse", tool_name: "Edit" }, "Mac", "t", plan, "claude", undefined, "").label).toBe("proj");
  });

  test("buildEnvelope threads the pinned label into the encrypted blob", async () => {
    const env = (await buildEnvelope(
      { session_id: "abc", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/Users/x/api-status/server" },
      "Mac", 5, "t", KEY, false, "claude", undefined, undefined, "api-status",
    ))!;
    expect(await decryptBlob(KEY, (env as { blob: string }).blob)).toMatchObject({ label: "api-status" });
  });
});

// --- folderKey (the phone's folder GROUPING identity; `label` stays the DISPLAY name) ----------
//
// `label` is the cwd BASENAME, and basenames collide: two checkouts both called `api` under different
// parents merged into ONE card in the phone's session list. `folderKey` is the truncated SHA-256 of the
// session's first-seen ABSOLUTE cwd, so the two are told apart WITHOUT the path ever entering a blob.
// It is pinned exactly like `label`, and by the same mechanism (one folderIdentity call), so the pair
// can never end up describing two different folders.
describe("folderKey (grouping identity derived from the first-seen absolute cwd)", () => {
  const plan = planOp("PreToolUse", { session_id: "s" }, false)!;
  const blobFor = (cwd: string | undefined, pinned?: string | { label?: unknown; folderKey?: unknown }) =>
    buildBlob({ session_id: "s", hook_event_name: "PreToolUse", tool_name: "Edit", ...(cwd ? { cwd } : {}) },
              "Mac", "t", plan, "claude", undefined, pinned);

  test("SAME basename under different parents ⇒ same label, DIFFERENT keys (the whole point)", () => {
    const work = blobFor("/w/api");
    const side = blobFor("/s/api");
    expect(work.label).toBe("api");
    expect(side.label).toBe("api");
    expect(work.folderKey).not.toBe(side.folderKey);
    // 12 lowercase hex chars, and nothing path-shaped: the digest is all that crosses the wire.
    expect(work.folderKey).toMatch(/^[0-9a-f]{12}$/);
    expect(work.folderKey).toBe(folderKeyFromCwd("/w/api"));
  });

  test("the key is PINNED across a mid-session `cd`, and stays the one that matches the label", () => {
    // Event 1: no record yet → both halves derive from the first-seen cwd.
    const first = blobFor("/w/api");
    // The shell then `cd`s into a DIFFERENT project whose basename also happens to collide. Both the
    // record's label and its key win, so the row cannot hop to another folder card mid-flight — and it
    // must be the key OF THE LABEL'S folder, never the one the shell has wandered into.
    const second = blobFor("/s/api", { label: first.label, folderKey: first.folderKey });
    expect(second.label).toBe("api");
    expect(second.folderKey).toBe(folderKeyFromCwd("/w/api"));
    expect(second.folderKey).not.toBe(folderKeyFromCwd("/s/api"));
    // …and a third event, pinned off the second, still describes the same first-seen folder.
    expect(blobFor("/elsewhere/api", second).folderKey).toBe(folderKeyFromCwd("/w/api"));
  });

  test("a record pinned by an OLDER plugin keeps no key rather than inventing one from the current cwd", () => {
    // Such a record has a label and no folderKey. Deriving a key here would pair THIS folder's name
    // with WHEREVER the shell now is — so the session simply keeps grouping by label (what the phone
    // falls back to) until it ends.
    const blob = blobFor("/s/api", { label: "api" });
    expect(blob.label).toBe("api");
    expect(blob).not.toHaveProperty("folderKey");
  });

  test("an unknown cwd omits the key entirely — never null, never empty", () => {
    const blob = blobFor(undefined);
    expect(blob.label).toBe("session");
    expect(blob).not.toHaveProperty("folderKey");
    expect(JSON.stringify(blob)).not.toContain("folderKey");
  });

  test("trackSessionAt pins BOTH halves on the record, so every later blob reuses them verbatim", async () => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-folderkey-"));
    try {
      const folder = { label: "api", folderKey: folderKeyFromCwd("/w/api")! };
      await trackSessionAt(dir, "s1", "update", 0, "working", "b", "Mac", folder, "/t.jsonl");
      const rec = JSON.parse(await readFile(join(dir, "s1.json"), "utf8")) as SessionRecord;
      expect(rec.label).toBe("api");
      expect(rec.folderKey).toBe(folder.folderKey);
      expect(rec.pluginVersion).toBe(PLUGIN_VERSION); // 2.5.3: the writing integration's own version
      // A bare-string caller (every pre-folderKey call site, and the tests below) writes no key at all.
      await trackSessionAt(dir, "s2", "update", 0, "working", "b", "Mac", "api", "/t.jsonl");
      const legacy = JSON.parse(await readFile(join(dir, "s2.json"), "utf8")) as SessionRecord;
      expect(legacy.label).toBe("api");
      expect(legacy).not.toHaveProperty("folderKey");
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
});

// --- branch (the session folder's LIVE git branch; the phone shows it next to the folder name) ----
//
// Optional and omitted when absent, in ONE slot — immediately after `folderKey`, before the fitted
// plan/dbg tail — in every producer of this shape, because the phone's decrypt is all-or-nothing and a
// LAN row and a worker row for one state must stay textually identical. The resolver itself (the
// upward walk, worktree/submodule pointers, detached HEAD, the cap) is covered in shared.test.ts;
// these cover the THREADING: the slot, the omission, and that it is live rather than pinned.
describe("branch (live git branch of the pinned folder, threaded into the blob)", () => {
  const plan = planOp("PreToolUse", { session_id: "s" }, false)!;
  const roots: string[] = [];
  /** A real temp checkout: `<dir>/.git/HEAD` naming `head`. */
  const repo = async (head: string): Promise<string> => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-blob-branch-"));
    roots.push(dir);
    await mkdir(join(dir, ".git"), { recursive: true });
    await writeFile(join(dir, ".git", "HEAD"), `ref: refs/heads/${head}\n`);
    return dir;
  };
  const plain = async (): Promise<string> => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-blob-plain-"));
    roots.push(dir);
    return dir;
  };
  afterEach(async () => {
    await Promise.all(roots.splice(0).map((d) => rm(d, { recursive: true, force: true })));
  });

  test("rides immediately AFTER folderKey and BEFORE the plan/dbg tail", async () => {
    const cwd = await repo("feat/hybrid-lan");
    const blob = buildBlob(
      { session_id: "s", cwd, hook_event_name: "PreToolUse", tool_name: "Edit" },
      "Mac", "t", plan, "codex", 1_751_900_000, undefined, "gpt-5-codex", 1_751_900_999,
    );
    expect(blob.branch).toBe("feat/hybrid-lan");
    expect(Object.keys(blob)).toEqual([
      "status", "title", "machine", "label", "detail", "agent", "turnStartedAt", "model", "at", "folderKey", "branch", "sid", "pluginVersion", "dbg",
    ]);
  });

  test("a folder that is not a repo OMITS the key entirely — never null, never empty", async () => {
    const cwd = await plain();
    const blob = buildBlob({ session_id: "s", cwd, hook_event_name: "PreToolUse", tool_name: "Edit" }, "Mac", "t", plan);
    expect(blob).not.toHaveProperty("branch");
    expect(JSON.stringify(blob)).not.toContain("branch");
    // …as does an event with no cwd at all.
    expect(buildBlob({ session_id: "s", hook_event_name: "Stop" }, "Mac", "t", plan)).not.toHaveProperty("branch");
  });

  test("LIVE, not pinned: a `git checkout` mid-session changes the branch the next event carries", async () => {
    const cwd = await repo("main");
    const input = { session_id: "s", cwd, hook_event_name: "PreToolUse", tool_name: "Edit" };
    // Event 1 pins the folder (what the record then stores); event 2 is pinned off it, as every later
    // hook of a session is.
    const pin = folderIdentity(cwd);
    const first = buildBlob(input, "Mac", "t", plan);
    expect(first.branch).toBe("main");
    // The user checks out a branch. The label/key stay pinned to the same folder; the BRANCH moves.
    await writeFile(join(cwd, ".git", "HEAD"), "ref: refs/heads/release/2.0\n");
    const second = buildBlob(input, "Mac", "t", plan, "claude", undefined, pin);
    expect(second.branch).toBe("release/2.0");
    expect(second.label).toBe(first.label);
    expect(second.folderKey).toBe(first.folderKey);
  });

  test("the ABSOLUTE cwd is pinned on the RECORD and never in the blob", async () => {
    const cwd = await repo("dev");
    const dir = await mkdtemp(join(tmpdir(), "nomo-branch-rec-"));
    try {
      const folder = folderIdentity(cwd);
      // The blob carries the digest and the branch — never the path (adapter.ts's DiscoveredSession rule).
      const blob = buildBlob({ session_id: "s", cwd, hook_event_name: "PreToolUse", tool_name: "Edit" }, "Mac", "t", plan, "claude", undefined, folder);
      expect(blob.branch).toBe("dev");
      expect(JSON.stringify(blob)).not.toContain(cwd);
      // The record pins the path facts so the watchdog/LAN producers — which have no cwd of their own —
      // can re-read HEAD for the SAME folder later.
      await trackSessionAt(dir, "s1", "update", 0, "working", "b", "Mac", folder, "/t.jsonl");
      const rec = JSON.parse(await readFile(join(dir, "s1.json"), "utf8")) as SessionRecord;
      expect(rec.cwd).toBe(cwd);
      expect(rec.gitDir).toBe(join(cwd, ".git"));
      expect(sessionBranch(rec)).toBe("dev");
      // A bare-string caller (every call site predating the pin) writes neither, so such a session
      // simply shows no branch rather than one read from wherever the shell has since wandered.
      await trackSessionAt(dir, "s2", "update", 0, "working", "b", "Mac", "api-status", "/t.jsonl");
      const legacy = JSON.parse(await readFile(join(dir, "s2.json"), "utf8")) as SessionRecord;
      expect(legacy).not.toHaveProperty("cwd");
      expect(legacy).not.toHaveProperty("gitDir");
      expect(sessionBranch(legacy)).toBeUndefined();
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
});

describe("buildEnvelope (v2 envelope + encrypted blob)", () => {
  test("NOM-125: the sealed blob's `sid` is the envelope's own clear sessionId (relay-swap binding)", async () => {
    for (const hook of ["SessionStart", "PreToolUse", "Stop", "SessionEnd"]) {
      const env = (await buildEnvelope({ session_id: "sess-A", hook_event_name: hook, cwd: "/x" }, "m", 5, "t", KEY, false))!;
      if (!env.blob) continue;
      expect((await decryptBlob(KEY, env.blob as string) as Record<string, unknown>).sid).toBe(env.sessionId as string);
    }
  });
  // A cwd that exists on NO machine: buildBlob reads the folder's live git HEAD (see the `branch`
  // describe below), so a fixture pointing at a real checkout would make this assertion depend on
  // whichever branch the machine running the suite happens to be on.
  const input = { session_id: "abc", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/Users/x/api-status" };

  test("builds a v2 envelope whose blob decrypts back to the plaintext", async () => {
    const env = (await buildEnvelope(input, "Karrix's MacBook", 1234, "add font and timer", KEY, false))!;
    expect(env).toMatchObject({ v: 2, sessionId: "abc", op: "update", prio: 0, ts: 1234 });
    expect(typeof (env as { blob: string }).blob).toBe("string");
    expect(await decryptBlob(KEY, (env as { blob: string }).blob)).toEqual({
      status: "working", detail: "editing", title: "add font and timer", machine: "Karrix's MacBook", label: "api-status",
      at: 1, // buildEnvelope always freezes the real event time (floor(now/1000); now=1234 → 1)
      folderKey: folderKeyFromCwd(input.cwd), sid: "abc", pluginVersion: PLUGIN_VERSION,
    });
  });

  test("a Stop → op done, status done in the blob", async () => {
    const env = (await buildEnvelope({ session_id: "abc", hook_event_name: "Stop", cwd: "/x" }, "m", 5, undefined, KEY, false))!;
    expect(env).toMatchObject({ op: "done", prio: 0 });
    expect(await decryptBlob(KEY, (env as { blob: string }).blob)).toMatchObject({ status: "done", title: "", label: "x" });
  });

  test("a classified Codex Plan picker overrides Stop with prio:1 user-input attention", async () => {
    const env = (await buildEnvelope(
      { session_id: "abc", hook_event_name: "Stop", cwd: "/x" }, "m", 5, "plan", KEY, false,
      "codex", undefined, undefined, undefined, undefined,
      { op: "update", prio: 1, status: "needsAttention" }, "userInput", "# Proposed\n\nShip it.",
    ))!;
    expect(env).toMatchObject({ op: "update", prio: 1, attentionKind: "userInput" });
    expect(await decryptBlob(KEY, env.blob as string)).toMatchObject({
      status: "needsAttention", agent: "codex", plan: "# Proposed\n\nShip it.",
    });
  });

  test("blob decode round-trips with and without the optional plan key", async () => {
    const plan = { op: "update" as const, prio: 1 as const, status: "needsAttention" as const };
    const withPlan = (await buildEnvelope(
      { session_id: "abc", hook_event_name: "Stop", cwd: "/x" }, "m", 5, "t", KEY, false,
      "codex", undefined, undefined, undefined, undefined, plan, "userInput", "Read me",
    ))!;
    const withoutPlan = (await buildEnvelope(
      { session_id: "abc", hook_event_name: "Stop", cwd: "/x" }, "m", 5, "t", KEY, false,
      "codex", undefined, undefined, undefined, undefined, plan, "userInput",
    ))!;
    expect(await decryptBlob(KEY, withPlan.blob as string)).toHaveProperty("plan", "Read me");
    expect(await decryptBlob(KEY, withoutPlan.blob as string)).not.toHaveProperty("plan");
  });

  test("a permission Notification → op update prio 1, needsAttention blob", async () => {
    const env = (await buildEnvelope({ session_id: "abc", hook_event_name: "Notification", notification_type: "permission_prompt", cwd: "/x" }, "m", 5, "t", KEY, false))!;
    expect(env).toMatchObject({ op: "update", prio: 1 });
    expect(env).not.toHaveProperty("attentionKind");
    expect(await decryptBlob(KEY, (env as { blob: string }).blob)).toMatchObject({ status: "needsAttention" });
  });

  test("only Codex request_user_input carries clear attentionKind:'userInput'", async () => {
    const input = {
      session_id: "abc", hook_event_name: "PreToolUse", tool_name: "request_user_input", cwd: "/x",
      tool_input: { questions: [{ header: "Scope", question: "Keep the API?" }] },
    };
    const codex = (await buildEnvelope(input, "m", 5, "t", KEY, false, "codex"))!;
    expect(codex).toMatchObject({ op: "update", prio: 1, attentionKind: "userInput" });
    expect(await decryptBlob(KEY, codex.blob as string)).toMatchObject({
      status: "needsAttention", detail: "Scope: Keep the API?", agent: "codex",
    });

    const claude = (await buildEnvelope(input, "m", 5, "t", KEY, false, "claude"))!;
    expect(claude).not.toHaveProperty("attentionKind");
    const permission = (await buildEnvelope({
      session_id: "abc", hook_event_name: "PermissionRequest", tool_name: "apply_patch", cwd: "/x",
    }, "m", 5, "t", KEY, false, "codex"))!;
    expect(permission).not.toHaveProperty("attentionKind");
  });

  test("SessionEnd → op end with a terminal blob", async () => {
    const env = (await buildEnvelope({ session_id: "abc", hook_event_name: "SessionEnd", cwd: "/x" }, "m", 5, "t", KEY, false))!;
    expect(env).toMatchObject({ v: 2, sessionId: "abc", op: "end", prio: 0, ts: 5 });
    expect(await decryptBlob(KEY, env.blob as string)).toMatchObject({ status: "done" });
  });

  test("re-arm: a SessionStart after done builds op update, not start", async () => {
    const env = (await buildEnvelope({ session_id: "abc", hook_event_name: "SessionStart", cwd: "/x" }, "m", 5, "t", KEY, true))!;
    expect(env).toMatchObject({ op: "update" });
  });

  test("null for unknown hooks, dropped idle nudge, or missing session id", async () => {
    expect(await buildEnvelope({ session_id: "abc", hook_event_name: "SubagentStop" }, "m", 1, "t", KEY, false)).toBeNull();
    expect(await buildEnvelope({ session_id: "abc", hook_event_name: "Notification", message: "waiting for your input" }, "m", 1, "t", KEY, false)).toBeNull();
    expect(await buildEnvelope({ hook_event_name: "Stop" }, "m", 1, "t", KEY, false)).toBeNull();
    expect(await buildEnvelope(null, "m", 1, "t", KEY, false)).toBeNull();
  });

  test("threads a known startedAt onto the envelope; OMITS it when unknown (byte-compat)", async () => {
    const withStart = (await buildEnvelope(input, "m", 1234, "t", KEY, false, "claude", 999))!;
    expect(withStart).toMatchObject({ startedAt: 999 });
    const without = (await buildEnvelope(input, "m", 1234, "t", KEY, false))!;
    expect(without).not.toHaveProperty("startedAt");
  });

  test("startedAt rides even on an op:end envelope (the worker times its final frame too)", async () => {
    const env = (await buildEnvelope({ session_id: "abc", hook_event_name: "SessionEnd", cwd: "/x" }, "m", 5, "t", KEY, false, "claude", 42))!;
    expect(env).toMatchObject({ v: 2, sessionId: "abc", op: "end", prio: 0, ts: 5, startedAt: 42 });
    expect(await decryptBlob(KEY, env.blob as string)).toMatchObject({ status: "done" });
  });

  test("a non-finite startedAt is dropped from the envelope", async () => {
    const env = (await buildEnvelope(input, "m", 1, "t", KEY, false, "claude", Infinity))!;
    expect(env).not.toHaveProperty("startedAt");
  });
});

// --- turnStartedAt (the per-turn island-timer anchor, epoch SECONDS, blob-only) ----------------
//
// Stamped by UserPromptSubmit, cached in the session record, threaded into the ENCRYPTED blob by
// every later hook of the turn. The clear wire envelope must NOT gain the field (zero server
// changes); an unknown anchor is OMITTED from the blob (old-blob byte-compat, like `agent`).
describe("turnStartedAt threading (blob-only; omitted when unknown)", () => {
  const input = { session_id: "abc", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/x/api-status" };

  test("buildBlob includes a known turnStartedAt; OMITS the key when undefined or non-finite", () => {
    const plan = planOp("PreToolUse", input, false)!;
    expect(buildBlob(input, "Mac", "t", plan, "claude", 1_751_900_000))
      .toEqual({ status: "working", detail: "editing", title: "t", machine: "Mac", label: "api-status", turnStartedAt: 1_751_900_000, folderKey: folderKeyFromCwd(input.cwd), sid: "abc", pluginVersion: PLUGIN_VERSION });
    expect(buildBlob(input, "Mac", "t", plan)).not.toHaveProperty("turnStartedAt");
    expect(buildBlob(input, "Mac", "t", plan, "claude", Infinity)).not.toHaveProperty("turnStartedAt");
  });

  test("buildEnvelope carries it INSIDE the encrypted blob — the clear envelope shape is unchanged", async () => {
    const env = (await buildEnvelope(input, "m", 1234, "t", KEY, false, "claude", 999, 1_751_900_000))!;
    expect(env).not.toHaveProperty("turnStartedAt"); // never on the wire — the worker stays blind
    expect(Object.keys(env).sort()).toEqual(["blob", "op", "prio", "sessionId", "startedAt", "ts", "v"]);
    expect(await decryptBlob(KEY, (env as { blob: string }).blob)).toMatchObject({ turnStartedAt: 1_751_900_000 });
  });

  test("without a turn anchor the decrypted blob omits the key (pre-0.3.5 byte-compat)", async () => {
    const env = (await buildEnvelope(input, "m", 1234, "t", KEY, false, "claude", 999))!;
    expect(await decryptBlob(KEY, (env as { blob: string }).blob)).not.toHaveProperty("turnStartedAt");
  });
});

// --- model (the blob's OPTIONAL raw model id, v0.8.5) ------------------------------------------
//
// Wire contract with the app (build 54): JSON key `model`, a raw model id string (e.g.
// "claude-fable-5", "gpt-5-codex"), OMITTED entirely when unknown — never required, never "". Rides
// ONLY inside the encrypted blob (like turnStartedAt): the clear envelope / worker stay blind.
describe("model threading (blob-only, optional; omitted when unknown — never an empty string)", () => {
  const input = { session_id: "abc", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/x/api-status" };
  const plan = planOp("PreToolUse", input, false)!;

  test("buildBlob includes a known model; OMITS the key when undefined or empty", () => {
    expect(buildBlob(input, "Mac", "t", plan, "claude", undefined, undefined, "claude-fable-5"))
      .toEqual({ status: "working", detail: "editing", title: "t", machine: "Mac", label: "api-status", model: "claude-fable-5", folderKey: folderKeyFromCwd(input.cwd), sid: "abc", pluginVersion: PLUGIN_VERSION });
    expect(buildBlob(input, "Mac", "t", plan)).not.toHaveProperty("model");
    expect(buildBlob(input, "Mac", "t", plan, "claude", undefined, undefined, "")).not.toHaveProperty("model");
  });

  test("buildEnvelope carries it INSIDE the encrypted blob — the clear envelope shape is unchanged", async () => {
    const env = (await buildEnvelope(input, "m", 1234, "t", KEY, false, "codex", 999, undefined, undefined, "gpt-5-codex"))!;
    expect(env).not.toHaveProperty("model"); // never on the wire — the worker stays blind
    expect(Object.keys(env).sort()).toEqual(["blob", "op", "prio", "sessionId", "startedAt", "ts", "v"]);
    expect(await decryptBlob(KEY, (env as { blob: string }).blob)).toMatchObject({ agent: "codex", model: "gpt-5-codex" });
    const without = (await buildEnvelope(input, "m", 1234, "t", KEY, false))!;
    expect(await decryptBlob(KEY, (without as { blob: string }).blob)).not.toHaveProperty("model");
  });

  test("a mid-pairing stash carries the model inside its plaintext blob (the first pairing frame)", () => {
    const stop = { session_id: "s1", hook_event_name: "Stop", cwd: "/x" };
    expect(buildPendingStash(stop, "Mac", "t", 1, 7, "claude", "claude-fable-5")!.blob)
      .toMatchObject({ model: "claude-fable-5" });
    expect(buildPendingStash(stop, "Mac", "t", 1, 7)!.blob).not.toHaveProperty("model");
  });
});

// --- at (the blob's frozen REAL-activity time, epoch SECONDS — v1.1.6) -------------------------
//
// PINNED CROSS-REPO CONTRACT: JSON key `at`, epoch SECONDS (the SAME unit as `turnStartedAt`, NOT the
// envelope's ms `ts`). It is the phone's honest sort/age key — the worker stamps every inbound frame
// (including the watchdog's 5-min heartbeats, which re-send the blob VERBATIM) into lastEventAt, so an
// idle-open TUI that only ever gets heartbeated looked eternally fresh; a blob-frozen `at` lets the phone
// age it. Appended LAST in the blob (after `model`) so the E2E vectors / older decoders are unaffected.
describe("at threading (frozen real-event time, blob-only, epoch seconds; appended LAST)", () => {
  const input = { session_id: "abc", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/x/api-status" };
  const plan = planOp("PreToolUse", input, false)!;

  test("buildBlob includes a known at; OMITS the key when undefined or non-finite", () => {
    expect(buildBlob(input, "Mac", "t", plan, "claude", undefined, undefined, undefined, 1_751_900_000))
      .toEqual({ status: "working", detail: "editing", title: "t", machine: "Mac", label: "api-status", at: 1_751_900_000, folderKey: folderKeyFromCwd(input.cwd), sid: "abc", pluginVersion: PLUGIN_VERSION });
    expect(buildBlob(input, "Mac", "t", plan)).not.toHaveProperty("at");
    expect(buildBlob(input, "Mac", "t", plan, "claude", undefined, undefined, undefined, Infinity)).not.toHaveProperty("at");
  });

  test("at, then folderKey, close the base blob (append-last discipline for byte-stable decoders)", () => {
    const blob = buildBlob(input, "Mac", "t", plan, "codex", 1_751_900_000, undefined, "gpt-5-codex", 1_751_900_999);
    expect(Object.keys(blob)).toEqual(["status", "title", "machine", "label", "detail", "agent", "turnStartedAt", "model", "at", "folderKey", "sid", "pluginVersion", "dbg"]);
    // …and a cwd-less event simply omits the grouping key, leaving the pre-folderKey order untouched.
    expect(Object.keys(buildBlob({ session_id: "abc", hook_event_name: "Stop" }, "Mac", "t", plan, "claude", undefined, undefined, undefined, 1_751_900_999)))
      .toEqual(["status", "title", "machine", "label", "at", "sid", "pluginVersion"]);
  });

  test("buildEnvelope ALWAYS freezes at = floor(now/1000) INSIDE the blob; the clear envelope stays blind", async () => {
    const env = (await buildEnvelope(input, "m", 1_751_900_123_456, "t", KEY, false))!;
    expect(env).not.toHaveProperty("at"); // never on the wire — the worker stays blind
    expect(Object.keys(env).sort()).toEqual(["blob", "op", "prio", "sessionId", "ts", "v"]);
    expect(await decryptBlob(KEY, (env as { blob: string }).blob)).toMatchObject({ at: 1_751_900_123 });
  });

  test("a mid-pairing stash freezes at = floor(now/1000) inside its plaintext blob (the first pairing frame)", () => {
    const stop = { session_id: "s1", hook_event_name: "Stop", cwd: "/x" };
    expect(buildPendingStash(stop, "Mac", "t", 1_751_900_123_456, 7)!.blob).toMatchObject({ at: 1_751_900_123 });
  });
});

// --- pending-pairing stash (a hook that fires WHILE pairing is still pending) -----------------
//
// Mid-pairing the hook has no e2eKey, so instead of POSTing it stashes the PLAINTEXT event; the
// pairing completer (completePendingPairing, tested in pair.test.ts) encrypts + flushes it. These
// cover the STASH side: what gets written, and what is (correctly) NOT stashed.
describe("buildPendingStash (plaintext event stashed while pairing is pending)", () => {
  test("a Stop mid-pairing stashes an op:done event with the plaintext blob, a timestamp, and the session pid", () => {
    const input = { session_id: "s1", hook_event_name: "Stop", cwd: "/Users/x/api-status" };
    expect(buildPendingStash(input, "Mac", "add font", 1234, 4242)).toEqual({
      sessionId: "s1", op: "done", prio: 0, stashedAt: 1234, pid: 4242,
      // real event time frozen (floor(1234/1000)); the stash derives its folder from cwd like any
      // first event, so the flushed first pairing frame already groups correctly on the phone.
      blob: { status: "done", title: "add font", machine: "Mac", label: "api-status", at: 1, folderKey: folderKeyFromCwd(input.cwd), sid: "s1", pluginVersion: PLUGIN_VERSION },
    });
  });
  test("records process.ppid as the session pid by default (the `claude` process, per trackSession)", () => {
    const input = { session_id: "s1", hook_event_name: "Stop", cwd: "/x" };
    expect(buildPendingStash(input, "Mac", "t", 1)!.pid).toBe(process.ppid);
  });
  test("a PreToolUse mid-pairing stashes an op:update working event with the tool detail and pid", () => {
    const input = { session_id: "s2", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/x" };
    expect(buildPendingStash(input, "Mac", "t", 9, 77)).toMatchObject({
      sessionId: "s2", op: "update", prio: 0, pid: 77, blob: { status: "working", detail: "editing" },
    });
  });
  test("returns null for a hook with nothing to post: unknown hook, dropped idle nudge, no session id", () => {
    expect(buildPendingStash({ session_id: "s", hook_event_name: "SubagentStop" }, "m", "t", 1)).toBeNull();
    expect(buildPendingStash({ session_id: "s", hook_event_name: "Notification", message: "waiting for your input" }, "m", "t", 1)).toBeNull();
    expect(buildPendingStash({ hook_event_name: "Stop" }, "m", "t", 1)).toBeNull();
  });
  test("returns null for an op:end (SessionEnd) — don't materialize history before pairing completes", () => {
    expect(buildPendingStash({ session_id: "s", hook_event_name: "SessionEnd", cwd: "/x" }, "m", "t", 1)).toBeNull();
  });
  test("a UserPromptSubmit stash stamps turnStartedAt (floor(now/1000)); any other hook omits it", () => {
    // Mid-pairing there is no session record to read a cached anchor from, so ONLY the turn opener
    // itself can stamp one — a stashed PreToolUse/Stop genuinely doesn't know the turn start.
    const prompt = { session_id: "s3", hook_event_name: "UserPromptSubmit", cwd: "/x" };
    expect(buildPendingStash(prompt, "Mac", "t", 1_751_900_123_456, 77)!.blob)
      .toMatchObject({ turnStartedAt: 1_751_900_123 });
    const tool = { session_id: "s3", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/x" };
    expect(buildPendingStash(tool, "Mac", "t", 1_751_900_123_456, 77)!.blob).not.toHaveProperty("turnStartedAt");
  });
});

describe("stashPendingEvent (owner-only write; no-op when nothing to stash)", () => {
  let dir: string;
  let stashPath: string;
  beforeEach(async () => {
    dir = await mkdtemp(join(tmpdir(), "cc-stash-test-"));
    stashPath = join(dir, "pending-event.json");
  });
  afterEach(async () => { await rm(dir, { recursive: true, force: true }); });

  test("writes the stash 0600 with the built event and the session pid", async () => {
    await stashPendingEvent({ session_id: "s1", hook_event_name: "Stop", cwd: "/x" }, "Mac", "t", 42, stashPath, 9191);
    const written = JSON.parse(await readFile(stashPath, "utf8")) as PendingEventStash;
    expect(written).toMatchObject({ sessionId: "s1", op: "done", stashedAt: 42, pid: 9191, blob: { status: "done", machine: "Mac" } });
    expect((await stat(stashPath)).mode & 0o777).toBe(0o600);
  });
  test("writes NOTHING when there is nothing to stash (a dropped hook)", async () => {
    await stashPendingEvent({ session_id: "s", hook_event_name: "SubagentStop" }, "Mac", "t", 1, stashPath);
    await expect(stat(stashPath)).rejects.toBeDefined();
  });
});

describe("firstUserPrompt (title logic untouched)", () => {
  const line = (o: unknown) => JSON.stringify(o);
  test("returns the first user message text, whitespace-collapsed", () => {
    const t = [
      line({ type: "user", message: { role: "user", content: "add font   and\ntimer" } }),
      line({ type: "user", message: { role: "user", content: "second prompt" } }),
    ].join("\n");
    expect(firstUserPrompt(t)).toBe("add font and timer");
  });
  test("skips command/UI artifacts wrapped in <tags>", () => {
    const t = [
      line({ type: "user", message: { role: "user", content: "<command-name>/clear</command-name>" } }),
      line({ type: "user", message: { role: "user", content: "the real ask" } }),
    ].join("\n");
    expect(firstUserPrompt(t)).toBe("the real ask");
  });
  test("reads text parts out of a content array", () => {
    const t = line({ type: "user", message: { role: "user", content: [{ type: "text", text: "array prompt" }] } });
    expect(firstUserPrompt(t)).toBe("array prompt");
  });
  test("a single long word with no spaces hard-cuts at the cap and appends an ellipsis (≤ 81)", () => {
    const long = "x".repeat(200);
    const out = firstUserPrompt(line({ type: "user", message: { role: "user", content: long } }))!;
    expect(out.length).toBeLessThanOrEqual(81);
    expect(out.endsWith("…")).toBe(true);
    expect(out.startsWith("x".repeat(80))).toBe(true);
  });
  test("truncates a long prompt on a WORD boundary with an ellipsis (no mid-word cut)", () => {
    const words = `${"alpha ".repeat(30)}omega`; // well over the 80-char cap, all whole words
    const out = firstUserPrompt(line({ type: "user", message: { role: "user", content: words } }))!;
    expect(out.endsWith("…")).toBe(true);
    // The char before the ellipsis is a word char (a whole word survived), never a space.
    expect(out.slice(0, -1)).toMatch(/\w$/);
    // Every retained token is a complete "alpha" — no "alph"/"alp" fragment from a hard cut.
    for (const tok of out.slice(0, -1).trim().split(" ")) expect(tok).toBe("alpha");
  });
  test("strips Markdown emphasis/backticks/heading markers from the fallback title", () => {
    const md = "**Fix** the `parseConfig` bug in _cc-shared_";
    expect(firstUserPrompt(line({ type: "user", message: { role: "user", content: md } })))
      .toBe("Fix the parseConfig bug in cc-shared");
    const heading = "# Refactor the watchdog loop";
    expect(firstUserPrompt(line({ type: "user", message: { role: "user", content: heading } })))
      .toBe("Refactor the watchdog loop");
  });
  test("the exact field-reported stashed pairing prompt: no raw ** and a clean word-boundary ellipsis", () => {
    const field = "Pairing is two quick steps: **show the QR fast**, then **wait for the phone to scan**, and you're all done pairing this computer with the app.";
    const out = firstUserPrompt(line({ type: "user", message: { role: "user", content: field } }))!;
    expect(out).not.toContain("*");        // literal markdown asterisks are gone
    expect(out.endsWith("…")).toBe(true);  // truncated with an ellipsis, not a hard mid-word cut
    expect(out).toBe("Pairing is two quick steps: show the QR fast, then wait for the phone to scan…");
  });
  test("undefined when no user prompt is present", () => {
    expect(firstUserPrompt(line({ type: "assistant", message: { content: "hi" } }))).toBeUndefined();
    expect(firstUserPrompt("")).toBeUndefined();
    expect(firstUserPrompt("not json\n{bad")).toBeUndefined();
  });
});

describe("aiTitle (title logic untouched)", () => {
  const line = (o: unknown) => JSON.stringify(o);
  test("returns the aiTitle CC wrote, whitespace-collapsed", () => {
    const t = line({ type: "ai-title", aiTitle: "Investigate title\n display" });
    expect(aiTitle(t)).toBe("Investigate title display");
  });
  test("prefers the last ai-title when CC re-emits it (freshest wins)", () => {
    const t = [
      line({ type: "ai-title", aiTitle: "early title" }),
      line({ type: "user", message: { role: "user", content: "some prompt" } }),
      line({ type: "ai-title", aiTitle: "later title" }),
    ].join("\n");
    expect(aiTitle(t)).toBe("later title");
  });
  test("truncates to 80 chars", () => {
    expect(aiTitle(line({ type: "ai-title", aiTitle: "x".repeat(200) }))!.length).toBe(80);
  });
  test("undefined when no ai-title / empty / bad json", () => {
    expect(aiTitle(line({ type: "user", message: { content: "hi" } }))).toBeUndefined();
    expect(aiTitle(line({ type: "ai-title", aiTitle: "" }))).toBeUndefined();
    expect(aiTitle("")).toBeUndefined();
    expect(aiTitle("not json\n{bad")).toBeUndefined();
  });
});

describe("sessionTitle (title logic untouched)", () => {
  const line = (o: unknown) => JSON.stringify(o);
  test("prefers CC's ai-title over the first user prompt", () => {
    const t = [
      line({ type: "user", message: { role: "user", content: "the raw first ask" } }),
      line({ type: "ai-title", aiTitle: "Clean CC title" }),
    ].join("\n");
    expect(sessionTitle(t)).toBe("Clean CC title");
  });
  test("falls back to the first user prompt when no ai-title exists yet", () => {
    const t = line({ type: "user", message: { role: "user", content: "the raw first ask" } });
    expect(sessionTitle(t)).toBe("the raw first ask");
  });
  test("undefined when neither is present", () => {
    expect(sessionTitle("")).toBeUndefined();
  });
});

// The session's TRUE start, read from the transcript head — one scan covers both agents (first
// parseable line with a top-level string ISO `timestamp`). Verified against live transcripts: Claude
// opens with timestamp-less meta rows then a SessionStart entry; Codex's first line is session_meta.
describe("transcriptStartMs (session true-start from the transcript head)", () => {
  const line = (o: unknown) => JSON.stringify(o);
  test("claude: skips the timestamp-less meta rows, takes the first real entry's ISO timestamp", () => {
    const t = [
      line({ type: "last-prompt", leafUuid: "x", sessionId: "s" }),
      line({ type: "mode", mode: "normal", sessionId: "s" }),
      line({ type: "attachment", timestamp: "2026-07-07T16:14:10.165Z", sessionId: "s" }),
      line({ type: "user", timestamp: "2026-07-07T16:15:00.000Z" }),
    ].join("\n");
    expect(transcriptStartMs(t)).toBe(Date.parse("2026-07-07T16:14:10.165Z"));
  });
  test("codex: the session_meta first line's TOP-LEVEL timestamp (not payload.timestamp)", () => {
    const t = line({
      timestamp: "2026-06-02T23:34:34.587Z", type: "session_meta",
      payload: { id: "019e8ab0", timestamp: "2026-06-02T23:34:34.452Z" },
    });
    expect(transcriptStartMs(t)).toBe(Date.parse("2026-06-02T23:34:34.587Z"));
  });
  test("a malformed / byte-sliced first line is skipped; the next valid timestamp wins", () => {
    const t = `{"type":"attachment","timestamp":"2026-07-07T16:14:10.1` + "\n" +
      line({ type: "user", timestamp: "2026-07-07T16:20:00.000Z" });
    expect(transcriptStartMs(t)).toBe(Date.parse("2026-07-07T16:20:00.000Z"));
  });
  test("no timestamp anywhere / empty → undefined", () => {
    expect(transcriptStartMs(line({ type: "mode" }))).toBeUndefined();
    expect(transcriptStartMs("")).toBeUndefined();
  });
  test("a non-string or unparseable timestamp value is ignored", () => {
    const t = [line({ timestamp: 12345 }), line({ timestamp: "not-a-date" })].join("\n");
    expect(transcriptStartMs(t)).toBeUndefined();
  });
});

describe("parseConfig (config v2 validation)", () => {
  const e2eKeyB64 = b64url(new Uint8Array(32).fill(3));
  const valid = { url: "https://x.dev/", pairingId: "pair-1", pcSecret: "secret-1", e2eKeyB64 };

  test("accepts a full v2 config, strips a trailing slash, decodes the 32-byte key", () => {
    const c = parseConfig(JSON.stringify(valid))!;
    expect(c.url).toBe("https://x.dev");
    expect(c.pairingId).toBe("pair-1");
    expect(c.pcSecret).toBe("secret-1");
    expect(c.e2eKey).toBeInstanceOf(Uint8Array);
    expect(c.e2eKey.length).toBe(32);
  });
  test("carries an optional machineName when present", () => {
    expect(parseConfig(JSON.stringify({ ...valid, machineName: "Studio" }))!.machineName).toBe("Studio");
    expect(parseConfig(JSON.stringify(valid))!.machineName).toBeUndefined();
  });
  test("rejects an OLD {url,key} config (forces re-pair, no silent migration)", () => {
    expect(parseConfig(JSON.stringify({ url: "https://x.dev", key: "legacy" }))).toBeNull();
  });
  test("rejects a config missing any required field", () => {
    expect(parseConfig(JSON.stringify({ ...valid, pairingId: undefined }))).toBeNull();
    expect(parseConfig(JSON.stringify({ ...valid, pcSecret: undefined }))).toBeNull();
    expect(parseConfig(JSON.stringify({ ...valid, e2eKeyB64: undefined }))).toBeNull();
    expect(parseConfig(JSON.stringify({ ...valid, url: undefined }))).toBeNull();
  });
  test("rejects a key that doesn't decode to 32 bytes", () => {
    expect(parseConfig(JSON.stringify({ ...valid, e2eKeyB64: b64url(new Uint8Array(16)) }))).toBeNull();
  });
  test("rejects non-JSON / non-object", () => {
    expect(parseConfig("not json")).toBeNull();
    expect(parseConfig("42")).toBeNull();
  });
});

// --- trackSession → readRecord file glue (cross-invocation sentDone re-arm) -------------------
//
// The re-arm ITSELF (planOp(sentDone)) is unit-tested above with sentDone passed in-memory, but a
// real re-arm crosses a process boundary: the Stop hook's trackSession() writes sentDone:true to
// disk and exits, then the NEXT hook invocation (a fresh process) calls readRecord() to read it back
// before calling planOp(). This exercises that real write→exit→fresh-read→plan path end to end,
// using a uniquely-named session file under an injected temp sessions directory. It must never use
// the real SESSIONS_DIR: the production watchdog could reap/POST the synthetic row between write/read.
describe("trackSession + readRecord file glue (sentDone survives a fresh disk read)", () => {
  let glueHome: string;
  let glueSessions: string;

  beforeEach(async () => {
    glueHome = await mkdtemp(join(tmpdir(), "cc-file-glue-"));
    glueSessions = join(glueHome, "sessions");
    await mkdir(glueSessions, { recursive: true });
  });

  afterEach(async () => {
    await rm(glueHome, { recursive: true, force: true });
  });

  test("a Stop (done) write's sentDone is readable by a separate readRecord call, and re-arms the NEXT SessionStart to `update`", async () => {
    const sessionId = `test-glue-${randomUUID()}`;
    try {
      // The Stop hook's write path: exactly what main() does on a Stop event.
      await trackSessionAt(glueSessions, sessionId, "done", 0, "done", "ENCRYPTEDBLOB", "mac", "proj", "/tmp/t.jsonl");

      // A NEW read, as a separate later process/hook invocation would do — not the in-memory value.
      const record = await readRecord(sessionId, glueSessions);
      expect(record?.sentDone).toBe(true);
      expect(record?.op).toBe("done");
      expect(record?.blob).toBe("ENCRYPTEDBLOB");

      // Feed the freshly-read sentDone into planOp: the re-arm case is a SessionStart, which maps to
      // `update` (not a fresh `start`) only when sentDone is true — proving the disk round-trip, not
      // just the in-memory boolean, drives the re-arm.
      expect(planOp("SessionStart", { session_id: sessionId, cwd: "/x" }, record?.sentDone === true))
        .toEqual({ op: "update", prio: 0, status: "working" });

      // The already-`update`-mapped hooks (e.g. PostToolUse) stay `update` regardless, so the very
      // next hook after a done never regresses to a dropped/unknown state.
      expect(planOp("PostToolUse", { session_id: sessionId, cwd: "/x" }, record?.sentDone === true))
        .toEqual({ op: "update", prio: 0, status: "working" });
    } finally {
      await unlink(`${glueSessions}/${sessionId}.json`).catch(() => {});
    }
  });

  // The done-delivery ACK marker. trackSession runs BEFORE the POST, so `sentDone` can only ever mean
  // "a done was RECORDED"; `donePending` is the separate, pessimistic "…and nobody has confirmed the
  // worker got it". The two must not be conflated: sentDone keeps driving planOp's re-arm and
  // codex-notify's dedupe, while only the marker drives the watchdog's re-POST.
  test("markUpdatePendingAt stamps the debt only on this hook's own non-terminal record; the next event drops it", async () => {
    const sessionId = `test-debt-${randomUUID()}`;
    await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "MINE", "mac", "proj", "/tmp/t.jsonl");
    await markUpdatePendingAt(glueSessions, sessionId, "OLDER"); // a newer hook already rewrote the record
    expect((await readRecord(sessionId, glueSessions))?.updatePending).toBeUndefined();
    await markUpdatePendingAt(glueSessions, sessionId, "MINE");
    expect(await readRecord(sessionId, glueSessions)).toMatchObject({ updatePending: true, blob: "MINE", op: "update" });
    // trackSession rebuilds the record whole → the next event starts with no debt.
    await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "NEXT", "mac", "proj", "/tmp/t.jsonl");
    expect((await readRecord(sessionId, glueSessions))?.updatePending).toBeUndefined();
    // A done owes `donePending` instead; a missing record is a no-op.
    await trackSessionAt(glueSessions, sessionId, "done", 0, "done", "DONE", "mac", "proj", "/tmp/t.jsonl");
    await markUpdatePendingAt(glueSessions, sessionId, "DONE");
    expect((await readRecord(sessionId, glueSessions))?.updatePending).toBeUndefined();
    await markUpdatePendingAt(glueSessions, "absent", "X");
    expect(await readRecord("absent", glueSessions)).toBeNull();
  });

  test("traceSendFailure traces once per failure streak; a delivered send (last-send) opens the next one", async () => {
    const failPath = join(glueHome, "last-send-fail");
    const lastSend = join(glueHome, "last-send");
    const traced: object[] = [];
    const fail = () => traceSendFailure({ error: "timeout", ms: 2001 }, failPath, lastSend, (e) => { traced.push(e); });
    expect(await fail()).toBe(true);
    expect(await fail()).toBe(false);
    expect(traced).toEqual([{ event: "post-failed", error: "timeout", ms: 2001 }]);
    await Bun.sleep(5);
    await writeFile(lastSend, String(Date.now())); // the hook's success path writes this
    await Bun.sleep(5);
    expect(await fail()).toBe(true);
    expect(await fail()).toBe(false);
    expect(traced).toHaveLength(2);
  });

  test("a done write stamps donePending alongside sentDone; markDoneDelivered clears ONLY the marker", async () => {
    const sessionId = `test-ack-${randomUUID()}`;
    try {
      await trackSessionAt(glueSessions, sessionId, "done", 0, "done", "ENCRYPTEDBLOB", "mac", "proj", "/tmp/t.jsonl");
      expect((await readRecord(sessionId, glueSessions))?.donePending).toBe(true);

      await markDoneDeliveredAt(glueSessions, sessionId); // what the hook calls on a confirmed 2xx
      const acked = await readRecord(sessionId, glueSessions);
      expect(acked?.donePending).toBeUndefined();
      // sentDone's meaning is untouched, so the next SessionStart still re-arms to `update`.
      expect(acked?.sentDone).toBe(true);
      expect(acked?.op).toBe("done");
      expect(acked?.blob).toBe("ENCRYPTEDBLOB");
      expect(planOp("SessionStart", { session_id: sessionId, cwd: "/x" }, acked?.sentDone === true))
        .toEqual({ op: "update", prio: 0, status: "working" });

      // Idempotent, and a NON-done event never carries the marker (only a done can owe a delivery).
      await markDoneDeliveredAt(glueSessions, sessionId);
      expect((await readRecord(sessionId, glueSessions))?.donePending).toBeUndefined();
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl");
      const working = await readRecord(sessionId, glueSessions);
      expect(working?.donePending).toBeUndefined();
      expect(working?.sentDone).toBe(false);
    } finally {
      await unlink(`${glueSessions}/${sessionId}.json`).catch(() => {});
    }
  });

  test("op:end deletes the record instead of writing sentDone (nothing left to re-read)", async () => {
    const sessionId = `test-glue-${randomUUID()}`;
    try {
      await trackSessionAt(glueSessions, sessionId, "start", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl");
      expect(await readRecord(sessionId, glueSessions)).not.toBeNull();
      await trackSessionAt(glueSessions, sessionId, "end", 0, "done", undefined, "mac", "proj", "/tmp/t.jsonl");
      expect(await readRecord(sessionId, glueSessions)).toBeNull();
    } finally {
      await unlink(`${glueSessions}/${sessionId}.json`).catch(() => {});
    }
  });

  test("op:end also retires a hold marker a killed permission hook left behind", async () => {
    const sessionId = `test-glue-${randomUUID()}`;
    try {
      await trackSessionAt(glueSessions, sessionId, "start", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl");
      // A SIGKILL/SIGTERM skips the holding hook's `finally`, so the marker outlives its hold. The
      // frames feed already treats it as inert (dead holder / TTL), but nothing removed the FILE — and
      // "the session is over" is known exactly here.
      await writeDecisionHoldAt(glueSessions, sessionId, { blob: "card", at: Date.now(), pid: 1 });
      expect(await readDecisionHoldAt(glueSessions, sessionId)).not.toBeNull();
      await trackSessionAt(glueSessions, sessionId, "end", 0, "done", undefined, "mac", "proj", "/tmp/t.jsonl");
      expect(await readDecisionHoldAt(glueSessions, sessionId)).toBeNull();
    } finally {
      await unlink(`${glueSessions}/${sessionId}.json`).catch(() => {});
      await unlink(`${glueSessions}/${sessionId}.hold`).catch(() => {});
    }
  });

  test("sessionStartedAt round-trips through the record; omitted when unknown (backward-compat)", async () => {
    const sessionId = `test-start-${randomUUID()}`;
    try {
      // A known start is cached in the record so the next hook / the watchdog re-send it without re-parsing.
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl", "claude", 1_699_999_999_000);
      expect((await readRecord(sessionId, glueSessions))?.sessionStartedAt).toBe(1_699_999_999_000);
      // Unknown start → the field is simply absent (an old record without it must still load).
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl");
      const rec = await readRecord(sessionId, glueSessions);
      expect(rec).not.toBeNull();
      expect(rec?.sessionStartedAt).toBeUndefined();
    } finally {
      await unlink(`${glueSessions}/${sessionId}.json`).catch(() => {});
    }
  });

  test("turnStartedAt round-trips through the record; omitted when unknown (pre-0.3.5 compat)", async () => {
    const sessionId = `test-turn-${randomUUID()}`;
    try {
      // A UserPromptSubmit's stamp is cached (epoch seconds) so the turn's later hooks re-send it.
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl", "claude", 1_699_999_999_000, 1_751_900_000);
      expect((await readRecord(sessionId, glueSessions))?.turnStartedAt).toBe(1_751_900_000);
      // No anchor known → the field is simply absent (an old record without it must still load).
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl");
      const rec = await readRecord(sessionId, glueSessions);
      expect(rec).not.toBeNull();
      expect(rec?.turnStartedAt).toBeUndefined();
    } finally {
      await unlink(`${glueSessions}/${sessionId}.json`).catch(() => {});
    }
  });

  test("model round-trips through the record (cached like title for the watchdog's rebuilt blobs); omitted when unknown", async () => {
    const sessionId = `test-model-${randomUUID()}`;
    try {
      // A hook that resolved the model caches it so the watchdog's corrective done/needsAttention
      // envelopes (which rebuild their blobs from the record) keep the phone's model badge.
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl", "claude",
        undefined, undefined, undefined, "add font", undefined, "claude-fable-5");
      expect((await readRecord(sessionId, glueSessions))?.model).toBe("claude-fable-5");
      // Unknown model → the field is simply absent (an old record without it must still load), and an
      // empty string is never persisted.
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl", "claude",
        undefined, undefined, undefined, undefined, undefined, "");
      const rec = await readRecord(sessionId, glueSessions);
      expect(rec).not.toBeNull();
      expect(rec?.model).toBeUndefined();
    } finally {
      await unlink(`${glueSessions}/${sessionId}.json`).catch(() => {});
    }
  });

  test("turnId round-trips through the record; omitted when unknown; preserved across a watchdog-style spread", async () => {
    const sessionId = `test-turnid-${randomUUID()}`;
    try {
      // A Codex hook binds the record to its turn_id so the notify backstop's stale-turn guard works.
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl", "codex", 1_699_999_999_000, 1_751_900_000, "tu-42");
      const rec = await readRecord(sessionId, glueSessions);
      expect(rec?.turnId).toBe("tu-42");
      // The watchdog's corrective-done re-write is `{ ...record, lastEvent, sentDone, op }` — the spread
      // carries turnId through verbatim, exactly like turnStartedAt.
      const rewritten = { ...rec!, lastEvent: "done", sentDone: true, op: "done" as const };
      expect(rewritten.turnId).toBe("tu-42");
      // A claude hook (no turn_id / empty) omits the field — an old record without it must still load.
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl");
      expect((await readRecord(sessionId, glueSessions))?.turnId).toBeUndefined();
    } finally {
      await unlink(`${glueSessions}/${sessionId}.json`).catch(() => {});
    }
  });

  test("attentionKind round-trips through the record (append-last), and an OLD record without it still parses", async () => {
    const sessionId = `test-attn-${randomUUID()}`;
    const path = `${glueSessions}/${sessionId}.json`;
    try {
      // A Codex request_user_input event caches its clear discriminator so the LAN frames feed — which
      // rebuilds frames from the RECORD, not from the POST — keeps labelling it a question.
      await trackSessionAt(glueSessions, sessionId, "update", 1, "needsAttention", "B", "mac", "proj", "/tmp/t.jsonl", "codex",
        undefined, undefined, undefined, undefined, undefined, undefined, false, 4242, undefined, false, undefined, "userInput");
      expect((await readRecord(sessionId, glueSessions))?.attentionKind).toBe("userInput");
      // APPEND-LAST: the new key is the LAST one in the serialized record, so no existing key moved.
      expect(Object.keys(JSON.parse(await readFile(path, "utf8")) as object).at(-1)).toBe("attentionKind");
      // A plain approval / a later working event writes no discriminator at all — the record is rebuilt
      // whole on every event, so the marker cannot linger past its episode.
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl");
      expect((await readRecord(sessionId, glueSessions))?.attentionKind).toBeUndefined();
      // An OLD plugin's record (written before the field existed) has no such key: it must load fine and
      // simply read back undefined — never a crash, never a default.
      await writeFile(path, JSON.stringify({
        pid: 4242, machine: "mac", label: "proj", ts: Date.now(), op: "update", prio: 1,
        lastEvent: "needsAttention", blob: "B", pairingId: "p",
      }));
      const legacy = await readRecord(sessionId, glueSessions);
      expect(legacy).not.toBeNull();
      expect(legacy?.attentionKind).toBeUndefined();
      expect(legacy?.blob).toBe("B");
    } finally {
      await unlink(path).catch(() => {});
    }
  });

  test("planFull round-trips (append-last), is dropped by the next event, and an OLD record still parses", async () => {
    const sessionId = `test-planfull-${randomUUID()}`;
    const path = `${glueSessions}/${sessionId}.json`;
    const full = "# Plan\n".repeat(500);
    try {
      // A picker frame whose blob could only carry a PREFIX of the plan tees the whole thing here, so a
      // phone on the same network can pull it over LAN (the worker's 3072-char ceiling is untouched).
      await trackSessionAt(glueSessions, sessionId, "update", 1, "needsAttention", "B", "mac", "proj", "/tmp/t.jsonl", "codex",
        undefined, undefined, undefined, undefined, undefined, undefined, false, 4242, undefined, false, undefined, "userInput", full);
      expect((await readRecord(sessionId, glueSessions))?.planFull).toBe(full);
      // APPEND-LAST: the newest key is the LAST one serialized, so no existing key moved.
      expect(Object.keys(JSON.parse(await readFile(path, "utf8")) as object).at(-1)).toBe("planFull");
      // The record is rebuilt whole on every event, so the next hook drops the copy with the episode.
      await trackSessionAt(glueSessions, sessionId, "update", 0, "working", "B", "mac", "proj", "/tmp/t.jsonl");
      expect((await readRecord(sessionId, glueSessions))?.planFull).toBeUndefined();
      // A record written before the field existed loads fine and reads back undefined.
      await writeFile(path, JSON.stringify({
        pid: 4242, machine: "mac", label: "proj", ts: Date.now(), op: "update", prio: 1,
        lastEvent: "needsAttention", blob: "B", pairingId: "p",
      }));
      const legacy = await readRecord(sessionId, glueSessions);
      expect(legacy).not.toBeNull();
      expect(legacy?.planFull).toBeUndefined();
      expect(legacy?.blob).toBe("B");
    } finally {
      await unlink(path).catch(() => {});
    }
  });
});

describe("buildEnvelope's blob-plaintext tee (the unabridged-plan source)", () => {
  const input = {
    session_id: "s-tee", hook_event_name: "Stop", cwd: "/Users/x/api-status", transcript_path: "/tmp/t.jsonl",
  };
  const plan = { op: "update" as const, prio: 1 as const, status: "needsAttention" as const };

  test("a plan too big for the sealed ceiling is FITTED in the blob and kept whole for the record", async () => {
    const full = `${"a".repeat(6000)}END`;
    let teed: { plan?: string } | undefined;
    await buildEnvelope(input, "mac", 1_800_000_000_000, "T", KEY, false, "codex", undefined, undefined, "proj",
      undefined, plan, "userInput", full, undefined, (plaintext) => { teed = plaintext; });
    // What rode the wire is a prefix with the truncation marker — the worker ceiling is untouched.
    expect(teed?.plan).not.toBe(full);
    expect(teed?.plan?.endsWith(PLAN_BLOB_TRUNCATION_MARKER)).toBe(true);
    // What the record keeps is the whole thing, so the LAN read serves the real plan.
    expect(fullTextForRecord(full, teed?.plan)).toBe(full);
  });

  test("a plan that rides WHOLE stores nothing — the phone just reads the blob's own copy", async () => {
    const full = "# Short plan\n- do the thing";
    let teed: { plan?: string } | undefined;
    await buildEnvelope(input, "mac", 1_800_000_000_000, "T", KEY, false, "codex", undefined, undefined, "proj",
      undefined, plan, "userInput", full, undefined, (plaintext) => { teed = plaintext; });
    expect(teed?.plan).toBe(full);
    expect(fullTextForRecord(full, teed?.plan)).toBeUndefined();
  });

  test("a throwing tee never breaks the envelope it observes", async () => {
    const envelope = await buildEnvelope(input, "mac", 1_800_000_000_000, "T", KEY, false, "claude", undefined, undefined,
      "proj", undefined, plan, undefined, undefined, undefined, () => { throw new Error("tee exploded"); });
    expect(typeof envelope?.blob).toBe("string");
  });
});

// ---- NOM-44 phase 5: the same cut text, pushed to the blind worker for an OFF-network pull --------
//
// runHook has no fetch seam, so the wire contract is asserted on postFullText itself (the permission
// hook's end-to-end wiring is covered in permission.test.ts). What it is a copy OF — `what:"plan"` here,
// `"permission-detail"` there — is the only difference between the two call sites.

describe("postFullText — the remote full-text upload", () => {
  const CONFIG = { url: "https://w.example", pairingId: "p1", pcSecret: "s1", e2eKey: KEY };
  const spy = (status: number | "throw" = 200) => {
    const calls: Array<{ url: string; init: { method?: string; body?: string; headers?: Record<string, string> } }> = [];
    const fn = (async (url: string, init: { method?: string; body?: string; headers?: Record<string, string> }) => {
      calls.push({ url, init });
      if (status === "throw") throw new Error("network");
      return new Response(JSON.stringify({ ok: status === 200 }), { status });
    }) as unknown as typeof fetch;
    return { fn, calls };
  };

  test("nothing was cut (fullTextForRecord → undefined) ⇒ no POST at all", async () => {
    const { fn, calls } = spy();
    await postFullText(CONFIG, "s1", "plan", fullTextForRecord("# Short plan", "# Short plan"), fn);
    expect(calls).toHaveLength(0);
  });

  test("a cut plan POSTs /v1/cc/full with sessionId + what + complete sealed inside", async () => {
    const full = "# Plan\n".repeat(2000);
    const { fn, calls } = spy();
    const traced: object[] = [];
    await postFullText(CONFIG, "sess-9", "plan", fullTextForRecord(full, "# Plan\n…"), fn, (e) => traced.push(e));
    expect(calls).toHaveLength(1);
    expect(calls[0].url).toBe("https://w.example/v1/cc/full");
    expect(calls[0].init.method).toBe("POST");
    expect(calls[0].init.headers?.["x-cc-pairing"]).toBe("p1");
    expect(calls[0].init.headers?.["x-cc-auth"]).toBe("s1");
    const body = JSON.parse(calls[0].init.body!) as { v: number; sessionId: string; what: string; blob: string };
    expect({ v: body.v, sessionId: body.sessionId, what: body.what }).toEqual({ v: 2, sessionId: "sess-9", what: "plan" });
    // The sealed copy repeats sessionId/what so the phone can reject a body the blind relay substituted.
    expect(await decryptBlob(KEY, body.blob)).toEqual({
      sessionId: "sess-9", what: "plan", content: full, complete: true,
    });
    expect(traced).toEqual([{ event: "full-text", what: "plan", chars: full.length, status: 200 }]);
  });

  test("a non-200 and a transport failure are both SOFT — traced, never thrown, never retried", async () => {
    for (const status of [500, "throw"] as const) {
      const { fn, calls } = spy(status);
      const traced: Array<{ status?: number }> = [];
      await postFullText(CONFIG, "s", "permission-detail", "cut text", fn, (e) => traced.push(e));
      expect(calls).toHaveLength(1);                      // exactly one attempt
      expect(traced[0].status).toBe(status === 500 ? 500 : 0);
    }
  });
});

// --- F6 phantom-session lineage + local trace ------------------------------------------------

describe("runHook phantom-session lineage, origin stamp, and session-trace.log", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const claudeEntry = join(import.meta.dir, "cc-status.ts");
  const codexEntry = join(import.meta.dir, "codex-status.ts");

  async function setupHookHome(url: string): Promise<{ home: string; ccDir: string; sessionsDir: string }> {
    const home = await mkdtemp(join(tmpdir(), "cc-f6-"));
    const ccDir = join(home, ".config", "cc-status");
    const sessionsDir = join(ccDir, "sessions");
    await mkdir(sessionsDir, { recursive: true });
    await writeFile(join(ccDir, "config.json"), JSON.stringify({
      url, pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
    }));
    return { home, ccDir, sessionsDir };
  }

  async function spawnHook(
    entry: string, home: string, payload: Record<string, unknown>,
    env: Record<string, string | undefined> = {},
  ): Promise<void> {
    const proc = spawnTestProcess({
      cmd: ["bun", entry],
      env: isolatedTestEnv(home, env),
      stdin: Buffer.from(JSON.stringify(payload)),
      stdout: "ignore",
      stderr: "ignore",
    });
    await proc.exited;
  }

  async function spawnHookThroughBroker(entry: string, home: string, payload: Record<string, unknown>): Promise<void> {
    const broker = join(home, "app-server-broker.mjs");
    const appServer = join(home, "codex-app-server.mjs");
    await writeFile(appServer, `
const [entry, hookHome, encoded] = process.argv.slice(2);
const child = Bun.spawn({
  cmd: ["bun", entry],
  env: { ...process.env, HOME: hookHome },
  stdin: Buffer.from(encoded, "base64"),
  stdout: "ignore",
  stderr: "ignore",
});
await child.exited;
`);
    await writeFile(broker, `
const [appServer, entry, hookHome, encoded] = process.argv.slice(2);
const child = Bun.spawn({
  cmd: ["bun", appServer, entry, hookHome, encoded, "codex", "app-server"],
  env: { ...process.env, HOME: hookHome },
  stdout: "ignore",
  stderr: "ignore",
});
await child.exited;
`);
    const proc = spawnTestProcess({
      cmd: ["bun", broker, appServer, entry, home, Buffer.from(JSON.stringify(payload)).toString("base64")],
      env: isolatedTestEnv(home),
      stdout: "ignore",
      stderr: "ignore",
    });
    await proc.exited;
  }

  async function readLocalRecord(sessionsDir: string, sessionId: string): Promise<SessionRecord | null> {
    try {
      return JSON.parse(await readFile(join(sessionsDir, `${sessionId}.json`), "utf8")) as SessionRecord;
    } catch {
      return null;
    }
  }

  test("a hook POST that never gets an answer leaves updatePending + ONE post-failed trace; a healthy POST leaves neither", async () => {
    const closed = Bun.serve({ port: 0, fetch: () => new Response("{}") });
    const deadUrl = `http://127.0.0.1:${closed.port}`;
    await closed.stop(true);
    const sessionId = "0d0d0d0d-1111-4222-8333-444444444444";
    const event = (hook_event_name: string) => ({ session_id: sessionId, hook_event_name, cwd: "/x/api-status", prompt: "hi", tool_name: "Bash" });
    const traces = async (ccDir: string) => (await readFile(join(ccDir, "session-trace.log"), "utf8").catch(() => ""))
      .split("\n").filter(Boolean).map((l) => JSON.parse(l) as Record<string, unknown>).filter((e) => e.event === "post-failed");

    const dead = await setupHookHome(deadUrl);
    const server = Bun.serve({ port: 0, fetch: () => new Response("{}", { status: 200 }) });
    const live = await setupHookHome(`http://127.0.0.1:${server.port}`);
    try {
      await spawnHook(claudeEntry, dead.home, event("UserPromptSubmit"));
      await spawnHook(claudeEntry, dead.home, event("PostToolUse"));
      expect(await readLocalRecord(dead.sessionsDir, sessionId)).toMatchObject({ updatePending: true, op: "update", lastEvent: "working" });
      const failed = await traces(dead.ccDir);
      expect(failed).toHaveLength(1); // once per streak, not per event
      expect(failed[0]).toMatchObject({ sessionId, hook_event_name: "UserPromptSubmit", op: "update", error: "network" });
      expect(typeof failed[0].ms).toBe("number");
      // A failed Stop is the pending-done net's debt, never this one.
      await spawnHook(claudeEntry, dead.home, event("Stop"));
      const done = await readLocalRecord(dead.sessionsDir, sessionId);
      expect(done).toMatchObject({ op: "done", donePending: true });
      expect(done?.updatePending).toBeUndefined();

      await spawnHook(claudeEntry, live.home, event("UserPromptSubmit"));
      const healthy = await readLocalRecord(live.sessionsDir, sessionId);
      expect(healthy).toMatchObject({ op: "update", lastEvent: "working" });
      expect(healthy?.updatePending).toBeUndefined();
      expect(await traces(live.ccDir)).toHaveLength(0);
      expect(await readdir(live.ccDir)).not.toContain("last-send-fail");
      expect(await readdir(live.ccDir)).toContain("last-send");
    } finally {
      await server.stop(true);
      await rm(dead.home, { recursive: true, force: true });
      await rm(live.home, { recursive: true, force: true });
    }
  });

  test("SessionStart source:clear retires the same-pid predecessor and stamps full create origin", async () => {
    const bodies: Array<Record<string, unknown>> = [];
    const server = Bun.serve({
      port: 0,
      async fetch(req) {
        bodies.push(await req.json() as Record<string, unknown>);
        return new Response("{}", { status: 200 });
      },
    });
    const { home, ccDir, sessionsDir } = await setupHookHome(`http://127.0.0.1:${server.port}`);
    try {
      const oldId = "11111111-2222-4333-8444-555555555555";
      const newId = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
      await writeFile(join(sessionsDir, `${oldId}.json`), JSON.stringify({
        pid: process.pid, machine: "m", label: "api-status", ts: Date.now(),
        lastEvent: "done", sentDone: true, op: "done", prio: 0,
      }));
      const transcript = join(home, `${newId}.jsonl`);
      await writeFile(transcript, JSON.stringify({ type: "ai-title", aiTitle: "After clear" }));
      await spawnHook(claudeEntry, home, {
        session_id: newId,
        hook_event_name: "SessionStart",
        source: "clear",
        agent_id: "agent-7",
        agent_type: "main",
        cwd: "/x/api-status",
        transcript_path: transcript,
      });

      expect(await readLocalRecord(sessionsDir, oldId)).toBeNull();
      const created = await readLocalRecord(sessionsDir, newId);
      expect(created).not.toBeNull();
      expect(created?.origin).toMatchObject({
        hook_event_name: "SessionStart",
        source: "clear",
        agent_id: "agent-7",
        agent_type: "main",
        cwd: "/x/api-status",
        ppid: process.pid,
      });
      expect(typeof created?.origin?.ppid_command).toBe("string");
      expect(bodies.some((b) => b.sessionId === oldId && b.op === "end")).toBe(true);
      expect(bodies.some((b) => b.sessionId === newId && b.op === "start")).toBe(true);

      const trace = (await readFile(join(ccDir, "session-trace.log"), "utf8"))
        .trim().split("\n").map((line) => JSON.parse(line) as Record<string, unknown>);
      expect(trace.some((e) => e.event === "retire" && e.sessionId === oldId)).toBe(true);
      expect(trace.some((e) => e.event === "create" && e.sessionId === newId)).toBe(true);
    } finally {
      server.stop(true);
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  // --- NOM-67 ---------------------------------------------------------------------------------
  async function withEventServer<T>(
    run: (ctx: { home: string; ccDir: string; sessionsDir: string; bodies: Record<string, unknown>[] }) => Promise<T>,
  ): Promise<T> {
    const bodies: Record<string, unknown>[] = [];
    const server = Bun.serve({
      port: 0,
      async fetch(req) {
        bodies.push(await req.json() as Record<string, unknown>);
        return new Response("{}", { status: 200 });
      },
    });
    const ctx = await setupHookHome(`http://127.0.0.1:${server.port}`);
    try {
      return await run({ ...ctx, bodies });
    } finally {
      server.stop(true);
      await rm(ctx.home, { recursive: true, force: true });
    }
  }
  const exists = (path: string) => stat(path).then(() => true, () => false);

  test("Cursor import guard: the Claude entry writes NOTHING and POSTs nothing inside Cursor", async () => {
    await withEventServer(async ({ home, ccDir, sessionsDir, bodies }) => {
      const payload = (sid: string) => ({
        session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "hello from a chat", cwd: "/x/api-status",
      });
      // (a) the environment fingerprint — present counts, even empty
      await spawnHook(claudeEntry, home, payload("cursor-env"), { CURSOR_VERSION: "" });
      // (b) the payload fingerprint
      await spawnHook(claudeEntry, home, { ...payload("cursor-payload"), cursor_version: "1.7.52" });
      expect(bodies).toEqual([]);
      expect(await readdir(sessionsDir)).toEqual([]);
      expect(await exists(join(ccDir, "last-hook-claude"))).toBe(false); // not even the liveness stamp
      expect(await exists(join(ccDir, "session-trace.log"))).toBe(false);

      // CONTROL: the identical hook from real Claude Code is mirrored.
      await spawnHook(claudeEntry, home, payload("real-claude"));
      expect(await readLocalRecord(sessionsDir, "real-claude")).not.toBeNull();
      expect(bodies.map((b) => b.sessionId)).toEqual(["real-claude"]);
      expect(await exists(join(ccDir, "last-hook-claude"))).toBe(true);
    });
  }, 20000);

  // --- 2.5.0 free pairing ----------------------------------------------------------------------
  test("free mode skips the session event POST but still tracks the session locally", async () => {
    await withEventServer(async ({ home, ccDir, sessionsDir, bodies }) => {
      await writeFile(join(ccDir, "free-mode"), String(Date.now()));
      const sid = "f1f1f1f1-1111-4222-8333-444444444444";
      await spawnHook(claudeEntry, home, { session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/x/api-status" });
      await spawnHook(claudeEntry, home, { session_id: sid, hook_event_name: "Stop", cwd: "/x/api-status" });
      expect(bodies).toEqual([]); // no /v1/cc/event (and no full-text upload) left the computer
      const record = await readLocalRecord(sessionsDir, sid);
      expect(record).toMatchObject({ op: "done", lastEvent: "done" });
      expect(record?.donePending).toBeUndefined(); // nothing owed to a relay that refuses it
      // CONTROL: an expired marker (older than 15 min) is Pro again — fail open.
      await writeFile(join(ccDir, "free-mode"), String(Date.now() - 16 * 60_000));
      await spawnHook(claudeEntry, home, { session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "again", cwd: "/x/api-status" });
      expect(bodies.map((b) => b.sessionId)).toEqual([sid]);
    });
  }, 20000);

  test("a 403 suspended reply marks free mode (and is not a gone strike)", async () => {
    let posts = 0;
    const server = Bun.serve({
      port: 0,
      fetch: () => { posts += 1; return new Response('{"error":"entitlement suspended"}', { status: 403 }); },
    });
    const { home, ccDir, sessionsDir } = await setupHookHome(`http://127.0.0.1:${server.port}`);
    try {
      const sid = "f2f2f2f2-1111-4222-8333-444444444444";
      await spawnHook(claudeEntry, home, { session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/x/api-status" });
      expect(posts).toBe(1);
      const marker = Number(await readFile(join(ccDir, "free-mode"), "utf8"));
      expect(Date.now() - marker).toBeLessThan(60_000);
      expect(await readdir(ccDir)).not.toContain("gone-strikes");
      expect(await readdir(ccDir)).toContain("config.json"); // never torn down
      // The next event is already free: no second POST.
      await spawnHook(claudeEntry, home, { session_id: sid, hook_event_name: "PostToolUse", tool_name: "Bash", cwd: "/x/api-status" });
      expect(posts).toBe(1);
      expect(await readLocalRecord(sessionsDir, sid)).not.toBeNull();
    } finally {
      server.stop(true);
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  // 409 {"error":"pairing not claimed"}: the server refuses a still-pending pairing (a colo can serve the
  // pending record for ~60 s after the claim). Transient like a network failure: never a gone strike (that
  // would unpair a brand-new computer), never free mode, and the update is left for the watchdog to retry.
  test("a 409 pairing-not-claimed reply is transient: no gone strike, no free mode, update left to retry", async () => {
    let posts = 0;
    const server = Bun.serve({
      port: 0,
      fetch: () => { posts += 1; return new Response('{"error":"pairing not claimed"}', { status: 409 }); },
    });
    const { home, ccDir, sessionsDir } = await setupHookHome(`http://127.0.0.1:${server.port}`);
    try {
      // One strike already on the books: if a 409 counted, this hook would reach GONE_STRIKE_LIMIT and unpair.
      await writeFile(join(ccDir, "gone-strikes"), JSON.stringify({ pairingId: "p", n: 1 }));
      const sid = "f3f3f3f3-1111-4222-8333-444444444444";
      await spawnHook(claudeEntry, home, { session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/x/api-status" });
      await spawnHook(claudeEntry, home, { session_id: sid, hook_event_name: "PostToolUse", tool_name: "Bash", cwd: "/x/api-status" });
      expect(posts).toBe(2); // not free: every event still tries
      const files = await readdir(ccDir);
      expect(files).toContain("config.json"); // never torn down
      expect(files).not.toContain("gone-strikes"); // the streak is broken, not extended
      expect(files).not.toContain("free-mode");
      expect(await readLocalRecord(sessionsDir, sid)).toMatchObject({ updatePending: true, op: "update" });
    } finally {
      server.stop(true);
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("runHook claude stands down under Devin (DEVIN_PROJECT_DIR + a Devin payload)", async () => {
    await withEventServer(async ({ home, ccDir, sessionsDir, bodies }) => {
      const payload = { session_id: "brawny-shirt", prompt_id: "p1", hook_event_name: "UserPromptSubmit", prompt: "hi" };
      await spawnHook(claudeEntry, home, payload, { DEVIN_PROJECT_DIR: "/w" });
      expect(bodies).toEqual([]);
      expect(await readdir(sessionsDir)).toEqual([]);
      expect(await exists(join(ccDir, "last-hook-claude"))).toBe(false);
      // CONTROL: a real claude launched from a Devin exec inherits the env but sends transcript_path.
      await spawnHook(claudeEntry, home, { ...payload, session_id: "real-claude", transcript_path: join(home, "t.jsonl") }, { DEVIN_PROJECT_DIR: "/w" });
      expect(bodies.map((b) => b.sessionId)).toEqual(["real-claude"]);
    });
  }, 20000);

  const workingRecord = (over: Record<string, unknown> = {}) => JSON.stringify({
    pid: process.pid, machine: "m", label: "api-status", ts: Date.now(), lastEvent: "working",
    sentDone: false, op: "update", prio: 0, title: "Kept title", ...over,
  });

  test("the mid-turn NOM-67 events yield to a LIVE approval hold; a turn end (StopFailure, like Stop) lands its done over it", async () => {
    await withEventServer(async ({ home, ccDir, sessionsDir, bodies }) => {
      const stopFailure = (sid: string) => ({
        session_id: sid, hook_event_name: "StopFailure", cwd: "/x/api-status",
        error: "rate_limit", error_details: "429 Too Many Requests", last_assistant_message: "API Error: Rate limit reached",
      });
      await writeFile(join(sessionsDir, "free.json"), workingRecord());
      await spawnHook(claudeEntry, home, stopFailure("free"));
      expect(await readLocalRecord(sessionsDir, "free")).toMatchObject({ op: "done", lastEvent: "done", sentDone: true });
      expect(bodies).toEqual([expect.objectContaining({ sessionId: "free", op: "done", prio: 0 })]);

      // A parked approval: needsAttention record + a hold whose holder (this test process) is alive.
      const held = workingRecord({ lastEvent: "needsAttention", prio: 1 });
      await writeFile(join(sessionsDir, "held.json"), held);
      await writeDecisionHoldAt(sessionsDir, "held", { blob: "sealed-card", at: Date.now(), pid: process.pid });
      for (const event of ["PostToolUseFailure", "PreCompact", "PostCompact", "Elicitation", "ElicitationResult"]) {
        await spawnHook(claudeEntry, home, { ...stopFailure("held"), hook_event_name: event, trigger: "auto" });
      }
      expect(await readFile(join(sessionsDir, "held.json"), "utf8")).toBe(held);
      expect(bodies.filter((b) => b.sessionId === "held")).toEqual([]);
      expect(await readDecisionHoldAt(sessionsDir, "held")).toMatchObject({ blob: "sealed-card" });
      const trace = (await readFile(join(ccDir, "session-trace.log"), "utf8")).trim().split("\n")
        .map((line) => JSON.parse(line) as Record<string, unknown>);
      expect(trace.filter((e) => e.event === "hold-yield" && e.sessionId === "held")).toHaveLength(5);

      // The holder is gone (a dead pid) → the marker is inert and a yielding event goes through again.
      await writeDecisionHoldAt(sessionsDir, "held", { blob: "sealed-card", at: Date.now(), pid: 2_147_483_646 });
      await spawnHook(claudeEntry, home, { ...stopFailure("held"), hook_event_name: "PostToolUseFailure" });
      expect(await readLocalRecord(sessionsDir, "held")).toMatchObject({ op: "update", prio: 0, lastEvent: "working" });
      await writeDecisionHoldAt(sessionsDir, "held", { blob: "sealed-card", at: Date.now(), pid: process.pid });

      // The turn died UNDER the still-live hold. Byte-for-byte what a plain Stop does there: the done is
      // recorded and POSTed (the worker supersedes the pending decision on a hook done, and the LAN state
      // ranks a done record above a live hold), and the marker is left to the hook that owns it.
      for (const event of ["Stop", "StopFailure"]) {
        await writeFile(join(sessionsDir, "held.json"), held);
        bodies.length = 0;
        await spawnHook(claudeEntry, home, { ...stopFailure("held"), hook_event_name: event });
        expect(await readLocalRecord(sessionsDir, "held")).toMatchObject({ op: "done", lastEvent: "done", sentDone: true });
        expect(bodies).toEqual([expect.objectContaining({ sessionId: "held", op: "done", prio: 0 })]);
        expect(await readDecisionHoldAt(sessionsDir, "held")).toMatchObject({ blob: "sealed-card", pid: process.pid });
      }
    });
  }, 30000);

  test("a Stop with a running background subagent keeps the row working, and the later plain Stop finishes it", async () => {
    await withEventServer(async ({ home, sessionsDir, bodies }) => {
      await writeFile(join(sessionsDir, "bg.json"), workingRecord());
      const stop = (background_tasks: unknown[]) => ({
        session_id: "bg", hook_event_name: "Stop", cwd: "/x/api-status", background_tasks, session_crons: [],
      });
      await spawnHook(claudeEntry, home, stop([{ id: "t1", type: "subagent", status: "running", agent_type: "Explore" }]));
      expect(await readLocalRecord(sessionsDir, "bg")).toMatchObject({ op: "update", lastEvent: "working", sentDone: false });
      expect((await readLocalRecord(sessionsDir, "bg"))?.donePending).toBeUndefined();
      const frame = await decryptBlob(rawKey, bodies[0].blob as string) as Record<string, unknown>;
      expect(frame).toMatchObject({ status: "working", detail: "delegating" });

      await spawnHook(claudeEntry, home, stop([]));
      expect(await readLocalRecord(sessionsDir, "bg")).toMatchObject({ op: "done", lastEvent: "done", sentDone: true });
      expect(bodies.map((b) => b.op)).toEqual(["update", "done"]);
    });
  }, 20000);

  test("a manual compact at the idle prompt touches nothing (both agents); an auto compact still reads working", async () => {
    await withEventServer(async ({ home, sessionsDir, bodies }) => {
      const doneRecord = workingRecord({ lastEvent: "done", sentDone: true, op: "done" });
      await writeFile(join(sessionsDir, "cmp.json"), doneRecord);
      const compact = (event: string, trigger: string) => ({ session_id: "cmp", hook_event_name: event, cwd: "/x/api-status", trigger });
      // A CANCELLED manual compact is just the PreCompact with no PostCompact after it: the done row
      // must already be untouched at this point, not rescued by a second hook that may never fire.
      await spawnHook(claudeEntry, home, compact("PreCompact", "manual"));
      expect(await readFile(join(sessionsDir, "cmp.json"), "utf8")).toBe(doneRecord);
      await spawnHook(claudeEntry, home, compact("PostCompact", "manual"));
      await spawnHook(codexEntry, home, { ...compact("PreCompact", "manual"), turn_id: "t1" });
      await spawnHook(codexEntry, home, { ...compact("PostCompact", "manual"), turn_id: "t1" });
      expect(await readFile(join(sessionsDir, "cmp.json"), "utf8")).toBe(doneRecord);
      expect(bodies).toEqual([]);

      await writeFile(join(sessionsDir, "cmp.json"), workingRecord());
      await spawnHook(claudeEntry, home, compact("PreCompact", "auto"));
      await spawnHook(claudeEntry, home, compact("PostCompact", "auto"));
      expect(await readLocalRecord(sessionsDir, "cmp")).toMatchObject({ op: "update", lastEvent: "working" });
      expect(bodies.map((b) => b.op)).toEqual(["update", "update"]);
    });
  }, 30000);

  test("an auto compact at the idle prompt (over a done row) touches nothing and posts nothing", async () => {
    await withEventServer(async ({ home, sessionsDir, bodies }) => {
      const doneRecord = workingRecord({ lastEvent: "done", sentDone: true, op: "done" });
      await writeFile(join(sessionsDir, "cmp.json"), doneRecord);
      const compact = (event: string, trigger: string) => ({ session_id: "cmp", hook_event_name: event, cwd: "/x/api-status", trigger });
      await spawnHook(claudeEntry, home, compact("PreCompact", "auto"));
      await spawnHook(claudeEntry, home, compact("PostCompact", "auto"));
      await spawnHook(claudeEntry, home, { session_id: "cmp", hook_event_name: "SessionStart", cwd: "/x/api-status", source: "compact" });
      expect(await readFile(join(sessionsDir, "cmp.json"), "utf8")).toBe(doneRecord);
      expect(bodies).toEqual([]);
    });
  }, 30000);

  // Claude Code reads a hook's exit code 2 as a DECISION on these two: it declines the MCP elicitation and
  // blocks the compaction. The status entry is an observer, so whatever it is fed it must exit 0 and
  // print nothing — a paired machine, a dead worker and unparseable stdin alike.
  test("the status entry can never decline an elicitation or block a compact: exit 0, silent, on every path", async () => {
    const run = async (home: string, stdin: string): Promise<{ code: number; out: string }> => {
      const proc = spawnTestProcess({
        cmd: ["bun", claudeEntry], env: isolatedTestEnv(home), stdin: Buffer.from(stdin), stdout: "pipe", stderr: "ignore",
      });
      const out = await new Response(proc.stdout).text();
      return { code: await proc.exited, out };
    };
    const payloads = [
      { session_id: "x2", hook_event_name: "Elicitation", cwd: "/x/api-status", mcp_server_name: "srv", message: "Token?", mode: "form" },
      { session_id: "x2", hook_event_name: "PreCompact", cwd: "/x/api-status", trigger: "auto", custom_instructions: null },
      { session_id: "x2", hook_event_name: "PreCompact", cwd: "/x/api-status", trigger: "manual", custom_instructions: null },
    ];
    await withEventServer(async ({ home }) => {
      for (const payload of payloads) expect(await run(home, JSON.stringify(payload))).toEqual({ code: 0, out: "" });
      expect(await run(home, "{not json")).toEqual({ code: 0, out: "" });
      expect(await run(home, "")).toEqual({ code: 0, out: "" });
    });
    // A worker that refuses the connection (the POST throws inside runHook).
    const dead = await setupHookHome("http://127.0.0.1:9");
    try {
      for (const payload of payloads) expect(await run(dead.home, JSON.stringify(payload))).toEqual({ code: 0, out: "" });
    } finally {
      await rm(dead.home, { recursive: true, force: true });
    }
  }, 30000);

  test("Codex Interrupt under a LIVE approval hold still finishes the row (Esc with a card up)", async () => {
    await withEventServer(async ({ home, sessionsDir, bodies }) => {
      await writeFile(join(sessionsDir, "cxh.json"), workingRecord({ agent: "codex", turnId: "turn-1", lastEvent: "needsAttention", prio: 1 }));
      await writeDecisionHoldAt(sessionsDir, "cxh", { blob: "sealed-card", at: Date.now(), pid: process.pid });
      await spawnHook(codexEntry, home, {
        session_id: "cxh", hook_event_name: "Interrupt", cwd: "/x/api-status", turn_id: "turn-1", permission_mode: "default",
        transcript_path: join(home, "missing-rollout.jsonl"),
      });
      expect(await readLocalRecord(sessionsDir, "cxh")).toMatchObject({ agent: "codex", op: "done", lastEvent: "done", sentDone: true });
      expect(bodies).toEqual([expect.objectContaining({ sessionId: "cxh", op: "done", prio: 0 })]);
    });
  }, 20000);

  test("Codex Interrupt finishes the row at once, without the Stop-only Plan-picker probe", async () => {
    await withEventServer(async ({ home, sessionsDir, bodies }) => {
      await writeFile(join(sessionsDir, "cx.json"), workingRecord({ agent: "codex", turnId: "turn-1" }));
      await spawnHook(codexEntry, home, {
        session_id: "cx", hook_event_name: "Interrupt", cwd: "/x/api-status", turn_id: "turn-1", permission_mode: "default",
        transcript_path: join(home, "missing-rollout.jsonl"),
      });
      const record = await readLocalRecord(sessionsDir, "cx");
      expect(record).toMatchObject({ agent: "codex", op: "done", lastEvent: "done", sentDone: true });
      expect(record?.planPickerVerificationPending).toBeUndefined();
      expect(bodies).toEqual([expect.objectContaining({ sessionId: "cx", op: "done", prio: 0 })]);
    });
  }, 20000);

  test("promptless Codex create is traced as suppressed, then first prompt creates, and SessionEnd traces retire", async () => {
    const { home, ccDir, sessionsDir } = await setupHookHome("http://127.0.0.1:9");
    try {
      const sid = "019f4a6a-88ad-7ed3-8f0a-cdfcc32ff98f";
      const transcript = join(home, "rollout.jsonl");
      const meta = JSON.stringify({
        timestamp: "2026-07-29T00:00:00Z",
        type: "session_meta",
        payload: { id: sid, source: "vscode" },
      });
      await writeFile(transcript, meta);
      await spawnHook(codexEntry, home, {
        session_id: sid, hook_event_name: "SessionStart", cwd: "/x/api-status",
        transcript_path: transcript,
      });
      expect(await readLocalRecord(sessionsDir, sid)).toBeNull();

      const user = JSON.stringify({
        timestamp: "2026-07-29T00:00:01Z",
        type: "event_msg",
        payload: { type: "user_message", message: "Fix the phantom row" },
      });
      await writeFile(transcript, `${meta}\n${user}\n`);
      await spawnHook(codexEntry, home, {
        session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "Fix the phantom row",
        cwd: "/x/api-status", transcript_path: transcript,
      });
      expect(await readLocalRecord(sessionsDir, sid)).not.toBeNull();

      await spawnHook(codexEntry, home, {
        session_id: sid, hook_event_name: "SessionEnd", cwd: "/x/api-status",
        transcript_path: transcript,
      });
      expect(await readLocalRecord(sessionsDir, sid)).toBeNull();

      const trace = (await readFile(join(ccDir, "session-trace.log"), "utf8"))
        .trim().split("\n").map((line) => JSON.parse(line) as Record<string, unknown>);
      expect(trace.some((e) =>
        e.event === "suppress" && e.sessionId === sid && e.guard === "codex-promptless-rollout"
      )).toBe(true);
      expect(trace.some((e) => e.event === "create" && e.sessionId === sid)).toBe(true);
      expect(trace.some((e) => e.event === "retire" && e.sessionId === sid)).toBe(true);
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("a rollout-proven codex exec one-shot is suppressed even though it has a real user message", async () => {
    const { home, ccDir, sessionsDir } = await setupHookHome("http://127.0.0.1:9");
    try {
      const sid = "019f4a6a-88ad-7ed3-8f0a-cdfcc32ff990";
      // A local discovery-suppression marker is not an existing visible session. Creation guards must
      // still run, or `codex exec resume <retired-id>` could turn the marker back into a phone row.
      await writeFile(join(sessionsDir, `${sid}.json`), JSON.stringify({
        pid: process.pid, tuiPid: process.pid, retiredAt: Date.now(),
        machine: "m", label: "api-status", ts: Date.now() - 3_600_000, agent: "codex",
      }));
      const transcript = join(home, "exec-rollout.jsonl");
      await writeFile(transcript, [
        JSON.stringify({ type: "session_meta", payload: {
          id: sid, source: "exec", originator: "codex_exec", thread_source: "user",
        } }),
        JSON.stringify({ type: "event_msg", payload: { type: "user_message", message: "Review this tree" } }),
      ].join("\n"));
      await spawnHook(codexEntry, home, {
        session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "Review this tree",
        cwd: "/x/api-status", transcript_path: transcript,
      });

      const marker = await readLocalRecord(sessionsDir, sid);
      expect(marker).toMatchObject({ agent: "codex", retiredAt: expect.any(Number) });
      expect(marker?.blob).toBeUndefined();
      const trace = (await readFile(join(ccDir, "session-trace.log"), "utf8"))
        .trim().split("\n").map((line) => JSON.parse(line) as Record<string, unknown>);
      expect(trace).toContainEqual(expect.objectContaining({
        event: "suppress", sessionId: sid, guard: "codex-headless-exec",
      }));
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("a genuine interactive hook revives a retired-owner marker by rebuilding the row", async () => {
    const { home, sessionsDir } = await setupHookHome("http://127.0.0.1:9");
    try {
      const sid = "019f4a6a-88ad-7ed3-8f0a-cdfcc32ff989";
      await writeFile(join(sessionsDir, `${sid}.json`), JSON.stringify({
        pid: process.pid, tuiPid: process.pid, retiredAt: Date.now(),
        machine: "m", label: "api-status", ts: Date.now() - 3_600_000, agent: "codex",
      }));
      const transcript = join(home, "interactive-rollout.jsonl");
      await writeFile(transcript, [
        JSON.stringify({ type: "session_meta", payload: {
          id: sid, source: "vscode", originator: "Claude Code", thread_source: "user",
        } }),
        JSON.stringify({ type: "event_msg", payload: { type: "user_message", message: "Real prompt" } }),
      ].join("\n"));
      await spawnHook(codexEntry, home, {
        session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "Real prompt",
        cwd: "/x/api-status", transcript_path: transcript,
      });

      const revived = await readLocalRecord(sessionsDir, sid);
      expect(revived?.retiredAt).toBeUndefined();
      expect(revived).toMatchObject({ agent: "codex", lastEvent: "working", op: "update" });
      expect(typeof revived?.blob).toBe("string");
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("companion broker ancestry suppresses a new Codex row and traces guard + reason", async () => {
    const { home, ccDir, sessionsDir } = await setupHookHome("http://127.0.0.1:9");
    try {
      const sid = "019f4a6a-88ad-7ed3-8f0a-cdfcc32ff991";
      const transcript = join(home, "companion-rollout.jsonl");
      await writeFile(transcript, [
        JSON.stringify({ timestamp: "2026-07-30T00:00:00Z", type: "session_meta", payload: { id: sid, source: "cli" } }),
        JSON.stringify({ timestamp: "2026-07-30T00:00:01Z", type: "event_msg", payload: { type: "user_message", message: "Delegated rescue" } }),
      ].join("\n"));
      await spawnHookThroughBroker(codexEntry, home, {
        session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "Delegated rescue",
        cwd: "/x/api-status", transcript_path: transcript,
      });

      expect(await readLocalRecord(sessionsDir, sid)).toBeNull();
      const trace = (await readFile(join(ccDir, "session-trace.log"), "utf8"))
        .trim().split("\n").map((line) => JSON.parse(line) as Record<string, unknown>);
      expect(trace).toContainEqual(expect.objectContaining({
        event: "suppress",
        sessionId: sid,
        guard: "codex-companion-broker",
        reason: "broker ancestry proven by app-server-broker.mjs",
        brokerMatch: "app-server-broker.mjs",
      }));
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("an older companion record is retired idempotently on its next broker-owned event", async () => {
    const bodies: Array<Record<string, unknown>> = [];
    const server = Bun.serve({
      port: 0,
      async fetch(req) {
        bodies.push(await req.json() as Record<string, unknown>);
        return new Response("{}", { status: 200 });
      },
    });
    const { home, ccDir, sessionsDir } = await setupHookHome(`http://127.0.0.1:${server.port}`);
    try {
      const sid = "019f4a6a-88ad-7ed3-8f0a-cdfcc32ff992";
      await writeFile(join(sessionsDir, `${sid}.json`), JSON.stringify({
        pid: 123, machine: "m", label: "api-status", ts: Date.now(),
        lastEvent: "working", sentDone: false, op: "update", prio: 0, agent: "codex",
      }));
      await spawnHookThroughBroker(codexEntry, home, {
        session_id: sid, hook_event_name: "PostToolUse", cwd: "/x/api-status",
      });

      expect(await readLocalRecord(sessionsDir, sid)).toBeNull();
      expect(bodies).toContainEqual(expect.objectContaining({ sessionId: sid, op: "end", prio: 0 }));
      const trace = (await readFile(join(ccDir, "session-trace.log"), "utf8"))
        .trim().split("\n").map((line) => JSON.parse(line) as Record<string, unknown>);
      expect(trace.some((event) =>
        event.event === "retire" && event.sessionId === sid
        && typeof event.reason === "string" && event.reason.includes("codex companion broker ancestry proven")
      )).toBe(true);
      expect(trace.some((event) =>
        event.event === "suppress" && event.sessionId === sid && event.guard === "codex-companion-broker"
      )).toBe(true);
    } finally {
      server.stop(true);
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  // --- Claude desktop app: the row is minted by the first PROMPT, never by SessionStart -----------
  //
  // Transcript existence was tried as the discriminator first and is wrong in BOTH directions: the
  // desktop app silently re-warms old conversations with `--resume=<id>`, and those HAVE a transcript
  // (one such ghost sat "Running" on the phone for 10+ minutes untouched), while a real desktop
  // session has NO transcript yet at its first UserPromptSubmit (traced live: the row only appeared
  // at Stop, after the whole first turn, with no model badge).
  const desktopEnv = { CLAUDE_CODE_ENTRYPOINT: "claude-desktop" };

  test("a desktop launch phantom defers, and the first real prompt creates the row with NO transcript on disk", async () => {
    const { home, ccDir, sessionsDir } = await setupHookHome("http://127.0.0.1:9");
    try {
      const sid = "5c0a2f10-1b7c-4a1e-9f3a-2d6e8b41c701";
      // Deliberately never written: the desktop app's first-turn hooks run before Claude flushes it.
      const transcript = join(home, "desktop-absent.jsonl");

      await spawnHook(claudeEntry, home, {
        session_id: sid, hook_event_name: "SessionStart", source: "startup",
        cwd: "/x/api-status", transcript_path: transcript,
      }, desktopEnv);
      expect(await readLocalRecord(sessionsDir, sid)).toBeNull();

      // A whitespace-only prompt is not a prompt.
      await spawnHook(claudeEntry, home, {
        session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "   ",
        cwd: "/x/api-status", transcript_path: transcript,
      }, desktopEnv);
      expect(await readLocalRecord(sessionsDir, sid)).toBeNull();

      await spawnHook(claudeEntry, home, {
        session_id: sid, hook_event_name: "UserPromptSubmit", prompt: "Ship the desktop fix",
        cwd: "/x/api-status", transcript_path: transcript,
      }, desktopEnv);
      expect(await readLocalRecord(sessionsDir, sid))
        .toMatchObject({ lastEvent: "working", op: "update", title: "Ship the desktop fix" });
      expect(await stat(transcript).then(() => true, () => false)).toBe(false);

      // An EXISTING record is never subject to the defer, whatever the hook.
      await spawnHook(claudeEntry, home, {
        session_id: sid, hook_event_name: "PreToolUse", tool_name: "Bash",
        cwd: "/x/api-status", transcript_path: transcript,
      }, desktopEnv);
      expect(await readLocalRecord(sessionsDir, sid)).not.toBeNull();

      const trace = (await readFile(join(ccDir, "session-trace.log"), "utf8"))
        .trim().split("\n").map((line) => JSON.parse(line) as Record<string, unknown>);
      expect(trace.filter((e) => e.event === "suppress" && e.guard === "claude-desktop-no-prompt")
        .map((e) => e.hook_event_name)).toEqual(["SessionStart", "UserPromptSubmit"]);
      expect(trace.some((e) => e.event === "create" && e.sessionId === sid)).toBe(true);
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("a background desktop --resume re-warm mints no row even though its transcript is fully written", async () => {
    const { home, ccDir, sessionsDir } = await setupHookHome("http://127.0.0.1:9");
    try {
      const sid = "b4348975-45a5-4b90-a84d-70581c75336b";
      const transcript = join(home, "rewarmed.jsonl");
      await writeFile(transcript, [
        JSON.stringify({ type: "user", message: { role: "user", content: "an old conversation" } }),
        JSON.stringify({ type: "assistant", message: { role: "assistant", model: "claude-opus-4-8", content: [] } }),
      ].join("\n"));

      await spawnHook(claudeEntry, home, {
        session_id: sid, hook_event_name: "SessionStart", source: "resume",
        cwd: "/x/fruit-game", transcript_path: transcript,
      }, desktopEnv);

      expect(await readLocalRecord(sessionsDir, sid)).toBeNull();
      const trace = (await readFile(join(ccDir, "session-trace.log"), "utf8"))
        .trim().split("\n").map((line) => JSON.parse(line) as Record<string, unknown>);
      expect(trace).toContainEqual(expect.objectContaining({
        event: "suppress", sessionId: sid, hook_event_name: "SessionStart", source: "resume",
        guard: "claude-desktop-no-prompt",
      }));
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("a terminal CLI SessionStart still creates its row at startup, before any transcript exists", async () => {
    const { home, sessionsDir } = await setupHookHome("http://127.0.0.1:9");
    try {
      const sid = "5c0a2f10-1b7c-4a1e-9f3a-2d6e8b41c702";
      await spawnHook(claudeEntry, home, {
        session_id: sid, hook_event_name: "SessionStart", source: "startup",
        cwd: "/x/api-status", transcript_path: join(home, "terminal-absent.jsonl"),
      });
      expect(await readLocalRecord(sessionsDir, sid))
        .toMatchObject({ lastEvent: "sessionStart", op: "start" });
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("SESSION_TRACE_PATH sits next to config and the permission trace", () => {
    expect(SESSION_TRACE_PATH).toBe(`${CC_DIR}/session-trace.log`); // CC_DIR = the preload's temp dir in tests
  });
});

// --- native Codex plugin detection (D6/D7.1) --------------------------------------------------
//
// status-cmd learns to read the native plugin's state from <CODEX_HOME>/config.toml (naive line-scan,
// no TOML dep) and to warn when the legacy hooks.json path overlaps it (double-fire). These cover the
// pure parser and the end-to-end Codex `Plugin` row across every detection state.
describe("parseCodexPluginState (naive config.toml line-scan)", () => {
  test("empty / unrelated config → not installed, default-enabled, 0 trusted, 0 ccTrusted", () => {
    expect(parseCodexPluginState("")).toEqual({ installed: false, enabled: true, trusted: 0, ccTrusted: 0 });
    expect(parseCodexPluginState("[other.section]\nkey = 1\n")).toEqual({ installed: false, enabled: true, trusted: 0, ccTrusted: 0 });
  });
  test("a [plugins.\"nomo@…\"] section marks installed; no `enabled` key is enabled by default", () => {
    expect(parseCodexPluginState(`[plugins."nomo@nomo"]\n`)).toMatchObject({ installed: true, enabled: true });
  });
  test("`enabled = false` inside the nomo section marks it disabled; a later section ends the scan", () => {
    const toml = `[plugins."nomo@nomo"]\nenabled = false\n\n[plugins."other@x"]\nenabled = true\n`;
    expect(parseCodexPluginState(toml)).toMatchObject({ installed: true, enabled: false });
  });
  test("counts one trusted hook per [hooks.state.\"nomo@…\"] section header", () => {
    const trust = Array.from({ length: 4 }, (_, i) =>
      `[hooks.state."nomo@nomo:hooks/codex-hooks.json#${i}"]\ntrusted_hash = "h${i}"`).join("\n\n");
    expect(parseCodexPluginState(`[plugins."nomo@nomo"]\nenabled = true\n\n${trust}\n`))
      .toEqual({ installed: true, enabled: true, trusted: 4, ccTrusted: 0 });
  });
  test("counts nomo-cc (Claude plugin) hooks trusted in Codex separately from the native nomo count", () => {
    const nomo = `[hooks.state."nomo@nomo:hooks/codex-hooks.json#0"]\ntrusted_hash = "a"`;
    const cc = Array.from({ length: 3 }, (_, i) =>
      `[hooks.state."nomo-cc@nomo:hooks/hooks.json#${i}"]\ntrusted_hash = "c${i}"`).join("\n\n");
    // nomo-cc@ must NOT be miscounted as the native nomo@ (prefix stops at the `-`).
    expect(parseCodexPluginState(`[plugins."nomo@nomo"]\n\n${nomo}\n\n${cc}\n`))
      .toEqual({ installed: true, enabled: true, trusted: 1, ccTrusted: 3 });
  });
  test("`enabled` of an UNRELATED plugin section does not flip nomo's state", () => {
    const toml = `[plugins."other@x"]\nenabled = false\n\n[plugins."nomo@nomo"]\n`;
    expect(parseCodexPluginState(toml)).toMatchObject({ installed: true, enabled: true });
  });
});

describe("statusCmd — Codex plugin detection states", () => {
  // A config.toml with (optionally) the nomo plugin section + N trusted-hook sections.
  const cfgToml = (o: { installed?: boolean; enabled?: boolean; trusted?: number; ccTrusted?: number } = {}): string => {
    const parts: string[] = [];
    if (o.installed !== false) {
      parts.push(`[plugins."nomo@nomo"]`);
      if (o.enabled !== undefined) parts.push(`enabled = ${o.enabled}`);
      parts.push("");
    }
    for (let i = 0; i < (o.trusted ?? 0); i++) {
      parts.push(`[hooks.state."nomo@nomo:hooks/codex-hooks.json#h${i}"]`);
      parts.push(`trusted_hash = "deadbeef${i}"`);
      parts.push("");
    }
    // The CLAUDE plugin's hooks trusted INSIDE Codex's config.toml (auto-discovery double-fire).
    for (let i = 0; i < (o.ccTrusted ?? 0); i++) {
      parts.push(`[hooks.state."nomo-cc@nomo:hooks/hooks.json#h${i}"]`);
      parts.push(`trusted_hash = "cafebabe${i}"`);
      parts.push("");
    }
    return parts.join("\n");
  };
  // A legacy hooks.json registering OUR command (codex-status.mjs) under N events.
  const legacyHooks = (n: number): string => JSON.stringify({
    hooks: Object.fromEntries(
      ["SessionStart", "Stop", "PreToolUse", "PostToolUse", "UserPromptSubmit", "PermissionRequest"]
        .slice(0, n)
        .map((e) => [e, [{ hooks: [{ command: "node ~/.codex/plugins/nomo/dist/codex-status.mjs" }] }]]),
    ),
  });

  async function runStatus(opts: { configToml?: string; hooksJson?: string }): Promise<string[]> {
    const dir = await mkdtemp(join(tmpdir(), "cc-status-detect-"));
    try {
      const codexConfigPath = join(dir, "config.toml");
      const codexHooksPath = join(dir, "hooks.json");
      if (opts.configToml !== undefined) await writeFile(codexConfigPath, opts.configToml);
      if (opts.hooksJson !== undefined) await writeFile(codexHooksPath, opts.hooksJson);
      const lines: string[] = [];
      await statusCmd({
        print: (l) => lines.push(l),
        // Asked FROM Codex: the plugin/trust rows are Codex's own detail, and detail only prints in
        // the section belonging to the agent that asked.
        audience: "codex",
        configPath: join(dir, "config.json"),      // absent → the pairing lines are irrelevant here
        lastSendPath: join(dir, "last-send"),
        sessionsDir: join(dir, "sessions"),
        watchdogPidPath: join(dir, "watchdog.pid"),
        codexConfigPath,
        codexHooksPath,
        codexSessionsDir: join(dir, "codex-sessions"),
        claudeProjectsDir: join(dir, "claude-projects"),
        lastHookCodexPath: join(dir, "lh-codex"),
        lastHookClaudePath: join(dir, "lh-claude"),
        lastHookOpencodePath: join(dir, "lh-opencode"),
        opencodeStubPaths: [join(dir, "absent-stub.js")],
        noHoldPath: join(dir, "no-hold"),
        codexAppServerAvailable: async () => false,
        isAlive: () => false,
        now: () => 0,
      });
      return lines;
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  }
  /** The Codex section's Plugin row, minus its label column. */
  const pluginLine = (lines: string[]): string => lines.find((l) => l.startsWith("  Plugin"))!.slice(14);

  test("reports whether the responder-backed Codex Plan bridge is actually available", async () => {
    const dir = await mkdtemp(join(tmpdir(), "cc-status-bridge-"));
    try {
      for (const available of [false, true]) {
        const lines: string[] = [];
        await statusCmd({
          print: (line) => lines.push(line), audience: "codex",
          configPath: join(dir, "config.json"), codexConfigPath: join(dir, "config.toml"),
          codexHooksPath: join(dir, "hooks.json"), noHoldPath: join(dir, "no-hold"),
          codexAppServerAvailable: async () => available,
        });
        // A capability, not a fault: it is a row in Codex's own section and never a warning, because a
        // perfectly healthy plugin can simply have no daemon running.
        const bridge = lines.find((line) => line.startsWith("  Plan"));
        expect(bridge).toContain(available ? "answerable from your phone" : "answered here");
      }
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  test("statusCmd always returns exit code 0 (not-paired/absent is information, not an error)", async () => {
    const dir = await mkdtemp(join(tmpdir(), "cc-status-exit-"));
    const code = await statusCmd({ print: () => {}, configPath: join(dir, "config.json"),
      codexConfigPath: join(dir, "config.toml"), codexHooksPath: join(dir, "hooks.json") });
    await rm(dir, { recursive: true, force: true });
    expect(code).toBe(0);
  });

  test("nothing installed → `not installed`", async () => {
    expect(pluginLine(await runStatus({}))).toBe("not installed");
  });

  test("installed + all 10 hooks trusted → `installed, trusted (10/10)`", async () => {
    expect(pluginLine(await runStatus({ configToml: cfgToml({ enabled: true, trusted: 10 }) })))
      .toBe("installed, trusted (10/10)");
  });

  // An install from before NOM-67 trusted seven; the three new hooks are skipped by Codex until the
  // user re-opens /hooks, and the readout has to say so rather than claim a full house.
  test("an upgraded install that trusted the old seven reads 7/10", async () => {
    expect(pluginLine(await runStatus({ configToml: cfgToml({ enabled: true, trusted: 7 }) })))
      .toBe("installed, trusted (7/10)");
  });

  test("installed + a partial N trusted → `installed, trusted (N/10)`", async () => {
    expect(pluginLine(await runStatus({ configToml: cfgToml({ trusted: 3 }) })))
      .toBe("installed, trusted (3/10)");
  });

  test("installed but no hooks trusted yet → the row says so AND it becomes a problem with a fix", async () => {
    const lines = await runStatus({ configToml: cfgToml({ enabled: true, trusted: 0 }) });
    expect(pluginLine(lines)).toBe("installed, hooks NOT trusted");
    // Untrusted hooks mean Codex sessions never reach the phone at all — that is a fault, not a state,
    // so it earns a `!` line and the command that fixes it rather than a parenthetical.
    expect(lines.some((l) => l.includes("! Codex has not trust-reviewed Nomo's hooks"))).toBe(true);
    expect(lines.some((l) => l.includes("→ in Codex run /hooks and trust the Nomo entries"))).toBe(true);
  });

  test("installed but explicitly disabled → `installed, disabled` AND a problem with a fix", async () => {
    const lines = await runStatus({ configToml: cfgToml({ enabled: false, trusted: 7 }) });
    expect(pluginLine(lines)).toBe("installed, disabled");
    expect(lines.some((l) => l.includes("! The Nomo plugin is switched off in Codex"))).toBe(true);
  });

  test("legacy hooks.json only (no native plugin) → `legacy hooks.json (N events)` + migrate hint", async () => {
    const lines = await runStatus({ hooksJson: legacyHooks(6) });
    expect(pluginLine(lines)).toBe("legacy hooks.json (6 events)");
    expect(lines.some((l) => l.includes("the native Nomo plugin is the supported path now"))).toBe(true);
  });

  test("overlap (native enabled+trusted AND legacy) → trusted line + a double-fire WARNING naming codex-status.mjs", async () => {
    const lines = await runStatus({ configToml: cfgToml({ enabled: true, trusted: 10 }), hooksJson: legacyHooks(6) });
    expect(pluginLine(lines)).toBe("installed, trusted (10/10)");
    const warn = lines.find((l) => l.includes("every Codex event is sent twice"));
    expect(warn).toContain("6 legacy Nomo event");
    expect(lines.some((l) => l.includes("codex-status.mjs"))).toBe(true);
    // No spurious "migrate" hint when the native plugin is present.
    expect(lines.some((l) => l.includes("the supported path now"))).toBe(false);
  });

  // Auto-discovery double-fire (D7.2): Codex auto-discovers the CLAUDE plugin (nomo-cc) and, when its
  // hooks.json hooks are ALSO trusted in Codex's config.toml, runs BOTH plugins on every Codex event.
  const ccWarn = (lines: string[]): string | undefined =>
    lines.find((l) => l.includes("! Also runs the Claude Code plugin's hooks on every Codex event"));

  test("both nomo AND nomo-cc trusted in Codex → auto-discovery double-fire WARNING + untrust hint", async () => {
    const lines = await runStatus({ configToml: cfgToml({ enabled: true, trusted: 7, ccTrusted: 6 }) });
    const warn = ccWarn(lines);
    expect(warn).toBeDefined();
    expect(warn).toContain("double the work, no benefit");
    // Every problem line sits in the value column and is immediately followed by its `→` fix.
    expect(warn!.startsWith(" ".repeat(14) + "!")).toBe(true);
    const hint = lines[lines.indexOf(warn!) + 1]!;
    expect(hint).toBe(" ".repeat(14) + "→ in Codex run /hooks and untrust the `nomo-cc@nomo` entries");
  });

  test("only the native nomo trusted (no nomo-cc) → NO auto-discovery warning", async () => {
    const lines = await runStatus({ configToml: cfgToml({ enabled: true, trusted: 7 }) });
    expect(ccWarn(lines)).toBeUndefined();
  });

  test("only nomo-cc trusted in Codex (no native nomo entries) → NO auto-discovery warning", async () => {
    const lines = await runStatus({ configToml: cfgToml({ installed: false, ccTrusted: 6 }) });
    expect(ccWarn(lines)).toBeUndefined();
  });
});

// --- "hooks not firing" detector (Codex #16430/#30835) -----------------------------------------
//
// A paired machine with RECENT session activity but a last-hook stamp that's absent or badly lagging
// the newest session means the agent's plugin-bundled hooks are silently not firing. hooksAppearStale
// is the pure decision rule; the statusCmd cases exercise the end-to-end warning render + the gates.
describe("the LAN readout (parseLanTrace + renderLanTrace)", () => {
  const NOW = 1_000_000_000;
  const line = (o: object) => JSON.stringify({ ts: NOW, pid: 1, event: "lan", ...o });

  test("a machine with no LAN history prints NOTHING — LAN is opt-in and off by default", () => {
    expect(renderLanTrace(parseLanTrace(""), NOW)).toEqual([]);
    // other events in the same file must not conjure a section
    expect(renderLanTrace(parseLanTrace(JSON.stringify({ ts: NOW, event: "hold-prune" })), NOW)).toEqual([]);
  });

  test("newest line of each kind wins, and a torn/foreign line never breaks the read", () => {
    const raw = [
      "{ this is a torn line",
      line({ result: "bound", port: 1111, lid: "aaaaaaaa-old", ts: NOW - 60_000 }),
      JSON.stringify({ ts: NOW - 5_000, pid: 1, event: "lan", result: "bound", port: 2222, lid: "bbbbbbbb-new" }),
      JSON.stringify({ ts: NOW - 1_000, pid: 1, event: "focus", result: "ok" }),
    ].join("\n");
    const s = parseLanTrace(raw);
    expect(s.bound?.port).toBe(2222);
    expect(s.bound?.lid).toBe("bbbbbbbb-new");
  });

  test("THE headline number: the phone's own arrival, stamped by this Mac", () => {
    const raw = [
      JSON.stringify({ ts: NOW - 90_000, pid: 1, event: "lan", result: "bound", port: 5000, lid: "abcdefgh-1" }),
      JSON.stringify({ ts: NOW - 40_000, pid: 1, event: "lan", result: "hint", hosts: 2 }),
      JSON.stringify({ ts: NOW - 10_000, pid: 1, event: "lan", result: "ok", op: "ping" }),
    ].join("\n");
    const out = renderLanTrace(parseLanTrace(raw), NOW);
    expect(out[0]).toContain("listening on port 5000");
    expect(out[1]).toContain("phone last reached this Mac");
    expect(out[1]).toContain("(ping)");
    expect(out[2]).toContain("address last advertised");
    expect(out[2]).toContain("2 interfaces");
  });

  test("advertised but never reached is called out — that is the leg-splitting case", () => {
    const raw = [
      JSON.stringify({ ts: NOW - 90_000, pid: 1, event: "lan", result: "bound", port: 5000, lid: "abcdefgh-1" }),
      JSON.stringify({ ts: NOW - 40_000, pid: 1, event: "lan", result: "hint", hosts: 1 }),
    ].join("\n");
    const out = renderLanTrace(parseLanTrace(raw), NOW);
    expect(out.some((l) => l.includes("NEVER reached this Mac"))).toBe(true);
    expect(out.some((l) => l.includes("1 interface") && !l.includes("interfaces"))).toBe(true);
  });

  test("bound but never advertised names the actual cause: the hint has no request of its own", () => {
    const raw = JSON.stringify({ ts: NOW - 5_000, pid: 1, event: "lan", result: "bound", port: 5000, lid: "abcdefgh-1" });
    const out = renderLanTrace(parseLanTrace(raw), NOW);
    expect(out.some((l) => l.includes("NEVER advertised"))).toBe(true);
  });

  test("a bind failure reads as NOT listening, not as silence", () => {
    const raw = JSON.stringify({ ts: NOW - 5_000, pid: 1, event: "lan", result: "bind-failed", why: "no-port" });
    const out = renderLanTrace(parseLanTrace(raw), NOW);
    expect(out[0]).toContain("NOT listening");
    expect(out[0]).toContain("no-port");
  });

  test("a refusal surfaces ONLY while it is the latest word — a served request supersedes it", () => {
    const bound = JSON.stringify({ ts: NOW - 90_000, pid: 1, event: "lan", result: "bound", port: 5000, lid: "abcdefgh-1" });
    const rejected = [bound, JSON.stringify({ ts: NOW - 3_000, pid: 1, event: "lan", result: "reject", why: "bad-lid" })].join("\n");
    expect(renderLanTrace(parseLanTrace(rejected), NOW).some((l) => l.includes("REFUSED") && l.includes("bad-lid"))).toBe(true);
    const healed = [rejected, JSON.stringify({ ts: NOW - 1_000, pid: 1, event: "lan", result: "ok", op: "ping" })].join("\n");
    expect(renderLanTrace(parseLanTrace(healed), NOW).some((l) => l.includes("REFUSED"))).toBe(false);
  });
});

describe("hooksAppearStale (pure decision rule)", () => {
  const NOW = 1_000_000_000_000;
  const MIN = 60_000;
  const DAY = 24 * 60 * MIN;

  test("no session activity (mtime 0) → never warn", () => {
    expect(hooksAppearStale(NOW, 0, 0)).toBe(false);
    expect(hooksAppearStale(NOW, 0, NOW - DAY)).toBe(false);
  });
  test("recent activity but NO stamp → warn", () => {
    expect(hooksAppearStale(NOW, NOW - 5 * MIN, 0)).toBe(true);
  });
  test("stamp newer than (or equal to) the newest session → healthy", () => {
    expect(hooksAppearStale(NOW, NOW - 30 * MIN, NOW - MIN)).toBe(false);
    expect(hooksAppearStale(NOW, NOW - 30 * MIN, NOW - 30 * MIN)).toBe(false);
  });
  test("stamp within the 10-min grace of the newest session → healthy", () => {
    expect(hooksAppearStale(NOW, NOW - 2 * MIN, NOW - 11 * MIN)).toBe(false); // 9 min behind
  });
  test("stamp lagging the newest session by MORE than 10 min → warn", () => {
    expect(hooksAppearStale(NOW, NOW - 2 * MIN, NOW - 20 * MIN)).toBe(true); // 18 min behind
  });
  test("activity older than 7 days → too stale to judge, never warn", () => {
    expect(hooksAppearStale(NOW, NOW - 8 * DAY, 0)).toBe(false);
    expect(hooksAppearStale(NOW, NOW - 8 * DAY, NOW - 30 * DAY)).toBe(false);
  });
});

describe("statusCmd — hooks-not-firing warning", () => {
  const NOW = 1_700_000_000_000;
  const MIN = 60_000;

  // Build the temp scaffold: a paired config (unless paired:false), a codex sessions tree with one
  // nested rollout file, a claude projects tree with one nested transcript, and optional per-agent
  // stamp files — each aged relative to NOW. Returns the printed lines.
  async function run(opts: {
    /** Which agent asked. Undefined = the no-argument render (every agent in full). */
    audience?: "claude" | "codex" | "opencode";
    paired?: boolean;
    // Whether the native Codex plugin is installed+trusted in config.toml. Default true so the Codex
    // detector is eligible (its `enabled` gate keys off plugin.installed); set false to exercise the
    // "other agent's CLI, no Nomo plugin" false-positive-suppression case.
    codexInstalled?: boolean;
    codexSessionAgeMs?: number; claudeSessionAgeMs?: number;
    codexStampAgeMs?: number; claudeStampAgeMs?: number;
    freeModeAgeMs?: number;
    lastSendAgeMs?: number;
  }): Promise<string[]> {
    const dir = await mkdtemp(join(tmpdir(), "cc-hooksniff-"));
    try {
      const configPath = join(dir, "config.json");
      if (opts.paired !== false) {
        await writeFile(configPath, JSON.stringify({
          url: "https://w.example", pairingId: "pair1234", pcSecret: "s", e2eKeyB64: b64url(new Uint8Array(32).fill(3)),
        }));
      }
      const codexConfigPath = join(dir, "config.toml");
      if (opts.codexInstalled !== false) {
        // A native nomo plugin section + one trusted hook → parseCodexPluginState reports installed.
        await writeFile(codexConfigPath, `[plugins."nomo@nomo"]\n\n[hooks.state."nomo@nomo:hooks/codex-hooks.json#h0"]\ntrusted_hash = "d0"\n`);
      }
      const codexSessionsDir = join(dir, "codex", "sessions");
      const claudeProjectsDir = join(dir, "claude", "projects");
      const lastHookCodexPath = join(dir, "last-hook-codex");
      const lastHookClaudePath = join(dir, "last-hook-claude");

      if (opts.codexSessionAgeMs !== undefined) {
        const p = join(codexSessionsDir, "2026", "07", "08", "rollout-2026-07-08T00-00-00-abc.jsonl");
        await mkdir(join(codexSessionsDir, "2026", "07", "08"), { recursive: true });
        await writeFile(p, "{}\n");
        const t = (NOW - opts.codexSessionAgeMs) / 1000;
        await utimes(p, t, t);
      }
      if (opts.claudeSessionAgeMs !== undefined) {
        const p = join(claudeProjectsDir, "-x-proj", "sess.jsonl");
        await mkdir(join(claudeProjectsDir, "-x-proj"), { recursive: true });
        await writeFile(p, "{}\n");
        const t = (NOW - opts.claudeSessionAgeMs) / 1000;
        await utimes(p, t, t);
      }
      if (opts.codexStampAgeMs !== undefined) await writeFile(lastHookCodexPath, String(NOW - opts.codexStampAgeMs));
      if (opts.claudeStampAgeMs !== undefined) await writeFile(lastHookClaudePath, String(NOW - opts.claudeStampAgeMs));
      if (opts.freeModeAgeMs !== undefined) await writeFile(join(dir, "free-mode"), String(NOW - opts.freeModeAgeMs));
      if (opts.lastSendAgeMs !== undefined) await writeFile(join(dir, "last-send"), String(NOW - opts.lastSendAgeMs));

      const lines: string[] = [];
      await statusCmd({
        print: (l) => lines.push(l),
        audience: opts.audience,
        configPath,
        lastSendPath: join(dir, "last-send"),
        sessionsDir: join(dir, "sessions"),
        watchdogPidPath: join(dir, "watchdog.pid"),
        codexConfigPath,
        codexHooksPath: join(dir, "hooks.json"),
        codexSessionsDir, claudeProjectsDir, lastHookCodexPath, lastHookClaudePath,
        lastHookOpencodePath: join(dir, "last-hook-opencode"),
        opencodeStubPaths: [join(dir, "absent-stub.js")],
        noHoldPath: join(dir, "no-hold"),
        freeModePath: join(dir, "free-mode"),
        codexAppServerAvailable: async () => false,
        isAlive: () => false,
        now: () => NOW,
      });
      return lines;
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  }
  /** A hooks-not-firing verdict for `agent`. The ROW only says "NOT FIRING" (it has to survive the
   *  one-line collapsed view); the plain-English explanation and its fix live on the `!` line, which
   *  prints identically whether the agent is the subject or somebody else. */
  const warnedFor = (lines: string[], agent: "Codex" | "Claude"): boolean => {
    const name = agent === "Codex" ? "Codex" : "Claude Code";
    return lines.some((l) => l.includes(`! ${name} was active`) && l.includes("Nomo never heard about it"));
  };

  test("plan: a fresh free-mode marker prints Nomo Free and what Pro adds", async () => {
    const lines = await run({ freeModeAgeMs: 2 * MIN, lastSendAgeMs: 60 * MIN });
    const i = lines.findIndex((l) => l.startsWith("Plan"));
    expect(lines[i]).toBe(`${"Plan".padEnd(14)}Nomo Free — your streak, coding time and live status sync.`);
    expect(lines[i + 1]).toBe(`${" ".repeat(14)}Live sessions, the Dynamic Island and approvals come with Nomo Pro.`);
    expect(lines.some((l) => l.startsWith("Free mode"))).toBe(false);
  });

  test("plan: no marker + a delivered event (the server's last answer was Pro) prints Nomo Pro", async () => {
    const plan = (await run({ lastSendAgeMs: 5 * MIN })).filter((l) => l.startsWith("Plan"));
    expect(plan).toEqual([`${"Plan".padEnd(14)}Nomo Pro`]);
  });

  test("plan: unknown prints no row — just paired (no signal), or an expired marker (absence is not proof of Pro)", async () => {
    const plan = (lines: string[]) => lines.find((l) => l.startsWith("Plan"));
    expect(plan(await run({}))).toBeUndefined();
    expect(plan(await run({ freeModeAgeMs: 16 * MIN }))).toBeUndefined();
    expect(plan(await run({ freeModeAgeMs: 16 * MIN, lastSendAgeMs: 5 * MIN }))).toBeUndefined();
    expect(plan(await run({ paired: false, lastSendAgeMs: 5 * MIN }))).toBeUndefined();
  });

  test("free mode: the Approvals row says prompts stay in the terminal (holds are skipped)", async () => {
    const approvals = (lines: string[]) => lines.find((l) => l.startsWith("Approvals"));
    expect(approvals(await run({ freeModeAgeMs: 2 * MIN })))
      .toBe(`${"Approvals".padEnd(14)}off — free pairing, prompts stay in this terminal`);
    expect(approvals(await run({}))).toBe(`${"Approvals".padEnd(14)}on — permission prompts are held and sent to your phone`);
  });

  test("recent codex rollout + NO stamp → codex hooks-not-firing warning with the #16430/#30835 hint", async () => {
    const lines = await run({ codexSessionAgeMs: 3 * MIN });
    expect(warnedFor(lines, "Codex")).toBe(true);
    expect(lines.some((l) => l.includes("#16430") && l.includes("#30835"))).toBe(true);
    expect(lines.some((l) => l.includes("/hooks"))).toBe(true);
  });

  test("recent codex rollout + FRESH stamp → no warning (healthy)", async () => {
    const lines = await run({ codexSessionAgeMs: 3 * MIN, codexStampAgeMs: 2 * MIN });
    expect(warnedFor(lines, "Codex")).toBe(false);
  });

  test("codex rollout is old (>7d) → no warning even with no stamp", async () => {
    const lines = await run({ codexSessionAgeMs: 8 * 24 * 60 * MIN });
    expect(warnedFor(lines, "Codex")).toBe(false);
  });

  test("not paired → no warning even with recent activity and no stamp", async () => {
    const lines = await run({ paired: false, codexSessionAgeMs: 3 * MIN });
    expect(warnedFor(lines, "Codex")).toBe(false);
  });

  test("no sessions dir at all → no warning", async () => {
    const lines = await run({});
    expect(warnedFor(lines, "Codex")).toBe(false);
    expect(warnedFor(lines, "Claude")).toBe(false);
  });

  test("recent claude transcript + stamp lagging by >10min → claude warning with the /plugin hint", async () => {
    const lines = await run({ claudeSessionAgeMs: 2 * MIN, claudeStampAgeMs: 20 * MIN });
    expect(warnedFor(lines, "Claude")).toBe(true);
    expect(lines.some((l) => l.includes("/plugin"))).toBe(true);
  });

  test("stamp within 10-min grace of the newest transcript → healthy", async () => {
    const lines = await run({ claudeSessionAgeMs: 2 * MIN, claudeStampAgeMs: 9 * MIN });
    expect(warnedFor(lines, "Claude")).toBe(false);
  });

  // --- Fix B: false-positive suppression when the OTHER agent's CLI runs without the Nomo plugin ---

  test("codex NOT installed + recent rollouts, no stamp → NO warning (plain-Codex user)", async () => {
    // A paired user running plain Codex (no native plugin) leaves fresh rollouts but no stamp — the old
    // detector cried wolf; now the Codex check is gated on plugin.installed, so it stays quiet.
    const lines = await run({ codexInstalled: false, codexSessionAgeMs: 3 * MIN });
    expect(warnedFor(lines, "Codex")).toBe(false);
  });

  test("codex installed+trusted + recent rollouts, no stamp → STILL warns (#16430 silent-hooks case)", async () => {
    // The whole point of the detector: an installed-but-silent plugin (no stamp despite activity).
    const lines = await run({ codexInstalled: true, codexSessionAgeMs: 3 * MIN });
    expect(warnedFor(lines, "Codex")).toBe(true);
  });

  test("claude recent transcripts + NO stamp ever → NO warning (indistinguishable from not-installed)", async () => {
    // No claude stamp is indistinguishable from "the Nomo plugin isn't installed in Claude Code", so
    // the Claude check only warns when a stamp EXISTS but lags — never on a never-written stamp.
    const lines = await run({ claudeSessionAgeMs: 3 * MIN });
    expect(warnedFor(lines, "Claude")).toBe(false);
  });

  test("claude stamp EXISTS but lags the newest transcript by >10min → STILL warns (preserved true-positive)", async () => {
    const lines = await run({ claudeSessionAgeMs: 2 * MIN, claudeStampAgeMs: 20 * MIN });
    expect(warnedFor(lines, "Claude")).toBe(true);
  });

  test("claude ASKED and has never stamped → NOW warns (the caller's plugin is installed by definition)", async () => {
    // The old gate stayed silent here because a never-written Claude stamp is indistinguishable from
    // "the Nomo plugin isn't installed in Claude Code". That ambiguity vanishes the moment Claude Code
    // is the agent invoking this command — the command only exists as a slash command the plugin
    // ships — so the caller's own agent is always judged, and this true positive stops being invisible.
    const lines = await run({ audience: "claude", claudeSessionAgeMs: 3 * MIN });
    expect(warnedFor(lines, "Claude")).toBe(true);
    // Somebody else's Claude, same disk state, still keeps the old gate.
    expect(warnedFor(await run({ audience: "codex", claudeSessionAgeMs: 3 * MIN }), "Claude")).toBe(false);
  });
});

// --- runHook writes the per-agent hook-liveness stamp ------------------------------------------
//
// The stamp is what the detector above reads. runHook must rewrite <CC_DIR>/last-hook-<agent> on
// every invocation, BEFORE the pairing gate — so it lands even for a run whose POST fails. Spawns the
// REAL claude entry with a temp HOME (the faithful way to exercise the stdin-driven hook) and asserts
// the stamp exists with a fresh epoch-ms value, for both a claude and a turn_id-restamped-codex run.
describe("runHook per-agent hook-liveness stamp", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");

  async function runAndReadStamp(payload: Record<string, unknown>): Promise<{ claude?: number; codex?: number }> {
    const home = await mkdtemp(join(tmpdir(), "cc-hook-stamp-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url: "http://127.0.0.1:9", pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      const proc = spawnTestProcess({
        cmd: ["bun", entry],
        env: isolatedTestEnv(home),
        stdin: Buffer.from(JSON.stringify(payload)),
        stdout: "ignore", stderr: "ignore",
      });
      await proc.exited;
      const read = async (agent: string): Promise<number | undefined> => {
        try { return Number.parseInt((await readFile(join(ccDir, `last-hook-${agent}`), "utf8")).trim(), 10); }
        catch { return undefined; }
      };
      return { claude: await read("claude"), codex: await read("codex") };
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }

  test("a claude run stamps last-hook-claude (and not last-hook-codex)", async () => {
    const before = Date.now();
    const { claude, codex } = await runAndReadStamp({
      session_id: "stamp-claude", hook_event_name: "PreToolUse", tool_name: "Edit",
      cwd: "/x/api-status", transcript_path: "",
    });
    expect(claude).toBeGreaterThanOrEqual(before);
    expect(codex).toBeUndefined();
  }, 20000);

  test("a turn_id (codex) run stamps last-hook-codex (agent resolved from the payload)", async () => {
    const before = Date.now();
    const { claude, codex } = await runAndReadStamp({
      session_id: "stamp-codex", hook_event_name: "PreToolUse", tool_name: "apply_patch",
      cwd: "/x/api-status", turn_id: "t1", transcript_path: "",
    });
    expect(codex).toBeGreaterThanOrEqual(before);
    expect(claude).toBeUndefined();
  }, 20000);
});

// --- runHook turn_id sniff (D7.2 Codex compat-layer misfire guard) -----------------------------
//
// Codex ≥0.142 auto-discovers installed Claude Code plugins and can run cc-status.mjs (the CLAUDE
// entry, runHook("claude")) inside a Codex session. runHook must notice the Codex-only `turn_id` on
// stdin and restamp the session as codex. This spawns the REAL claude entry with an isolated temp
// HOME, pipes a hook payload on stdin, and reads back the written session record (+ decrypts its
// blob) to confirm the agent stamp — the only faithful way to exercise the stdin-parse guard.
describe("runHook turn_id sniff (claude entry invoked inside a Codex session)", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");

  async function runClaudeEntry(payload: Record<string, unknown>, extraEnv: Record<string, string> = {}): Promise<{ agent?: string; blobAgent?: string; blobTitle?: string }> {
    const home = await mkdtemp(join(tmpdir(), "cc-hook-sniff-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      // A valid v2 config so the hook is live; url points at the discard port so the POST fails fast
      // (the session record is written BEFORE the fetch either way).
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url: "http://127.0.0.1:9", pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      // Rollout EVIDENCE for the payload's session id: since the internal-job ghost guard, a codex-
      // restamped run with a never-tracked id and no transcript content is only mirrored when its
      // rollout exists under $CODEX_HOME/sessions — so these synthetic sessions get an (empty)
      // rollout file whose FILENAME carries the id, under the temp HOME's ~/.codex tree.
      const day = join(home, ".codex", "sessions", "2026", "07", "09");
      await mkdir(day, { recursive: true });
      await writeFile(join(day, `rollout-2026-07-09T12-00-00-${String(payload.session_id)}.jsonl`), "");
      const codexShaped = (typeof payload.turn_id === "string" && payload.turn_id.length > 0) ||
        (typeof payload.transcript_path === "string" && payload.transcript_path.includes("/.codex/"));
      // New Codex rows are intentionally deferred until a real user prompt exists. These tests target
      // agent restamping/title resolution, so make their synthetic Codex invocation a first-prompt
      // hook; the rollout filename above remains the independent no-internal-job evidence.
      const effectivePayload = codexShaped
        ? { ...payload, hook_event_name: "UserPromptSubmit", prompt: "real ask" }
        : payload;

      const proc = spawnTestProcess({
        cmd: ["bun", entry],
        env: isolatedTestEnv(home, extraEnv),
        stdin: Buffer.from(JSON.stringify(effectivePayload)),
        stdout: "ignore",
        stderr: "ignore",
      });
      await proc.exited;

      const rec = JSON.parse(await readFile(join(ccDir, "sessions", `${payload.session_id}.json`), "utf8")) as { agent?: string; blob?: string };
      const blob = rec.blob ? ((await decryptBlob(rawKey, rec.blob)) as { agent?: string; title?: string }) : undefined;
      return { agent: rec.agent, blobAgent: blob?.agent, blobTitle: blob?.title };
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }

  test("stdin carrying a non-empty turn_id restamps the run agent codex (session record + blob)", async () => {
    const { agent, blobAgent } = await runClaudeEntry({
      session_id: "sniff-codex", hook_event_name: "PreToolUse", tool_name: "apply_patch",
      cwd: "/x/api-status", turn_id: "t1", transcript_path: "",
    });
    expect(agent).toBe("codex");
    expect(blobAgent).toBe("codex");
  }, 20000);

  test("stdin with NO turn_id stays claude (no agent key on the record or blob)", async () => {
    const { agent, blobAgent } = await runClaudeEntry({
      session_id: "sniff-claude", hook_event_name: "PreToolUse", tool_name: "Edit",
      cwd: "/x/api-status", transcript_path: "",
    });
    expect(agent).toBeUndefined();
    expect(blobAgent).toBeUndefined();
  }, 20000);

  // A CODEX-SHAPED payload (apply_patch tool + model/permission_mode extras) that arrives via the
  // claude entry WITHOUT a turn_id AND WITHOUT a codex transcript path (transcript_path: "") is NOT
  // restamped — NEITHER restamp signal fires, so it stays claude. This pins the conservative floor of
  // the guard: absent both a non-empty turn_id (Codex's per-turn events) and a "/.codex/" transcript
  // path (the session-scoped backstop exercised below), a run is never wrongly flipped to codex.
  test("a codex-shaped payload with NO turn_id and NO codex transcript path stays claude", async () => {
    const { agent, blobAgent } = await runClaudeEntry({
      session_id: "sniff-no-turnid", hook_event_name: "PreToolUse", tool_name: "apply_patch",
      cwd: "/x/api-status", model: "gpt-5-codex", permission_mode: "default", transcript_path: "",
    });
    expect(agent).toBeUndefined();
    expect(blobAgent).toBeUndefined();
  }, 20000);

  // The transcript-path backstop: session-scoped Codex events carry NO turn_id (observed in the wild
  // 2026-07-09 — such events flipped Codex sessions onto the Claude tab on the phone), but their
  // transcript_path still points under ~/.codex/sessions/. A claude-entry run whose payload has no
  // turn_id but a "/.codex/" transcript path IS restamped to codex (record + blob).
  test("no turn_id but a /.codex/ transcript path restamps the run agent codex", async () => {
    const { agent, blobAgent } = await runClaudeEntry({
      session_id: "sniff-codex-transcript", hook_event_name: "PreToolUse", tool_name: "apply_patch",
      cwd: "/x/api-status",
      transcript_path: "/Users/x/.codex/sessions/2026/07/09/rollout-2026-07-09T12-00-00-abcdef.jsonl",
    });
    expect(agent).toBe("codex");
    expect(blobAgent).toBe("codex");
  }, 20000);

  // The complement: a NORMAL Claude payload (no turn_id, transcript under ~/.claude/projects/) is
  // never restamped — the "/.claude/" path must not trip the "/.codex/" backstop.
  test("a normal Claude transcript path (~/.claude/projects) is never restamped", async () => {
    const { agent, blobAgent } = await runClaudeEntry({
      session_id: "sniff-claude-transcript", hook_event_name: "PreToolUse", tool_name: "Edit",
      cwd: "/x/api-status",
      transcript_path: "/Users/x/.claude/projects/-x-api-status/1234.jsonl",
    });
    expect(agent).toBeUndefined();
    expect(blobAgent).toBeUndefined();
  }, 20000);

  test("codex run picks up the session_index thread_name (PRIMARY title) end-to-end", async () => {
    // No transcript, but $CODEX_HOME/session_index.jsonl carries the clean thread_name — the whole
    // resolution chain runs in the spawned entry and the decrypted blob title is the index title.
    const codexHome = await mkdtemp(join(tmpdir(), "codex-home-e2e-"));
    try {
      const sid = "019e1d05-4cf4-7751-8c59-b9573047900e";
      await writeFile(join(codexHome, "session_index.jsonl"),
        JSON.stringify({ id: sid, thread_name: "Stock monitor automation", updated_at: "2026-05-12T16:29:14Z" }));
      // CODEX_HOME overrides the helper's ~/.codex rollout fixture, so this home needs its own
      // rollout evidence or the internal-job ghost guard would (correctly) defer the session.
      const day = join(codexHome, "sessions", "2026", "05", "12");
      await mkdir(day, { recursive: true });
      await writeFile(join(day, `rollout-2026-05-12T16-29-14-${sid}.jsonl`), "");
      const { blobAgent, blobTitle } = await runClaudeEntry({
        session_id: sid, hook_event_name: "PreToolUse", tool_name: "apply_patch",
        cwd: "/x/api-status", turn_id: "t1", transcript_path: "",
      }, { CODEX_HOME: codexHome });
      expect(blobAgent).toBe("codex");
      expect(blobTitle).toBe("Stock monitor automation");
    } finally {
      await rm(codexHome, { recursive: true, force: true });
    }
  }, 20000);
});

// --- Computer-use access heads-up (notify-only) -------------------------------------------------
//
// Claude Code's built-in computer-use access dialog cannot be answered by any hook, so the phone only
// NAMES what is asked. This drives the REAL claude entry through the three hooks that actually fire —
// PreToolUse, the permission_prompt Notification ~6-10 s later, PostToolUse — against ONE temp HOME,
// decrypting the record's blob after each, so the Notification's keep-the-detail wiring is exercised.
describe("computer-use request_access heads-up", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");
  const access = { apps: ["iPhone Mirroring", "Notes"], reason: "check the phone" };

  test("detail names the apps, encrypted in the blob; no apps → no detail", () => {
    expect(detailForHook("PreToolUse", "mcp__computer-use__request_access", access)).toBe("Use iPhone Mirroring, Notes");
    expect(detailForHook("PreToolUse", "mcp__computer-use__request_access", { apps: [] })).toBeUndefined();
    expect(detailForHook("PreToolUse", "mcp__computer-use__request_access", undefined)).toBeUndefined();
    const long = detailForHook("PreToolUse", "mcp__computer-use__request_access", { apps: Array(100).fill("App") })!;
    expect(Array.from(long)).toHaveLength(240);
    expect(long.endsWith("…")).toBe(true);
    expect(planOp("PreToolUse", { tool_name: "mcp__computer-use__request_access" }, false))
      .toEqual({ op: "update", prio: 1, status: "needsAttention" });
  });

  test("PreToolUse → needsAttention + apps; the permission Notification keeps them; PostToolUse → working", async () => {
    const home = await mkdtemp(join(tmpdir(), "cc-hook-cu-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url: "http://127.0.0.1:9", pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      const base = { session_id: "cu-access", cwd: "/x/api-status", transcript_path: "" };
      const run = async (payload: Record<string, unknown>) => {
        const proc = spawnTestProcess({
          cmd: ["bun", entry], env: isolatedTestEnv(home),
          stdin: Buffer.from(JSON.stringify({ ...base, ...payload })), stdout: "ignore", stderr: "ignore",
        });
        await proc.exited;
        const rec = JSON.parse(await readFile(join(ccDir, "sessions", "cu-access.json"), "utf8")) as { blob: string };
        return await decryptBlob(rawKey, rec.blob) as Record<string, unknown>;
      };
      const tool = { tool_name: "mcp__computer-use__request_access", tool_input: access };
      expect(await run({ hook_event_name: "PreToolUse", ...tool }))
        .toMatchObject({ status: "needsAttention", detail: "Use iPhone Mirroring, Notes" });
      expect(await run({ hook_event_name: "Notification", notification_type: "permission_prompt", message: "Claude needs your permission" }))
        .toMatchObject({ status: "needsAttention", detail: "Use iPhone Mirroring, Notes" });
      expect(await run({ hook_event_name: "PostToolUse", ...tool }))
        .toMatchObject({ status: "working", detail: "thinking" });
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }, 30000);
});

// --- runHook provisional reconcile (a real codex hook ends the watchdog's discovered provisional) --
//
// Codex fires no hook at session OPEN (openai/codex#15269), so the watchdog surfaces a live Codex TUI
// as a PROVISIONAL session keyed on the TUI pid. When the REAL codex hook finally fires, runHook must
// end + delete that provisional (matched by pid — the hook's process.ppid IS the TUI). This spawns the
// REAL codex entry with a temp HOME: the spawned bun's process.ppid is THIS test runner's pid, so a
// provisional keyed on `process.pid` is the reconcile's equality match. Deletion is GATED on a
// delivered (2xx) op:end POST: a scripted local server exercises the success path, and the discard
// port exercises the failure path — the file must SURVIVE a failed POST (it's the only retry handle;
// unconditional deletion orphaned a worker ghost row for hours, the codex-pid-40738 incident) while
// the real record, written BEFORE the reconcile, marks the survivor for the sweep backstop.
describe("runHook provisional reconcile (codex entry retires a matching provisional)", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "codex-status.ts");

  async function fileExists(p: string): Promise<boolean> {
    return readFile(p, "utf8").then(() => true, () => false);
  }

  /** A local server that 200s every POST, so the reconcile's op:end counts as delivered. */
  function startOkServer(): { url: string; close: () => void } {
    const server = Bun.serve({ port: 0, fetch: () => new Response("{}", { status: 200 }) });
    return { url: `http://127.0.0.1:${server.port}`, close: () => server.stop(true) };
  }

  async function runReconcile(provPid: number, url: string): Promise<{ provGone: boolean; realAgent?: string; home: string; ccDir: string; sessionsDir: string }> {
    const home = await mkdtemp(join(tmpdir(), "cc-reconcile-"));
    const ccDir = join(home, ".config", "cc-status");
    const sessionsDir = join(ccDir, "sessions");
    await mkdir(sessionsDir, { recursive: true });
    await writeFile(join(ccDir, "config.json"), JSON.stringify({
      url, pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
    }));
    const provFile = join(sessionsDir, `codex-pid-${provPid}.json`);
    await writeFile(provFile, JSON.stringify({
      pid: provPid, machine: "mac", label: "proj", ts: Date.now(),
      lastEvent: "sessionStart", op: "start", prio: 0, blob: "X", provisional: true, agent: "codex",
    }));
    // Rollout evidence for the real session (see the sniff helper's note): without it the internal-
    // job ghost guard would defer the never-tracked id before the provisional reconcile runs.
    const day = join(home, ".codex", "sessions", "2026", "07", "09");
    await mkdir(day, { recursive: true });
    await writeFile(join(day, "rollout-2026-07-09T12-00-00-real-codex-sess.jsonl"), "");
    const proc = spawnTestProcess({
      cmd: ["bun", entry],
      env: isolatedTestEnv(home),
      stdin: Buffer.from(JSON.stringify({
        session_id: "real-codex-sess", hook_event_name: "UserPromptSubmit", prompt: "real ask",
        cwd: "/x/api-status", turn_id: "t1", transcript_path: "",
      })),
      stdout: "ignore", stderr: "ignore",
    });
    await proc.exited;
    const provGone = !(await fileExists(provFile));
    let realAgent: string | undefined;
    try {
      realAgent = (JSON.parse(await readFile(join(sessionsDir, "real-codex-sess.json"), "utf8")) as { agent?: string }).agent;
    } catch { /* no real record */ }
    return { provGone, realAgent, home, ccDir, sessionsDir };
  }

  test("a matching provisional is ended + deleted on a DELIVERED (2xx) op:end; the real session is tracked", async () => {
    // The spawned entry's process.ppid is this runner's pid, so a provisional keyed on it matches.
    const srv = startOkServer();
    const { provGone, realAgent, home } = await runReconcile(process.pid, srv.url);
    try {
      expect(provGone).toBe(true);
      expect(realAgent).toBe("codex");
    } finally {
      srv.close();
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("a FAILED op:end POST leaves the provisional file (the retry handle) and the sweep backstop can retire it", async () => {
    // The discard port fails every POST fast. The provisional must SURVIVE — deleting it would strand
    // the worker's ghost row with nothing left to retry from (the codex-pid-40738 incident) — and the
    // real record (written BEFORE the reconcile runs) must already exist, so the surviving provisional
    // is exactly what reconcileProvisionalsSweep's covered-by-real matcher retries within a sweep.
    const { provGone, realAgent, home, ccDir, sessionsDir } = await runReconcile(process.pid, "http://127.0.0.1:9");
    try {
      expect(provGone).toBe(false); // the retry handle survives the failed POST
      expect(realAgent).toBe("codex"); // reordering kept the normal path: the real session is tracked
      // The survivor is "covered by real" → the watchdog sweep matches it…
      const entries: { sessionId: string; rec: SessionRecord }[] = [];
      for (const f of await readdir(sessionsDir)) {
        if (f.endsWith(".json")) entries.push({ sessionId: basename(f, ".json"), rec: JSON.parse(await readFile(join(sessionsDir, f), "utf8")) as SessionRecord });
      }
      expect(provisionalsCoveredByReal(entries)).toEqual([`codex-pid-${process.pid}`]);
      // …and a delivered retry retires it: end POSTed, file deleted.
      const config = parseConfig(await readFile(join(ccDir, "config.json"), "utf8"))!;
      const posted: string[] = [];
      await reconcileProvisionalsSweep(config, {
        post: async (body: object) => { posted.push((body as { sessionId: string }).sessionId); return "delivered"; },
        readEntries: async () => entries,
        deleteRecord: (sessionId: string) => unlink(join(sessionsDir, `${sessionId}.json`)),
      });
      expect(posted).toEqual([`codex-pid-${process.pid}`]);
      expect(await fileExists(join(sessionsDir, `codex-pid-${process.pid}.json`))).toBe(false);
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("a NON-matching provisional (unrelated pid) is left untouched", async () => {
    // 999_999 is neither the child's ppid nor any of its ancestors → no reconcile.
    const srv = startOkServer();
    const provFileName = `codex-pid-999999.json`;
    const { home, sessionsDir } = await runReconcile(999_999, srv.url);
    try {
      expect(await fileExists(join(sessionsDir, provFileName))).toBe(true);
    } finally {
      srv.close();
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);
});

// --- runHook startedAt precedence (hook.ts: `cachedStart ?? transcriptStartMs`) -------------
//
// The envelope's startedAt — and the sessionStartedAt written back into the record — resolves as
// `cachedStart ?? transcriptStartMs(head)`: a record that ALREADY cached a start wins over the
// transcript head (so the start survives the transcript later vanishing and is never re-parsed), and
// with no cache the transcript head's first timestamp is used. This spawns the REAL claude entry and
// reads back the written record's sessionStartedAt — the faithful way to exercise runHook's resolution
// (the blob doesn't carry startedAt, but trackSession persists the resolved value into the record).
describe("runHook startedAt precedence (cached record start wins over the transcript head)", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");
  const transcriptHeadTs = Date.parse("2026-07-07T16:15:00.000Z"); // the transcript's head timestamp

  async function runWithStart(opts: { cachedStart?: number }): Promise<number | undefined> {
    const home = await mkdtemp(join(tmpdir(), "cc-hook-start-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      // A live v2 config so the hook runs; the POST fails fast against the discard port (127.0.0.1:9),
      // but the record — carrying the resolved sessionStartedAt — is written BEFORE the fetch.
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url: "http://127.0.0.1:9", pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      const sid = "start-precedence";
      // A transcript whose head timestamp DIFFERS from any cached start, so the winner is unambiguous.
      const transcriptPath = join(home, "transcript.jsonl");
      await writeFile(transcriptPath, JSON.stringify({ type: "user", timestamp: "2026-07-07T16:15:00.000Z" }));
      // Optionally pre-seed a record carrying a cached sessionStartedAt (as an earlier hook would have).
      if (opts.cachedStart !== undefined) {
        await writeFile(join(ccDir, "sessions", `${sid}.json`), JSON.stringify({
          pid: process.ppid, machine: "m", label: "l", ts: Date.now(), sessionStartedAt: opts.cachedStart,
        }));
      }

      const proc = spawnTestProcess({
        cmd: ["bun", entry],
        env: isolatedTestEnv(home),
        stdin: Buffer.from(JSON.stringify({
          session_id: sid, hook_event_name: "PreToolUse", tool_name: "Edit",
          cwd: "/x/api-status", transcript_path: transcriptPath,
        })),
        stdout: "ignore",
        stderr: "ignore",
      });
      await proc.exited;

      const rec = JSON.parse(await readFile(join(ccDir, "sessions", `${sid}.json`), "utf8")) as { sessionStartedAt?: number };
      return rec.sessionStartedAt;
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }

  test("a cached sessionStartedAt on the record WINS over the transcript head timestamp", async () => {
    // cachedStart differs from the transcript head, so a cached-wins result is unambiguous.
    expect(await runWithStart({ cachedStart: 111_000 })).toBe(111_000);
  }, 20000);

  test("with no cached start, it falls back to the transcript head's first timestamp", async () => {
    expect(await runWithStart({})).toBe(transcriptHeadTs);
  }, 20000);
});

// --- runHook label pinning (first-seen cwd wins over the event's live cwd) --------------------
//
// hook.ts resolves `label = existingRecord.label ?? basename(input.cwd)`: once a session record holds
// a label, every later hook reuses it verbatim — a mid-session `cd` must not silently rename the phone
// row / island folder chip (observed live: "api-status" → "server"). This spawns the REAL claude entry
// and reads back the record the run rewrote, the same faithful harness as the startedAt suite above.
describe("runHook label pinning (a mid-session cd must not rename the session)", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");

  async function runWithCwd(opts: { seededLabel?: string; cwd: string }): Promise<string | undefined> {
    const home = await mkdtemp(join(tmpdir(), "cc-hook-label-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url: "http://127.0.0.1:9", pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      const sid = "label-pinning";
      // Optionally pre-seed a record carrying the FIRST-SEEN label, as the session's first hook would have.
      if (opts.seededLabel !== undefined) {
        await writeFile(join(ccDir, "sessions", `${sid}.json`), JSON.stringify({
          pid: process.ppid, machine: "m", label: opts.seededLabel, ts: Date.now(),
        }));
      }
      const proc = spawnTestProcess({
        cmd: ["bun", entry],
        env: isolatedTestEnv(home),
        stdin: Buffer.from(JSON.stringify({
          session_id: sid, hook_event_name: "PreToolUse", tool_name: "Edit",
          cwd: opts.cwd, transcript_path: "",
        })),
        stdout: "ignore",
        stderr: "ignore",
      });
      await proc.exited;
      return (JSON.parse(await readFile(join(ccDir, "sessions", `${sid}.json`), "utf8")) as { label?: string }).label;
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }

  test("a record's existing label WINS over a later event's changed cwd (the `cd server` repro)", async () => {
    expect(await runWithCwd({ seededLabel: "api-status", cwd: "/Users/x/api-status/server" })).toBe("api-status");
  }, 20000);

  test("with no record yet, the first event stamps the label from its cwd (unchanged first-event behavior)", async () => {
    expect(await runWithCwd({ cwd: "/Users/x/api-status/server" })).toBe("server");
  }, 20000);
});

// --- runHook awaitingPrompt (the "session opened, no prompt yet" marker) -----------------------
//
// Claude Code has no idle hook: a SessionStart maps to "working" and only a Stop (which needs a turn) or
// a SessionEnd retracts it, so a session resumed and left at the empty prompt showed "Running" until the
// watchdog's 30-min idle reap. The hook stamps `awaitingPrompt` on a non-compact SessionStart and every
// other hook's whole-record rewrite drops it; a source:"compact" SessionStart fires MID-turn and must
// carry the previous value through untouched. Same faithful spawn-the-real-entry harness as above.
describe("runHook awaitingPrompt (set by SessionStart, cleared by any other hook, preserved by compact)", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");
  const sid = "awaiting-prompt";

  /** Runs each hook payload in order in ONE home and returns the record as it stood after each. */
  async function runHooks(hooks: Record<string, unknown>[], seed?: Record<string, unknown>): Promise<SessionRecord[]> {
    const home = await mkdtemp(join(tmpdir(), "cc-hook-awaiting-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url: "http://127.0.0.1:9", pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      const recordPath = join(ccDir, "sessions", `${sid}.json`);
      if (seed) await writeFile(recordPath, JSON.stringify({ pid: process.ppid, machine: "m", label: "l", ts: Date.now(), ...seed }));
      const out: SessionRecord[] = [];
      for (const hook of hooks) {
        const proc = spawnTestProcess({
          cmd: ["bun", entry],
          env: isolatedTestEnv(home),
          stdin: Buffer.from(JSON.stringify({ session_id: sid, cwd: "/x/api-status", transcript_path: "", ...hook })),
          stdout: "ignore",
          stderr: "ignore",
        });
        await proc.exited;
        out.push(JSON.parse(await readFile(recordPath, "utf8")) as SessionRecord);
      }
      return out;
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }

  const resume = { hook_event_name: "SessionStart", source: "resume" };
  const compact = { hook_event_name: "SessionStart", source: "compact" };

  test("a resume SessionStart sets the marker", async () => {
    const [rec] = await runHooks([resume]);
    expect(rec).toMatchObject({ lastEvent: "sessionStart", op: "start", awaitingPrompt: true });
  }, 20000);

  for (const next of [
    { hook_event_name: "UserPromptSubmit", prompt: "hi" },
    { hook_event_name: "PreToolUse", tool_name: "Edit" },
    { hook_event_name: "Stop" },
  ]) {
    test(`${next.hook_event_name} after the SessionStart clears it`, async () => {
      const [start, after] = await runHooks([resume, next]);
      expect(start.awaitingPrompt).toBe(true);
      expect("awaitingPrompt" in after).toBe(false);
    }, 20000);
  }

  test("a resume over a DONE record still sets it, though lastEvent reads working (not sessionStart)", async () => {
    const [rec] = await runHooks([resume], { lastEvent: "done", op: "done", sentDone: true });
    expect(rec).toMatchObject({ lastEvent: "working", op: "update", awaitingPrompt: true });
  }, 20000);

  // The marker may only ever describe a session that is NOT in a turn. A SessionStart landing on a
  // record that is live-working (a second `claude --resume <same id>`, a mid-turn auto-compact) must
  // not mark it, or the short reap could finish a real turn during a hook-quiet stretch.
  test("a resume over a LIVE working record leaves it unset", async () => {
    const [rec] = await runHooks([resume], { lastEvent: "working", op: "update" });
    expect("awaitingPrompt" in rec).toBe(false);
  }, 20000);

  test("a compact SessionStart mid-turn (working record) leaves it unset", async () => {
    const [rec] = await runHooks([compact], { lastEvent: "working", op: "update" });
    expect("awaitingPrompt" in rec).toBe(false);
  }, 20000);

  test("a compact SessionStart over a DONE record (a /compact at the idle prompt) leaves the done row as it was", async () => {
    const [rec] = await runHooks([compact], { lastEvent: "done", op: "done", sentDone: true });
    expect(rec).toMatchObject({ lastEvent: "done", op: "done", sentDone: true });
    expect("awaitingPrompt" in rec).toBe(false);
  }, 20000);

  test("a compact SessionStart on a still-unprompted session (marker set) keeps it set", async () => {
    const [rec] = await runHooks([compact], { lastEvent: "sessionStart", op: "start", awaitingPrompt: true });
    expect(rec.awaitingPrompt).toBe(true);
  }, 20000);

  test("a compact SessionStart with NO record yet (plugin enabled mid-turn) leaves it unset", async () => {
    const [rec] = await runHooks([compact]);
    expect("awaitingPrompt" in rec).toBe(false);
  }, 20000);

  test("a daemon fork/replay SessionStart reusing its predecessor's row never marks it — even a done one", async () => {
    const predecessor = "11111111-2222-3333-4444-555555555555";
    const home = await mkdtemp(join(tmpdir(), "cc-hook-awaiting-fork-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url: "http://127.0.0.1:9", pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      const recordPath = join(ccDir, "sessions", `${predecessor}.json`);
      await writeFile(recordPath, JSON.stringify({
        pid: process.ppid, machine: "m", label: "l", ts: 1, lastEvent: "done", op: "done", sentDone: true,
      }));
      // The hook's PARENT must carry the daemon's argv (adapter.forkResumePredecessor reads process.ppid's
      // command line), so a tiny wrapper process stands in for that `claude --fork-session …` daemon.
      const wrapper = join(home, "daemon.mjs");
      await writeFile(wrapper, `
const [entry, encoded] = process.argv.slice(2);
const child = Bun.spawn({ cmd: ["bun", entry], env: process.env, stdin: Buffer.from(encoded, "base64"), stdout: "ignore", stderr: "ignore" });
await child.exited;
`);
      const payload = { session_id: "99999999-2222-3333-4444-555555555555", hook_event_name: "SessionStart", source: "resume", cwd: "/x/api-status", transcript_path: "" };
      const proc = spawnTestProcess({
        cmd: ["bun", wrapper, entry, Buffer.from(JSON.stringify(payload)).toString("base64"),
          "--fork-session", "--resume", `/x/${predecessor}.jsonl`, "--reply-on-resume"],
        env: isolatedTestEnv(home),
        stdout: "ignore",
        stderr: "ignore",
      });
      await proc.exited;
      const rec = JSON.parse(await readFile(recordPath, "utf8")) as SessionRecord;
      expect(rec.ts).toBeGreaterThan(1); // the alias path really rewrote the predecessor's row…
      expect("awaitingPrompt" in rec).toBe(false); // …without marking it
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);
});

// --- runHook gone-strike teardown (a revoked pairing must stop POSTing forever) -----------------
//
// The hook's POST path counts CONSECUTIVE "gone" responses (404 = pairing deleted, 410 = dormant-GC'd)
// in a `gone-strikes` marker next to last-send; at GONE_STRIKE_LIMIT (2) it tears the local pairing
// down exactly like the watchdog (removeRevokedConfig: config.json + last-send + gone-strikes). Any
// success or non-gone status resets the streak; 401/403/5xx never tear down. This spawns the REAL
// claude entry against a tiny local server whose per-request status is scripted, then inspects the
// on-disk config/marker — the faithful way to exercise the whole POST-response branch.
describe("runHook gone-strike teardown (revoked pairing stops POSTing forever)", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");

  // A server whose response status is driven by a scripted list: request i returns statuses[i],
  // clamping to the last entry once the list drains (so [404] answers every request 404, while
  // [404, 200] answers the 2nd+ requests 200). port:0 → an ephemeral port read back off `.port`.
  function startServer(statuses: number[]): { url: string; close: () => void } {
    let i = 0;
    const server = Bun.serve({
      port: 0,
      fetch() {
        const s = statuses[Math.min(i, statuses.length - 1)];
        i++;
        return new Response(s === 200 ? "{}" : "gone", { status: s });
      },
    });
    return { url: `http://127.0.0.1:${server.port}`, close: () => server.stop(true) };
  }

  async function setupHome(url: string): Promise<{ home: string; ccDir: string }> {
    const home = await mkdtemp(join(tmpdir(), "cc-hook-gone-"));
    const ccDir = join(home, ".config", "cc-status");
    await mkdir(join(ccDir, "sessions"), { recursive: true });
    // A live v2 config pointed at the scripted server. Pre-seed a live watchdog pidfile (this test
    // process) so the entry's ensureWatchdog() no-ops instead of spawning a detached poller.
    await writeFile(join(ccDir, "config.json"), JSON.stringify({
      url, pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
    }));
    return { home, ccDir };
  }

  async function runOnce(home: string, sid: string): Promise<void> {
    const proc = spawnTestProcess({
      cmd: ["bun", entry],
      env: isolatedTestEnv(home),
      stdin: Buffer.from(JSON.stringify({
        session_id: sid, hook_event_name: "PreToolUse", tool_name: "Edit",
        cwd: "/x/api-status", transcript_path: "",
      })),
      stdout: "ignore",
      stderr: "ignore",
    });
    await proc.exited;
  }

  async function fileExists(p: string): Promise<boolean> {
    try { await stat(p); return true; } catch { return false; }
  }

  test("two consecutive 404s tear the pairing down and clean the strikes marker", async () => {
    const srv = startServer([404]);
    const { home, ccDir } = await setupHome(srv.url);
    try {
      await runOnce(home, "gone-a");
      // First 404 = one strike: config kept, marker at 1.
      expect(await fileExists(join(ccDir, "config.json"))).toBe(true);
      expect(await readGoneStrikes("p", join(ccDir, "gone-strikes"))).toBe(1);

      await runOnce(home, "gone-b");
      // Second consecutive 404 hits the limit: config removed, strikes marker cleaned up.
      expect(await fileExists(join(ccDir, "config.json"))).toBe(false);
      expect(await fileExists(join(ccDir, "gone-strikes"))).toBe(false);
    } finally {
      srv.close();
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("a 404 then a 200 keeps the pairing and resets the strike counter", async () => {
    const srv = startServer([404, 200]);
    const { home, ccDir } = await setupHome(srv.url);
    try {
      await runOnce(home, "reset-a"); // 404 → one strike
      expect(await readGoneStrikes("p", join(ccDir, "gone-strikes"))).toBe(1);
      await runOnce(home, "reset-b"); // 200 → streak broken
      expect(await fileExists(join(ccDir, "config.json"))).toBe(true);
      expect(await fileExists(join(ccDir, "gone-strikes"))).toBe(false);
    } finally {
      srv.close();
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("two consecutive 410s tear the pairing down (the dormant-GC path, same as 404×2)", async () => {
    const srv = startServer([410]);
    const { home, ccDir } = await setupHome(srv.url);
    try {
      await runOnce(home, "gone410-a"); // first 410 = one strike
      expect(await fileExists(join(ccDir, "config.json"))).toBe(true);
      expect(await readGoneStrikes("p", join(ccDir, "gone-strikes"))).toBe(1);

      await runOnce(home, "gone410-b"); // second consecutive 410 hits the limit
      expect(await fileExists(join(ccDir, "config.json"))).toBe(false);
      expect(await fileExists(join(ccDir, "gone-strikes"))).toBe(false);
    } finally {
      srv.close();
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("a 5xx between two 404s resets the streak → no teardown", async () => {
    // 404 (strike 1) → 500 (transient: streak cleared) → 404 (strike 1 again, not 2) → pairing survives.
    const srv = startServer([404, 500, 404]);
    const { home, ccDir } = await setupHome(srv.url);
    try {
      await runOnce(home, "reset5xx-a"); // 404 → strike 1
      expect(await readGoneStrikes("p", join(ccDir, "gone-strikes"))).toBe(1);
      await runOnce(home, "reset5xx-b"); // 500 → streak broken, marker cleared
      expect(await fileExists(join(ccDir, "gone-strikes"))).toBe(false);
      await runOnce(home, "reset5xx-c"); // 404 → strike 1 again (NOT 2 → no teardown)
      expect(await fileExists(join(ccDir, "config.json"))).toBe(true);
      expect(await readGoneStrikes("p", join(ccDir, "gone-strikes"))).toBe(1);
    } finally {
      srv.close();
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("a single 410 counts one strike and keeps the pairing", async () => {
    const srv = startServer([410]);
    const { home, ccDir } = await setupHome(srv.url);
    try {
      await runOnce(home, "gone410");
      expect(await fileExists(join(ccDir, "config.json"))).toBe(true);
      expect(await readGoneStrikes("p", join(ccDir, "gone-strikes"))).toBe(1);
    } finally {
      srv.close();
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);

  test("401 never tears down, even repeated, and writes no strike marker", async () => {
    const srv = startServer([401]);
    const { home, ccDir } = await setupHome(srv.url);
    try {
      await runOnce(home, "auth-a");
      await runOnce(home, "auth-b");
      expect(await fileExists(join(ccDir, "config.json"))).toBe(true);
      expect(await fileExists(join(ccDir, "gone-strikes"))).toBe(false);
    } finally {
      srv.close();
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);
});

// --- runHook attentionKind reaches the RECORD, not just the wire (the LAN/worker render split) ----
//
// buildEnvelope derives `attentionKind:"userInput"` itself for a Codex PreToolUse request_user_input,
// but runHook used to hand trackSession its own LOCAL `attentionKind` variable — which only the Codex
// Plan-picker branch ever sets. So the commonest question there is went out labelled a question on the
// worker envelope and UNLABELLED on the session record, and lan-frames.ts (which rebuilds its frames
// from the record, never from the POST) rendered the very same prompt as a plain approval over LAN.
// This spawns the REAL codex entry against a capturing server so the wire envelope and the on-disk
// record are compared as the field sees them — a direct trackSessionAt call, which is how the record's
// own append-last test shipped green, cannot catch a caller passing the wrong argument.
describe("runHook attentionKind (the record caches what the envelope POSTed)", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const codexEntry = join(import.meta.dir, "codex-status.ts");

  /** A 200 server that records every POSTed envelope. */
  function startCapturingServer(): { url: string; posts: Array<Record<string, unknown>>; close: () => void } {
    const posts: Array<Record<string, unknown>> = [];
    const server = Bun.serve({
      port: 0,
      async fetch(request) {
        try { posts.push(await request.json() as Record<string, unknown>); } catch { /* non-JSON probe */ }
        return new Response("{}", { status: 200 });
      },
    });
    return { url: `http://127.0.0.1:${server.port}`, posts, close: () => server.stop(true) };
  }

  async function runCodexHook(input: Record<string, unknown>): Promise<{
    record: SessionRecord | undefined;
    envelope: Record<string, unknown> | undefined;
  }> {
    const srv = startCapturingServer();
    const home = await mkdtemp(join(tmpdir(), "cc-hook-attn-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url: srv.url, pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      // A real rollout with a user_message: without it the codex-promptless-rollout create guard
      // suppresses the session entirely and no event of any kind is produced.
      const rollout = join(home, "rollout.jsonl");
      await writeFile(rollout, [
        JSON.stringify({ type: "session_meta", payload: { id: input.session_id, source: "vscode" } }),
        JSON.stringify({ type: "event_msg", payload: { type: "user_message", message: "Ship it" } }),
      ].join("\n"));
      const proc = spawnTestProcess({
        cmd: ["bun", codexEntry],
        env: isolatedTestEnv(home),
        stdin: Buffer.from(JSON.stringify({ transcript_path: rollout, ...input })),
        stdout: "ignore",
        stderr: "ignore",
      });
      await proc.exited;
      const path = join(ccDir, "sessions", `${input.session_id as string}.json`);
      let record: SessionRecord | undefined;
      try { record = JSON.parse(await readFile(path, "utf8")) as SessionRecord; } catch { record = undefined; }
      // The event POST is the one carrying this session's op — a provisional reconcile can precede it.
      const envelope = srv.posts.find((post) => post.sessionId === input.session_id);
      return { record, envelope };
    } finally {
      srv.close();
      await rm(home, { recursive: true, force: true });
    }
  }

  test("a Codex request_user_input stamps attentionKind on BOTH the envelope and the record", async () => {
    const { record, envelope } = await runCodexHook({
      session_id: "attn-userinput", hook_event_name: "PreToolUse", tool_name: "request_user_input",
      cwd: "/x/api-status",
      tool_input: { questions: [{ id: "scope", header: "Scope", question: "Keep the API?" }] },
    });
    expect(envelope).toMatchObject({ op: "update", prio: 1, attentionKind: "userInput" });
    expect(record?.attentionKind).toBe("userInput");
    // The whole point: the two channels describe the same event with the same discriminator.
    expect(envelope?.attentionKind).toBe(record?.attentionKind);
  }, 20000);

  test("an ordinary Codex tool event leaves both the envelope and the record without one", async () => {
    const { record, envelope } = await runCodexHook({
      session_id: "attn-plain", hook_event_name: "PreToolUse", tool_name: "shell",
      cwd: "/x/api-status",
    });
    expect(envelope).not.toHaveProperty("attentionKind");
    expect(record?.attentionKind).toBeUndefined();
  }, 20000);
});

// --- runHook done-delivery ack (the Stop that landed on disk but never on the worker) ------------
//
// trackSession persists the record BEFORE the POST is attempted, and the whole hook body sits inside a
// blanket catch — so a Stop whose POST 500s, times out on the 2 s AbortSignal, or throws used to leave
// sentDone:true on disk while the worker still held the previous op:"update". Every watchdog self-heal
// net gates itself off on that done state, so nothing ever repaired it (live incident 2026-07-26: the
// phone showed a finished session running for ~13 h). The fix is an ack marker the hook only clears on a
// confirmed 2xx. Spawning the REAL entry against a scripted server is the faithful way to exercise it —
// a mocked fetch would not reproduce the write-before-POST ordering that causes the bug.
describe("runHook done-delivery ack (donePending survives a failed Stop POST, clears on a 2xx)", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");

  // `url` undefined → point the hook at the discard port (127.0.0.1:9) so its fetch fails outright,
  // standing in for the network-error / timeout arm that never reaches the post-POST bookkeeping.
  async function runStop(status?: number): Promise<SessionRecord | null> {
    const server = status === undefined ? null : Bun.serve({
      port: 0,
      fetch: () => new Response(status === 200 ? "{}" : "nope", { status }),
    });
    const url = server ? `http://127.0.0.1:${server.port}` : "http://127.0.0.1:9";
    const home = await mkdtemp(join(tmpdir(), "cc-hook-ack-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url, pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      const proc = spawnTestProcess({
        cmd: ["bun", entry],
        env: isolatedTestEnv(home),
        stdin: Buffer.from(JSON.stringify({
          session_id: "ack-1", hook_event_name: "Stop", cwd: "/x/api-status", transcript_path: "",
        })),
        stdout: "ignore", stderr: "ignore",
      });
      await proc.exited;
      try { return JSON.parse(await readFile(join(ccDir, "sessions", "ack-1.json"), "utf8")) as SessionRecord; } catch { return null; }
    } finally {
      server?.stop(true);
      await rm(home, { recursive: true, force: true });
    }
  }

  test("a 2xx Stop clears the marker (nothing owed)", async () => {
    const record = await runStop(200);
    expect(record?.op).toBe("done");
    expect(record?.sentDone).toBe(true);
    expect(record?.donePending).toBeUndefined();
  }, 20000);

  test("a 500 Stop leaves the marker set — the worker never got the done", async () => {
    const record = await runStop(500);
    expect(record?.sentDone).toBe(true);       // unchanged meaning: a done WAS recorded
    expect(record?.donePending).toBe(true);    // …and it is still owed to the worker
  }, 20000);

  test("a THROWN fetch (dead host) leaves the marker set — the arm that skips all post-POST bookkeeping", async () => {
    const record = await runStop(undefined);
    expect(record?.sentDone).toBe(true);
    expect(record?.donePending).toBe(true);
  }, 20000);

  test("a 404 (gone) leaves the marker set too — only a 2xx is proof of delivery", async () => {
    const record = await runStop(404);
    expect(record?.donePending).toBe(true);
  }, 20000);
});

// --- runHook turnStartedAt stamp-and-cache (hook.ts: fresh on UserPromptSubmit, cached after) --
//
// The per-turn anchor's lifecycle crosses hook invocations: UserPromptSubmit stamps a FRESH epoch-
// seconds value and trackSession caches it in the record; the turn's later hooks (PreToolUse/…) read
// the cache and thread the SAME value into their blobs; with no cache and no prompt the blob simply
// omits it. Spawning the REAL claude entry and reading back the record + decrypted blob is the
// faithful way to exercise that write→exit→fresh-read chain (same harness as the tests above).
describe("runHook turnStartedAt (UserPromptSubmit stamps + caches; later hooks re-use; unknown omits)", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");

  async function runTurnHook(
    payload: Record<string, unknown>, opts: { cachedTurn?: number } = {},
  ): Promise<{ recordTurn?: number; blobTurn?: number }> {
    const home = await mkdtemp(join(tmpdir(), "cc-hook-turn-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      // A live v2 config so the hook runs; the POST fails fast against the discard port (127.0.0.1:9),
      // but the record — carrying the resolved turnStartedAt — is written BEFORE the fetch.
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url: "http://127.0.0.1:9", pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      // Optionally pre-seed a record carrying a cached turnStartedAt (as the turn's prompt hook would have).
      if (opts.cachedTurn !== undefined) {
        await writeFile(join(ccDir, "sessions", `${payload.session_id}.json`), JSON.stringify({
          pid: process.ppid, machine: "m", label: "l", ts: Date.now(), turnStartedAt: opts.cachedTurn,
        }));
      }

      const proc = spawnTestProcess({
        cmd: ["bun", entry],
        env: isolatedTestEnv(home),
        stdin: Buffer.from(JSON.stringify(payload)),
        stdout: "ignore",
        stderr: "ignore",
      });
      await proc.exited;

      const rec = JSON.parse(await readFile(join(ccDir, "sessions", `${payload.session_id}.json`), "utf8")) as { turnStartedAt?: number; blob?: string };
      const blob = rec.blob ? ((await decryptBlob(rawKey, rec.blob)) as { turnStartedAt?: number }) : undefined;
      return { recordTurn: rec.turnStartedAt, blobTurn: blob?.turnStartedAt };
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }

  test("UserPromptSubmit stamps a FRESH epoch-seconds anchor and caches it (record + blob agree)", async () => {
    const before = Math.floor(Date.now() / 1000);
    const { recordTurn, blobTurn } = await runTurnHook({
      session_id: "turn-prompt", hook_event_name: "UserPromptSubmit", cwd: "/x/api-status", transcript_path: "",
    });
    const after = Math.ceil(Date.now() / 1000);
    // Epoch SECONDS (an integer inside the run window), not the ms the rest of the plugin uses.
    expect(Number.isInteger(recordTurn)).toBe(true);
    expect(recordTurn!).toBeGreaterThanOrEqual(before);
    expect(recordTurn!).toBeLessThanOrEqual(after);
    expect(blobTurn).toBe(recordTurn!);
  }, 20000);

  test("a later PreToolUse re-uses the CACHED anchor (threaded into its blob, re-cached verbatim)", async () => {
    const { recordTurn, blobTurn } = await runTurnHook({
      session_id: "turn-tool", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/x/api-status", transcript_path: "",
    }, { cachedTurn: 1_751_900_000 });
    expect(recordTurn).toBe(1_751_900_000);
    expect(blobTurn).toBe(1_751_900_000);
  }, 20000);

  test("no cache and no prompt yet → the record and blob both omit the anchor (widget falls back)", async () => {
    const { recordTurn, blobTurn } = await runTurnHook({
      session_id: "turn-unknown", hook_event_name: "PreToolUse", tool_name: "Edit", cwd: "/x/api-status", transcript_path: "",
    });
    expect(recordTurn).toBeUndefined();
    expect(blobTurn).toBeUndefined();
  }, 20000);

  test("a UserPromptSubmit RESTAMPS over a stale cached anchor (a new turn resets the timer)", async () => {
    const before = Math.floor(Date.now() / 1000);
    const { recordTurn } = await runTurnHook({
      session_id: "turn-restamp", hook_event_name: "UserPromptSubmit", cwd: "/x/api-status", transcript_path: "",
    }, { cachedTurn: 1_000_000 }); // an hour-old anchor from the previous turn
    expect(recordTurn!).toBeGreaterThanOrEqual(before); // fresh, not the stale 1_000_000
  }, 20000);

  // --- SessionStart is a turn boundary too (the 40h resume-flash fix) --------------------------
  // A resumed session's SessionStart fires BEFORE the first UserPromptSubmit. With the record reaped
  // (no cache) the blob previously omitted turnStartedAt and the widget fell back to `startedAt` — the
  // transcript-head timestamp, which for a session opened 40h ago reads "40h" on the island until the
  // prompt hook lands ~5s later. SessionStart must now re-anchor to NOW, EXCEPT for source:"compact"
  // (auto-compaction fires MID-turn, so re-anchoring would jerk the live timer backward).
  test("SessionStart (source:resume, NO cache) stamps a FRESH anchor — the 40h resume-flash fix", async () => {
    const before = Math.floor(Date.now() / 1000);
    const { recordTurn, blobTurn } = await runTurnHook({
      session_id: "ss-resume", hook_event_name: "SessionStart", source: "resume", cwd: "/x/api-status", transcript_path: "",
    });
    const after = Math.ceil(Date.now() / 1000);
    expect(Number.isInteger(recordTurn)).toBe(true);
    expect(recordTurn!).toBeGreaterThanOrEqual(before);
    expect(recordTurn!).toBeLessThanOrEqual(after);
    expect(blobTurn).toBe(recordTurn!); // record + blob agree, exactly like UserPromptSubmit
  }, 20000);

  test("SessionStart (source:startup) stamps a fresh anchor", async () => {
    const before = Math.floor(Date.now() / 1000);
    const { recordTurn } = await runTurnHook({
      session_id: "ss-startup", hook_event_name: "SessionStart", source: "startup", cwd: "/x/api-status", transcript_path: "",
    });
    expect(recordTurn!).toBeGreaterThanOrEqual(before);
  }, 20000);

  test("SessionStart (source:resume) RESTAMPS over a stale cached anchor (a fresh turn resets the timer)", async () => {
    const before = Math.floor(Date.now() / 1000);
    const { recordTurn } = await runTurnHook({
      session_id: "ss-resume-restamp", hook_event_name: "SessionStart", source: "resume", cwd: "/x/api-status", transcript_path: "",
    }, { cachedTurn: 1_000_000 }); // a 40h-stale anchor cached on the record
    expect(recordTurn!).toBeGreaterThanOrEqual(before); // fresh, not the stale 1_000_000
  }, 20000);

  test("SessionStart (source:compact) PRESERVES the cached anchor — auto-compaction fires mid-turn", async () => {
    const { recordTurn, blobTurn } = await runTurnHook({
      session_id: "ss-compact", hook_event_name: "SessionStart", source: "compact", cwd: "/x/api-status", transcript_path: "",
    }, { cachedTurn: 1_751_900_000 });
    expect(recordTurn).toBe(1_751_900_000); // the in-progress turn's anchor is untouched
    expect(blobTurn).toBe(1_751_900_000);
  }, 20000);

  test("SessionStart with an ABSENT source stamps fresh (fail toward a fresh anchor, never the 40h fallback)", async () => {
    const before = Math.floor(Date.now() / 1000);
    const { recordTurn } = await runTurnHook({
      session_id: "ss-nosource", hook_event_name: "SessionStart", cwd: "/x/api-status", transcript_path: "",
    });
    expect(recordTurn!).toBeGreaterThanOrEqual(before);
  }, 20000);
});

// --- runHook title resolution (tail ai-title reaches the blob; found titles never regress) -------
//
// The long-transcript title fix, end to end: on a 3.7 MB transcript the freshest ai-title lives near
// EOF — outside the 128 KB head window — so the claude adapter now also scans a bounded transcript
// TAIL (hook.ts threads transcriptPath into adapter.title). And `title` resolves as
// `readTitle() ?? existingRecord.title`, so a hook whose bounded reads find nothing must not regress
// an already-found title to "" in the LIVE blob (previously only the record cache was protected).
// Spawning the REAL claude entry and reading back the record + decrypted blob is the faithful way to
// exercise the whole chain (same harness as the turnStartedAt suite above).
describe("runHook title (tail ai-title reaches the blob; a found title never regresses to empty)", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");

  async function runTitleHook(
    opts: { transcript?: string; cachedTitle?: string },
  ): Promise<{ recordTitle?: string; blobTitle?: string }> {
    const home = await mkdtemp(join(tmpdir(), "cc-hook-title-"));
    try {
      const ccDir = join(home, ".config", "cc-status");
      await mkdir(join(ccDir, "sessions"), { recursive: true });
      // A live v2 config so the hook runs; the POST fails fast against the discard port (127.0.0.1:9),
      // but the record — carrying the resolved title + blob — is written BEFORE the fetch.
      await writeFile(join(ccDir, "config.json"), JSON.stringify({
        url: "http://127.0.0.1:9", pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
      }));
      const sid = "title-resolution";
      let transcriptPath = "";
      if (opts.transcript !== undefined) {
        transcriptPath = join(home, "transcript.jsonl");
        await writeFile(transcriptPath, opts.transcript);
      }
      // Optionally pre-seed a record carrying a cached title, as an earlier hook that found one would.
      if (opts.cachedTitle !== undefined) {
        await writeFile(join(ccDir, "sessions", `${sid}.json`), JSON.stringify({
          pid: process.ppid, machine: "m", label: "l", ts: Date.now(), title: opts.cachedTitle,
        }));
      }
      const proc = spawnTestProcess({
        cmd: ["bun", entry],
        env: isolatedTestEnv(home),
        stdin: Buffer.from(JSON.stringify({
          session_id: sid, hook_event_name: "PreToolUse", tool_name: "Edit",
          cwd: "/x/api-status", transcript_path: transcriptPath,
        })),
        stdout: "ignore",
        stderr: "ignore",
      });
      await proc.exited;
      const rec = JSON.parse(await readFile(join(ccDir, "sessions", `${sid}.json`), "utf8")) as { title?: string; blob?: string };
      const blob = rec.blob ? ((await decryptBlob(rawKey, rec.blob)) as { title?: string }) : undefined;
      return { recordTitle: rec.title, blobTitle: blob?.title };
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }

  test("an ai-title BEYOND the 128 KB head window still reaches the record and the live blob (the 3.7 MB repro)", async () => {
    // The real-world shape, shrunk: the first user line alone overflows the head window (readPrefix
    // slices it mid-JSON → unparseable → the head yields NOTHING), and the only ai-title sits after
    // it — head-only resolution stayed empty forever; the tail read must find it.
    const giantFirstLine = JSON.stringify({ type: "user", message: { content: "z".repeat(140 * 1024) } });
    const transcript = [giantFirstLine, `{"type":"ai-title","aiTitle":"Ship the tail scan"}`].join("\n");
    const { recordTitle, blobTitle } = await runTitleHook({ transcript });
    expect(recordTitle).toBe("Ship the tail scan");
    expect(blobTitle).toBe("Ship the tail scan");
  }, 20000);

  test("a hook that resolves NO title keeps the record's cached title in the live blob (no regress to empty)", async () => {
    const { recordTitle, blobTitle } = await runTitleHook({ cachedTitle: "Cached title" }); // no transcript at all
    expect(recordTitle).toBe("Cached title");
    expect(blobTitle).toBe("Cached title"); // previously the live blob regressed to title:""
  }, 20000);

  test("a freshly resolved title still UPGRADES a stale cached one (the backstop is a fallback, not a pin)", async () => {
    const { recordTitle, blobTitle } = await runTitleHook({
      transcript: `{"type":"ai-title","aiTitle":"Fresh topic"}`, cachedTitle: "Old topic",
    });
    expect(recordTitle).toBe("Fresh topic");
    expect(blobTitle).toBe("Fresh topic");
  }, 20000);

  test("no transcript and no cache → title stays empty in the blob (unchanged no-title behavior)", async () => {
    const { recordTitle, blobTitle } = await runTitleHook({});
    expect(recordTitle).toBeUndefined(); // trackSession omits an empty title
    expect(blobTitle).toBe(""); // buildBlob's `title ?? ""` — the phone falls back to the label
  }, 20000);
});

// The plugin's version rides EVERY /cc/event POST as the plaintext x-cc-version header (never in the
// blob). Spawn the real claude entry against a header-capturing local server and assert the header is
// present. Run from source (not the bundled dist), so __NOMO_VERSION__ is undefined and PLUGIN_VERSION
// is the "0.0.0-dev" fallback — deterministic to assert on.
describe("runHook sends the plugin version as the x-cc-version header", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");

  test("every /cc/event POST carries x-cc-version (the unbundled fallback when run from source)", async () => {
    let seen: string | null = "NOT-CALLED";
    const server = Bun.serve({
      port: 0,
      fetch(req) { seen = req.headers.get("x-cc-version"); return new Response("{}", { status: 200 }); },
    });
    const url = `http://127.0.0.1:${server.port}`;
    const home = await mkdtemp(join(tmpdir(), "cc-hook-ver-"));
    const ccDir = join(home, ".config", "cc-status");
    await mkdir(join(ccDir, "sessions"), { recursive: true });
    await writeFile(join(ccDir, "config.json"), JSON.stringify({
      url, pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
    }));
    try {
      const proc = spawnTestProcess({
        cmd: ["bun", entry],
        env: isolatedTestEnv(home),
        stdin: Buffer.from(JSON.stringify({
          session_id: "s1", hook_event_name: "PreToolUse", tool_name: "Edit",
          cwd: "/x/api-status", transcript_path: "",
        })),
        stdout: "ignore", stderr: "ignore",
      });
      await proc.exited;
      expect(seen).toBe("0.0.0-dev");
    } finally {
      server.stop(true);
      await rm(home, { recursive: true, force: true });
    }
  }, 20000);
});

// --- runHook reports this computer's LOCAL approvals pause as x-cc-approvals -------------------
//
// `/nomo-cc:approvals off` writes a zero-byte <CC_DIR>/no-hold flag that pauses remote approvals ON
// THIS MAC — the phone could not see it, so its "Answer permission prompts from iPhone" toggle read
// ON while nothing would ever arrive. Every /cc/event POST now carries the state as a plaintext
// header so the worker can record it per computer.
//
// THE CONTRACT IS LITERAL: the worker (server/src/cc.ts) accepts ONLY the exact lowercase strings
// "on" and "off" and IGNORES anything else without complaint — "true"/"OFF"/"On"/"1"/a trailing
// space all mean the feature is silently dead with no error anywhere. So these assert the EXACT
// header bytes with toBe(), never a case-insensitive or "contains" match. Spawning the REAL claude
// entry against a header-capturing server (the x-cc-version harness above) is the faithful proof.
describe("runHook sends the local approvals pause as the x-cc-approvals header", () => {
  const rawKey = new Uint8Array(32).fill(9);
  const entry = join(import.meta.dir, "cc-status.ts");

  /** Spawn the real hook with a temp HOME; `paused` pre-creates the no-hold flag. Returns the exact
   *  header string the worker would see (null = header absent, "NOT-CALLED" = no POST happened). */
  async function headerFor(paused: boolean): Promise<string | null> {
    let seen: string | null = "NOT-CALLED";
    const server = Bun.serve({
      port: 0,
      fetch(req) { seen = req.headers.get("x-cc-approvals"); return new Response("{}", { status: 200 }); },
    });
    const url = `http://127.0.0.1:${server.port}`;
    const home = await mkdtemp(join(tmpdir(), "cc-hook-appr-"));
    const ccDir = join(home, ".config", "cc-status");
    await mkdir(join(ccDir, "sessions"), { recursive: true });
    await writeFile(join(ccDir, "config.json"), JSON.stringify({
      url, pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
    }));
    if (paused) await writeFile(join(ccDir, "no-hold"), ""); // exactly what `permission off` writes
    try {
      const proc = spawnTestProcess({
        cmd: ["bun", entry],
        env: isolatedTestEnv(home),
        stdin: Buffer.from(JSON.stringify({
          session_id: "appr-1", hook_event_name: "PreToolUse", tool_name: "Edit",
          cwd: "/x/api-status", transcript_path: "",
        })),
        stdout: "ignore", stderr: "ignore",
      });
      await proc.exited;
      return seen;
    } finally {
      server.stop(true);
      await rm(home, { recursive: true, force: true });
    }
  }

  test("the no-hold flag EXISTS → exactly \"off\" (byte-for-byte; the worker literal-matches)", async () => {
    expect(await headerFor(true)).toBe("off");
  }, 20000);

  test("no flag → exactly \"on\" (byte-for-byte; bracketed against the \"off\" case above)", async () => {
    expect(await headerFor(false)).toBe("on");
  }, 20000);
});

describe("interrupt: what the status hook tells Claude Code when the phone asked to stop", () => {
  test("PreToolUse stops the turn AND denies the tool (continue:false alone lets the tool run)", () => {
    expect(JSON.parse(interruptHookOutput("PreToolUse")!)).toEqual({
      continue: false,
      stopReason: INTERRUPT_STOP_REASON,
      hookSpecificOutput: {
        hookEventName: "PreToolUse",
        permissionDecision: "deny",
        permissionDecisionReason: INTERRUPT_STOP_REASON,
      },
    });
  });

  test("PostToolUse stops the turn (this is how a long-running tool's turn ends when it finishes)", () => {
    expect(JSON.parse(interruptHookOutput("PostToolUse")!)).toEqual({
      continue: false, stopReason: INTERRUPT_STOP_REASON,
    });
  });

  test("PostToolUseFailure is the same tool boundary for a tool that errored (it fires INSTEAD of PostToolUse)", () => {
    expect(interruptHookOutput("PostToolUseFailure")).toBe(interruptHookOutput("PostToolUse"));
  });

  test("no other event can carry it", () => {
    for (const name of ["SessionStart", "UserPromptSubmit", "Notification", "Stop", "StopFailure", "SessionEnd", "PermissionRequest",
      "Elicitation", "ElicitationResult", "PreCompact", "PostCompact", "Interrupt", ""]) {
      expect(interruptHookOutput(name)).toBeNull();
    }
  });

  test("the output is one line (hook stdout is parsed as a single JSON document)", () => {
    expect(interruptHookOutput("PreToolUse")!.includes("\n")).toBe(false);
  });

  test("a turn boundary clears the flag, so a late flag can never stop the user's NEXT prompt", () => {
    expect(clearsInterruptFlag("UserPromptSubmit")).toBe(true);
    expect(clearsInterruptFlag("Stop")).toBe(true);
    expect(clearsInterruptFlag("StopFailure")).toBe(true);
    expect(clearsInterruptFlag("SessionEnd")).toBe(true);
  });

  test("a Stop that is not a turn end (a background subagent still in flight) keeps the flag", () => {
    const stop = (status: string) => clearsInterruptFlag("Stop", { background_tasks: [{ type: "subagent", status }] });
    expect(stop("running")).toBe(false);
    expect(stop("pending")).toBe(false);
    expect(stop("completed")).toBe(true);
    expect(clearsInterruptFlag("Stop", { background_tasks: [] })).toBe(true);
    // StopFailure is always the end of the turn, whatever is listed.
    expect(clearsInterruptFlag("StopFailure", { background_tasks: [{ type: "subagent", status: "running" }] })).toBe(true);
  });

  test("a tool event never clears it (the remaining tool calls in the message must be denied too)", () => {
    expect(clearsInterruptFlag("PreToolUse")).toBe(false);
    expect(clearsInterruptFlag("PostToolUse")).toBe(false);
    expect(clearsInterruptFlag("PostToolUseFailure")).toBe(false);
  });

  test("the real hook: silent without a flag; with one it prints the stop line and reports a Stop-shaped done; Stop clears the flag", async () => {
    const rawKey = new Uint8Array(32).fill(9);
    const entry = join(import.meta.dir, "cc-status.ts");
    const posts: Array<{ op?: string; blob?: string }> = [];
    const server = Bun.serve({
      port: 0,
      async fetch(req) { posts.push(await req.json() as { op?: string; blob?: string }); return new Response("{}", { status: 200 }); },
    });
    const home = await mkdtemp(join(tmpdir(), "cc-hook-int-"));
    const ccDir = join(home, ".config", "cc-status");
    const sessions = join(ccDir, "sessions");
    await mkdir(sessions, { recursive: true });
    await writeFile(join(ccDir, "config.json"), JSON.stringify({
      url: `http://127.0.0.1:${server.port}`, pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(rawKey),
    }));
    /** Spawn the real hook for one event and return exactly what it printed. */
    const stdoutFor = async (hook_event_name: string, extra: Record<string, unknown> = {}): Promise<string> => {
      const proc = spawnTestProcess({
        cmd: ["bun", entry],
        env: isolatedTestEnv(home),
        stdin: Buffer.from(JSON.stringify({
          session_id: "int-1", hook_event_name, tool_name: "Bash", cwd: "/x/api-status", transcript_path: "", ...extra,
        })),
        stdout: "pipe", stderr: "ignore",
      });
      const out = await new Response(proc.stdout).text();
      await proc.exited;
      return out;
    };
    try {
      // No flag: the contract's NOTHING on stdout, and an ordinary working update (this also creates the record).
      expect(await stdoutFor("PreToolUse")).toBe("");
      expect(posts.at(-1)?.op).toBe("update");

      await writeInterruptFlagAt(sessions, "int-1", Date.now());
      expect(await stdoutFor("PreToolUse")).toBe(`${interruptHookOutput("PreToolUse")}\n`);
      // Claude Code fires no Stop hook after a hook-stopped turn, so THIS event is the done — and its blob
      // is a Stop's, not a done still labelled with the tool it interrupted.
      expect(posts.at(-1)?.op).toBe("done");
      const blob = await decryptBlob(rawKey, posts.at(-1)!.blob!);
      expect(blob).toMatchObject({ status: "done" });
      expect(blob).not.toHaveProperty("detail");
      // Not consumed: the other tool calls of the same message must be stopped too.
      expect(await readdir(sessions)).toContain(interruptFlagFileName("int-1"));

      // A parallel tool FAILING after the stop must not plan `working` and flip the row back (no Stop
      // would ever correct it) — and it lands as a done even under a live approval hold, like Stop does.
      await writeDecisionHoldAt(sessions, "int-1", { blob: "sealed-card", pid: process.pid, at: Date.now() });
      expect(await sessionHoldIsLive(sessions, "int-1")).toBe(true);
      const before = posts.length;
      expect(await stdoutFor("PostToolUseFailure")).toBe(`${interruptHookOutput("PostToolUseFailure")}\n`);
      expect(posts.at(-1)?.op).toBe("done");
      expect(posts.length).toBe(before + 1);
      await rm(join(sessions, decisionHoldFileName("int-1")), { force: true });

      // A Codex-in-Claude event (this entry invoked inside a Codex session: the payload carries turn_id)
      // is restamped to the codex adapter, whose interrupt is the app-server's — the hook prints nothing.
      expect(await stdoutFor("PreToolUse", { turn_id: "turn-1" })).toBe("");
      expect(await readdir(sessions)).toContain(interruptFlagFileName("int-1"));

      // A Stop with a background subagent still running plans `working`, not a turn end: the interrupt
      // is still owed, so the flag survives it. A plain Stop and a StopFailure both retire it.
      expect(await stdoutFor("Stop", { background_tasks: [{ type: "subagent", status: "running" }] })).toBe("");
      expect(posts.at(-1)?.op).toBe("update");
      expect(await readdir(sessions)).toContain(interruptFlagFileName("int-1"));

      expect(await stdoutFor("Stop")).toBe("");
      expect(await readdir(sessions)).not.toContain(interruptFlagFileName("int-1"));

      await writeInterruptFlagAt(sessions, "int-1", Date.now());
      expect(await stdoutFor("StopFailure", { background_tasks: [{ type: "subagent", status: "running" }] })).toBe("");
      expect(await readdir(sessions)).not.toContain(interruptFlagFileName("int-1"));
    } finally {
      server.stop(true);
      await rm(home, { recursive: true, force: true });
    }
  }, 30000);

  test("op:end leaves no flag behind, under the id the record was tracked as", async () => {
    const dir = await mkdtemp(join(tmpdir(), "cc-int-end-"));
    try {
      await writeInterruptFlagAt(dir, "s", Date.now());
      await trackSessionAt(dir, "s", "end", 0, "done", undefined, "Mac", "x", "");
      expect(await readdir(dir)).toEqual([]);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  test("the blob an interrupted tool event seals IS the blob a real Stop seals — done, with no working detail left on it", () => {
    const plan = { op: "done", prio: 0, status: "done" } as const;
    const stop = buildBlob({ session_id: "s", cwd: "/Users/x/api-status", hook_event_name: "Stop" }, "Mac", "t", plan);
    expect(stop).not.toHaveProperty("detail");
    for (const hook_event_name of ["PreToolUse", "PostToolUse"]) {
      const input = { session_id: "s", cwd: "/Users/x/api-status", hook_event_name, tool_name: "Bash", tool_input: { command: "sleep 600" } };
      // Bracket: the raw tool event really does carry a working detail, so the equality below is the remap's doing.
      expect(buildBlob(input, "Mac", "t", plan).detail).toBeDefined();
      expect(buildBlob(interruptedEventInput(input), "Mac", "t", plan)).toEqual(stop);
    }
  });

  test("the remap changes the event name and nothing else (the session id still addresses the same row)", () => {
    const input = { session_id: "s", cwd: "/x", hook_event_name: "PreToolUse", tool_name: "Bash" };
    expect(interruptedEventInput(input)).toEqual({ ...input, hook_event_name: "Stop" });
    expect(input.hook_event_name).toBe("PreToolUse");
  });
});

describe("runtimeFloorWarning (CVE-2026-111497)", () => {
  test("bun below 1.4.4 and node 22.x below 22.23.4 warn; fixed or unverified lines do not", () => {
    expect(runtimeFloorWarning("bun", "1.4.3")?.fix).toContain("bun upgrade");
    expect(runtimeFloorWarning("bun", "1.4.2")?.what).toBe("bun 1.4.2 is affected by CVE-2026-111497 (brotli decompression)");
    expect(runtimeFloorWarning("bun", "1.3.9")).toBeDefined();
    expect(runtimeFloorWarning("bun", "1.4.4")).toBeUndefined();
    expect(runtimeFloorWarning("bun", "1.5.0")).toBeUndefined();
    expect(runtimeFloorWarning("node", "22.23.3")?.fix).toContain("22.23.4");
    expect(runtimeFloorWarning("node", "22.23.4")).toBeUndefined();
    expect(runtimeFloorWarning("node", "20.1.0")).toBeUndefined(); // no verified fix version: no guess
    expect(runtimeFloorWarning("bun", "garbage")).toBeUndefined();
  });

  test("status prints the warning as a Runtime row (and still exits normally)", async () => {
    const lines: string[] = [];
    await statusCmd({ print: (l) => lines.push(l), runtime: ["bun", "1.4.3"], configPath: "/nonexistent/config.json" });
    expect(lines.some((l) => l.startsWith("Runtime") && l.includes("CVE-2026-111497"))).toBe(true);
    expect(lines.some((l) => l.includes("bun upgrade"))).toBe(true);
  });
});
