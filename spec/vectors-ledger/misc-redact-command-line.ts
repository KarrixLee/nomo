// redactCommandLine (NOM-242) rows the frozen spec/vectors/redact-command-line.json family lacks: what the
// persisted-line Codex classifiers key on. Mirrors src/core/no-raw-argv.test.ts ("the persisted-line Codex
// classifiers still see what they key on").
import { redactCommandLine } from "../../src/core/shared";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const family: LedgerFamily = {
  source: "src/core/shared.ts (redactCommandLine)",
  rows: () => {
    const rows: LedgerRow[] = [];
    const add = (name: string, command: string) => rows.push({ name: `redactCommandLine ${name}`, input: command, expected: redactCommandLine(command) });
    add("bare known agent kept, unknown flag redacted (codex --yolo)", "codex --yolo");
    return rows;
  },
};
export default family;
