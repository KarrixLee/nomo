// AG: Phone replies inbox — a sealed send-message / cancel-message reaches the helper on a sweep and is
// queued, resumed in a headless agy, or refused, with a one-letter receipt the phone reads back. The
// hook side (a sync PreInvocation) prunes, evicts and refuses what it cannot deliver.
import { expect } from "bun:test";
import { mkdirSync, readFileSync, readdirSync, realpathSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { spec, type Sandbox } from "../../harness";

const CONV = "c0ffee00-0000-4000-8000-000000000001";
const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence,usage" };
const inbox = (mid: string) => `sessions/${CONV}.${mid}.agy-inbox`;
const receipt = (mid: string) => `sessions/${CONV}.${mid}.agy-reply`;
const DAY = 86_400_000;

/** An Antigravity row with a sealed blob (the helper republishes it with the receipts). */
async function agyRecord(sb: Sandbox, fields: Record<string, unknown> = {}): Promise<void> {
  sb.record(CONV, { agent: "antigravity", blob: await sb.phone.seal({ status: "working", agent: "antigravity" }), ...fields });
}
/** A finished `agy` CLI row whose owner is gone, in an existing workspace: a reply resumes it. */
async function idleCliRecord(sb: Sandbox): Promise<string> {
  const cwd = sb.path("~/w/proj");
  mkdirSync(cwd, { recursive: true });
  await agyRecord(sb, {
    op: "done", lastEvent: "done", pid: await sb.deadPid(), cwd,
    transcript: sb.path(`~/.gemini/antigravity-cli/brain/${CONV}/transcript_full.jsonl`),
  });
  return cwd;
}

let triggers = 0;
/** Deliver phone commands on one helper sweep: a dead row's end POST carries them back. */
async function sweepWith(sb: Sandbox, commands: Record<string, unknown>[], env: Record<string, string | undefined> = {}): Promise<void> {
  sb.record(`trigger-${++triggers}`, { pid: await sb.deadPid() });
  for (const c of commands) sb.relay.queueCommand(await sb.phone.command({ kind: "send-message", sessionId: CONV, ...c }));
  const r = await sb.helper.sweepOnce({ env: { ...quiet, ...env } });
  expect(r.exitCode).toBe(0);
}
/** A long-running helper with the LAN listener and no sweep for the rest of the case. */
async function residentHelper(sb: Sandbox, env: Record<string, string> = {}): Promise<void> {
  // Past the first sweep: a case then writes rows only the next sweep (ten minutes away) would act on.
  await sb.helper.startPastFirstSweep({ env: { NOMO_NO_SERVICES: "bridge,activity,presence,usage", NOMO_POLL_MS: "600000", ...env } });
  await sb.lanReady();
}
/** A send-message over LAN; resolves once its receipt is on disk. */
async function lanSend(sb: Sandbox, mid: string, text: string): Promise<void> {
  const sent = await sb.phone.lan("command", { blob: await sb.phone.command({ kind: "send-message", sessionId: CONV, mid, text }) });
  expect(sent.reply?.payload).toEqual({ ok: true });
  await sb.waitFor(() => sb.file(receipt(mid)).text, { what: `the receipt for ${mid}` });
}
const results = (sb: Sandbox) => sb.trace("focus-terminal").filter((t) => t.sessionId === CONV).map((t) => t.result);
/** The `replies` map of every frame the relay got for the conversation. */
const published = async (sb: Sandbox) => {
  const out: unknown[] = [];
  for (const e of sb.relay.find("POST /v1/cc/event")) {
    if (e.json.sessionId !== CONV || !e.json.blob) continue;
    const blob = await sb.phone.open(e.json.blob);
    if ("replies" in blob) out.push(blob.replies);
  }
  return out;
};
const convFiles = (sb: Sandbox) => sb.ls("sessions").filter((n) => n.startsWith(`${CONV}.`) && n !== `${CONV}.json`);

/** A fake `agy` that records its cwd and argv (NUL-separated), then waits for `<out>/stop` (≤ 15 s). */
function fakeAgy(sb: Sandbox, path: string): { out: string; runs: () => { pid: number; argv: string[]; cwd: string }[]; stop: () => void } {
  const out = join(sb.root, `agy-out-${Math.random().toString(36).slice(2)}`);
  mkdirSync(out, { recursive: true });
  sb.write(path, [
    "#!/bin/sh",
    // cwd first, then argv renamed into place: argv.<pid> is the "it ran" marker runs() lists, so it must
    // only appear once both files are whole.
    `pwd -P > "${out}/cwd.$$"`,
    `for a in "$@"; do printf '%s\\0' "$a"; done > "${out}/.argv.$$" && mv "${out}/.argv.$$" "${out}/argv.$$"`,
    `i=0; while [ ! -e '${out}/stop' ] && [ $i -lt 150 ]; do sleep 0.1; i=$((i+1)); done`,
  ].join("\n"), { mode: 0o755 });
  return {
    out,
    runs: () => readdirSync(out).filter((n) => n.startsWith("argv.")).map((n) => {
      const pid = Number(n.slice(5));
      return { pid, argv: readFileSync(join(out, n), "utf8").split("\0").slice(0, -1), cwd: readFileSync(join(out, `cwd.${pid}`), "utf8").trim() };
    }),
    stop: () => writeFileSync(join(out, "stop"), ""),
  };
}
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };

