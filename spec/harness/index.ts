// The behaviour-suite harness. Cases import only from here (see spec/README.md).
//
//   spec("BS-HK-01", "what it proves", async (sb) => { … })            // fresh paired sandbox per case
//   spec("BS-HK-10", "…", { paired: false }, async (sb) => { … })      // with sandbox options

import { expect, test } from "bun:test";
import { engineSkipReason, ENTRIES, missingEntries } from "./engine";
import { Sandbox, type SandboxOptions } from "./sandbox";
import { RUN_LISTED, windowsSkipReason } from "./windows-skip";

export { claudeHook, claudeHookArgv, entryArgv, OS_TAG, PLUGIN, PLUGIN_VERSION, REPO, NOMO_AI, rustBinary, setupArgv, terminalCommand } from "./engine";
export { jsonl, Sandbox, TEST_PAIRING } from "./sandbox";
export { rebuildPluginCopy } from "./rebuild";
export type { Env, FileView, LiveProcess, Proc, PtyResult, PtyStep, RunOptions, RunResult, SandboxOptions } from "./sandbox";
export type { RelayRequest, Reply, Responder } from "./relay";
export type { LanReply } from "./phone";
export * as crypto from "./crypto";

export interface CaseOptions extends SandboxOptions {
  /** Per-case timeout (default 30 s). */
  timeoutMs?: number;
  /** Let the case pass with relay contract violations (only for cases that test the relay's refusals). */
  allowViolations?: boolean;
  /** The engine entries the case runs. Inferred from the case's source (entry names in quotes or paths,
   *  `sb.helper.*` → cc-watchdog, `sb.opencode(…)` → opencode-bridge); declare it only when a name is built at run time. A case
   *  whose entries are not all in `nomo --entries` is skipped. */
  entries?: string[];
  /** The operating systems the case applies to (default all). Terminal focus ("Open on Mac") exists on macOS
   *  only; off it the engine answers unsupported (BS-AD-24), so a case pinning what focus does on a Mac is
   *  `["darwin"]` and is skipped elsewhere with "[darwin only]" in its title. */
  platforms?: NodeJS.Platform[];
}

