// Nomo forwarding file (plan 4.1): the engine is bin/nomo-<platform>; this path stays for older callers.
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
const run = fileURLToPath(new URL("../scripts/run.sh", import.meta.url));
const r = spawnSync(run, ["antigravity-approve", ...process.argv.slice(2)], { stdio: "inherit", env: { ...process.env, NOMO_FORWARDED: "1" } });
process.exit(r.status ?? 0);
