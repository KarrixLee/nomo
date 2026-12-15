// The harness's own promise for `keepStdinOpen` (NOM-344): what a case writes reaches the child, and the
// child sees EOF when the case ends stdin. Two ways this failed, each pinned below:
//   - the case wrote and closed before the spawner's feeder had opened the fifo: the fifo dropped the lines
//     and the feeder waited forever for a writer (BS-AG-703's bridge read nothing and never exited);
//   - macOS now and then never wakes a fifo reader once the last writer closes: the feeder had copied every
//     byte but never saw EOF (BS-AG-723's bridge answered everything, then waited).
import { expect, test } from "bun:test";
import { closeSync, openSync } from "node:fs";
import { join } from "node:path";
import { RUN_LISTED, windowsSkipReason } from "./windows-skip";
import { Sandbox } from "./index";

// Windows: listed in spec/windows-skip.txt (as `harness:stdin-fifo`): its spawner has no stdin kept open.
const windows = process.platform === "win32" && !RUN_LISTED ? windowsSkipReason("harness:stdin-fifo") : undefined;
const posixTest = windows !== undefined ? test.skip : test;

posixTest("a stdin written and ended before its feeder starts still reaches the child, then EOF", async () => {
  const sb = await Sandbox.create();
  try {
    const proc = sb.startExec(["/bin/cat"], { keepStdinOpen: true, feedDelayMs: 300, timeoutMs: 5_000 });
    proc.stdin!.write("first\n");
    proc.stdin!.write("second\n");
    proc.stdin!.end();
    const r = await proc.done;
    expect([r.exitCode, r.signal, r.stdout]).toEqual([0, null, "first\nsecond\n"]);
  } finally {
    await sb.close();
  }
}, 30_000);

posixTest("ending stdin reaches the child as EOF without the fifo's own EOF (a lost wakeup stands in as a second writer)", async () => {
  const sb = await Sandbox.create();
  try {
    const proc = sb.startExec(["/bin/cat"], { keepStdinOpen: true, timeoutMs: 5_000 });
    // The fifo never reaches EOF while this is open: exactly what the feeder saw when macOS lost the wakeup.
    const stuck = openSync(join(sb.root, "procs", "1.in"), "r+");
    try {
      proc.stdin!.write("only\n");
      proc.stdin!.end();
      const r = await proc.done;
      expect([r.exitCode, r.signal, r.stdout]).toEqual([0, null, "only\n"]);
    } finally {
      closeSync(stuck);
    }
  } finally {
    await sb.close();
  }
}, 30_000);
