// A scripted stand-in for `nomo opencode-bridge`, for the plugin's unit tests — run as its OWN process (the
// plugin starts it through its NOMO_TEST_OPENCODE_BRIDGE seam), never imported. It speaks the bridge's JSON
// lines (engine/src/opencode_bridge/proto.rs), logs every request it gets, and answers from a script:
//
//   NOMO_FAKE_BRIDGE      JSON { paired?: false, hold?: boolean (granted, default false; granted with no
//                                answer = pending until the bridge exits), answer?: verb,
//                                answerMessage?: string, answers?: {[question]: picks} (verb "answer"), gateFirstSend?: true, holdDelayMs?: number,
//                                waiting?: {[sessionId]: {interrupt, replies}} — what `take` hands over, once }
//   NOMO_FAKE_BRIDGE_LOG  file it appends one line per request to:
//                           send <op> <status> · keys <op> <extra json> · hold <tool> grant=<json> ·
//                           holdquestions <questions json> · holdextra <cardExtra json> · resolve · receipt <sid> <mid> <state> · take <sid> ·
//                           trace <event>
//   <log>.events          JSON lines it emits as bridge events, in order, as they appear (polled)
//   <log>.release         its creation releases a parked first `send` (gateFirstSend)
//
// The answer verb becomes the decision line the engine's hold would print for it.

import { appendFileSync, existsSync, readFileSync } from "node:fs";

const script = JSON.parse(process.env.NOMO_FAKE_BRIDGE ?? "{}") as {
  paired?: boolean; hold?: boolean; answer?: string; answerMessage?: string; answers?: Record<string, string>; typed?: Record<string, string>; gateFirstSend?: boolean; holdDelayMs?: number;
  waiting?: Record<string, { interrupt: boolean; replies: { mid: string; text: string }[] }>;
};
const log = process.env.NOMO_FAKE_BRIDGE_LOG ?? "/dev/null";
const note = (line: string): void => { try { appendFileSync(log, `${line}\n`); } catch { /* best-effort */ } };
const out = (m: Record<string, unknown>): void => { process.stdout.write(`${JSON.stringify(m)}\n`); };
const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

function decisionLine(verb: string | undefined): string | null {
  const wrap = (decision: Record<string, unknown>) => JSON.stringify({ hookSpecificOutput: { hookEventName: "PermissionRequest", decision } });
  switch (verb) {
    case "allow": return wrap({ behavior: "allow" });
    case "allow_always": return wrap({ behavior: "allow", updatedPermissions: [{ type: "addRules", rules: [], behavior: "allow", destination: "session" }] });
    case "deny": return wrap({ behavior: "deny", message: script.answerMessage ?? "Denied from phone" });
    case "answer": return wrap({ behavior: "allow", updatedInput: { answers: script.answers ?? {}, ...(script.typed ? { typed: script.typed } : {}) } });
    default: return null;
  }
}

let gated = script.gateFirstSend === true;
async function handle(m: Record<string, unknown>): Promise<void> {
  const id = m.id;
  switch (m.type) {
    case "hello":
      out({ id, proto: 1, paired: script.paired !== false, machine: "Test Mac", version: "0.0.0" });
      return;
    case "send": {
      const f = m.frame as Record<string, unknown>;
      note(`send ${String(f.op)} ${String(f.status)}`);
      if (m.extra) note(`keys ${String(f.op)} ${JSON.stringify(m.extra)}`);
      if (gated) {
        gated = false;
        while (!existsSync(`${log}.release`)) await sleep(20);
      }
      out({ id, delivered: true, sealed: true });
      return;
    }
    case "hold": {
      const input = JSON.parse(String(m.input)) as { tool_name?: string; tool_input?: { questions?: unknown } };
      note(`hold ${String(input.tool_name)} grant=${JSON.stringify(m.grant ?? null)}`);
      if (input.tool_input?.questions) note(`holdquestions ${JSON.stringify(input.tool_input.questions)}`);
      if (m.cardExtra) note(`holdextra ${JSON.stringify(m.cardExtra)}`);
      const granted = script.hold === true;
      // A granted hold the phone never answers stays open, like the real one, until the bridge goes away.
      if (granted && !script.answer) return;
      await sleep(script.holdDelayMs ?? 50);
      out({ id, line: granted ? decisionLine(script.answer) : null, granted, delegated: false });
      return;
    }
    case "resolve": note("resolve"); out({ id, ok: true }); return;
    case "receipt": note(`receipt ${String(m.sessionId)} ${String(m.mid)} ${String(m.state)}`); out({ id, ok: true }); return;
    case "take": {
      const sid = String(m.sessionId);
      note(`take ${sid}`);
      const taken = script.waiting?.[sid] ?? { interrupt: false, replies: [] };
      if (script.waiting) delete script.waiting[sid];
      out({ id, ...taken });
      return;
    }
    case "trace": note(`trace ${JSON.stringify(m.event)}`); return;
    default: if (typeof id === "number") out({ id, error: "bad-request" });
  }
}

let buffer = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk: string) => {
  buffer += chunk;
  for (let nl = buffer.indexOf("\n"); nl >= 0; nl = buffer.indexOf("\n")) {
    const line = buffer.slice(0, nl);
    buffer = buffer.slice(nl + 1);
    try { void handle(JSON.parse(line) as Record<string, unknown>); } catch { /* not ours to judge */ }
  }
});
process.stdin.on("end", () => process.exit(0));

let emitted = 0;
setInterval(() => {
  if (!existsSync(`${log}.events`)) return;
  const lines = readFileSync(`${log}.events`, "utf8").split("\n").filter(Boolean);
  for (; emitted < lines.length; emitted += 1) process.stdout.write(`${lines[emitted]}\n`);
}, 20);
