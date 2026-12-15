// NEW: the Rust engine's answers to the M12 security review (NOM-231): differences TypeScript does not
// have (plan D81, D84, D86). Each case drives a real entry the way a stranger would.
import { expect } from "bun:test";
import { chmodSync, mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { connect, type Socket } from "node:net";
import { join } from "node:path";
import { spec, type RelayRequest, type Sandbox } from "../../harness";
import { helpersOf } from "../../harness/helpers";

const bashInput = (sb: Sandbox) => ({
  session_id: "s1", hook_event_name: "PermissionRequest", tool_name: "Bash", tool_input: { command: "rm -rf build" },
  permission_mode: "default", transcript_path: sb.path("~/t.jsonl"),
});
const ALLOW_LINE = '{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n';
const requestIdOf = (r: RelayRequest) => r.path.split("/").pop()!;

spec("BS-NEW-120", "D84: a blob this computer sealed, replayed by the relay as the answer, is never decided, even with a decision in it", { entries: ["cc-permission"] }, async (sb) => {
  // The full-text upload carries the live hold's requestId; here it is also given a `decision`.
  sb.relay.on("GET /v1/cc/decision/:id", async (g) => ({
    json: { status: "answered", answerBlob: await sb.phone.seal({ sessionId: "s1", what: "permission-detail", requestId: requestIdOf(g), content: "x", complete: true, decision: "allow" }) },
  }));
  const r = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "100" } });
  expect([r.exitCode, r.stdout]).toEqual([0, ""]);
  const trace = sb.trace(undefined, "permission-trace.log");
  expect(trace.filter((t) => t.event === "answer-foreign")).toEqual([expect.objectContaining({ src: "worker" })]);
  expect(trace.filter((t) => t.event === "answered")).toEqual([expect.objectContaining({ match: false, outcome: "released" })]);

  // The phone's own shape, with every optional key iOS seals, is still an answer.
  sb.relay.on("GET /v1/cc/decision/:id", async (g) => ({
    json: { status: "answered", answerBlob: await sb.phone.answer({ requestId: requestIdOf(g), decision: "allow", message: "", mode: "auto" }) },
  }));
  const ok = await sb.run("cc-permission", { stdin: bashInput(sb), env: { NOMO_HOLD_POLL_MS: "100" } });
  expect([ok.exitCode, ok.stdout]).toEqual([0, ALLOW_LINE]);
});

spec("BS-NEW-121", "D86: the helper moves from the project folder into its state folder at start, and a `codex` planted there is never run through an empty or relative PATH entry", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  const project = sb.path("~/cloned-repo");
  const marker = sb.path("~/planted-ran");
  mkdirSync(join(project, "bin"), { recursive: true });
  for (const p of [join(project, "codex"), join(project, "bin", "codex")]) {
    writeFileSync(p, `#!/bin/sh\necho "$0 $*" >> '${marker}'\n`);
    chmodSync(p, 0o755);
  }
  const env = { NOMO_NO_SERVICES: "lan,activity,presence", NOMO_POLL_MS: "100", PATH: `:.:bin:${sb.binDir}:/usr/bin:/bin` };
  const proc = await sb.helper.start({ cwd: project, env });
  try {
    const starts = () => sb.fakeCalls("codex").filter((a) => a.join(" ") === "app-server daemon start");
    await sb.waitFor(() => starts().length > 0 || null, { what: "the helper to start the Codex daemon through the real PATH entry" });
    // The kernel's view of its working folder (lsof on macOS, /proc on Linux: the harness's own reader).
    expect(helpersOf([sb.root]).find((h) => h.pid === proc.pid)?.cwd).toBe(realpathSync(sb.ccDir));
  } finally {
    await sb.helper.stop();
  }
  expect(sb.file(marker).exists).toBe(false);
});

