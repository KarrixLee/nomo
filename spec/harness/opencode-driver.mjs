// A stand-in OpenCode server, run by `sb.opencode(scenario)` (sandbox.ts; checklist "Harness terms", OC1/OC2).
// Never imported:   bun opencode-driver.mjs <scenario.json> [extra argv…]
// (extra argv lands in process.argv, e.g. `serve` for the shared-server cases).
//
// It imports the BUILT plugin (scenario.dist), plays OpenCode — 1.x `server()` + `hooks.event()` fired
// without awaiting, or 2.x `setup(ctx)` with a scripted `ctx.event.subscribe` stream — and appends every
// call the plugin makes on its host to scenario.log as JSON lines: {call: "post"|"get"|"prompt"|
// "interrupt"|"reply"|"form.reply"|"form.cancel"|"subscribe"|"aborted"|"init"|"listeners"|"sigint"|"exit", …}.
//
// Scenario: { dist, log, mode: "import"|"v1"|"v2", directory?, steps: Step[],
//   v1:  client?: {status?: number}  (a fake `_client.post`; omitted = no client), serverUrl?
//   v2:  setupArg?: "empty"|"undefined", ctx?: { get?: false | {[sid]: info | "throw"}, wrap?: true (get → {data}),
//        prompt?: false|"ok"|"conflict"|"error", interrupt?: boolean, reply?: boolean, form?: true (2.4.5+), subscribe?: "ok"|"throwFirst" } }
// Steps: {ev} · {sleep: ms} · {waitCall: name, count?} (until the log has that many) · {waitFile: path}
//        · {waitText: [path, text]} (until the file contains text, e.g. a trace line the plugin writes)
//        · {touch: path} (create the file: tells the case the steps before it were delivered)
//        · {listeners: label} · {sigint: true}
//        · {killBridge: true} (SIGKILL this process's `opencode-bridge` child: the plugin's engine dies mid-session;
//          found with ps; on Windows from a kernel32 process snapshot)
//   v2 with `instances: [dir, …]`: ONE server hosting several directories (the 2.x background service), one
//        `setup(ctx)` per directory, each with its own stream. `{ev, i}` goes to instance i (default 0);
//        `{dispose: i}` runs that instance's cleanup now (the others keep the shared bridge).
// After the last step it disposes (1.x `hooks.dispose()`, 2.x the returned cleanup), logs `exit`, exits 0.

