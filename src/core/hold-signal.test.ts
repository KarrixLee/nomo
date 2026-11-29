// A hold stopped by a catchable signal (SIGTERM — a closed terminal, Ctrl-C, Antigravity's wrapper trap)
// must withdraw the phone's card before it exits, on EVERY hook entry: one signal path, owned by
// permission.ts, and the hold's own `abandoned` exit is the termination path (NOM-234, BS-AG-265).
// Real bundles, a fake worker on 127.0.0.1, a temp HOME — nothing touches the real state dir or relay.

import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { createProcessHygiene, isolatedTestEnv } from "../test/process-hygiene";
import { encryptBlob } from "./crypto";

const { spawnTestProcess } = createProcessHygiene();
const DIST = join(import.meta.dir, "../../plugin/dist");
const KEY = new Uint8Array(32).fill(7);
const SID = "c0ffee00-0000-4000-8000-0000000000aa";

const tmps: string[] = [];
afterEach(async () => { await Promise.all(tmps.splice(0).map((d) => rm(d, { recursive: true, force: true }))); });

const claudeLike = { hook_event_name: "PermissionRequest", session_id: SID, tool_name: "Bash", tool_input: { command: "rm -rf build" }, permission_mode: "default" };
const ENTRIES: Array<{ name: string; agent: string; stdin: object; env?: Record<string, string>; stdout?: string }> = [
  { name: "cc-permission", agent: "claude", stdin: claudeLike },
  // An MCP tool: Codex's rollout reviewer gate is not authoritative for those, so it holds without a rollout.
  { name: "codex-permission", agent: "codex", stdin: { ...claudeLike, tool_name: "mcp__fs__write", tool_input: { path: "/w/a" } } },
  {
    name: "devin-approve", agent: "devin", env: { DEVIN_PROJECT_DIR: "/w/api" },
    stdin: { hook_event_name: "PermissionRequest", session_id: SID, prompt_id: "p1", tool_name: "exec", tool_input: { command: "rm -rf build" } },
  },
  {
    // Its contract is exactly one line on every path: the fallback (the wrapper has already answered).
    name: "antigravity-approve", agent: "antigravity", stdout: '{"decision":"allow"}\n',
    stdin: { conversationId: SID, workspacePaths: ["/w/api"], toolCall: { name: "run_command", args: { CommandLine: "rm -rf build" } } },
  },
];

describe("SIGTERM mid-hold withdraws the card, then exits 0 with no phone decision on stdout", () => {
  for (const entry of ENTRIES) {
    test(entry.name, async () => {
      const home = await realpath(await mkdtemp(join(tmpdir(), "nomo-hold-signal-")));
      tmps.push(home);
      const calls: string[] = [];
      const server = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(req) {
        const path = new URL(req.url).pathname;
        calls.push(`${req.method} ${path}`);
        if (path === "/v1/cc/decision") return Response.json({ hold: true });
        if (req.method === "GET" && path.startsWith("/v1/cc/decision/")) return Response.json({ status: "pending" });
        return Response.json({ ok: true });
      } });
      try {
        const cc = join(home, ".config", "cc-status");
        await mkdir(join(cc, "sessions"), { recursive: true });
        await writeFile(join(cc, "config.json"), JSON.stringify({
          url: `http://127.0.0.1:${server.port}`, pairingId: "p", pcSecret: "s", e2eKeyB64: Buffer.from(KEY).toString("base64url"),
        }), { mode: 0o600 });
        await writeFile(join(cc, "sessions", `${SID}.json`), JSON.stringify({
          op: "update", prio: 0, lastEvent: "working", ts: Date.now(), agent: entry.agent, pid: 1, sentDone: false,
        }), { mode: 0o600 });
        const proc = spawnTestProcess({
          cmd: [process.execPath, join(DIST, `${entry.name}.mjs`)],
          env: isolatedTestEnv(home, entry.env), stdin: new Blob([JSON.stringify(entry.stdin)]), stdout: "pipe", stderr: "pipe",
        });
        for (let i = 0; i < 200 && !calls.some((c) => c.startsWith("GET /v1/cc/decision/")); i++) await Bun.sleep(25);
        expect(calls).toContain("POST /v1/cc/decision"); // the card is up and the hold is polling
        const killedAt = Date.now();
        proc.kill("SIGTERM");
        const stdout = await new Response(proc.stdout).text();
        expect(await proc.exited).toBe(0);
        expect(stdout).toBe(entry.stdout ?? "");
        expect(calls).toContain("POST /v1/cc/decision/resolve");
        expect(Date.now() - killedAt).toBeLessThan(5_000); // the signal wakes the hold: no waiting out a poll round
      } finally {
        server.stop(true);
      }
    }, 20_000);
  }
});

