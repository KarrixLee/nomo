// TR: `approvals on|off|status` (checklist TR-153).
import { expect } from "bun:test";
import { spec } from "../../harness";

const NOMO = process.platform === "win32" ? "npx nomo-ai" : "nomo"; // as a person types it

const OFF = "Remote approvals are OFF for this computer — permission prompts will appear in the terminal as usual (your phone is not asked). The Nomo app shows the change within seconds while a session is working, otherwise with the next activity.";
const ON = "Remote approvals are ON for this computer — when a session is on your phone's Live Activity, its permission prompts are sent to the phone to Allow or Deny. The Nomo app shows the change within seconds while a session is working, otherwise with the next activity.";
const STATUS_OFF = `Remote approvals: OFF (paused locally) — permission prompts appear in the terminal. Run \`${NOMO} approvals on\` to resume.`;
const STATUS_ON = `Remote approvals: ON — permission prompts for phone-attached sessions are sent to your phone. Run \`${NOMO} approvals off\` to pause them here.`;

spec("BS-TR-64", "cc-permission off|status|on|status prints the exact lines, toggles no-hold, and the next hook reports approvals off", async (sb) => {
  const hook = () => sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" } });
  const approvals = async (sub: string) => {
    const r = await sb.run("cc-permission", { args: [sub] });
    expect(r.exitCode).toBe(0);
    return r.stdout;
  };

  expect(await approvals("off")).toBe(`${OFF}\n`);
  const flag = sb.file("no-hold");
  expect(flag.mode).toBe("0600");
  expect(flag.size).toBe(0);
  expect(await approvals("status")).toBe(`${STATUS_OFF}\n`);
  await hook();
  expect(sb.relay.find("POST /v1/cc/event").at(-1)!.headers["x-cc-approvals"]).toBe("off");

  expect(await approvals("on")).toBe(`${ON}\n`);
  expect(sb.file("no-hold").exists).toBe(false);
  expect(await approvals("status")).toBe(`${STATUS_ON}\n`);
  await hook();
  expect(sb.relay.find("POST /v1/cc/event").at(-1)!.headers["x-cc-approvals"]).toBe("on");
});