spec("BS-AG-205", "a send-message for a running turn is queued: receipt q first, a 0600 message file, a republished frame", { entries: ["cc-watchdog"] }, async (sb) => {
  await agyRecord(sb);
  const t0 = Date.now();
  await sweepWith(sb, [{ mid: "mid-aaaaaaaa", text: "hi" }]);

  const msg = sb.file(inbox("mid-aaaaaaaa"));
  expect(msg.mode).toBe("0600");
  const m = msg.json();
  expect(Object.keys(m)).toEqual(["mid", "text", "ts"]);
  expect(m).toMatchObject({ mid: "mid-aaaaaaaa", text: "hi" });
  expect(m.ts).toBeGreaterThanOrEqual(t0);
  expect(sb.file(receipt("mid-aaaaaaaa")).text).toBe("q");
  expect(sb.file(receipt("mid-aaaaaaaa")).mode).toBe("0600");
  expect(statSync(sb.path(receipt("mid-aaaaaaaa"))).mtimeMs).toBeLessThanOrEqual(statSync(msg.path).mtimeMs);
  expect(results(sb)).toEqual(["reply-queued"]);
  expect(await published(sb)).toEqual([{ "mid-aaaaaaaa": "q" }]);
});

spec("BS-AG-206", "a re-sent mid is a duplicate; cancel withdraws a queued message once, then it is too late", { entries: ["cc-watchdog"] }, async (sb) => {
  await agyRecord(sb);
  await sweepWith(sb, [{ mid: "mid-aaaaaaaa", text: "hi" }]);
  const first = sb.file(inbox("mid-aaaaaaaa")).text;

  await sweepWith(sb, [{ mid: "mid-aaaaaaaa", text: "hi again" }]);
  expect(sb.file(inbox("mid-aaaaaaaa")).text).toBe(first);
  expect(convFiles(sb)).toEqual([`${CONV}.mid-aaaaaaaa.agy-inbox`, `${CONV}.mid-aaaaaaaa.agy-reply`]);

  await sweepWith(sb, [{ kind: "cancel-message", mid: "mid-aaaaaaaa" }]);
  expect(sb.file(inbox("mid-aaaaaaaa")).exists).toBe(false);
  expect(sb.file(receipt("mid-aaaaaaaa")).text).toBe("c");

  await sweepWith(sb, [{ kind: "cancel-message", mid: "mid-aaaaaaaa" }]);
  expect(convFiles(sb)).toEqual([`${CONV}.mid-aaaaaaaa.agy-reply`]);
  expect(sb.file(receipt("mid-aaaaaaaa")).text).toBe("c");
  expect(results(sb)).toEqual(["reply-queued", "reply-duplicate", "reply-cancelled", "reply-too-late"]);
});