// THE INVARIANT (NOM-235 L2): a signal never yields a decision — not a card posted after it, not an answer
// that was already on its way when it arrived. Real cc-permission bundle, fake worker, temp HOME.
describe("a signal never yields a decision", () => {
  async function sandbox(handle: (req: Request, path: string, body: Record<string, unknown>) => Promise<Response>) {
    const home = await realpath(await mkdtemp(join(tmpdir(), "nomo-hold-signal-race-")));
    tmps.push(home);
    const calls: string[] = [];
    const server = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(req) {
      const path = new URL(req.url).pathname;
      calls.push(`${req.method} ${path}`);
      const body = req.method === "POST" ? await req.json().catch(() => ({})) as Record<string, unknown> : {};
      return handle(req, path, body);
    } });
    const cc = join(home, ".config", "cc-status");
    await mkdir(join(cc, "sessions"), { recursive: true });
    await writeFile(join(cc, "config.json"), JSON.stringify({
      url: `http://127.0.0.1:${server.port}`, pairingId: "p", pcSecret: "s", e2eKeyB64: Buffer.from(KEY).toString("base64url"),
    }), { mode: 0o600 });
    // A record younger than a minute: a hold:false answer is re-asked once (the hold-retry wait).
    await writeFile(join(cc, "sessions", `${SID}.json`), JSON.stringify({
      op: "update", prio: 0, lastEvent: "working", ts: Date.now(), agent: "claude", pid: 1, sentDone: false,
    }), { mode: 0o600 });
    const proc = spawnTestProcess({
      cmd: [process.execPath, join(DIST, "cc-permission.mjs")],
      env: isolatedTestEnv(home), stdin: new Blob([JSON.stringify(claudeLike)]), stdout: "pipe", stderr: "pipe",
    });
    return { proc, calls, stop: () => server.stop(true) };
  }

  test("signalled during the hold-retry wait: no second card is posted, nothing is printed", async () => {
    let signal = (): void => {};
    const box = await sandbox(async (_req, path) => {
      if (path === "/v1/cc/decision") { signal(); return Response.json({ hold: false }); } // round 1 lands, then the signal
      return Response.json({ ok: true });
    });
    signal = () => { setTimeout(() => box.proc.kill("SIGTERM"), 50); signal = () => {}; };
    try {
      const stdout = await new Response(box.proc.stdout).text();
      expect(await box.proc.exited).toBe(0);
      expect(stdout).toBe("");
      expect(box.calls.filter((c) => c === "POST /v1/cc/decision")).toHaveLength(1);
    } finally {
      box.stop();
    }
  }, 20_000);

  test("signalled while the poll that carries the answer is in flight: the answer is not printed, the card is withdrawn", async () => {
    let requestId = "";
    const box = await sandbox(async (_req, path, body) => {
      if (path === "/v1/cc/decision") { requestId = String(body.requestId); return Response.json({ hold: true }); }
      if (path.startsWith("/v1/cc/decision/") && path !== "/v1/cc/decision/resolve") {
        box.proc.kill("SIGTERM"); // the signal arrives while this GET is still unanswered…
        await Bun.sleep(300);
        // …and the phone's Allow comes back on it anyway.
        return Response.json({ status: "answered", answerBlob: await encryptBlob(KEY, { requestId, decision: "allow" }) });
      }
      return Response.json({ ok: true });
    });
    try {
      const stdout = await new Response(box.proc.stdout).text();
      expect(await box.proc.exited).toBe(0);
      expect(stdout).toBe("");
      expect(box.calls).toContain("POST /v1/cc/decision/resolve");
    } finally {
      box.stop();
    }
  }, 20_000);
});
