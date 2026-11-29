// TR: `unpair` (checklist TR-138…TR-140).
import { expect } from "bun:test";
import { existsSync, lstatSync, mkdirSync, readdirSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { spec, TEST_PAIRING, type Reply } from "../../harness";

// What the worker answers to the revoke → the line unpair prints before `Unpaired ✓`. "closed" = the
// relay's port is shut (a network error), so it goes last.
const answers: [Reply | "closed", string][] = [
  [{ status: 200, json: { ok: true } }, "Revoked the pairing on the server."],
  [{ status: 404, json: { error: "not found" } }, "Pairing was already revoked on the server."],
  [{ status: 500, json: { error: "boom" } }, "Server revoke returned HTTP 500 — removing the local pairing anyway."],
  ["closed", "Could not reach the worker to revoke — removing the local pairing anyway."],
];
const TRACES = ["config.json", "last-send", "free-mode", "pair.html", "sessions/s1.devin-allow"];

spec("BS-TR-57", "unpair revokes on the worker, prints the exact line for each answer, and removes every local trace", { paired: false }, async (sb) => {
  // No config: nothing to revoke, no request, Devin grants still forgotten.
  sb.write("sessions/s1.devin-allow", "{}");
  let r = await sb.run("unpair");
  expect(r.exitCode).toBe(0);
  expect(r.stdout).toBe("Not paired.\n");
  expect(sb.relay.requests).toEqual([]);
  expect(sb.file("sessions/s1.devin-allow").exists).toBe(false);

  // A config that is not a pairing: removed, no request.
  sb.write("config.json", "{not json");
  r = await sb.run("unpair");
  expect(r.stdout).toBe("Local config is not a valid pairing — removing it.\nUnpaired ✓\n");
  expect(sb.relay.requests).toEqual([]);
  expect(sb.file("config.json").exists).toBe(false);

  for (const [reply, line] of answers) {
    sb.write("config.json", sb.pairing);
    for (const f of TRACES.slice(1)) sb.write(f, String(Date.now()));
    const before = sb.relay.find("POST /v1/cc/pair/revoke").length;
    if (reply === "closed") await sb.relay.stop();
    else sb.relay.on("POST /v1/cc/pair/revoke", reply);
    r = await sb.run("unpair");

    expect(r.exitCode).toBe(0);
    expect(r.stdout).toBe(`${line}\nUnpaired ✓\n`);
    for (const f of TRACES) expect(sb.file(f).exists).toBe(false);
    if (reply !== "closed") {
      const revokes = sb.relay.find("POST /v1/cc/pair/revoke");
      expect(revokes).toHaveLength(before + 1);
      expect(revokes.at(-1)!.headers).toMatchObject({ "x-cc-pairing": TEST_PAIRING.pairingId, "x-cc-auth": TEST_PAIRING.pcSecret });
    }
  }
});

spec("BS-TR-71", "unpair deletes the hook outbox and its lock folder, paired or not, and never follows a link", async (sb) => {
  const frame = (n: number) => sb.write(`outbox/${Date.now()}-1-${n}.json`, { v: 1, sessionId: "s1", pairingId: TEST_PAIRING.pairingId });
  const arrange = () => {
    frame(0);
    sb.write(`outbox/${Date.now()}-1-1.held.json`, "{}");
    sb.write("outbox-locks/0123456789abcdef01234567.lock", "1 0123456789abcdef");
  };
  const gone = () => ["outbox", "outbox-locks"].filter((d) => existsSync(sb.path(d)));

  arrange();
  let r = await sb.run("unpair");
  expect(r.exitCode).toBe(0);
  expect(r.stdout.endsWith("Unpaired ✓\n")).toBe(true);
  expect(gone()).toEqual([]);

  // Not paired: frames an earlier teardown left go too.
  arrange();
  r = await sb.run("unpair");
  expect(r.stdout).toBe("Not paired.\n");
  expect(gone()).toEqual([]);

  // Links: the link is removed, never what it points at.
  const elsewhere = join(sb.root, "elsewhere");
  mkdirSync(join(elsewhere, "o"), { recursive: true });
  mkdirSync(join(elsewhere, "l"), { recursive: true });
  sb.write(join(elsewhere, "o", "keep.json"), "{}");
  sb.write(join(elsewhere, "l", "keep.lock"), "1 x");
  symlinkSync(join(elsewhere, "o"), sb.path("outbox"));
  symlinkSync(join(elsewhere, "l"), sb.path("outbox-locks"));
  sb.write("config.json", sb.pairing);
  await sb.run("unpair");
  for (const d of ["outbox", "outbox-locks"]) expect(() => lstatSync(sb.path(d))).toThrow();
  expect(readdirSync(join(elsewhere, "o"))).toEqual(["keep.json"]);
  expect(readdirSync(join(elsewhere, "l"))).toEqual(["keep.lock"]);
});
