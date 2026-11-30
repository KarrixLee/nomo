// CC's own session file (~/.claude/sessions/<pid>.json): the shape check, the UTC procStart parse, and the
// four join/freshness gates. Mirrors src/core/session-state.test.ts ("CC session file — …") and the store-level
// "the CC file is ignored unless BOTH join keys…" case in src/core/lan-listener.test.ts.
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { ccOpinion, CC_PROC_START_TOLERANCE_MS, CC_STATUS_MAX_AGE_MS, parseCcProcStart, parseCcSessionFile } from "../../src/core/session-state";
import type { CcSessionFile } from "../../src/core/session-state";

/** JSON round-trip: the row's input is exactly what the TS function saw (undefined keys omitted). */
const j = <T>(x: T): T => JSON.parse(JSON.stringify(x ?? null));
const row = <I>(name: string, input: I, fn: (i: I) => unknown): LedgerRow => {
  const i = j(input);
  return { name, input: i, expected: j(fn(i)) };
};

const NOW = 1_800_000_000_000;
const SESSION = "996bca26-c381-4cf3-acb8-314eb3e8c0a8";
/** VERBATIM ~/.claude/sessions/4391.json, CC 2.1.220. */
const CC_RAW = '{"pid":4391,"sessionId":"996bca26-c381-4cf3-acb8-314eb3e8c0a8","cwd":"/Users/karrix/api-status",'
  + '"startedAt":1785615095362,"procStart":"Sat Aug  1 20:11:34 2026","version":"2.1.220","peerProtocol":1,'
  + '"kind":"interactive","entrypoint":"cli","name":"api-status-53","nameSource":"derived","status":"idle",'
  + '"updatedAt":1785673169315,"statusUpdatedAt":1785673169315}';
/** `ps -o lstart=` for the same process on a TZ +08 machine ("Sun  2 Aug 04:11:34 2026"), as epoch. */
const PS_PROBE = Date.UTC(2026, 7, 1, 20, 11, 34);
const cc = (over: Partial<CcSessionFile> = {}): CcSessionFile => ({
  pid: 4391, sessionId: SESSION, startedAt: NOW - 3_600_000, procStart: "Sat Aug  1 20:11:34 2026",
  entrypoint: "cli", name: "api-status-53", nameSource: "derived", status: "idle", statusUpdatedAt: NOW - 1_000, ...over,
});
const JOIN = { pid: 4391, sessionId: SESSION, procStartedAt: NOW - 3_600_000 };

type OpinionIn = { file: CcSessionFile | null; join: { pid?: number; sessionId: string; procStartedAt?: number }; now: number };
const opinion = (name: string, file: CcSessionFile | null, join: OpinionIn["join"], now = NOW): LedgerRow =>
  row(`ccOpinion ${name}`, { file, join, now }, (i: OpinionIn) => ccOpinion(i.file, { pid: i.join.pid, sessionId: i.join.sessionId, procStartedAt: i.join.procStartedAt }, i.now));

