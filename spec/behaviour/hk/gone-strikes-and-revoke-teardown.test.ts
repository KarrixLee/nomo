// HK: Gone strikes and revoke teardown — two consecutive 404/410s tear the local pairing down; any
// other answer resets the streak. A strike belongs to the pairing its request was sent for (NOM-241): the
// file is {"pairingId","n"}, and a teardown removes only that pairing's config.
import { expect } from "bun:test";
import { type Reply, type Sandbox, spec, TEST_PAIRING } from "../../harness";

/** The strike file's exact text: `n` strikes recorded against `pairingId`. */
const strikes = (n: number, pairingId: string = TEST_PAIRING.pairingId) => JSON.stringify({ pairingId, n });

const TEARDOWN_LINE = "[nomo-cc] pairing gone server-side (HTTP 404) — removed local pairing; re-pair with `nomo-cc pair` to reconnect\n";

/** Fresh pairing files and a scripted run of relay answers. */
function fresh(sb: Sandbox, statuses: number[]) {
  sb.write("config.json", sb.pairing);
  sb.write("last-send", String(Date.now() - 60_000));
  sb.write("free-mode", "1"); // long expired: present, but never blocks a send
  if (statuses.length) sb.relay.on("POST /v1/cc/event", ...statuses.map((status): Reply => ({ status, json: { error: "x" } })));
}
/** One hook event; returns its stderr (stdout must stay empty whatever happens). */
async function hookOnce(sb: Sandbox): Promise<string> {
  const r = await sb.run("cc-status", { stdin: { session_id: "s1", hook_event_name: "UserPromptSubmit", prompt: "hi", cwd: "/tmp/p", transcript_path: "" } });
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("");
  return r.stderr;
}

spec("BS-HK-48", "two gone answers in a row remove the pairing with one stderr line; anything in between resets the streak", { entries: ["cc-status"], env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  fresh(sb, [404, 404]);
  expect(await hookOnce(sb)).toBe("");
  expect(sb.file("gone-strikes").text).toBe(strikes(1));
  expect(sb.file("gone-strikes").mode).toBe("0600");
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
    expect(sb.file("gone-strikes").exists ? sb.file("gone-strikes").text : "none").toBe(statuses.at(-1) === 404 ? strikes(1) : "none");
  }
});

spec("BS-HK-67", "a strike counts only for the pairing it was recorded against: another pairing's file or a pre-2.5.4 bare count reads 0", { entries: ["cc-status"], env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  for (const stale of [strikes(1, "ffffffffffffffffffffffffffffffff"), "1", strikes(5, "ffffffffffffffffffffffffffffffff"), "{\"pairingId\":null,\"n\":1}"]) {
    fresh(sb, [404]);
    sb.write("gone-strikes", stale);
    expect({ stale, stderr: await hookOnce(sb) }).toEqual({ stale, stderr: "" });
    expect({ stale, config: sb.file("config.json").exists, strikes: sb.file("gone-strikes").text }).toEqual({ stale, config: true, strikes: strikes(1) });
  }
  // This pairing's own strike does count: the next gone answer is the second.
  fresh(sb, [404]);
  sb.write("gone-strikes", strikes(1));
  expect(await hookOnce(sb)).toBe(TEARDOWN_LINE);
  expect(sb.file("config.json").exists).toBe(false);
});

spec("BS-HK-68", "a teardown removes only the pairing that collected the strikes: a re-pair that lands mid-request survives, and its own streak starts at 1", { entries: ["cc-status"], env: { NOMO_OUTBOX: "0" } }, async (sb) => {
  const B = { ...sb.pairing, pairingId: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", pcSecret: "pairing-b-secret-000000000000000" };
  await sb.relay.addPairing(B.pairingId, B.pcSecret);
  fresh(sb, []);
  sb.write("gone-strikes", strikes(1)); // A is one strike from teardown
  // A's request 404s, and while it is on the wire the user re-pairs (B's config lands first).
  let swapped = false;
  sb.relay.on("POST /v1/cc/event", (req) => {
    if (req.headers["x-cc-pairing"] !== TEST_PAIRING.pairingId) return undefined;
    if (!swapped) { swapped = true; sb.write("config.json", B); }
    return { status: 404, json: { error: "not found" } };
  });
  expect(await hookOnce(sb)).toBe(""); // strike 2 for A, but A is no longer on disk: no teardown, no line
  expect(sb.file("config.json").json<typeof B>()).toEqual(B);
  expect(["last-send", "free-mode"].filter((f) => sb.file(f).exists)).toEqual(["last-send", "free-mode"]);
  // D39: only the pairing config.json names collects strikes, so A's late gone answer records nothing
  // (A's earlier strike stays as it was, inert for B).
  expect(sb.file("gone-strikes").text).toBe(strikes(1));
  expect(sb.ls().filter((f) => f.startsWith("config.json."))).toEqual([]); // no claimed copy left behind

  // B's own first gone answer is strike 1 of B's streak, not A's third.
  sb.relay.on("POST /v1/cc/event", { status: 404, json: { error: "not found" } });
  expect(await hookOnce(sb)).toBe("");
  expect(sb.file("config.json").json<typeof B>()).toEqual(B);
  expect(sb.file("gone-strikes").text).toBe(strikes(1, B.pairingId));
});
