// codexCompanionBrokerEvidence rows the ledger had no vector for: a standalone codex app-server with no
// broker script or cxc socket in its ancestry is not a companion (plus the two matching shapes for contrast).
import { codexCompanionBrokerEvidence } from "../../src/core/shared";
import type { LedgerFamily } from "../gen-vectors-ledger";

const family: LedgerFamily = {
  source: "src/core/shared.ts codexCompanionBrokerEvidence(pid, ancestorsOf, commandOf)",
  note: "input.ancestors is pid's ancestor chain; input.commands maps a pid to its argv (missing = unreadable). expected.evidence null = not a companion session.",
  rows: () => ([
    ["standalone app-server under launchd is not a companion", 10, [20], { 10: "/Applications/Codex.app/codex app-server --listen unix:///tmp/codex.sock", 20: "/sbin/launchd" }],
    ["app-server-broker.mjs ancestor matches", 10, [20], { 10: "/opt/codex codex app-server", 20: "node /Users/x/.claude/plugins/cache/openai-codex/codex/1.2.3/scripts/app-server-broker.mjs" }],
    ["cxc broker socket on the app-server itself matches", 10, [], { 10: "codex app-server --listen unix:///private/tmp/cxc-a81f/broker.sock" }],
    ["unreadable ancestor command", 10, [20], {}],
  ] as const).map(([name, pid, ancestors, commands]) => ({
    name: `codexCompanionBrokerEvidence ${name}`,
    input: { pid, ancestors, commands },
    expected: { evidence: codexCompanionBrokerEvidence(pid, () => [...ancestors], (p) => (commands as Record<number, string>)[p]) },
  })),
};
export default family;