spec("BS-AG-207", "bad text (control chars, too long, blank) or a bad mid writes nothing and publishes nothing", { entries: ["cc-watchdog"] }, async (sb) => {
  await agyRecord(sb);
  await sweepWith(sb, [
    { mid: "mid-text-nul", text: "a\u0000b" },
    { mid: "mid-text-tab", text: "a\tb" },
    { mid: "mid-text-long", text: "x".repeat(4001) },
    { mid: "mid-text-blank", text: "   \n " },
    { mid: "../x", text: "hi" },
    { mid: "short", text: "hi" },
    { mid: "has.dot12345", text: "hi" },
  ]);

  expect(results(sb)).toEqual(Array(7).fill("malformed"));
  expect(convFiles(sb)).toEqual([]);
  expect(await published(sb)).toEqual([]);
});

spec("BS-AG-208", "a reply to an idle desktop-app conversation is refused with receipt x", { entries: ["cc-watchdog"] }, async (sb) => {
  // A live owner: a desktop-app row whose owner died is reaped by the same sweep before any reply routes.
  await agyRecord(sb, { op: "done", lastEvent: "done", cwd: "/w/proj", transcript: sb.path(`~/.gemini/antigravity/brain/${CONV}/transcript_full.jsonl`) });
  await sweepWith(sb, [{ mid: "mid-aaaaaaaa", text: "hi" }]);

  expect(sb.file(receipt("mid-aaaaaaaa")).text).toBe("x");
  expect(sb.file(inbox("mid-aaaaaaaa")).exists).toBe(false);
  expect(results(sb)).toEqual(["reply-rejected"]);
});

spec("BS-AG-209", "an idle agy CLI conversation is resumed headless once; later messages queue behind it, then ride the next resume", { entries: ["cc-watchdog"] }, async (sb) => {
  const cwd = await idleCliRecord(sb);
  const agy = fakeAgy(sb, join(sb.root, "fake-agy"));
  // Over LAN to a resident helper: a sweep in between would resume the left-over message on its own
  // (BS-AG-212) before the new one arrives.
  await residentHelper(sb, { NOMO_AGY_BIN: join(sb.root, "fake-agy") });
  try {
    await lanSend(sb, "mid-aaaaaaaa", "write the notes");
    const [run, ...more] = await sb.waitFor(() => agy.runs().length > 0 && agy.runs(), { what: "the fake agy started" });
    expect(more).toEqual([]);
    expect(run!.argv).toEqual(["--conversation", CONV, "--print=write the notes"]);
    expect(run!.cwd).toBe(realpathSync(cwd));
    expect(sb.file(receipt("mid-aaaaaaaa")).text).toBe("w");
    await sb.waitFor(() => sb.file(`sessions/${CONV}.agy-resume`).text === String(run!.pid), { what: "the resume marker" });

    await lanSend(sb, "mid-bbbbbbbb", "left over");
    // The q receipt is written FIRST, then the message file (AG-246), so the receipt lanSend waits for can
    // land before the message: wait for the message itself.
    await sb.waitFor(() => sb.file(inbox("mid-bbbbbbbb")).exists || null, { what: "the queued message file" });
    expect(sb.file(receipt("mid-bbbbbbbb")).text).toBe("q");
    expect(agy.runs()).toHaveLength(1);

    agy.stop();
    await sb.waitFor(() => !alive(run!.pid), { what: "the fake agy exited" });
    await lanSend(sb, "mid-cccccccc", "new");
    const second = await sb.waitFor(() => agy.runs().find((r) => r.pid !== run!.pid), { what: "a second agy" });
    expect(second.argv).toEqual(["--conversation", CONV, "--print=left over\n\nnew"]);
    expect(results(sb)).toEqual(["reply-resumed", "reply-queued", "reply-resumed"]);
  } finally {
    agy.stop();
  }
});

spec("BS-AG-210", "when agy cannot be started the message stays queued (receipt back to q)", { entries: ["cc-watchdog"] }, async (sb) => {
  await idleCliRecord(sb);
  await sweepWith(sb, [{ mid: "mid-aaaaaaaa", text: "write the notes" }], { NOMO_AGY_BIN: join(sb.root, "no-such-agy") });

  expect(sb.file(inbox("mid-aaaaaaaa")).json()).toMatchObject({ mid: "mid-aaaaaaaa", text: "write the notes" });
  expect(sb.file(receipt("mid-aaaaaaaa")).text).toBe("q");
  expect(results(sb)).toEqual(["reply-queued"]);
});

