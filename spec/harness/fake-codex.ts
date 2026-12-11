// A stand-in Codex app-server, run by `sb.codexAppServer()` (sandbox.ts). Never imported.
//
//   bun fake-codex.ts daemon <codexHome>   listen on <codexHome>/app-server-control/app-server-control.sock
//                                          (the helper only builds its bridge when that socket accepts);
//                                          removes the socket when stopped
//   bun fake-codex.ts proxy                what the helper spawns as `codex app-server proxy`: the websocket
//                                          server side of the upgrade + JSON-RPC, on stdin/stdout
//
// $NOMO_SPEC_FAKE_CODEX is a directory shared with the case:
//   script.json   { connections?: ("ok" | "bad-accept" | "exit")[]  (the n-th spawn's handshake, the last one
//                   repeats; default ["ok"]),
//                   loaded?: string[][]  (thread/loaded/list pages),
//                   errors?: {[method]: {code, message}}  (answer that method with this JSON-RPC error),
//                   delays?: {[method]: ms}  (hold that method's answer this long) }
//                 Re-read on every request, so a case may rewrite it mid-connection (e.g. a new loaded page).
//   log.jsonl     appended: {at, pid, kind: spawn | upgrade | frame | recv | sent | stdin-end, …}
//   send/*.json   the case drops messages here; a connected proxy sends each one (in name order) and deletes
//                 it. A JSON-RPC object goes out as a text frame; {"$raw": base64} as raw bytes;
//                 {"$endStdout": true} closes stdout (the proxy's "daemon went away" signal).

import { createHash } from "node:crypto";
import { appendFileSync, closeSync, existsSync, fstatSync, mkdirSync, readdirSync, readFileSync, rmSync, unlinkSync } from "node:fs";
import { join } from "node:path";

const [mode, arg] = process.argv.slice(2);
const dir = process.env.NOMO_SPEC_FAKE_CODEX ?? "";
const log = (entry: Record<string, unknown>): void => {
  appendFileSync(join(dir, "log.jsonl"), `${JSON.stringify({ at: Date.now(), pid: process.pid, ...entry })}\n`);
};

if (mode === "daemon") {
  const home = arg!;
  mkdirSync(join(home, "app-server-control"), { recursive: true });
  const server = Bun.listen({ unix: join(home, "app-server-control", "app-server-control.sock"), socket: { data() {} } });
  const cleanup = (): void => { server.stop(true); rmSync(join(home, "app-server-control"), { recursive: true, force: true }); };
  process.on("exit", cleanup);
  for (const sig of ["SIGTERM", "SIGINT"] as const) process.on(sig, () => process.exit(0));
  setInterval(() => {}, 1 << 30);
} else if (mode === "proxy") {
  proxy();
} else {
  process.exit(1);
}

