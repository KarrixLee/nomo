// NOM-242: no raw process command line is ever persisted. `ps` prints an EMPTY-argv[0] process's
// first environment variable as an argument, so a raw `ppid_command` could carry a secret to disk.
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, test } from "bun:test";
import { b64url } from "./crypto";
import { REDACTED, REDACTED_COMMAND_MAX_CHARS, redactCommandLine, scrubTraceCommandLines } from "./shared";
import { createProcessHygiene, isolatedTestEnv } from "../test/process-hygiene";

const { spawnTestProcess } = createProcessHygiene();

describe("redactCommandLine", () => {
  test("keeps the executable and the classifier flags; every value and positional is redacted", () => {
    expect(redactCommandLine("claude -p --output-format stream-json --model opus \"fix the bug\""))
      .toBe(`claude -p --output-format ${REDACTED}`);
    expect(redactCommandLine("/opt/claude --fork-session --resume /Users/x/.claude/a.jsonl --reply-on-resume"))
      .toBe(`/opt/claude --fork-session --resume ${REDACTED} --reply-on-resume`);
    expect(redactCommandLine("claude --resume=0d0d0d0d-1111 --api-key sk-live-123"))
      .toBe(`claude --resume=${REDACTED} ${REDACTED}`);
    expect(redactCommandLine("claude daemon run --origin transient")).toBe("claude daemon run --origin transient");
    expect(redactCommandLine("/x/claude.app/Contents/MacOS/claude --bg-spare 3 --bg-pty-host"))
      .toBe(`/x/claude.app/Contents/MacOS/claude --bg-spare ${REDACTED} --bg-pty-host`);
  });

  test("the persisted-line Codex classifiers still see what they key on", () => {
    expect(redactCommandLine("/Users/x/.codex/standalone/1.2/codex app-server --listen unix:///tmp/s.sock"))
      .toBe(`/Users/x/.codex/standalone/1.2/codex app-server ${REDACTED}`);
    expect(redactCommandLine("codex exec --json \"do it\"")).toBe(`codex exec ${REDACTED}`);
    expect(redactCommandLine("codex --yolo")).toBe(`codex ${REDACTED}`);
  });

  test("env-looking tokens are never kept — not as an argument, not as the executable", () => {
    // The empty-argv[0] shift: macOS ps prints `9 SECRETX=hunter2` for `exec -a "" sleep 9`.
    expect(redactCommandLine("9 SECRETX=hunter2")).toBe(REDACTED);
    expect(redactCommandLine("SECRETX=hunter2")).toBe(REDACTED);
    expect(redactCommandLine("/bin/sleep SECRETX=hunter2 exec=hunter2")).toBe(`/bin/sleep ${REDACTED}`);
    expect(redactCommandLine("/a=b/claude -p")).toBe(`${REDACTED} -p`);
    // A bare first token is only kept when it is a known agent name (a shifted argument is not).
    expect(redactCommandLine("hunter2 -p")).toBe(`${REDACTED} -p`);
    expect(redactCommandLine("-zsh")).toBe(REDACTED);
    for (const out of [redactCommandLine("9 SECRETX=hunter2"), redactCommandLine("claude --x=hunter2 hunter2")]) {
      expect(out).not.toContain("hunter2");
    }
  });

  test("hard length cap, idempotent", () => {
    const long = `claude ${"-p ".repeat(500)}`;
    const out = redactCommandLine(long);
    expect(out.length).toBeLessThanOrEqual(REDACTED_COMMAND_MAX_CHARS);
    expect(out.endsWith(REDACTED)).toBe(true);
    expect(redactCommandLine(`/${"d".repeat(500)}/claude -p`)).toBe(`${REDACTED} -p`);
    for (const raw of [long, "/opt/codex app-server --x 1", "9 SECRETX=hunter2", "claude --resume=a b c"]) {
      expect(redactCommandLine(redactCommandLine(raw))).toBe(redactCommandLine(raw));
    }
  });
});

/** Every file under `dir`, recursively, as text. */
async function allFileText(dir: string): Promise<Array<{ path: string; text: string }>> {
  const out: Array<{ path: string; text: string }> = [];
  for (const entry of await readdir(dir, { withFileTypes: true, recursive: true })) {
    if (!entry.isFile()) continue;
    const path = join(entry.parentPath, entry.name);
    out.push({ path, text: await readFile(path, "utf8") });
  }
  return out;
}