const family: LedgerFamily = {
  source: "src/core/session-state.ts (parseCcSessionFile, parseCcProcStart, ccOpinion)",
  note: "parse rows: input.raw is the file text. parseCcProcStart: input.value absent = undefined. ccOpinion: input.join.pid absent = undefined, procStartedAt absent = no probe; null expected = no opinion.",
  rows: () => {
    const rows: LedgerRow[] = [];
    const parse = (name: string, raw: string) => rows.push(row(`parseCcSessionFile ${name}`, { raw }, (i) => parseCcSessionFile(i.raw)));
    parse("real CC 2.1.220 row", CC_RAW);
    parse("version allow-list: unknown version", CC_RAW.replace('"2.1.220"', '"9.9.9-canary"'));
    parse("version allow-list: no version", '{"pid":1,"sessionId":"s","status":"busy","statusUpdatedAt":2}');
    parse("wrong-typed fields dropped", `{"pid":4391,"sessionId":"${SESSION}","status":7,"statusUpdatedAt":"soon","name":null,"startedAt":true}`);
    parse("void: no pid", '{"sessionId":"s","status":"idle"}');
    parse("void: no sessionId", '{"pid":1,"status":"idle"}');
    parse("void: pid of the wrong type", '{"pid":"1","sessionId":"s"}');
    parse("void: not json", "not json");
    parse("void: array", "[]");
    parse("void: null", "null");

    const proc = (name: string, input: { value?: unknown }) => rows.push(row(`parseCcProcStart ${name}`, input, (i) => parseCcProcStart(i.value)));
    proc("UTC: CC file rendering", { value: "Sat Aug  1 20:11:34 2026" });
    proc("UTC: Wed Jul 29", { value: "Wed Jul 29 11:35:12 2026" });
    proc("UTC: Tue Jul 28", { value: "Tue Jul 28 07:14:39 2026" });
    proc("renderings: ps lstart (local) rendering is not this shape", { value: "Sun  2 Aug 04:11:34 2026" });
    proc("unrecognised: rolled-over date", { value: "Sat Feb 31 10:00:00 2026" });
    proc("unrecognised: bad month", { value: "Sat Xyz  1 20:11:34 2026" });
    proc("unrecognised: ISO rendering", { value: "2026-08-01T20:11:34Z" });
    proc("unrecognised: absent", {});

    const real = parseCcSessionFile(CC_RAW)!;
    const at = 1_785_673_169_315 + 1_000;
    const claimed = 1_785_615_095_362;
    rows.push(opinion("join: real file vs real ps probe", real, { pid: 4391, sessionId: SESSION, procStartedAt: PS_PROBE }, at));
    rows.push(opinion("join: recycled pid (start 1 h off)", real, { pid: 4391, sessionId: SESSION, procStartedAt: PS_PROBE + 3_600_000 }, at));
    rows.push(opinion("join: start tolerance edge accepted", real, { pid: 4391, sessionId: SESSION, procStartedAt: claimed + CC_PROC_START_TOLERANCE_MS }, at));
    rows.push(opinion("join: 1 ms past start tolerance", real, { pid: 4391, sessionId: SESSION, procStartedAt: claimed + CC_PROC_START_TOLERANCE_MS + 1 }, at));
    rows.push(opinion("procStart fallback: no startedAt", cc({ startedAt: undefined, statusUpdatedAt: NOW }), { pid: 4391, sessionId: SESSION, procStartedAt: PS_PROBE }));
    rows.push(opinion("procStart fallback: unrecognised rendering", cc({ startedAt: undefined, procStart: "2026-08-01T20:11:34Z" }), { pid: 4391, sessionId: SESSION, procStartedAt: PS_PROBE }));
    rows.push(opinion("procStart fallback: rolled-over date", cc({ startedAt: undefined, procStart: "Sat Feb 31 10:00:00 2026" }), { pid: 4391, sessionId: SESSION, procStartedAt: PS_PROBE }));
    rows.push(opinion("no probe", cc(), { pid: 4391, sessionId: SESSION }));
    rows.push(opinion("join keys: filename pid differs", cc(), { ...JOIN, pid: 4392 }));
    rows.push(opinion("join keys: record pid absent", cc(), { sessionId: SESSION, procStartedAt: JOIN.procStartedAt }));
    rows.push(opinion("join keys: other sessionId", cc(), { ...JOIN, sessionId: "some-other-session" }));
    rows.push(opinion("join keys: no file", null, JOIN));
    rows.push(opinion("status: absent (sdk-cli row)", cc({ entrypoint: "sdk-cli", status: undefined, statusUpdatedAt: undefined }), JOIN));
    rows.push(opinion("status: not a literal", cc({ status: "thinking" }), JOIN));
    rows.push(opinion("status: empty", cc({ status: "" }), JOIN));
    rows.push(opinion("status: busy accepted", cc({ status: "busy" }), JOIN));
    rows.push(opinion("freshness: three days old", cc({ statusUpdatedAt: NOW - 3 * 86_400_000 }), JOIN));
    rows.push(opinion("freshness: 1 ms inside max age", cc({ statusUpdatedAt: NOW - CC_STATUS_MAX_AGE_MS + 1 }), JOIN));
    rows.push(opinion("freshness: exactly max age", cc({ statusUpdatedAt: NOW - CC_STATUS_MAX_AGE_MS }), JOIN));
    rows.push(opinion("freshness: future-dated", cc({ statusUpdatedAt: NOW + 60_000 }), JOIN));
    rows.push(opinion("freshness: absent", cc({ statusUpdatedAt: undefined }), JOIN));
    rows.push(opinion("name: non-derived nameSource carries no name", cc({ nameSource: "user" }), JOIN));
    // The store-level corpus (lan-listener.test.ts), each file as the store parses it off disk.
    const S = { pid: 4242, sessionId: "s1", procStartedAt: NOW - 3_600_000 };
    for (const [name, bent] of [
      ["other sessionId", { pid: 4242, sessionId: "someone-else", startedAt: NOW - 3_600_000, status: "busy", statusUpdatedAt: NOW - 1_000 }],
      ["other pid", { pid: 9999, sessionId: "s1", startedAt: NOW - 3_600_000, status: "busy", statusUpdatedAt: NOW - 1_000 }],
      ["start 2 h off", { pid: 4242, sessionId: "s1", startedAt: NOW - 7_200_000, status: "busy", statusUpdatedAt: NOW - 1_000 }],
      ["no status", { pid: 4242, sessionId: "s1", startedAt: NOW - 3_600_000, statusUpdatedAt: NOW - 1_000 }],
      ["3-day-old status", { pid: 4242, sessionId: "s1", startedAt: NOW - 3_600_000, status: "busy", statusUpdatedAt: NOW - 3 * 86_400_000 }],
      ["future status", { pid: 4242, sessionId: "s1", startedAt: NOW - 3_600_000, status: "busy", statusUpdatedAt: NOW + 60_000 }],
    ] as const) {
      rows.push(opinion(`store corpus: ${name}`, parseCcSessionFile(JSON.stringify(bent)), S));
    }
    return rows;
  },
};
export default family;