spec("BS-AG-211", "a resumed agy that died before its first step: its w receipts become x and the marker goes", async (sb) => {
  await idleCliRecord(sb);
  sb.write(`sessions/${CONV}.agy-resume`, String(await sb.deadPid()));
  sb.write(receipt("mid-aaaaaaaa"), "w");
  await sb.helper.sweepOnce({ env: quiet });

  expect(sb.file(receipt("mid-aaaaaaaa")).text).toBe("x");
  expect(sb.file(`sessions/${CONV}.agy-resume`).exists).toBe(false);
  expect(sb.trace("reply")).toContainEqual(expect.objectContaining({ sessionId: CONV, result: "resume-died", mids: ["mid-aaaaaaaa"] }));
});

spec("BS-AG-212", "the helper resumes a message stranded behind an owner that has exited, once", async (sb) => {
  await idleCliRecord(sb);
  sb.write(receipt("mid-aaaaaaaa"), "q");
  sb.write(inbox("mid-aaaaaaaa"), { mid: "mid-aaaaaaaa", text: "stranded", ts: Date.now() - 5_000 });
  const agy = fakeAgy(sb, join(sb.root, "fake-agy"));
  const env = { ...quiet, NOMO_AGY_BIN: join(sb.root, "fake-agy") };
  try {
    await sb.helper.sweepOnce({ env });
    const [run] = await sb.waitFor(() => agy.runs().length > 0 && agy.runs(), { what: "the fake agy started" });
    expect(run!.argv).toEqual(["--conversation", CONV, "--print=stranded"]);
    expect(sb.file(receipt("mid-aaaaaaaa")).text).toBe("w");
    expect(sb.file(inbox("mid-aaaaaaaa")).exists).toBe(false);

    await sb.helper.sweepOnce({ env });
    await Bun.sleep(200);
    expect(agy.runs()).toHaveLength(1);
  } finally {
    agy.stop();
  }
});

spec("BS-AG-213", "a sync PreInvocation prunes day-old inbox, receipt, nudge, resume and claim files of any conversation", async (sb) => {
  await agyRecord(sb);
  const old = Date.now() - 2 * DAY;
  const aged = [
    `${CONV}.mid-aaaaaaaa.agy-inbox`, `${CONV}.mid-aaaaaaaa.agy-reply`, `${CONV}.agy-nudge`, `${CONV}.agy-resume`,
    `${CONV}.mid-bbbbbbbb.agy-inbox.123.take`, `${CONV}.mid-cccccccc.agy-inbox.456.cancel`, "other-conv.mid-dddddddd.agy-reply",
  ];
  for (const n of aged) sb.write(`sessions/${n}`, n.endsWith(".agy-inbox") ? { mid: "mid-aaaaaaaa", text: "old", ts: 1 } : "1", { mtimeMs: old });
  const r = await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: { conversationId: CONV, workspacePaths: ["/w/proj"] }, env: { NOMO_AGY_SYNC: "1" } });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).not.toContain("injectSteps");
  expect(sb.ls("sessions").filter((n) => aged.includes(n))).toEqual([]);
  expect(sb.file(`sessions/${CONV}.json`).exists).toBe(true);
});

spec("BS-AG-214", "beyond the newest 16 receipts only final ones past the 1 h give-up are evicted, from disk and from the blob", async (sb) => {
  await agyRecord(sb, { ts: Date.now() - 60_000 });
  const now = Date.now();
  const twoHours = now - 2 * 3_600_000;
  const mids = Array.from({ length: 20 }, (_, i) => `mid-${String(i).padStart(8, "0")}`);
  mids.forEach((mid, i) => {
    const state = i === 1 ? "q" : i < 4 ? "d" : "d";
    sb.write(receipt(mid), state, { mtimeMs: i < 4 ? twoHours + i * 1000 : now - (20 - i) * 1000 });
  });
  const r = await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: { conversationId: CONV, workspacePaths: ["/w/proj"] } });
  expect(r.exitCode).toBe(0);

  const kept = [mids[1]!, ...mids.slice(4)];
  const [post] = sb.relay.find("POST /v1/cc/event").filter((e) => e.json.sessionId === CONV);
  const blob = await sb.phone.open(post!.json.blob);
  expect(Object.keys(blob.replies)).toEqual(kept);
  expect(blob.replies[mids[1]!]).toBe("q");
  for (const mid of [mids[0]!, mids[2]!, mids[3]!]) expect([mid, sb.file(receipt(mid)).exists]).toEqual([mid, false]);
  expect(sb.file(receipt(mids[1]!)).text).toBe("q");
});

