// AD: Title resolution — Claude (transcript ai-title, first prompt, prompt fallback).
import { expect } from "bun:test";
import { spec } from "../../harness";

const direct = { env: { NOMO_OUTBOX: "0" } };

spec("BS-AD-01", "the Claude title is the LAST ai-title in a large transcript, whitespace-collapsed", direct, async (sb) => {
  const filler = { type: "assistant", message: { role: "assistant", content: [{ type: "text", text: "x".repeat(1000) }] } };
  const transcript = sb.claudeTranscript([
    { type: "ai-title", aiTitle: "Old  title" },
    ...Array.from({ length: 200 }, () => filler),
    { type: "ai-title", aiTitle: "  Fresh\n title " },
  ]);
  await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "go", cwd: "/tmp/p", transcript_path: transcript } });

  const blob = await sb.phone.open(sb.relay.events()[0].blob);
  expect(blob.title).toBe("Fresh title");
  expect(blob).not.toHaveProperty("agent");
});