/** Entry names the case's source mentions (see CaseOptions.entries). Over-matching only skips more. */
export function entriesUsed(fn: Function, declared?: string[]): string[] {
  if (declared) return declared;
  const src = fn.toString();
  const used = new Set<string>(ENTRIES.filter((e) => new RegExp(`["'\`/]${e}(?:["'\`]|\\.mjs)`).test(src)));
  if (/\bhelper\.(start|startPastFirstSweep|sweepOnce)\b/.test(src)) used.add("cc-watchdog");
  // The OpenCode plugin talks to the engine through `opencode-bridge` (plan 3.9), started by the plugin.
  if (/\.opencode\(/.test(src)) used.add("opencode-bridge");
  if (/\bsetupArgv\(/.test(src)) used.add("setup");
  return [...used];
}
type CaseFn = (sb: Sandbox) => Promise<void>;

let warned = false;

/** One behaviour case. The title starts with the checklist id, which `tools/checklist-coverage.ts` reads.
 *  A fresh sandbox is made before and closed after; on failure the error carries the sandbox report
 *  (every process with stdin/stdout/stderr, every relay request with blobs opened, the state dir, the
 *  trace tail). A case also fails if the engine sent anything the real worker would refuse. */
export function spec(id: string, title: string, fn: CaseFn): void;
export function spec(id: string, title: string, opts: CaseOptions, fn: CaseFn): void;
export function spec(id: string, title: string, a: CaseOptions | CaseFn, b?: CaseFn): void {
  if (!/^BS-[A-Z]+-\d+$/.test(id)) throw new Error(`spec: "${id}" is not a checklist case id (BS-<PART>-<n>)`);
  const opts = typeof a === "function" ? {} : a;
  const fn = typeof a === "function" ? a : b!;
  const skip = engineSkipReason();
  if (skip && !warned) {
    warned = true;
    console.warn(`[spec] every case is skipped — ${skip}`);
  }
  const otherOs = opts.platforms && !opts.platforms.includes(process.platform);
  const used = entriesUsed(fn, opts.entries);
  const missing = skip || otherOs ? [] : missingEntries(used);
  const label = otherOs ? `${id} — ${title} [${opts.platforms!.join(", ")} only]`
    : missing.length ? `${id} — ${title} [engine lacks: ${missing.join(", ")}]` : `${id} — ${title}`;
  // Windows (NOM-320): only spec/windows-skip.txt skips a case; any other skip fails, naming why.
  if (process.platform === "win32") {
    const listed = windowsSkipReason(id);
    if (listed !== undefined && !RUN_LISTED) return void test.skip(`${id} — ${title} [windows: ${listed}]`, () => {});
    if (listed === undefined && (skip || otherOs || missing.length)) {
      return void test(label, () => { throw new Error(`${id} would be skipped on Windows (${skip ?? label}) but spec/windows-skip.txt does not list it`); });
    }
  }
  (skip || otherOs || missing.length ? test.skip : test)(label, async () => {
    const sb = await Sandbox.create(opts);
    const limit = opts.timeoutMs ?? 30_000;
    let failure: unknown;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      // Our own deadline, inside bun's: a hung case still gets its report and its processes killed.
      await Promise.race([
        fn(sb),
        new Promise((_, reject) => { timer = setTimeout(() => reject(new Error(`case timed out after ${limit} ms (set { timeoutMs } to allow longer)`)), limit); }),
      ]);
      if (!opts.allowViolations && sb.relay.violations.length) {
        throw new Error(`the engine sent requests the real worker would refuse:\n  ${sb.relay.violations.join("\n  ")}`);
      }
    } catch (e) {
      failure = e;
    } finally {
      clearTimeout(timer);
    }
    if (failure) {
      const report = await sb.report().catch((e) => `(sandbox report failed: ${e})`);
      if (failure instanceof Error) failure.message += `\n\n${report}\n`;
      else failure = new Error(`${String(failure)}\n\n${report}`);
    }
    // close() throws when a helper outlives the case; that fails it too (after any failure of its own).
    const leak = await sb.close().then(() => undefined, (e: unknown) => e);
    if (failure && leak && failure instanceof Error) failure.message += `\n${String(leak)}`;
    if (failure ?? leak) throw failure ?? leak;
  }, (opts.timeoutMs ?? 30_000) + 10_000);
}

/** Deep equality AND the same key order at every level (sealed JSON is compared as text, plan §6.2).
 *  `expected` may use bun's asymmetric matchers (expect.any(Number), expect.stringMatching(/…/)); their
 *  insides are not order-checked. On failure the first diff is the key order, the second the values. */
export function expectJson(actual: unknown, expected: unknown): void {
  expect(keyPaths(actual, expected)).toEqual(keyPaths(expected, expected));
  expect(actual).toEqual(expected as any);
}

/** A plain JSON object — not an array and not one of bun's asymmetric matchers ([object ExpectAny] …). */
const isPlain = (v: unknown): v is Record<string, unknown> =>
  Object.prototype.toString.call(v) === "[object Object]";

function keyPaths(v: unknown, shape: unknown, prefix = ""): string[] {
  if (Array.isArray(v) && Array.isArray(shape)) return v.flatMap((x, i) => keyPaths(x, shape[i], `${prefix}[${i}].`));
  if (!isPlain(v) || !isPlain(shape)) return [];
  return Object.keys(v).flatMap((k) => [`${prefix}${k}`, ...keyPaths(v[k], shape[k], `${prefix}${k}.`)]);
}

/** A done debt's slow tries (`pending-done` lines with `backoffMs`) keep their back-off, on the helper's own
 *  clock and with no slack: each failed try says when the next may go (`retryAt`: its sweep's time plus
 *  `backoffMs`), armed in the sweep that sent it (after the try before it was written, `after` for the first,
 *  and no later than its own POST began, `ts - ms`), and the next POST never begins earlier. The gap between
 *  trace lines undercounted the wait by what ran before the earlier POST in its sweep, and by that POST's own
 *  duration (160 ms read after a 200 ms back-off, NOM-363). */
export function expectPacedByRetryAt(tries: Record<string, any>[], after?: Record<string, any>): void {
  const began = (t: Record<string, any>) => t.ts - t.ms;
  tries.forEach((t, i) => {
    const armedFrom = t.retryAt - t.backoffMs;
    const floor = (i > 0 ? tries[i - 1] : after)?.ts ?? -Infinity;
    expect({ i, armedFrom: armedFrom >= floor && armedFrom <= began(t) }).toEqual({ i, armedFrom: true });
    if (i > 0) expect({ i, paced: began(t) >= tries[i - 1]!.retryAt }).toEqual({ i, paced: true });
  });
}

/** A ts (epoch ms) taken while the case ran: within [from, now]. */
export function expectRecentMs(ts: unknown, from: number): void {
  expect(typeof ts).toBe("number");
  expect(ts as number).toBeGreaterThanOrEqual(from);
  expect(ts as number).toBeLessThanOrEqual(Date.now());
}

/** "An hour ago" for activity fixtures, epoch ms: half past the previous UTC hour (30–90 min ago). The engine
 * buckets events by day and hour, and `Date.now() - 1 h` plus a few seconds of offsets split one fixture
 * across midnight when the case ran at 00:59:59 UTC (BS-AD-44 on CI). Half past an hour leaves ±29 min of room in UTC
 * and the whole-hour zones the cases set (Asia/Tokyo, Europe/Paris); a :30 or :45 zone would put its midnight
 * on the half hour. Take it once per fixture. */
export const anHourAgo = (): number => Math.floor(Date.now() / 3_600_000) * 3_600_000 - 1_800_000;
