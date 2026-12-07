// The manifests that ship beside the engine: the Claude and Codex hook manifests' content, and the version
// every manifest declares. Kept from the TypeScript engine's tests (src/entries/cc-status.test.ts,
// src/core/shared.test.ts, src/entries/opencode-update.test.ts; class K in spec/test-ledger.csv) when the
// engine moved to Rust (M13), plus the installer's REMOTE_IS_OURS pinned to the engine's, and the native
// Devin plugin's repo-root layout (from test/devin-install.test.ts when that installer moved to Rust, NOM-340).

import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { describe, expect, test } from "bun:test";

const REPO_ROOT = join(import.meta.dir, "..");
const PLUGIN = join(REPO_ROOT, "plugin");

/** Every manifest carrying the plugin version. The Claude plugin manifest is the source build.ts checks
 *  the rest against. */
const VERSION_MANIFESTS: [path: string, pick: (doc: any) => (string | undefined)[]][] = [
  ["plugin/.claude-plugin/plugin.json", (d) => [d.version]],
  ["plugin/.codex-plugin/plugin.json", (d) => [d.version]],
  [".claude-plugin/marketplace.json", (d) => (d.plugins ?? []).map((p: any) => p.version)],
  [".agents/plugins/marketplace.json", (d) => (d.plugins ?? []).map((p: any) => p.version)],
  ["package.json", (d) => [d.version]],
  [".devin-plugin/plugin.json", (d) => [d.version]],
  ["plugin/antigravity-plugin/plugin.json", (d) => [d.version]],
];

const manifestVersion = async (path: string): Promise<any> =>
  JSON.parse(await readFile(join(REPO_ROOT, path), "utf8"));

describe("native Codex hook manifest", () => {
  test("registers all ten lifecycle hooks, including bounded SessionEnd cleanup", async () => {
    const path = join(PLUGIN, "hooks/codex-hooks.json");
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
    const path = join(PLUGIN, "hooks/codex-hooks.json");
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
    const path = join(PLUGIN, "hooks/codex-hooks.json");
    const manifest = JSON.parse(await readFile(path, "utf8")) as {
      hooks: Record<string, Array<{ matcher?: string }>>;
    };
    expect(manifest.hooks.PreToolUse.some((entry) => entry.matcher === "request_user_input")).toBe(false);
  });
});

describe("Claude Code hook manifest (NOM-67 coverage)", () => {
  test("every newly mapped event is registered on the status entry — and on nothing that can decide", async () => {
    const path = join(PLUGIN, "hooks/hooks.json");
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
    const path = join(PLUGIN, "hooks/hooks.json");
    const manifest = JSON.parse(await readFile(path, "utf8")) as { hooks: Record<string, Array<{ matcher?: string }>> };
    expect(manifest.hooks.PermissionRequest.map((g) => g.matcher)).toEqual([undefined]);
    expect(manifest.hooks.PreToolUse.map((g) => g.matcher)).toEqual(["*"]);
  });
});

describe("release version stamp (manifests ↔ committed dist)", () => {
  test("every manifest declares the same version", async () => {
    const [sourcePath, sourcePick] = VERSION_MANIFESTS[0];
    const expected = sourcePick(await manifestVersion(sourcePath))[0];
    expect(expected).toMatch(/^\d+\.\d+\.\d+$/);

    for (const [path, pick] of VERSION_MANIFESTS) {
      const found = pick(await manifestVersion(path));
      expect(found.length).toBeGreaterThan(0);
      // Named per-manifest so a partial bump names the file that was missed.
      for (const version of found) expect({ path, version }).toEqual({ path, version: expected });
    }
  });

});

describe("checkUpdate only ever acts on Nomo's own checkout", () => {
  // The engine's twin is engine/src/base/paths.rs `remote_is_ours` (a prefix match, not a regex); both are
  // pinned to spec/vectors/ledger-misc-opencode-update.json, which recorded TypeScript's REMOTE_IS_OURS.
  test("bin/nomo-ai.mjs and the engine agree on REMOTE_IS_OURS", async () => {
    const bin = await readFile(join(REPO_ROOT, "bin/nomo-ai.mjs"), "utf8");
    const repo = /const REPO = "([^"]+)";/.exec(bin)?.[1];
    const m = /const REMOTE_IS_OURS = new RegExp\(`([^`]+)`, "([a-z]*)"\);/.exec(bin);
    expect(repo).toBe("KarrixLee/nomo");
    const twin = new RegExp(m![1]!.replace("${REPO}", repo!).replaceAll("\\\\", "\\"), m![2]);
    const rows = (JSON.parse(await readFile(join(REPO_ROOT, "spec/vectors/ledger-misc-opencode-update.json"), "utf8")).rows as { name: string; input: string; expected: boolean }[])
      .filter((r) => r.name.startsWith("REMOTE_IS_OURS/"));
    expect(rows.length).toBeGreaterThan(0);
    for (const r of rows) expect([r.input, twin.test(r.input)]).toEqual([r.input, r.expected]);
  });
});

describe("native Devin plugin (repo root)", () => {
  test("the manifest's logo is a file in the repo", async () => {
    const manifest = await manifestVersion(".devin-plugin/plugin.json");
    expect(existsSync(join(REPO_ROOT, String(manifest.logo)))).toBe(true);
  });

  test("the repo root carries nothing else Devin would load as part of the plugin", () => {
    for (const p of ["hooks", "skills", "AGENTS.md", "rules", "agents", ".mcp.json", "mcp.json", "plugin.json", ".claude-plugin/plugin.json"]) {
      expect({ p, exists: existsSync(join(REPO_ROOT, p)) }).toEqual({ p, exists: false });
    }
  });
});
