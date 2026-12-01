// The behaviour-suite harness. Cases import only from here (see spec/README.md).
//
//   spec("BS-HK-01", "what it proves", async (sb) => { … })            // fresh paired sandbox per case
//   spec("BS-HK-10", "…", { paired: false }, async (sb) => { … })      // with sandbox options

import { expect, test } from "bun:test";
import { ENGINE, engineSkipReason, ENTRIES, missingEntries, startedEntries, type Engine } from "./engine";
import { Sandbox, type SandboxOptions } from "./sandbox";

export { ENGINE, entryArgv, PLUGIN, PLUGIN_VERSION, REPO, rustBinary } from "./engine";
export type { Engine } from "./engine";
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
   *  `sb.helper.*` → cc-watchdog, `sb.opencode(…)` → opencode-bridge); declare it only when a name is built at run time. Under rust a case
   *  whose entries are not all in `nomo --entries` is skipped. */
  entries?: string[];
  /** The engines the case applies to (default both). A case for a planned difference that only the Rust
   *  engine has (`["rust"]`) is skipped under ts with "[rust only]" in its title. */
  engines?: Engine[];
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
    console.warn(`[spec] NOMO_ENGINE=${ENGINE}: every case is skipped — ${skip}`);
  }
  const otherEngine = opts.engines && !opts.engines.includes(ENGINE);
  const otherOs = opts.platforms && !opts.platforms.includes(process.platform);
  const used = entriesUsed(fn, opts.entries);
  const missing = skip || otherEngine || otherOs ? [] : missingEntries(used);
  const label = otherEngine ? `${id} — ${title} [${opts.engines!.join(", ")} only]`
    : otherOs ? `${id} — ${title} [${opts.platforms!.join(", ")} only]`
    : missing.length ? `${id} — ${title} [rust lacks: ${missing.join(", ")}]` : `${id} — ${title}`;
  (skip || otherEngine || otherOs || missing.length ? test.skip : test)(label, async () => {
    const sb = await Sandbox.create(opts);
    const limit = opts.timeoutMs ?? 30_000;
    let failure: unknown;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const started = new Set<string>();
    try {
      // Our own deadline, inside bun's: a hung case still gets its report and its processes killed.
      await Promise.race([
        startedEntries.run(started, () => fn(sb)),
        new Promise((_, reject) => { timer = setTimeout(() => reject(new Error(`case timed out after ${limit} ms (set { timeoutMs } to allow longer)`)), limit); }),
      ]);
      // THE DECLARATION GUARD (ts): every entry the case started must be one the rust gate will see, or the
      // case would throw "does not implement" under rust instead of being skipped.
      const undeclared = ENGINE === "ts" ? [...started].filter((e) => !used.includes(e)) : [];
      if (undeclared.length) {
        const all = ENTRIES.filter((e) => used.includes(e) || undeclared.includes(e));
        throw new Error(`this case starts ${undeclared.map((e) => `"${e}"`).join(", ")} where the entry scan cannot see it (a helper beside the case, or a name built at run time); declare it: { entries: [${all.map((e) => `"${e}"`).join(", ")}] }`);
      }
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

/** A ts (epoch ms) taken while the case ran: within [from, now]. */
export function expectRecentMs(ts: unknown, from: number): void {
  expect(typeof ts).toBe("number");
  expect(ts as number).toBeGreaterThanOrEqual(from);
  expect(ts as number).toBeLessThanOrEqual(Date.now());
}
