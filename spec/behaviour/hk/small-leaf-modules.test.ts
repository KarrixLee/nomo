// HK: Small leaf modules — how status and reset name a terminal command, from the installer's record.
import { expect } from "bun:test";
import { spec, terminalCommand } from "../../harness";

spec("BS-HK-66", "status and reset name `nomo …`, `bunx nomo-ai …` or both, as the short-command record says", { paired: false }, async (sb) => {
  // undefined = no record at all (an installer from before it existed).
  // Windows has no short command: `npx nomo-ai %` whatever the record says.
  const cases = [undefined, "1", "0", "junk"].map((record) => [record, terminalCommand("%", record)] as const);
  for (const [record, form] of cases) {
    if (record !== undefined) sb.write("short-command", `${record}\n`);
    const status = await sb.run("status-cmd");
    expect(status.stdout).toContain(`run ${form.replaceAll("%", "pair")}, or your agent's pair command`);
    const reset = await sb.run("reset");
    expect(reset.stdout.trim().split("\n").at(-1)).toBe(`Pairing and keys were not touched — to disconnect this computer, run ${form.replaceAll("%", "unpair")}, or your agent's unpair command.`);
  }
});
