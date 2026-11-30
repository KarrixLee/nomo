// Codex notify wiring — the pure pieces (src/core/notify-wire.ts): unwrapping nomo's chain (both wrapper forms,
// and a host's --previous-notify re-embed), the idempotent re-wire, the top-level TOML notify parse, and the cheap
// repair gate. Rows mirror src/core/notify-wire.test.ts, including the exact triple nest observed in the wild.

import { nomoNotifyProgram, parseNotifyFromToml, tomlMayNeedNotifyRepair, unwrapNotify, wireNotifyArray } from "../../src/core/notify-wire";
import type { LedgerFamily, LedgerRow } from "../gen-vectors-ledger";

const ROOT = "/Users/karrix/api-status/nomo/plugin";
const CHAIN = `${ROOT}/scripts/notify-chain.sh`;
const MJS = `${ROOT}/dist/codex-notify.mjs`;
const PROGRAM = nomoNotifyProgram("/Users/karrix");
const ENTRY = "codex-notify";
const SKY = "/Users/karrix/.codex/computer-use/Codex Computer Use.app/Contents/SharedSupport/SkyComputerUseClient.app/Contents/MacOS/SkyComputerUseClient";
const innermostNomo = JSON.stringify([
  "/Users/karrix/.codex/.tmp/marketplaces/nomo/plugin/scripts/notify-chain.sh",
  "/Users/karrix/.codex/.tmp/marketplaces/nomo/plugin/dist/codex-notify.mjs",
  "--", SKY, "turn-ended",
]);
const middle = JSON.stringify([CHAIN, MJS, "--", SKY, "turn-ended", "--previous-notify", innermostNomo]);
const TRIPLE = [CHAIN, MJS, "--", SKY, "turn-ended", "--previous-notify", middle];

function rows(): LedgerRow[] {
  const out: LedgerRow[] = [];
  const unwrap = (name: string, arr: string[]) => out.push({ name: `unwrapNotify/${name}`, input: arr, expected: unwrapNotify(arr) });
  unwrap("empty → null", []);
  unwrap("non-nomo passes through", [SKY, "turn-ended"]);
  unwrap("nomo-only legacy chain → null", [CHAIN, MJS]);
  unwrap("nomo-only stable chain → null", [PROGRAM, ENTRY]);
  unwrap("single legacy wrap → original", [CHAIN, MJS, "--", SKY, "turn-ended"]);
  unwrap("single stable wrap → original", [PROGRAM, ENTRY, "--", SKY, "turn-ended"]);
  unwrap("hook-shim without codex-notify is not nomo's", [PROGRAM, "other", "--", SKY]);
  unwrap("nomo-in-nomo double wrap → original", [CHAIN, MJS, "--", CHAIN, MJS, "--", SKY, "turn-ended"]);
  unwrap("host --previous-notify re-embedding nomo drops the re-entry", [SKY, "turn-ended", "--previous-notify", JSON.stringify([CHAIN, MJS, "--", SKY, "turn-ended"])]);
  unwrap("--previous-notify unwrapping to a different command is kept, unwrapped",
    [SKY, "turn-ended", "--previous-notify", JSON.stringify([CHAIN, MJS, "--", "/usr/local/bin/other-notify", "arg"])]);
  unwrap("non-nomo --previous-notify left alone", [SKY, "turn-ended", "--previous-notify", JSON.stringify(["/usr/bin/say", "done"])]);
  unwrap("unparseable nomo-referencing --previous-notify dropped", [SKY, "turn-ended", "--previous-notify", "[notify-chain.sh oops"]);
  unwrap("nomo-only --previous-notify embed dropped", [SKY, "turn-ended", "--previous-notify", JSON.stringify([CHAIN, MJS])]);
  unwrap("observed triple nest → host command", TRIPLE);

  const wire = (name: string, existing: string[] | null, program = PROGRAM) => out.push({
    name: `wireNotifyArray/${name}`, input: { existing, program }, expected: wireNotifyArray(existing ?? undefined, program),
  });
  wire("no existing → nomo-only", null);
  wire("empty existing → nomo-only", []);
  wire("wraps a plain original", [SKY, "turn-ended"]);
  wire("own output is a fixed point", wireNotifyArray([SKY, "turn-ended"], PROGRAM));
  wire("legacy wrap re-pointed", [CHAIN, MJS, "--", SKY, "turn-ended"]);
  wire("legacy nomo-only → stable nomo-only", [CHAIN, MJS]);
  wire("other HOME's shim re-pointed in place", wireNotifyArray([SKY, "turn-ended"], nomoNotifyProgram("/Users/someone-else")));
  wire("observed triple nest → one clean wrap", TRIPLE);
  wire("stable chain re-embedded under a host still unwraps", [SKY, "turn-ended", "--previous-notify", JSON.stringify([PROGRAM, ENTRY, "--", SKY, "turn-ended"])]);

  const parse = (name: string, toml: string) => out.push({ name: `parseNotifyFromToml/${name}`, input: toml, expected: parseNotifyFromToml(toml) });
  parse("absent", 'model = "gpt"\n\n[table]\nx = 1\n');
  parse("top-level single-line array", `model = "gpt"\nnotify = ["${SKY}", "turn-ended"]\n\n[table]\n`);
  parse("notify inside a table is not top-level", '[desktop]\nnotify = ["x"]\n');
  parse("notify after a table header is not top-level", 'model = "gpt"\n  [desktop]\nnotify = ["x"]\n');
  parse("multi-line array → present, unparseable", "notify = [\n  \"multi\",\n  \"line\",\n]\n");
  parse("inline table → present, unparseable", "notify = { a = 1 }\n");

  const gate = (name: string, toml: string) => out.push({ name: `tomlMayNeedNotifyRepair/${name}`, input: { toml, program: PROGRAM }, expected: tomlMayNeedNotifyRepair(toml, PROGRAM) });
  gate("empty file", "");
  gate("foreign notify", 'model = "gpt"\nnotify = ["/usr/bin/say", "hi"]\n');
  gate("legacy chain", `notify = ["${CHAIN}"]`);
  gate("current shim", `notify = ["${PROGRAM}","codex-notify"]`);
  gate("other HOME's shim", 'notify = ["/other/home/.config/cc-status/hook-shim.sh","codex-notify"]');
  gate("slash-escaped stable nomo re-embedded by a host", 'notify = ["/opt/host", "turn-ended", "--previous-notify", '
    + '"[\\"\\\\/Users\\\\/karrix\\\\/.config\\\\/cc-status\\\\/hook-shim.sh\\",\\"codex-notify\\"]"]');
  return out;
}

export default {
  source: "src/core/notify-wire.ts (unwrapNotify, wireNotifyArray, parseNotifyFromToml, tomlMayNeedNotifyRepair)",
  note: "program = nomoNotifyProgram(\"/Users/karrix\") = \"/Users/karrix/.config/cc-status/hook-shim.sh\". wireNotifyArray existing null = undefined. JSON-embedded --previous-notify strings must match JSON.stringify byte for byte.",
  rows,
} satisfies LedgerFamily;
