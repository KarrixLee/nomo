// AD: Activity — state files and day rows (activity-days.json, machine-id, the uploaded summary).
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { copyFileSync, rmSync, symlinkSync } from "node:fs";
import { anHourAgo, PLUGIN_VERSION, type Sandbox, spec, TEST_PAIRING } from "../../harness";

const DAY = 86_400_000;
/** YYYY-MM-DD of `ts` in `tz`. */
const dayOf = (ts: number, tz: string) => new Intl.DateTimeFormat("en-CA", { timeZone: tz }).format(ts);
/** The dedupe hash a hot row keeps for an event id: sha1 → base64 → first 12 chars. */
const h12 = (id: string) => createHash("sha1").update(id).digest("base64").slice(0, 12);
const prompt = (uuid: string, timestamp: string) =>
  ({ type: "user", userType: "external", sessionId: "s", uuid, timestamp, message: { role: "user", content: "Do it" } });
/** The days of the summary `reset` uploaded (the last /v1/cc/full). */
async function uploaded(sb: Sandbox) {
  const full = sb.relay.find("POST /v1/cc/full").at(-1)!;
  return sb.phone.open(full.json.blob);
}

spec("BS-AD-34", "reset uploads the activity summary: dedup by message id + requestId, reasoning split out", { env: { TZ: "Asia/Tokyo" } }, async (sb) => {
  const t0 = anHourAgo();
  const at = (s: number) => new Date(t0 + s * 1000).toISOString();
  const usage = (output: number) => ({ input_tokens: 3, output_tokens: output, cache_creation_input_tokens: 7, cache_read_input_tokens: 11, output_tokens_details: { thinking_tokens: 5 } });
  sb.write("~/.claude/projects/p/s.jsonl", [
    { type: "user", userType: "external", sessionId: "s", uuid: "u1", timestamp: at(0), message: { role: "user", content: "Fix it" } },
    { type: "user", userType: "external", sessionId: "s", uuid: "u2", timestamp: at(1), message: { role: "user", content: "<bash-stdout>ok</bash-stdout>" } },
    { type: "assistant", sessionId: "s", requestId: "r1", timestamp: at(2), message: { id: "m1", model: "claude-test-1", usage: usage(10) } },
    { type: "assistant", sessionId: "s", requestId: "r1", timestamp: at(3), message: { id: "m1", model: "claude-test-1", usage: usage(25) } },
  ].map((l) => JSON.stringify(l)).join("\n") + "\n");
  const r = await sb.run("reset");

  expect(r.stdout).toContain("Sent your activity summary (heatmap and streak) to your phone.");
  const [full] = sb.relay.find("POST /v1/cc/full");
  expect(full!.json).toMatchObject({ v: 2, sessionId: "activity", what: "activity" });
  const summary = await sb.phone.open(full!.json.blob);
  expect(summary).toMatchObject({ v: 1, tz: "Asia/Tokyo", days: [{ a: "claude", s: 1, t: 1, u: [{ m: "claude-test-1", i: 3, o: 20, cw: 7, cr: 11, r: 5 }] }] });
  expect(summary.days[0].b).toHaveLength(48);
  for (const f of ["activity-days.json", "activity-cursor.json", "machine-id"]) expect(sb.file(f).mode).toBe("0600");
});