import { dlopen, FFIType } from "bun:ffi";
import { spawnSync } from "node:child_process";
import { appendFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";

const s = JSON.parse(readFileSync(process.argv[2], "utf8"));
const calls = [];
const log = (entry) => { calls.push(entry); appendFileSync(s.log, `${JSON.stringify(entry)}\n`); };
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const SIGNALS = ["SIGTERM", "SIGINT", "SIGHUP", "uncaughtException", "unhandledRejection", "exit"];
process.on("SIGINT", () => log({ call: "sigint" })); // the host's own handler; the plugin must not add one

const listeners = (label) => log({ call: "listeners", label, counts: Object.fromEntries(SIGNALS.map((n) => [n, process.listenerCount(n)])) });
listeners("boot"); // before the plugin is even imported

const mod = await import(s.dist);
const plugin = mod.default;
if (s.mode === "import") {
  log({ call: "init", exportKeys: Object.keys(mod), id: plugin.id, server: typeof plugin.server, setup: typeof plugin.setup, defaultKeys: Object.keys(plugin) });
}

// 2.x: one queue per instance the steps push into, read by the plugin's own `for await`.
const streams = [];
let subscribes = 0;
function stream(signal, q) {
  subscribes += 1;
  if (s.ctx?.subscribe === "throwFirst" && subscribes === 1) {
    return { [Symbol.asyncIterator]: () => ({ next: async () => { throw new Error("stream down"); } }) };
  }
  signal.addEventListener("abort", () => { log({ call: "aborted", at: Date.now() }); q.wake(); }, { once: true });
  return (async function* () {
    while (!signal.aborted) {
      while (q.queue.length > 0) yield q.queue.shift();
      await new Promise((resolve) => { q.wake = resolve; });
    }
  })();
}

function v2ctx(directory) {
  const c = s.ctx ?? {};
  const q = { queue: [], wake: () => {} };
  streams.push(q);
  const ctx = {
    location: { directory },
    event: { subscribe: ({ types, signal }) => { log({ call: "subscribe", types, n: subscribes + 1, at: Date.now() }); return stream(signal, q); } },
    session: {},
    permission: {},
  };
  if (c.get !== false) {
    ctx.session.get = async ({ sessionID }) => {
      log({ call: "get", sessionID });
      const info = c.get?.[sessionID];
      if (info === undefined || info === "throw") throw new Error("Session.NotFoundError");
      return c.wrap ? { data: info } : info;
    };
  }
  if (c.prompt !== false) {
    ctx.session.prompt = async (input) => {
      log({ call: "prompt", input });
      if (c.prompt === "conflict") throw Object.assign(new Error("conflict"), { _tag: "Session.PromptConflictError" });
      if (c.prompt === "error") throw new Error("boom");
      return {};
    };
  }
  if (c.interrupt !== false) ctx.session.interrupt = async (input) => { log({ call: "interrupt", input }); return { interrupted: true }; };
  if (c.form === true) {
    ctx.session.form = {
      reply: async (input) => { log({ call: "form.reply", input }); },
      cancel: async (input) => { log({ call: "form.cancel", input }); },
    };
  }
  if (c.reply !== false) ctx.permission.reply = async (input) => { log({ call: "reply", input }); };
  return ctx;
}

let hooks = {};
const cleanups = [];
if (s.mode === "v1") {
  const input = { directory: s.directory };
  if (s.client) input.client = { _client: { post: async (o) => { log({ call: "post", url: o.url, body: o.body }); return { response: { status: s.client.status ?? 200 } }; } } };
  if (s.serverUrl !== undefined) input.serverUrl = s.serverUrl;
  hooks = await plugin.server(input);
  log({ call: "init", hookKeys: Object.keys(hooks ?? {}) });
} else if (s.mode === "v2") {
  for (const directory of s.instances ?? [s.directory]) {
    const arg = s.setupArg === "empty" ? {} : s.setupArg === "undefined" ? undefined : v2ctx(directory);
    const cleanup = await plugin.setup(arg);
    cleanups.push(cleanup);
    log({ call: "init", setupReturns: typeof cleanup });
  }
}

for (const step of s.steps ?? []) {
  if ("ev" in step) {
    if (s.mode === "v2") { const q = streams[step.i ?? 0]; if (q) { q.queue.push(step.ev); q.wake(); } } else void hooks.event?.({ event: step.ev }); // OpenCode never awaits it
    await sleep(20);
  } else if ("sleep" in step) {
    await sleep(step.sleep);
  } else if ("waitCall" in step) {
    const deadline = Date.now() + 15_000;
    while (calls.filter((c) => c.call === step.waitCall).length < (step.count ?? 1) && Date.now() < deadline) await sleep(20);
  } else if ("waitFile" in step) {
    const deadline = Date.now() + 15_000;
    while (!existsSync(step.waitFile) && Date.now() < deadline) await sleep(20);
  } else if ("touch" in step) {
    writeFileSync(step.touch, "");
  } else if ("waitText" in step) {
    const [path, text] = step.waitText;
    const deadline = Date.now() + 15_000;
    while (!(existsSync(path) && readFileSync(path, "utf8").includes(text)) && Date.now() < deadline) await sleep(20);
  } else if ("listeners" in step) {
    listeners(step.listeners);
  } else if ("killBridge" in step) {
    // Elsewhere ps; on Windows a Toolhelp snapshot (windowsChildren): the engine image among this process's children.
    const pids = process.platform === "win32"
      ? windowsChildren().filter((c) => /^nomo/i.test(c.exe)).map((c) => c.pid)
      : (spawnSync("/bin/ps", ["-axo", "pid=,ppid=,args="], { encoding: "utf8" }).stdout ?? "").split("\n")
        .map((l) => /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(l)).filter(Boolean)
        .filter((m) => Number(m[2]) === process.pid && m[3].includes("opencode-bridge")).map((m) => Number(m[1]));
    for (const pid of pids) try { process.kill(pid, "SIGKILL"); } catch { /* gone */ }
    log({ call: "killBridge", pids });
    await sleep(100);
  } else if ("dispose" in step) {
    const cleanup = cleanups[step.dispose];
    cleanups[step.dispose] = undefined;
    await cleanup?.();
    log({ call: "disposed", i: step.dispose });
  } else if ("sigint" in step) {
    process.kill(process.pid, "SIGINT");
    await sleep(100);
  }
}
await hooks.dispose?.();
for (const cleanup of cleanups) await cleanup?.();
log({ call: "exit" });
process.exit(0);

/** Windows: this process's children ({pid, exe}), from a kernel32 Toolhelp snapshot through bun:ffi, in
 *  milliseconds. Not PowerShell: in the sandbox's trimmed environment any cmdlet that loads a module
 *  (Get-CimInstance, Get-Process) took ~19.5 s on windows-latest, against 0.4 s with the runner's full
 *  environment from this same process (spec-pick 48651770462); the case waits 10 s. PROCESSENTRY32W
 *  (64-bit): th32ProcessID at 8, th32ParentProcessID at 32, szExeFile (WCHAR[260]) at 44, 568 bytes. */
function windowsChildren() {
  const { symbols: k } = dlopen("kernel32.dll", {
    CreateToolhelp32Snapshot: { args: [FFIType.u32, FFIType.u32], returns: FFIType.u64 },
    Process32FirstW: { args: [FFIType.u64, FFIType.ptr], returns: FFIType.i32 },
    Process32NextW: { args: [FFIType.u64, FFIType.ptr], returns: FFIType.i32 },
    CloseHandle: { args: [FFIType.u64], returns: FFIType.i32 },
  });
  const snapshot = k.CreateToolhelp32Snapshot(0x2, 0); // TH32CS_SNAPPROCESS; INVALID_HANDLE_VALUE fails the walk below
  const entry = new Uint8Array(568);
  const view = new DataView(entry.buffer);
  view.setUint32(0, entry.length, true); // dwSize
  const children = [];
  for (let ok = k.Process32FirstW(snapshot, entry); ok; ok = k.Process32NextW(snapshot, entry)) {
    if (view.getUint32(32, true) !== process.pid) continue;
    const exe = new TextDecoder("utf-16le").decode(entry.subarray(44, 564)).split("\0")[0];
    children.push({ pid: view.getUint32(8, true), exe });
  }
  k.CloseHandle(snapshot);
  return children;
}
