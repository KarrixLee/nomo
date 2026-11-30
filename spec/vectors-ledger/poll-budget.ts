// createPollBudget (src/core/decision-poll.ts, checklist HD-39) is stateful: each row is a SEQUENCE of
// operations on one fresh budget, and `expected` is the value every `next` returned, in order.
// Non-finite observations are written as the strings "NaN" / "Infinity" / "-Infinity" (JSON has no such
// numbers) and turned back into numbers before they reach `observe`.
import { createPollBudget } from "../../src/core/decision-poll";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

type Op = { observe: number | string } | { next: number };

const HEALTHY = 87;
const TUNNEL = 3_306;
const times = (ms: number | string, n: number): Op[] => Array.from({ length: n }, () => ({ observe: ms }));
const num = (v: number | string): number => (typeof v === "number" ? v : Number(v));

function run(name: string, ops: Op[]): LedgerRow {
  const budget = createPollBudget();
  const expected: number[] = [];
  for (const op of ops) {
    if ("next" in op) expected.push(budget.next(op.next));
    else budget.observe(num(op.observe));
  }
  return { name, input: { ops }, expected };
}

const family: LedgerFamily = {
  source: "src/core/decision-poll.ts createPollBudget",
  note: "Input: ops on ONE fresh budget, applied in order ({observe: ms} or {next: seq}). Expected: what each next(seq) returned, in order. Non-finite ms are the strings \"NaN\"/\"Infinity\".",
  rows: () => [
    run("createPollBudget nothing measured: first-contact floor then steady floor", [
      { next: 0 }, { next: 1 }, { next: 2 }, { next: 97 },
    ]),
    run("createPollBudget healthy window keeps the 2 s floor and the 4 s first-contact floor", [
      ...times(HEALTHY, 5), { next: 2 }, { next: 1 },
    ]),
    run("createPollBudget one tunnel sample sizes later polls to the ceiling", [
      { observe: TUNNEL }, { next: 2 },
    ]),
    run("createPollBudget adapts up proportionally mid-range", [...times(900, 5), { next: 2 }]),
    run("createPollBudget clamped at the floor for a 1 ms LAN", [...times(1, 5), { next: 2 }]),
    run("createPollBudget clamped at the ceiling for a 60 s tarpit; ceiling outranks first-contact floor", [
      ...times(60_000, 5), { next: 2 }, { next: 1 }, { next: 0 },
    ]),
    run("createPollBudget single and double slow outliers do not pin; three of five do", [
      ...times(HEALTHY, 5),
      { observe: 9_000 }, { next: 2 },
      { observe: 9_000 }, { next: 2 },
      { observe: 9_000 }, { next: 2 },
    ]),
    run("createPollBudget comes back down once healthy samples outnumber the stall in the bounded window", [
      ...times(TUNNEL, 5), { next: 2 }, ...times(HEALTHY, 2), { next: 2 }, ...times(HEALTHY, 3), { next: 2 },
    ]),
    run("createPollBudget garbage observations are ignored", [
      ...times(HEALTHY, 5), { observe: -1 }, { observe: "NaN" }, { observe: "Infinity" }, { next: 2 },
    ]),
    // Sharper than the TS test: if garbage were stored it would push the 3 tunnel samples out of the
    // window (or count as a sample) and change the median.
    run("createPollBudget garbage does not occupy a window slot", [
      ...times(TUNNEL, 3), ...times(HEALTHY, 2), { observe: -1 }, { observe: "NaN" }, { observe: "Infinity" },
      { observe: "-Infinity" }, { next: 2 },
    ]),
    run("createPollBudget even-length window takes the upper middle", [
      { observe: 100 }, { observe: 1_000 }, { next: 2 },
    ]),
    run("createPollBudget zero is a real sample", [...times(0, 5), { next: 2 }, { next: 0 }]),
  ],
};
export default family;
