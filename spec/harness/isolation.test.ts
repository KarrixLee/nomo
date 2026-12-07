// The harness's own promise, checked like a case: a stand-in TUI the suite starts is invisible to any
// helper that is not this sandbox's (the developer's real helper scans the whole Mac and posts what it
// finds to the real relay), while this sandbox's helper discovers it.
import { expect, test } from "bun:test";
import { missingEntries } from "./engine";
import { RUN_LISTED, windowsSkipReason } from "./windows-skip";
import { Sandbox } from "./index";

const quiet = { NOMO_NO_SERVICES: "lan,bridge,activity,presence" };

// Not a spec() case, so the rust entry gate is applied by hand: it needs the helper.
// Windows: listed in spec/windows-skip.txt (as `harness:isolation`) like any case.
const windows = process.platform === "win32" && !RUN_LISTED ? windowsSkipReason("harness:isolation") : undefined;
(missingEntries(["cc-watchdog"]).length || windows !== undefined ? test.skip : test)("a fake codex TUI is discovered by its sandbox's helper and ignored by an untagged (real) one", async () => {
  const sb = await Sandbox.create();
  try {
    const tui = await sb.tty("/opt/bin/codex", { cwd: sb.path("~/w/proj") });
    const id = `codex-pid-${tui.pid}`;
    const posted = () => sb.relay.events().filter((e) => e.sessionId === id);

    // A helper without the sandbox's tag sees the machine as a real one does (it may well discover the
    // developer's own Codex TUIs; they only reach this fake relay) — but never the stand-in.
    expect((await sb.helper.sweepOnce({ env: { ...quiet, NOMO_TEST_PROC_TAG: undefined } })).exitCode).toBe(0);
    expect(posted()).toEqual([]);
    expect(sb.file(`sessions/${id}.json`).exists).toBe(false);

    expect((await sb.helper.sweepOnce({ env: quiet })).exitCode).toBe(0);
    expect(posted()).toHaveLength(1);
  } finally {
    await sb.close();
  }
}, 30_000);