spec("BS-AD-36", "days and 5-minute slots are local to the zone pinned in the state, which travelling does not move", { env: { TZ: "Asia/Tokyo" } }, async (sb) => {
  // Relative dates keep the rows hot (a fixed 2026-01-01 would freeze after 40 days and expire after 400).
  const now = Date.now(); // read once: three reads across UTC midnight would skip or repeat a day
  const d0 = new Date(now - 3 * DAY).toISOString().slice(0, 10);
  const d1 = new Date(now - 2 * DAY).toISOString().slice(0, 10);
  const d2 = new Date(now - DAY).toISOString().slice(0, 10);
  // 14:59Z is 23:59 in Tokyo (slot 287 of d0); 15:01Z is 00:01 the next Tokyo day (slot 0 of d1).
  sb.write("~/.claude/projects/p/s.jsonl", [prompt("u1", `${d0}T14:59:00.000Z`), prompt("u2", `${d0}T15:01:00.000Z`)].map((l) => JSON.stringify(l)).join("\n") + "\n");
  await sb.run("reset");

  const first = await uploaded(sb);
  expect(first.tz).toBe("Asia/Tokyo");
  expect(first.days.map((r: any) => [r.d, r.t])).toEqual([[d0, 1], [d1, 1]]);
  const bits = (b: string) => [...Buffer.from(b, "base64")];
  expect(bits(first.days[0].b)).toEqual([...Array(35).fill(0), 0x01]);
  expect(bits(first.days[1].b)).toEqual([0x80, ...Array(35).fill(0)]);

  // The Mac moves to New York. 03:00Z on d2 is d2 in Tokyo but still d1 in New York: the pinned zone wins.
  sb.write("~/.claude/projects/p/t.jsonl", [prompt("u3", `${d2}T03:00:00.000Z`)].map((l) => JSON.stringify(l)).join("\n") + "\n");
  await sb.run("reset", { env: { TZ: "America/New_York" } });

  const second = await uploaded(sb);
  expect(second.tz).toBe("Asia/Tokyo");
  expect(second.days.map((r: any) => [r.d, r.t])).toEqual([[d0, 1], [d1, 1], [d2, 1]]);
  expect(sb.file("activity-days.json").json().tz).toBe("Asia/Tokyo");
});

spec("BS-AD-37", "an old state file adopts the current zone, freezes rows past 40 days, drops rows past 400, extends a bare-number baseline", { env: { TZ: "Europe/Paris" } }, async (sb) => {
  const tz = "Europe/Paris";
  const now = Date.now(); // read once: the assert after the reset must name the same days as the fixture
  const ts = now - 3_600_000;
  const today = dayOf(ts, tz);
  const id = h12("cc:m1:r1");
  const zero = Buffer.alloc(36).toString("base64");
  const u = { "claude-test-1": { i: 3, o: 12, cw: 0, cr: 0 } };
  // A 2.4.x file: no tz / lastVersion / lastPairing; ko holds the output alone as a bare number.
  sb.write("activity-days.json", {
    v: 1, lastUpload: 0, lastHash: "",
    days: [
      { d: today, a: "claude", s: 1, t: 0, b: zero, u, k: [id], ss: [h12("s")], ko: { [id]: 12 } },
      { d: dayOf(now - 50 * DAY, tz), a: "claude", s: 1, t: 1, b: zero, u: {}, k: ["x"], ss: ["y"], ko: {} },
      { d: dayOf(now - 500 * DAY, tz), a: "claude", s: 1, t: 1, b: zero, u: {} },
    ],
  });
  // The same message re-read: output 20 of which 5 thinking → o 15, r 5.
  sb.write("~/.claude/projects/p/s.jsonl", JSON.stringify({
    type: "assistant", sessionId: "s", requestId: "r1", timestamp: new Date(ts).toISOString(),
    message: { id: "m1", model: "claude-test-1", usage: { input_tokens: 3, output_tokens: 20, output_tokens_details: { thinking_tokens: 5 } } },
  }) + "\n");
  const r = await sb.run("reset");
  expect(r.stdout).toContain("Sent your activity summary (heatmap and streak) to your phone.");

  const state = sb.file("activity-days.json").json();
  expect(state).toMatchObject({ tz, lastPairing: TEST_PAIRING.pairingId, lastVersion: PLUGIN_VERSION });
  expect(state.days).toHaveLength(2);
  const [hot, frozen] = [state.days.find((x: any) => x.d === today), state.days.find((x: any) => x.d !== today)];
  // The bare 12 is the output baseline and this line's reasoning the reasoning one: only +3 output is new.
  expect(hot.u).toEqual({ "claude-test-1": { i: 3, o: 15, cw: 0, cr: 0 } });
  expect(hot.ko).toEqual({ [id]: [15, 5] });
  expect(frozen.d).toBe(dayOf(now - 50 * DAY, tz));
  expect(Object.keys(frozen)).not.toContain("k");
  expect(Object.keys(frozen)).not.toContain("ss");
  expect(Object.keys(frozen)).not.toContain("ko");
});