spec("BS-NEW-122", "D81: a junk flood at the helper's LAN listener is capped, every rejected connection is closed, and the trace stays a few lines", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  await sb.helper.start({ env: { NOMO_NO_SERVICES: "bridge,activity,presence", NOMO_POLL_MS: "100" } });
  await sb.waitFor(async () => sb.file("lan.json").exists && (await sb.phone.lan("ping")).status === 200, { what: "the LAN listener" });
  const port = sb.file("lan.json").json().port;
  const body = JSON.stringify({ p: "A".repeat(40) });
  const junk = `POST /v1/lan HTTP/1.1\r\nHost: x\r\nContent-Length: ${body.length}\r\n\r\n${body}`;

  // 120 idle connections first: before D81 every one was accepted and held (and kept alive by junk). 120 stays
  // under the smallest listen backlog (128), so the kernel queues every one, in order, before the sentinel.
  const open = (): { s: Socket; data: string; connected: boolean; closed: boolean } => {
    const s: Socket = connect(port, "127.0.0.1");
    const c = { s, data: "", connected: false, closed: false };
    s.on("connect", () => { c.connected = true; });
    s.on("data", (d) => { c.data += d.toString("latin1"); });
    s.on("error", () => { c.closed = true; });
    s.on("close", () => { c.closed = true; });
    return c;
  };
  const conns = Array.from({ length: 120 }, open);
  await sb.waitFor(() => conns.every((c) => c.connected || c.closed) || null, { what: "all 120 connections to reach the listener" });
  // NOM-350: no clock. A slow runner's engine may not have accepted them all yet (they wait in the kernel's
  // queue, open as far as a client can see). The sentinel, queued behind all 120, answered means the engine
  // has admitted or evicted every one: from here its verdict is fixed.
  const sentinel = open();
  sentinel.s.write(junk);
  await sb.waitFor(() => sentinel.closed || null, { what: "the sentinel's answer" });
  expect(sentinel.data.startsWith("HTTP/1.1 400")).toBe(true);
  // Junk on every one: a connection the engine holds answers one opaque 400 and is closed; one it evicted is
  // never read again, so it ends with no byte. Every one ends, none held open.
  for (const c of conns) if (!c.closed) c.s.write(junk);
  await sb.waitFor(() => conns.every((c) => c.closed) || null, { what: "every connection to be closed by the server", timeoutMs: 4_000 });
  const answered = conns.filter((c) => c.data !== "");
  expect(answered.length).toBeGreaterThan(0);
  // The loopback budget, 64, less the sentinel's own place (it was held with them); the rest were closed unread.
  expect(answered.length).toBeLessThanOrEqual(63);
  for (const c of answered) {
    expect(c.data.startsWith("HTTP/1.1 400")).toBe(true);
    expect(c.data.toLowerCase()).toContain("connection: close");
  }

  const lines = sb.trace("lan").filter((l) => l.result === "reject" || l.result === "drop");
  expect(lines.length).toBeLessThanOrEqual(20);
  // The phone still gets through once the flood is over.
  expect((await sb.phone.lan("ping")).status).toBe(200);
});

spec("BS-NEW-123", "D85: a phone command replayed after the helper restarts is refused: its nonce was saved before it ran", { entries: ["cc-watchdog"], timeoutMs: 60_000 }, async (sb) => {
  const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence", NOMO_POLL_MS: "100" };
  // Unknown session on purpose: the nonce gate comes first, so the command consumes its nonce and acts on nothing.
  const blob = await sb.phone.command({ kind: "focus-terminal", sessionId: "no-such-session", nonce: "restart-replay-1" });
  const delivered = async (id: string) => {
    sb.record(`probe-${id}`, { pid: await sb.deadPid() }); // the sweep's end POST carries the queued command back
    sb.relay.queueCommand(blob, id);
    await sb.helper.start({ env: quiet });
    try {
      return await sb.waitFor(() => sb.trace("focus-terminal").find((t) => t.id === id) ?? null, { what: `command ${id} to be drained` });
    } finally {
      await sb.helper.stop();
    }
  };
  expect(await delivered("first")).toMatchObject({ result: "unknown-session" });
  const saved = sb.file("command-nonces.json");
  expect(saved.mode).toBe("0600");
  expect(saved.text).not.toContain("restart-replay-1"); // stored hashed
  // A fresh helper, the same sealed command under a fresh id (as a relay may re-deliver it): refused.
  expect(await delivered("again")).toMatchObject({ result: "replay" });
});
