import { mkdtemp, readdir, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, test } from "bun:test";
import { classifyResetSession, isWatchdogCommand, reset } from "./reset";
import type { Config, SessionRecord } from "../core/shared";

// reset is the user-facing panic button: stop the watchdog, clear dead/phantom rows, KEEP the pairing.

const rec = (over: Partial<SessionRecord> = {}): SessionRecord => ({
  pid: 4242, machine: "Mac", label: "proj", ts: Date.now(), ...over,
});

describe("classifyResetSession (the dead-pid / provisional sweep decision)", () => {
  test("live real session → keep (reset must never touch a running session)", () => {
    expect(classifyResetSession(rec(), () => true)).toBe("keep");
  });

  test("dead pid → clear", () => {
    expect(classifyResetSession(rec(), () => false)).toBe("clear");
  });

  test("provisional records are cleared even when their pid is alive (the phantom-row case)", () => {
    expect(classifyResetSession(rec({ provisional: true }), () => true)).toBe("clear");
  });

  test("corrupt / pid-less records are cleared (nothing can ever reap them)", () => {
    expect(classifyResetSession(null, () => true)).toBe("clear");
    expect(classifyResetSession(rec({ pid: Number.NaN }), () => true)).toBe("clear");
    expect(classifyResetSession({ machine: "m" } as unknown as SessionRecord, () => true)).toBe("clear");
  });
});

describe("isWatchdogCommand (never kill a recycled pid)", () => {
  test("matches the daemon's runtime + script forms", () => {
    expect(isWatchdogCommand("/Users/k/.bun/bin/bun /path/plugin/dist/cc-watchdog.mjs")).toBe(true);
    expect(isWatchdogCommand("node /x/cc-watchdog.mjs")).toBe(true);
    expect(isWatchdogCommand("bun /repo/src/entries/cc-watchdog.ts")).toBe(true);
  });

  test("rejects unrelated processes that recycled the pid", () => {
    expect(isWatchdogCommand("/Applications/Safari.app/Contents/MacOS/Safari")).toBe(false);
    expect(isWatchdogCommand("")).toBe(false);
  });
});