function proxy(): void {
  const script = JSON.parse(readFileSync(join(dir, "script.json"), "utf8")) as {
    connections?: string[]; loaded?: string[][]; errors?: Record<string, { code: number; message: string }>;
  };
  const logPath = join(dir, "log.jsonl");
  const index = existsSync(logPath) ? readFileSync(logPath, "utf8").split("\n").filter((l) => l.includes('"kind":"spawn"')).length : 0;
  const plan = script.connections ?? ["ok"];
  const handshake = plan[Math.min(index, plan.length - 1)];
  log({ kind: "spawn", argv: process.argv.slice(2), index });
  if (handshake === "exit") process.exit(1);

  let buf = Buffer.alloc(0);
  let upgraded = false;
  let stdoutEnded = false;
  const write = (bytes: Uint8Array | string): void => { if (!stdoutEnded) process.stdout.write(bytes); };
  // `process.stdout.end()` does not close the pipe: bun keeps its own dup of fd 1, so the helper read no EOF
  // until the proxy died (its next answer wrote after end and crashed it), and then EOF and exit raced
  // (BS-HD-54). Close fd 1 and bun's dup of it (found by the pipe's identity): EOF now, with the proxy alive.
  // Never fd 0 or fd 2 (stderr is its own pipe; the helper only keeps its tail for an exit message). When the
  // identity is unknown (ino 0, as libuv reports for a Windows pipe) or stderr shares stdout's pipe, there is
  // no safe way to find the dup: plain end(). (The helper never spawns the proxy on Windows: no Codex bridge.)
  const endStdout = (): void => {
    stdoutEnded = true;
    const id = (fd: number): string | undefined => {
      try { const st = fstatSync(fd); return st.ino ? `${st.dev}:${st.ino}` : undefined; } catch { return undefined; }
    };
    const out = id(1);
    if (out === undefined || id(2) === out) { process.stdout.end(); return; }
    closeSync(1);
    // ponytail: scans fds 3..255; a stand-in has a handful open.
    for (let fd = 3; fd < 256; fd++) if (id(fd) === out) closeSync(fd);
  };
  /** One unmasked server frame. */
  const frame = (opcode: number, payload: Buffer): Buffer => {
    const n = payload.length;
    const head = n < 126 ? Buffer.from([0x80 | opcode, n])
      : n <= 0xffff ? Buffer.from([0x80 | opcode, 126, n >> 8, n & 0xff])
        : Buffer.concat([Buffer.from([0x80 | opcode, 127]), (() => { const b = Buffer.alloc(8); b.writeBigUInt64BE(BigInt(n)); return b; })()]);
    return Buffer.concat([head, payload]);
  };
  const sendJson = (msg: unknown): void => write(frame(0x1, Buffer.from(JSON.stringify(msg))));

  type Script = typeof script & { delays?: Record<string, number> };
  const current = (): Script => { try { return JSON.parse(readFileSync(join(dir, "script.json"), "utf8")); } catch { return script; } };
  const answer = (msg: { method: string; id: unknown; params?: Record<string, any> }): void => {
    const live = current();
    const wait = live.delays?.[msg.method];
    if (wait) { setTimeout(() => reply(msg, live), wait); return; }
    reply(msg, live);
  };
  const reply = (msg: { method: string; id: unknown; params?: Record<string, any> }, script: Script): void => {
    const p = msg.params ?? {};
    const pages = script.loaded ?? [[]];
    const page = typeof p.cursor === "string" ? Number(p.cursor.slice(1)) : 0;
    const results: Record<string, unknown> = {
      initialize: { userAgent: "codex-fake/0.167.0" },
      "thread/loaded/list": { data: pages[page] ?? [], nextCursor: page + 1 < pages.length ? `p${page + 1}` : null },
      "thread/resume": { thread: { id: p.threadId } },
      "thread/read": { thread: { id: p.threadId, status: { type: "idle" } } },
      "turn/interrupt": {},
    };
    const error = script.errors?.[msg.method];
    if (error) return sendJson({ id: msg.id, error });
    sendJson(msg.method in results ? { id: msg.id, result: results[msg.method] } : { id: msg.id, error: { code: -32601, message: "unknown method" } });
  };

  const pump = (): void => {
    if (!upgraded) {
      const end = buf.indexOf("\r\n\r\n");
      if (end < 0) return;
      const text = buf.subarray(0, end + 4).toString("latin1");
      buf = buf.subarray(end + 4);
      log({ kind: "upgrade", text });
      const key = /^sec-websocket-key:\s*(\S+)/im.exec(text)?.[1] ?? "";
      const accept = handshake === "bad-accept"
        ? "d3Jvbmctd3Jvbmctd3Jvbmc="
        : createHash("sha1").update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest("base64");
      write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
      upgraded = true;
    }
    for (;;) {
      if (buf.length < 2) return;
      const b0 = buf[0]!;
      const masked = (buf[1]! & 0x80) !== 0;
      let len = buf[1]! & 0x7f;
      let off = 2;
      if (len === 126) { if (buf.length < 4) return; len = buf.readUInt16BE(2); off = 4; }
      else if (len === 127) { if (buf.length < 10) return; len = Number(buf.readBigUInt64BE(2)); off = 10; }
      const maskLen = masked ? 4 : 0;
      if (buf.length < off + maskLen + len) return;
      const mask = buf.subarray(off, off + maskLen);
      const payload = Buffer.from(buf.subarray(off + maskLen, off + maskLen + len));
      if (masked) for (let i = 0; i < len; i++) payload[i] = payload[i]! ^ mask[i % 4]!;
      const opcode = b0 & 0x0f;
      buf = buf.subarray(off + maskLen + len);
      log({ kind: "frame", opcode, fin: (b0 & 0x80) !== 0, masked, len, ...(opcode >= 0x8 ? { payload: payload.toString("hex") } : {}) });
      if (opcode === 0x8) { write(frame(0x8, payload)); continue; }
      if (opcode === 0x9) { write(frame(0xa, payload)); continue; }
      if (opcode !== 0x1) continue;
      const msg = JSON.parse(payload.toString("utf8"));
      log({ kind: "recv", msg });
      if (typeof msg.method === "string" && msg.id !== undefined) answer(msg);
    }
  };

  process.stdin.on("data", (chunk: Buffer) => { buf = Buffer.concat([buf, chunk]); pump(); });
  process.stdin.on("end", () => { log({ kind: "stdin-end" }); process.exit(0); });

  const inbox = join(dir, "send");
  setInterval(() => {
    if (!upgraded || !existsSync(inbox)) return;
    for (const name of readdirSync(inbox).sort()) {
      const path = join(inbox, name);
      const item = JSON.parse(readFileSync(path, "utf8"));
      unlinkSync(path);
      log({ kind: "sent", item });
      if (item.$raw) write(Buffer.from(item.$raw, "base64"));
      else if (item.$endStdout) endStdout();
      else sendJson(item);
    }
  }, 20);
}
