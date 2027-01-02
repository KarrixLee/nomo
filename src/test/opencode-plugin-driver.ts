// A scripted OpenCode server for plugin.test.ts — run as its OWN process, never imported.
//
// It loads the real plugin, points it at a FAKE bridge (src/test/opencode-fake-bridge.ts, through the
// plugin's NOMO_TEST_OPENCODE_BRIDGE seam), replays a scripted event stream the way OpenCode does
// (fire-and-forget), and prints one JSON line: every request the bridge got and every call the plugin made
// on its host, in the order the driver saw them.
//
// argv[2] is the scenario: { hold, answer, answerMessage, gateFirstEvent, steps, v2, sessions }.
//   - hold            does the fake bridge report the hold GRANTED (and then answer `answer`)?
//   - answer          the phone's decision verb the granted hold answers with (default: none)
//   - answerMessage   the deny note sealed with `answer`
//   - gateFirstEvent  park the FIRST `send` reply until a `release` step: a backed-up send chain
//   - steps           { ev } fire one event · { waitFor, count } block until the log has that many
//                     entries starting with the string · { release } open the gate · { emit } a bridge
//                     event (reply / interrupt) · { sleep: ms }
//   - v2              drive the OpenCode 2.x entry (`setup` + a scripted `ctx.event.subscribe` stream);
//                     each `ctx.permission.reply` is logged as `reply <sessionID> <requestID> <decision>`
//   - sessions        v2: what `ctx.session.get` returns per sessionID (the bare Info, as 2.4.1 does);
//                     absent ids throw NotFound
//   - form            v2: give the context `session.form` ("settled": every call rejects as already over);
//                     logged as `form.reply <sid> <formID> <answer json>` / `form.cancel <sid> <formID>`
//   - answers         with `answer: "answer"`, the phone's picks by question text
//   - holdDelayMs     how long the fake phone takes to answer
//   The bridge's lines are the fake bridge's log (its header lists them); `ctx.session.prompt` /
//   `.interrupt` are logged as `prompt <sid> <text> <delivery> <id>` / `interrupt <sid>`, a 1.x client reply
//   as `post <url>`.

import { appendFileSync, existsSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

type Step = { ev: unknown } | { waitFor: string; count: number } | { release: true } | { emit: unknown } | { sleep: number };
const scenario = JSON.parse(process.argv[2] ?? "{}") as {
  hold?: boolean; gateFirstEvent?: boolean; steps: Step[]; v2?: boolean; answer?: string; answerMessage?: string;
  sessions?: Record<string, unknown>; waiting?: Record<string, unknown>;
  form?: "ok" | "settled"; answers?: Record<string, string>; typed?: Record<string, string>; holdDelayMs?: number;
};

const dir = mkdtempSync(join(process.env.HOME ?? tmpdir(), "fake-bridge-"));
const bridgeLog = join(dir, "bridge.log");
const bridgeBin = join(dir, "bridge");
writeFileSync(bridgeBin, `#!/bin/sh\nexec "${process.execPath}" "${join(import.meta.dir, "opencode-fake-bridge.ts")}"\n`, { mode: 0o755 });
process.env.NOMO_TEST_OPENCODE_BRIDGE = bridgeBin;
process.env.NOMO_FAKE_BRIDGE_LOG = bridgeLog;
process.env.NOMO_FAKE_BRIDGE = JSON.stringify({
  hold: scenario.hold === true, gateFirstSend: scenario.gateFirstEvent === true,
  ...(scenario.answer ? { answer: scenario.answer } : {}), ...(scenario.answerMessage ? { answerMessage: scenario.answerMessage } : {}),
  ...(scenario.waiting ? { waiting: scenario.waiting } : {}), ...(scenario.answers ? { answers: scenario.answers } : {}), ...(scenario.typed ? { typed: scenario.typed } : {}),
  ...(scenario.holdDelayMs ? { holdDelayMs: scenario.holdDelayMs } : {}),
});

const { default: plugin } = await import("../opencode/plugin");

const log: string[] = [];
let seen = 0;
/** Fold the bridge's new lines into the log, in the order they reach the file. */
const pull = (): void => {
  if (!existsSync(bridgeLog)) return;
  const lines = readFileSync(bridgeLog, "utf8").split("\n").filter(Boolean);
  for (; seen < lines.length; seen += 1) log.push(lines[seen]!);
};

// The 2.x stream: a queue the steps push into, read by the plugin's own `for await`.
const queue: unknown[] = [];
let wake = (): void => {};
async function* stream(signal: AbortSignal): AsyncGenerator<unknown> {
  while (!signal.aborted) {
    while (queue.length > 0) yield queue.shift();
    await new Promise<void>((resolve) => { wake = resolve; signal.addEventListener("abort", () => resolve(), { once: true }); });
  }
}
const host = (line: string): void => { pull(); log.push(line); };
const formCall = (line: string): void => {
  host(line);
  if (scenario.form === "settled") throw Object.assign(new Error("already answered: secret words"), { name: "Form.AlreadySettledError" });
};
const v2Cleanup = scenario.v2 ? await plugin.setup({
  location: { directory: "/tmp/oc-driver" },
  event: { subscribe: ({ signal }) => stream(signal) },
  session: {
    get: async ({ sessionID }) => {
      const data = scenario.sessions?.[sessionID];
      if (data === undefined) throw new Error("Session.NotFoundError");
      return data;
    },
    prompt: async (input) => { host(`prompt ${input.sessionID} ${input.text} ${input.delivery} ${input.id}`); return {}; },
    interrupt: async (input) => { host(`interrupt ${input.sessionID}`); return { interrupted: true }; },
    ...(scenario.form ? { form: {
      reply: async (i) => formCall(`form.reply ${i.sessionID} ${i.formID} ${JSON.stringify(i.answer)}`),
      cancel: async (i) => formCall(`form.cancel ${i.sessionID} ${i.formID}${Object.keys(i).length > 2 ? " EXTRA" : ""}`),
    } } : {}),
  },
  permission: {
    reply: async (input) => {
      host(`reply ${input.sessionID} ${input.requestID} ${input.decision}${input.message ? ` ${input.message}` : ""}`);
    },
  },
}) : undefined;
const hooks = scenario.v2 ? {} : await plugin.server({
  directory: "/tmp/oc-driver",
  client: { _client: { post: async (o: { url: string }) => { host(`post ${o.url}`); return { response: { status: 200 } }; } } },
});
const settle = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

for (const step of scenario.steps) {
  if ("ev" in step) {
    if (scenario.v2) { queue.push(step.ev); wake(); }
    else void hooks.event?.({ event: step.ev }); // OpenCode does not await its `event` hook either
    await settle(20);
  } else if ("release" in step) {
    writeFileSync(`${bridgeLog}.release`, "");
  } else if ("emit" in step) {
    appendFileSync(`${bridgeLog}.events`, `${JSON.stringify(step.emit)}\n`);
  } else if ("sleep" in step) {
    await settle(step.sleep);
  } else {
    const deadline = Date.now() + 15_000;
    for (pull(); log.filter((entry) => entry.startsWith(step.waitFor)).length < step.count; pull()) {
      if (Date.now() > deadline) { log.push(`TIMEOUT ${step.waitFor}`); break; }
      await settle(20);
    }
  }
}
writeFileSync(`${bridgeLog}.release`, "");
await hooks.dispose?.(); // rides the send chain's tail, so everything queued has been sent by now
await v2Cleanup?.();
await settle(100);
pull();
console.log(JSON.stringify(log));
process.exit(0);
