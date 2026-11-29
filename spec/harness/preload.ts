// bun test preload (bunfig.toml): after the whole run, no helper of any sandbox this run made may still be
// alive. close() already kills a case's helpers and fails the case if one survives; this is the net for a
// sandbox that never reached close() (a crashed case, a timeout bun enforced itself). Survivors are killed
// and the run fails, naming them.
import { afterAll } from "bun:test";
import { rmSync } from "node:fs";
import { helpersOf, killHelpersOf, sandboxRoots } from "./helpers";

afterAll(async () => {
  const leaked = helpersOf(sandboxRoots.keys());
  await killHelpersOf(sandboxRoots.keys());
  // A sandbox that never reached close() (it is gone otherwise) is removed here too.
  if (!process.env.NOMO_SPEC_KEEP) for (const root of sandboxRoots.keys()) rmSync(root, { recursive: true, force: true });
  if (!leaked.length) return;
  throw new Error(`spec sandboxes left helper processes running:\n  ${leaked.map((h) => `${h.pid} ${h.args}`).join("\n  ")}`);
});
