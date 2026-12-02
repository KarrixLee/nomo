// NEW (NOM-264, owner decision 2 Dec): the engine is built for macOS 12 or newer (engine/.cargo/config.toml).
// On macOS 11 the loader refuses it before main: dyld prints its reason and aborts (SIGABRT). A hook there
// must stay as quiet as on a machine with no engine at all (exit 0, nothing on stdout or stderr), and a
// command must say plainly what is wrong. Planted for real on macOS: the engine with its libSystem load
// command pointing at a library that does not exist, signed again, which dyld refuses exactly that way.
// Linux has no such loader step (its engines are static), so there the plant is a file that dies of the
// same signal at start. macOS 11 itself is a `uname` that answers Darwin 20.
import { expect } from "bun:test";
import { readFileSync, renameSync, writeFileSync, chmodSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN_VERSION, rustBinary, spec } from "../../harness";
import { SHIM_REV } from "../ag/launch-kit";

/** The engine as macOS 11's dyld treats this build: it aborts at load (SIGABRT) instead of running. */
function refusedByTheLoader(bin: string): void {
  if (process.platform !== "darwin") {
    writeFileSync(bin, "#!/bin/sh\nkill -ABRT $$\n");
    chmodSync(bin, 0o755);
    return;
  }
  const bytes = readFileSync(bin);
  const from = Buffer.from("/usr/lib/libSystem.B.dylib");
  const to = Buffer.from("/usr/lib/libSystem.X.dylib");
  let patched = 0;
  for (let at = bytes.indexOf(from); at >= 0; at = bytes.indexOf(from, at + 1), patched++) to.copy(bytes, at);
  expect(patched).toBeGreaterThan(0); // one per architecture
  writeFileSync(bin, bytes);
  chmodSync(bin, 0o755);
  expect(Bun.spawnSync(["/usr/bin/codesign", "-s", "-", "-f", bin], { stderr: "ignore" }).exitCode).toBe(0);
  const run = Bun.spawnSync([bin, "--version"], { stdout: "pipe", stderr: "pipe" });
  expect([run.signalCode, run.stdout.toString()]).toEqual(["SIGABRT", ""]);
}

spec("BS-NEW-2646", "on macOS 11 the engine cannot load: every hook through run.sh (sh and dash) and the shim exits 0 with no output; a command prints `Nomo needs macOS 12 or newer.` and exits 1", {
  env: { NOMO_OUTBOX: "0" },
}, async (sb) => {
  const root = join(sb.root, "plugin");
  renameSync(sb.pluginCopy(PLUGIN_VERSION, "copy"), root);
  sb.write("hook-shim.stamp", `${SHIM_REV} ${root}\n`);
  refusedByTheLoader(rustBinary(root));
  const dash = Bun.which("dash");
  expect(dash).not.toBeNull();

  const runSh = join(root, "scripts", "run.sh");
  const stdin = { session_id: "s1", hook_event_name: "PreToolUse", tool_name: "Bash", tool_input: { command: "ls" }, cwd: "/tmp/p", transcript_path: "" };
  for (const argv of [[runSh, "cc-status"], [dash!, runSh, "cc-status"], [dash!, runSh, "cc-permission"], [sb.path("hook-shim.sh"), "cc-status"]]) {
    const r = await sb.exec(argv, { stdin });
    expect([argv.join(" "), r.exitCode, r.stdout, r.stderr]).toEqual([argv.join(" "), 0, "", ""]);
  }
  expect(sb.relay.requests).toEqual([]);

  // A command on macOS 11 names the floor (whichever shell runs it).
  sb.fakeBin("uname", `[ "$1" = -sr ] && { echo "Darwin 20.6.0"; exit 0; }; exec /usr/bin/uname "$@"`);
  for (const argv of [[runSh, "status-cmd"], [dash!, runSh, "pair"], [runSh, "cc-permission", "status"]]) {
    const r = await sb.exec(argv);
    expect([argv.join(" "), r.exitCode, r.stdout, r.stderr]).toEqual([argv.join(" "), 1, "Nomo needs macOS 12 or newer.\n", ""]);
  }
  // A hook stays silent there too.
  const hook = await sb.exec([runSh, "cc-status"], { stdin });
  expect([hook.exitCode, hook.stdout, hook.stderr]).toEqual([0, "", ""]);
});