spec("BS-AD-45", "a summary over 900 000 characters drops the oldest days first and keeps the newest", async (sb) => {
  const zero = Buffer.alloc(36).toString("base64");
  // ~3 000 characters a day: 390 days are well over the limit.
  const u = Object.fromEntries(Array.from({ length: 40 }, (_, n) => [`model-${String(n).padStart(2, "0")}-abcdefgh`, { i: 123456, o: 123456, cw: 123456, cr: 123456 }]));
  const now = Date.now(); // read once: 390 reads across midnight would skip or repeat a day
  const days = Array.from({ length: 390 }, (_, n) => ({ d: dayOf(now - (390 - n) * DAY, "UTC"), a: "claude", s: 1, t: 1, b: zero, u }));
  sb.write("activity-days.json", { v: 1, lastUpload: 0, lastHash: "", lastPairing: "", lastVersion: "", tz: "UTC", days });
  await sb.run("reset");

  const sent = (await uploaded(sb)).days;
  const wire = (r: (typeof days)[number]) => ({ d: r.d, a: r.a, s: r.s, t: r.t, b: r.b, u: Object.entries(r.u).map(([m, k]) => ({ m, ...k })) });
  const all = days.map(wire);
  // Exactly the newest suffix that fits: one more (older) day would not.
  expect(sent.length).toBeLessThan(all.length);
  expect(sent).toEqual(all.slice(all.length - sent.length));
  expect(JSON.stringify(sent).length).toBeLessThanOrEqual(900_000);
  expect(JSON.stringify(all.slice(all.length - sent.length - 1)).length).toBeGreaterThan(900_000);
});

// NOM-262: with `TZ` unset the zone is /etc/localtime's (`NOMO_TEST_LOCALTIME` stands in for it). jiff names it
// only through a symlink into zoneinfo, so a REGULAR file (a container's copied localtime) used to pin UTC for
// good; TypeScript's ICU named it by the zoneinfo file with the same bytes. A POSIX `TZ` rule has no name in
// either engine (`Intl` answers undefined): UTC, as before.
spec("BS-AD-420", "with TZ unset, a regular-file localtime is named after the zoneinfo file with its bytes; a symlink as before; a UTC copy stays UTC; a POSIX TZ rule stays UTC (NOM-262)", async (sb) => {
  const d0 = new Date(Date.now() - 3 * DAY).toISOString().slice(0, 10);
  // 15:01Z is 00:01 the next day in Tokyo.
  sb.write("~/.claude/projects/p/s.jsonl", JSON.stringify(prompt("u1", `${d0}T15:01:00.000Z`)) + "\n");
  const localtime = sb.path("localtime");
  const pinned = async (env: Record<string, string | undefined>) => {
    rmSync(sb.path("activity-days.json"), { force: true });
    rmSync(sb.path("activity-cursor.json"), { force: true });
    await sb.run("reset", { env });
    return { tz: sb.file("activity-days.json").json().tz, days: (await uploaded(sb)).days.map((r: any) => r.d) };
  };
  const unset = { TZ: undefined, NOMO_TEST_LOCALTIME: localtime };

  copyFileSync("/usr/share/zoneinfo/Asia/Tokyo", localtime);
  expect(await pinned(unset)).toEqual({ tz: "Asia/Tokyo", days: [dayOf(Date.parse(`${d0}T15:01:00.000Z`), "Asia/Tokyo")] });

  rmSync(localtime);
  symlinkSync("/usr/share/zoneinfo/Europe/Paris", localtime);
  expect((await pinned(unset)).tz).toBe("Europe/Paris");

  rmSync(localtime);
  copyFileSync("/usr/share/zoneinfo/Etc/UTC", localtime);
  expect(await pinned(unset)).toEqual({ tz: "UTC", days: [d0] });

  expect(await pinned({ TZ: "JST-9", NOMO_TEST_LOCALTIME: localtime })).toEqual({ tz: "UTC", days: [d0] });
});