describe("no raw argv on disk (NOM-242)", () => {
  const SECRET = "hunter2-nom242-probe";
  const claudeEntry = join(import.meta.dir, "../entries/cc-status.ts");

  async function setup(): Promise<{ home: string; ccDir: string; stop: () => Promise<void>; url: string }> {
    const server = Bun.serve({ port: 0, fetch: () => new Response("{}", { status: 200 }) });
    const home = await mkdtemp(join(tmpdir(), "nom242-"));
    const ccDir = join(home, "state");
    await mkdir(join(ccDir, "sessions"), { recursive: true });
    const url = `http://127.0.0.1:${server.port}`;
    await writeFile(join(ccDir, "config.json"), JSON.stringify({
      url, pairingId: "p", pcSecret: "s", e2eKeyB64: b64url(new Uint8Array(32).fill(9)),
    }));
    return { home, ccDir, url, stop: async () => { await server.stop(true); await rm(home, { recursive: true, force: true }); } };
  }

  test("a hook whose parent has an empty argv[0] writes the parent's env var into NO file", async () => {
    const { home, ccDir, stop } = await setup();
    try {
      const sessionId = "24224224-2422-4242-8242-242242242242";
      const hookEnv = isolatedTestEnv(home, { NOMO_CC_DIR: ccDir });
      const assignments = Object.entries(hookEnv)
        .filter((e): e is [string, string] => typeof e[1] === "string" && /^[A-Z_][A-Z0-9_]*$/.test(e[0]))
        .map(([k, v]) => `${k}='${v.replaceAll("'", "'\\''")}'`).join(" ");
      // The hook's PARENT is a real `sh` with argv[0] = "" whose FIRST env var is the secret (perl's
      // indirect exec sets argv[0]; `env -i` makes the env exactly that one var). `; :` stops sh from
      // exec-ing the hook in its place, so process.ppid really is that sh.
      const script = `/usr/bin/env ${assignments} "${process.execPath}" "${claudeEntry}"; :`;
      const proc = spawnTestProcess({
        cmd: ["/usr/bin/env", "-i", `NOMO_SECRET_PROBE=${SECRET}`, "/usr/bin/perl", "-e", "exec {'/bin/sh'} '', '-c', $ARGV[0]", script],
        stdin: Buffer.from(JSON.stringify({ session_id: sessionId, hook_event_name: "UserPromptSubmit", cwd: "/x/api-status", prompt: "hi" })),
        stdout: "ignore",
        stderr: "ignore",
      });
      await proc.exited;

      const record = JSON.parse(await readFile(join(ccDir, "sessions", `${sessionId}.json`), "utf8"));
      expect(typeof record.origin?.ppid_command).toBe("string"); // the path really ran
      const trace = await readFile(join(ccDir, "session-trace.log"), "utf8");
      expect(trace).toContain("\"ppid_command\"");
      for (const { path, text } of await allFileText(ccDir)) {
        expect({ path, leaked: text.includes(SECRET) }).toEqual({ path, leaked: false });
      }
    } finally {
      await stop();
    }
  });

  test("a pre-2.5.4 record and trace line carrying raw argv are scrubbed", async () => {
    const { home, ccDir, stop } = await setup();
    try {
      const sessionId = "35335335-3533-4353-8353-353353353353";
      const raw = `9 NOMO_SECRET_PROBE=${SECRET}`;
      await writeFile(join(ccDir, "sessions", `${sessionId}.json`), JSON.stringify({
        pid: process.pid, machine: "m", label: "api-status", ts: Date.now(), lastEvent: "working", op: "update", prio: 1,
        origin: { hook_event_name: "SessionStart", ppid: 9, ppid_command: raw },
      }));
      const tracePath = join(ccDir, "session-trace.log");
      await writeFile(tracePath, [
        JSON.stringify({ ts: 1, event: "suppress", sessionId: "a" }),
        JSON.stringify({ ts: 2, event: "create", sessionId, origin: { hook_event_name: "SessionStart", ppid: 9, ppid_command: raw } }),
        `{"ts":3,"event":"create","origin":{"ppid_command":"${SECRET}`, // a torn line
        "",
      ].join("\n"));

      // The record: its next hook write re-redacts the inherited origin.
      const proc = spawnTestProcess({
        cmd: [process.execPath, claudeEntry],
        env: isolatedTestEnv(home, { NOMO_CC_DIR: ccDir }),
        stdin: Buffer.from(JSON.stringify({ session_id: sessionId, hook_event_name: "PostToolUse", cwd: "/x/api-status", tool_name: "Bash" })),
        stdout: "ignore",
        stderr: "ignore",
      });
      await proc.exited;
      const record = JSON.parse(await readFile(join(ccDir, "sessions", `${sessionId}.json`), "utf8"));
      expect(record.origin).toEqual({ hook_event_name: "SessionStart", ppid: 9, ppid_command: REDACTED });

      // The trace: the watchdog's start-up scrub.
      await scrubTraceCommandLines(tracePath);
      const lines = (await readFile(tracePath, "utf8")).split("\n").filter(Boolean).map((l) => JSON.parse(l));
      expect(lines.find((l) => l.ts === 1)).toEqual({ ts: 1, event: "suppress", sessionId: "a" });
      expect(lines.find((l) => l.ts === 2)?.origin.ppid_command).toBe(REDACTED);
      for (const { path, text } of await allFileText(ccDir)) {
        expect({ path, leaked: text.includes(SECRET) }).toEqual({ path, leaked: false });
      }
      const before = await readFile(tracePath, "utf8");
      await scrubTraceCommandLines(tracePath);
      expect(await readFile(tracePath, "utf8")).toBe(before);
    } finally {
      await stop();
    }
  });
});