spec("BS-AG-215", "an unreadable queued message is refused (x) and removed, never injected", async (sb) => {
  await agyRecord(sb);
  sb.write(receipt("mid-aaaaaaaa"), "q");
  sb.write(inbox("mid-aaaaaaaa"), "{not json");
  const r = await sb.run("antigravity-status", { args: ["PreInvocation"], stdin: { conversationId: CONV, workspacePaths: ["/w/proj"] }, env: { NOMO_AGY_SYNC: "1" } });

  expect(r.exitCode).toBe(0);
  expect(r.stdout).not.toContain("injectSteps");
  expect(sb.file(receipt("mid-aaaaaaaa")).text).toBe("x");
  expect(sb.ls("sessions").filter((n) => n.includes(".agy-inbox"))).toEqual([]);
});

spec("BS-AG-216", "an OpenCode row queues a reply while its server lives, and refuses it once the server is gone", { entries: ["cc-watchdog"] }, async (sb) => {
  const blob = await sb.phone.seal({ status: "working", agent: "opencode" });
  sb.record(CONV, { agent: "opencode", blob });
  await sweepWith(sb, [{ mid: "mid-aaaaaaaa", text: "hi" }]);
  expect(sb.file(receipt("mid-aaaaaaaa")).text).toBe("q");
  expect(sb.file(inbox("mid-aaaaaaaa")).exists).toBe(true);

  // A sweep would reap a dead-server row before routing, so these go over LAN to a resident helper
  // whose next sweep is far away.
  await residentHelper(sb);
  for (const [mid, pid] of [["mid-bbbbbbbb", await sb.deadPid()], ["mid-cccccccc", undefined]] as const) {
    sb.record(CONV, { agent: "opencode", blob, pid });
    await lanSend(sb, mid, "hi");
    expect([mid, sb.file(receipt(mid)).text, sb.file(inbox(mid)).exists]).toEqual([mid, "x", false]);
  }
});

spec("BS-AG-217", "without NOMO_AGY_BIN the resume uses the first absolute PATH dir with agy, else ~/.local/bin/agy", { entries: ["cc-watchdog"] }, async (sb) => {
  await idleCliRecord(sb);
  const relDir = join(sb.home, "rel");
  const absDir = join(sb.root, "abs");
  const rel = fakeAgy(sb, join(relDir, "agy"));
  const abs = fakeAgy(sb, join(absDir, "agy"));
  const home = fakeAgy(sb, sb.path("~/.local/bin/agy"));
  const base = `${sb.binDir}:/usr/bin:/bin`;
  try {
    // The helper runs in HOME, where the relative entry `rel` would resolve to rel/agy.
    await sweepWith(sb, [{ mid: "mid-aaaaaaaa", text: "one" }], { PATH: `rel:${absDir}:${base}`, NOMO_AGY_BIN: undefined });
    await sb.waitFor(() => abs.runs().length === 1, { what: "the absolute PATH agy" });
    abs.stop();
    await sb.waitFor(() => abs.runs().every((r) => !alive(r.pid)), { what: "it exited" });

    await sweepWith(sb, [{ mid: "mid-bbbbbbbb", text: "two" }], { PATH: `rel:${base}`, NOMO_AGY_BIN: undefined });
    await sb.waitFor(() => home.runs().length === 1, { what: "~/.local/bin/agy" });
    expect(rel.runs()).toEqual([]);
  } finally {
    rel.stop(); abs.stop(); home.stop();
  }
});
