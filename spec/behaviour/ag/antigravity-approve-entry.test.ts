// AG: Antigravity approve entry — exactly one decision line and exit 0, whatever arrives on stdin.
import { expect } from "bun:test";
import { spec } from "../../harness";

spec("BS-AG-203", "empty, garbage, array or null stdin → the fallback line, exit 0", async (sb) => {
  for (const stdin of ["", "garbage", "[]", "null"]) {
    const r = await sb.run("antigravity-approve", { stdin });
    expect([stdin, r.exitCode, r.stdout]).toEqual([stdin, 0, '{"decision":"allow"}\n']);
  }
  expect(sb.relay.requests).toEqual([]);
});
