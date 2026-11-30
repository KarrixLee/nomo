// lan.json parsing and the loopback gate for op:answer-poll. Mirrors src/core/lan-listener.test.ts
// ("parseLanState rejects corrupt/out-of-range persisted state…", "isLoopbackAddress accepts only…").
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";
import { isLoopbackAddress, parseLanState } from "../../src/core/lan-wire";

const family: LedgerFamily = {
  source: "src/core/lan-wire.ts (parseLanState, isLoopbackAddress)",
  note: "parseLanState: input.raw is the lan.json text; null = no persisted state. isLoopbackAddress: input.address absent = undefined.",
  rows: () => {
    const rows: LedgerRow[] = [];
    for (const [name, raw] of [
      ["full", '{"port":51234,"lid":"abc","createdAt":5}'],
      ["createdAt defaults to 0", '{"port":51234,"lid":"abc"}'],
      ["createdAt non-number defaults to 0", '{"port":51234,"lid":"abc","createdAt":"x"}'],
      ["port bounds: 1", '{"port":1,"lid":"abc"}'],
      ["port bounds: 65535", '{"port":65535,"lid":"abc"}'],
      ["port bounds: 0", '{"port":0,"lid":"abc"}'],
      ["port bounds: 70000", '{"port":70000,"lid":"abc"}'],
      ["port not an integer", '{"port":5123.5,"lid":"abc"}'],
      ["port a string", '{"port":"51234","lid":"abc"}'],
      ["lid empty", '{"port":51234,"lid":""}'],
      ["lid 128 chars", `{"port":51234,"lid":"${"l".repeat(128)}"}`],
      ["lid 129 chars", `{"port":51234,"lid":"${"l".repeat(129)}"}`],
      ["not json", "not json"],
      ["null", "null"],
    ]) rows.push({ name: `parseLanState ${name}`, input: { raw }, expected: parseLanState(raw) });
    const loop = (name: string, input: { address?: unknown }) =>
      rows.push({ name: `isLoopbackAddress ${name}`, input, expected: isLoopbackAddress(input.address) });
    for (const a of ["127.0.0.1", "127.0.0.53", "::1", "::ffff:127.0.0.1"]) loop(a, { address: a });
    for (const a of ["192.168.1.42", "10.0.0.7", "::ffff:192.168.1.42", "fd00::1", ""]) loop(a || "empty string", { address: a });
    loop("absent", {});
    loop("number 127", { address: 127 });
    return rows;
  },
};
export default family;
