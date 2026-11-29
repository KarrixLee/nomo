// HK: Gone strikes and revoke teardown — two consecutive 404/410s tear the local pairing down; any
// other answer resets the streak.
import { expect } from "bun:test";
import { type Reply, type Sandbox, spec } from "../../harness";

const TEARDOWN_LINE = "[nomo-cc] pairing gone server-side (HTTP 404) — removed local pairing; re-pair with `nomo-cc pair` to reconnect\n";

/** Fresh pairing files and a scripted run of relay answers. */
function fresh(sb: Sandbox, statuses: number[]) {
  sb.write("config.json", sb.pairing);
  sb.write("last-send", String(Date.now() - 60_000));
  sb.write("free-mode", "1"); // long expired: present, but never blocks a send
  sb.relay.on("POST /v1/cc/event", ...statuses.map((status): Reply => ({ status, json: { error: "x" } })));
}
/** One hook event; returns its stderr (stdout must stay empty whatever happens). */
async function hookOnce(sb: Sandbox): Promise<string> {
  const r = await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" } });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  return r.stderr;
}

spec("BS-HK-48", "two gone answers in a row remove the pairing with one stderr line; anything in between resets the streak", { env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  fresh(sb, [404, 404]);
  expect(await hookOnce(sb)).toBe("");
  expect(sb.file("gone-strikes").text).toBe("1");
  expect(sb.file("config.json").exists).toBe(true);
  expect(await hookOnce(sb)).toBe(TEARDOWN_LINE);
  for (const f of ["config.json", "last-send", "gone-strikes", "free-mode"]) expect(sb.file(f).exists).toBe(false);

  fresh(sb, [410, 410]);
  await hookOnce(sb);
  expect(await hookOnce(sb)).toBe(TEARDOWN_LINE.replace("404", "410"));
  expect(sb.file("config.json").exists).toBe(false);

  // A delivered event, or any other answer, breaks the streak.
  for (const statuses of [[404, 200], [404, 500, 404], [401, 401, 401]]) {
    fresh(sb, statuses);
    for (const _ of statuses) expect(await hookOnce(sb)).toBe("");
    expect(sb.file("config.json").exists).toBe(true);
    expect(sb.file("gone-strikes").exists ? sb.file("gone-strikes").text : "none").toBe(statuses.at(-1) === 404 ? "1" : "none");
  }
});