describe("reset (end-to-end with injected seams)", () => {
  const CONFIG: Config = {
    url: "https://worker.example", pairingId: "p-1", pcSecret: "s-1", e2eKey: new Uint8Array(32),
  };

  test("kills a verified watchdog, ends+clears dead/provisional rows, keeps live ones, keeps pairing", async () => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-reset-"));
    const sessions = join(dir, "sessions");
    await writeFile(join(dir, "watchdog.pid"), "555");
    const { mkdir } = await import("node:fs/promises");
    await mkdir(sessions, { recursive: true });
    await writeFile(join(sessions, "dead.json"), JSON.stringify(rec({ pid: 111 })));
    await writeFile(join(sessions, "live.json"), JSON.stringify(rec({ pid: 222 })));
    await writeFile(join(sessions, "prov.json"), JSON.stringify(rec({ pid: 222, provisional: true })));
    await writeFile(join(sessions, "corrupt.json"), "{nope");

    const killed: number[] = [];
    const posts: { sessionId: string }[] = [];
    const lines: string[] = [];
    const approvalsHeaders: (string | undefined)[] = [];
    const fetchFn = (async (_url: unknown, init?: { body?: string; headers?: Record<string, string> }) => {
      posts.push(JSON.parse(init?.body ?? "{}") as { sessionId: string });
      approvalsHeaders.push(init?.headers?.["x-cc-approvals"]);
      return new Response("{}", { status: 200 });
    }) as unknown as typeof fetch;

    const code = await reset({
      print: (l) => lines.push(l),
      fetchFn,
      loadConfigFn: async () => CONFIG,
      sessionsDir: sessions,
      watchdogPidPath: join(dir, "watchdog.pid"),
      isAlive: (pid) => pid === 222,
      commandOf: (pid) => (pid === 555 ? "bun /x/dist/cc-watchdog.mjs" : undefined),
      killPid: (pid) => { killed.push(pid); },
      activityCycle: async () => "sent",
      shortCommandPath: join(dir, "short-command"), // absent: the installer recorded nothing
    });

    expect(code).toBe(0);
    expect(killed).toEqual([555]);
    // pidfile removed
    await expect(readFile(join(dir, "watchdog.pid"), "utf8")).rejects.toThrow();
    // dead + provisional + corrupt cleared; live kept
    expect((await readdir(sessions)).sort()).toEqual(["live.json"]);
    // ends POSTed for every cleared record, under the current pairing
    expect(posts.map((p) => p.sessionId).sort()).toEqual(["corrupt", "dead", "prov"]);
    // reset is a /cc/event POSTer too, so it must report this computer's approvals pause like the
    // rest. The flag is read from the real CC_DIR here (no seam), so assert the LITERAL union the
    // worker matches rather than a fixed value — a missing/typo'd header fails either way.
    expect(approvalsHeaders).toHaveLength(3);
    for (const h of approvalsHeaders) expect(["on", "off"]).toContain(h as string);
    // summary mentions the kill, the clears, the kept session, and the pairing guarantee
    const all = lines.join("\n");
    expect(all).toContain("Stopped the watchdog");
    expect(all).toContain("Cleared 3 stale session records (3 end signals delivered to your phone).");
    expect(all).toContain("Left 1 live session untouched.");
    expect(all).toContain("Pairing and keys were not touched — to disconnect this computer, run nomo unpair (or bunx nomo-ai unpair), or your agent's unpair command.");
  });

  test("the last line names the short `nomo` command only when the installer recorded it", async () => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-reset-"));
    for (const [rec, want] of [["1", "run nomo unpair, or"], ["0", "run bunx nomo-ai unpair, or"]] as const) {
      await writeFile(join(dir, "short-command"), `${rec}\n`);
      const lines: string[] = [];
      expect(await reset({
        print: (l) => lines.push(l), loadConfigFn: async () => null,
        sessionsDir: join(dir, "sessions"), watchdogPidPath: join(dir, "watchdog.pid"),
        shortCommandPath: join(dir, "short-command"),
      })).toBe(0);
      expect(lines.at(-1)).toBe(`Pairing and keys were not touched — to disconnect this computer, ${want} your agent's unpair command.`);
    }
  });

  test("a recycled pid is NOT killed; unpaired sweep still clears locally", async () => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-reset-"));
    const sessions = join(dir, "sessions");
    const { mkdir } = await import("node:fs/promises");
    await mkdir(sessions, { recursive: true });
    await writeFile(join(dir, "watchdog.pid"), "777");
    await writeFile(join(sessions, "dead.json"), JSON.stringify(rec({ pid: 111 })));

    const killed: number[] = [];
    const lines: string[] = [];
    const code = await reset({
      print: (l) => lines.push(l),
      fetchFn: (async () => { throw new Error("must not POST while unpaired"); }) as unknown as typeof fetch,
      loadConfigFn: async () => null,
      sessionsDir: sessions,
      watchdogPidPath: join(dir, "watchdog.pid"),
      isAlive: () => false,
      commandOf: () => "/Applications/Safari.app/Contents/MacOS/Safari", // recycled pid
      killPid: (pid) => { killed.push(pid); },
    });

    expect(code).toBe(0);
    expect(killed).toEqual([]); // verified NOT the watchdog → untouched
    expect(await readdir(sessions)).toEqual([]); // still cleared locally
    const all = lines.join("\n");
    expect(all).toContain("stale watchdog pidfile");
    expect(all).toContain("not paired — cleared locally only");
  });

  test("deletes every Devin Always-allow grant, live session or not; session rows untouched by it", async () => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-reset-"));
    const sessions = join(dir, "sessions");
    const { mkdir } = await import("node:fs/promises");
    await mkdir(sessions, { recursive: true });
    await writeFile(join(sessions, "live.json"), JSON.stringify(rec({ pid: 222 })));
    await writeFile(join(sessions, "live.devin-allow"), '[{"tool":"Write"}]');
    await writeFile(join(sessions, "crashed.devin-allow"), '[{"tool":"Write"}]');
    await reset({
      print: () => {}, loadConfigFn: async () => null, sessionsDir: sessions,
      watchdogPidPath: join(dir, "watchdog.pid"), isAlive: (pid) => pid === 222,
    });
    expect(await readdir(sessions)).toEqual(["live.json"]);
  });

  test("nothing to do is a clean success", async () => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-reset-"));
    const lines: string[] = [];
    const code = await reset({
      print: (l) => lines.push(l),
      loadConfigFn: async () => null,
      sessionsDir: join(dir, "sessions"), // doesn't exist
      watchdogPidPath: join(dir, "watchdog.pid"), // doesn't exist
    });
    expect(code).toBe(0);
    const all = lines.join("\n");
    expect(all).toContain("No watchdog running.");
    expect(all).toContain("No stale sessions to clear.");
  });

  describe("the activity summary is sent now (forced upload) when paired", () => {
    const run = async (activityCycle: Parameters<typeof reset>[0] extends infer D ? D extends { activityCycle?: infer F } ? F : never : never, config: Config | null = CONFIG) => {
      const dir = await mkdtemp(join(tmpdir(), "nomo-reset-"));
      const lines: string[] = [];
      const seen: unknown[] = [];
      const code = await reset({
        print: (l) => lines.push(l),
        loadConfigFn: async () => config,
        sessionsDir: join(dir, "sessions"),
        watchdogPidPath: join(dir, "watchdog.pid"),
        activityCycle: activityCycle ? async (d) => { seen.push(d); return activityCycle(d); } : undefined,
      });
      return { code, all: lines.join("\n"), seen };
    };

    test("sent: one plain line, and the cycle was asked to force the upload under the current pairing", async () => {
      const r = await run(async () => "sent");
      expect(r.code).toBe(0);
      expect(r.all).toContain("Sent your activity summary (heatmap and streak) to your phone.");
      expect(r.seen).toEqual([expect.objectContaining({ config: CONFIG, force: true })]);
    });

    test("no rows: says there is nothing to send yet", async () => {
      const r = await run(async () => "empty");
      expect(r.code).toBe(0);
      expect(r.all).toContain("No activity to send yet.");
    });

    test("server unreachable, or the cycle throws: a retry-later line, still exit 0", async () => {
      for (const cycle of [async () => "not-sent" as const, async () => { throw new Error("disk full"); }]) {
        const r = await run(cycle);
        expect(r.code).toBe(0);
        expect(r.all).toContain("Could not send your activity summary right now — it will be sent again automatically later.");
      }
    });

    test("unpaired: the cycle is not run and nothing about activity is printed", async () => {
      const r = await run(async () => "sent", null);
      expect(r.code).toBe(0);
      expect(r.seen).toEqual([]);
      expect(r.all).not.toContain("activity");
    });
  });

  test("#2 the outbox frames (and held ends) of every row it clears are dropped first; a live row's stay", async () => {
    const dir = await mkdtemp(join(tmpdir(), "nomo-reset-outbox-"));
    const sessions = join(dir, "sessions");
    const outbox = join(dir, "outbox");
    const { mkdir } = await import("node:fs/promises");
    await mkdir(sessions, { recursive: true });
    await mkdir(outbox, { recursive: true });
    await writeFile(join(sessions, "dead.json"), JSON.stringify(rec({ pid: 111 })));
    await writeFile(join(sessions, "live.json"), JSON.stringify(rec({ pid: 222 })));
    const frameFor = (sessionId: string, op: string) => JSON.stringify({
      v: 1, sessionId, op, prio: 0, pairingId: "p-1", agent: "claude", event: "e", version: "2.5.4", writtenAt: Date.now(),
      body: { v: 2, sessionId, op, prio: 0, ts: Date.now(), blob: "b" },
    });
    const t = Date.now();
    await writeFile(join(outbox, `${t}-1-0.json`), frameFor("dead", "update"));
    await writeFile(join(outbox, `${t}-1-1.held.json`), frameFor("dead", "end"));
    await writeFile(join(outbox, `${t}-1-2.json`), frameFor("live", "update"));
    let outboxAtFirstPost: string[] | undefined;
    const fetchFn = (async () => {
      outboxAtFirstPost ??= (await readdir(outbox)).sort();
      return new Response("{}");
    }) as unknown as typeof fetch;
    await reset({
      print: () => {}, fetchFn, loadConfigFn: async () => CONFIG, sessionsDir: sessions,
      watchdogPidPath: join(dir, "watchdog.pid"), isAlive: (pid) => pid === 222, commandOf: () => undefined,
      killPid: () => {}, activityCycle: async () => "skipped" as never,
    });
    // Gone BEFORE the end went out, so no later courier can replay them over the hard-deleted row.
    expect(outboxAtFirstPost).toEqual([`${t}-1-2.json`]);
    expect((await readdir(outbox)).sort()).toEqual([`${t}-1-2.json`]);
  });
});
