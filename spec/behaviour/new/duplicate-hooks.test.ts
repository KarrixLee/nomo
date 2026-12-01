// NEW: duplicated Nomo hooks (NOM-247, plan D96). Re-running 2.5.4's Cursor or Devin installer after 2.5.5's
// adds its own line beside 2.5.5's (2.5.4 only knows its own shape), so every hook fires twice and a Devin
// approval shows two phone cards (tools/upgrade-test, the "raw" path). `status` names it; today's installers
// keep exactly one line per event.
import { expect } from "bun:test";
import { cpSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { PLUGIN, spec, type Sandbox } from "../../harness";

const PICK = "if [ -d /System/Library/CoreServices ]; then NOMOB=nomo-darwin; else read -r NOMOB </proc/sys/kernel/arch; NOMOB=nomo-linux-$NOMOB; fi 2>/dev/null; ";
const CURSOR_EVENTS = ["sessionStart", "beforeSubmitPrompt", "postToolUse", "postToolUseFailure", "afterShellExecution", "afterFileEdit", "stop", "sessionEnd"];
const CURSOR = "~/.cursor/hooks.json";
const DEVIN = "~/.config/devin/config.json";

/** Both installers' lines for checkout `root` (no trailing slash), as 2.5.4 and as 2.5.5 write them. 2.5.5's
 *  direct clause carries the stamp test since NOM-250; `…Unstamped` is the same line from a 2.5.5 build
 *  before it, which is still Nomo's. */
const lines = (root: string) => {
  const run = `'${root}/scripts/run.sh'`;
  const bin = `'${root}/bin/'"$NOMOB"`;
  const stamped = `[ -x ${bin} ] && [ "$HOME/.config/cc-status/engine-ok"'${root}/bin/'"$NOMOB" -nt ${bin} ] && `;
  const unstamped = `[ -x ${bin} ] && `;
  return {
    cursorOld: `${run} '${root}/dist/cursor-status.mjs'`,
    cursorNew: `${PICK}${stamped}exec ${bin} cursor-status; ${run} '${root}/dist/cursor-status.mjs'`,
    cursorUnstamped: `${PICK}${unstamped}exec ${bin} cursor-status; ${run} '${root}/dist/cursor-status.mjs'`,
    devinStatusOld: `${run} '${root}/dist/devin-status.mjs'`,
    devinApproveOld: `${run} '${root}/dist/devin-approve.mjs'; exit 0`,
    devinStatusNew: `${PICK}${stamped}exec ${bin} devin-status; ${run} '${root}/dist/devin-status.mjs'`,
    devinStatusUnstamped: `${PICK}${unstamped}exec ${bin} devin-status; ${run} '${root}/dist/devin-status.mjs'`,
    devinApproveNew: `${PICK}${stamped}{ ${bin} devin-approve; exit 0; }; ${run} '${root}/dist/devin-approve.mjs'; exit 0`,
    devinApproveUnstamped: `${PICK}${unstamped}{ ${bin} devin-approve; exit 0; }; ${run} '${root}/dist/devin-approve.mjs'; exit 0`,
  };
};

/** The raw downgrade's Cursor hooks.json: on every event 2.5.5's line, then 2.5.4's appended. */
const cursorRaw = (root: string) => {
  const l = lines(root);
  return { version: 1, hooks: Object.fromEntries(CURSOR_EVENTS.map((e) => [e, [{ command: l.cursorNew, timeout: 10 }, { command: l.cursorOld, timeout: 10 }]])) };
};
/** The raw downgrade's Devin config.json: each event's 2.5.5 entry, then 2.5.4's appended. */
const devinRaw = (root: string) => {
  const l = lines(root);
  const cmd = (command: string, timeout: number) => ({ hooks: [{ type: "command", command, timeout }] });
  const status = [cmd(l.devinStatusNew, 10), cmd(l.devinStatusOld, 10)];
  return {
    theme_mode: "dark",
    hooks: {
      UserPromptSubmit: status,
      PreToolUse: [{ matcher: "^ask_user_question$", ...cmd(l.devinApproveNew, 86400) }, { matcher: "^ask_user_question$", ...cmd(l.devinApproveOld, 86400) }],
      PostToolUse: status, Stop: status, SessionEnd: status,
      PermissionRequest: [cmd(l.devinApproveNew, 86400), cmd(l.devinApproveOld, 86400)],
    },
  };
};

/** A throwaway checkout holding both installers, stub bundles and a stub run.sh. */
function checkout(sb: Sandbox): { root: string; install: (agent: "cursor" | "devin") => ReturnType<Sandbox["exec"]> } {
  const at = join(sb.root, "nomo/plugin");
  for (const f of ["cursor-install.mjs", "devin-install.mjs"]) cpSync(join(PLUGIN, "scripts", f), join(at, "scripts", f));
  cpSync(join(PLUGIN, "cursor-skills"), join(at, "cursor-skills"), { recursive: true });
  cpSync(join(PLUGIN, "devin-skills"), join(at, "devin-skills"), { recursive: true });
  sb.write(join(at, "scripts/run.sh"), "#!/bin/sh\nexit 0\n", { mode: 0o755 });
  for (const b of ["cursor-status", "devin-status", "devin-approve"]) sb.write(join(at, `dist/${b}.mjs`), "", { mode: 0o644 });
  const root = realpathSync(at); // node reports the script's resolved path (TMPDIR /var is a symlink on macOS)
  return { root, install: (agent) => sb.exec([join(sb.binDir, "node"), join(root, `scripts/${agent}-install.mjs`)]) };
}

spec("BS-NEW-132", "status names a doubled Cursor or Devin install (either line shape) with its fix, and says nothing for one line per event", async (sb) => {
  const root = "/h/.nomo/plugin";
  const l = lines(root);
  const status = async (audience: string) => {
    const r = await sb.run("status-cmd", { args: [audience] });
    expect(r.exitCode).toBe(0);
    return r.stdout;
  };
  const CURSOR_TWICE = "! Nomo's hooks are installed twice in Cursor";
  const DEVIN_TWICE = "! Nomo's hooks are installed twice in Devin";

  // One line per event, in today's shape: healthy, no such line.
  sb.write(CURSOR, JSON.stringify({ version: 1, hooks: { stop: [{ command: l.cursorNew, timeout: 10 }], sessionEnd: [{ command: l.cursorNew, timeout: 10 }] } }));
  sb.write(DEVIN, JSON.stringify({ hooks: { Stop: [{ hooks: [{ command: l.devinStatusNew }] }], PermissionRequest: [{ hooks: [{ command: l.devinApproveNew }] }] } }));
  for (const who of ["cursor", "devin", "claude"]) {
    const out = await status(who);
    expect(out).not.toContain("installed twice");
  }

  // The raw downgrade (today's line, then 2.5.4's): named in its own section, with the fix…
  sb.write(CURSOR, JSON.stringify(cursorRaw(root)));
  sb.write(DEVIN, JSON.stringify(devinRaw(root)));
  const cursor = await status("cursor");
  expect(cursor).toContain(`${CURSOR_TWICE} — every Cursor event is sent twice.`);
  expect(cursor).toContain("→ run `bunx nomo-ai --ref main --cursor` (it keeps one), then restart Cursor — docs.nomo.gg/sessions/troubleshooting#hooks-installed-twice");
  const devin = await status("devin");
  expect(devin).toContain(`${DEVIN_TWICE} — every event is sent twice and each approval shows two cards on your phone.`);
  expect(devin).toContain("→ run `bunx nomo-ai --ref main --devin` (it keeps one), then restart devin — docs.nomo.gg/sessions/troubleshooting#hooks-installed-twice");
  // …and never hidden from another agent's reader (problems print in the collapsed view too).
  const other = await status("claude");
  expect(other).toContain(CURSOR_TWICE);
  expect(other).toContain(DEVIN_TWICE);

  // The same line twice (a hand edit), 2.5.4's line twice: still doubled.
  sb.write(CURSOR, JSON.stringify({ hooks: { stop: [{ command: l.cursorOld }, { command: l.cursorOld }] } }));
  sb.write(DEVIN, JSON.stringify({ hooks: { Stop: [{ hooks: [{ command: l.devinStatusNew }] }, { hooks: [{ command: l.devinStatusNew }] }] } }));
  expect(await status("cursor")).toContain(CURSOR_TWICE);
  expect(await status("devin")).toContain(DEVIN_TWICE);

  // Today's stamped line beside a 2.5.5 build's from before NOM-250 (no stamp test): both are Nomo's.
  sb.write(CURSOR, JSON.stringify({ hooks: { stop: [{ command: l.cursorNew }, { command: l.cursorUnstamped }] } }));
  sb.write(DEVIN, JSON.stringify({ hooks: { PermissionRequest: [{ hooks: [{ command: l.devinApproveUnstamped }] }, { hooks: [{ command: l.devinApproveNew }] }] } }));
  expect(await status("cursor")).toContain(CURSOR_TWICE);
  expect(await status("devin")).toContain(DEVIN_TWICE);

  // Not ours, so not a duplicate (a re-install would leave them): mixed roots, a key somebody added, a
  // Devin group that also runs their own command.
  sb.write(CURSOR, JSON.stringify({ hooks: { stop: [
    { command: l.cursorNew }, { command: l.cursorNew.replace(`'${root}/scripts`, "'/other/scripts") }, { command: l.cursorOld, matcher: "x" },
  ] } }));
  sb.write(DEVIN, JSON.stringify({ hooks: { Stop: [{ hooks: [{ command: l.devinStatusNew }] }, { hooks: [{ command: l.devinStatusOld }, { command: "./mine.sh" }] }] } }));
  for (const who of ["cursor", "devin"]) expect(await status(who)).not.toContain("installed twice");
});

spec("BS-NEW-133", "re-running today's Cursor and Devin installers over the raw downgrade, two direct lines or two run.sh lines keeps exactly one Nomo line per event, then status is clean", async (sb) => {
  const { root, install } = checkout(sb);
  const l = lines(root);
  // Every shape that leaves two lines: the raw downgrade (2.5.4's run.sh line beside 2.5.5's direct line)
  // on most events, two direct lines on one, two run.sh lines on another, and a pre-NOM-250 direct line
  // (no stamp test) beside today's stamped one.
  const cursorDoc = cursorRaw(root);
  cursorDoc.hooks.sessionEnd = [{ command: l.cursorNew, timeout: 10 }, { command: l.cursorNew, timeout: 10 }];
  cursorDoc.hooks.stop = [{ command: l.cursorOld, timeout: 10 }, { command: l.cursorOld, timeout: 10 }];
  cursorDoc.hooks.afterFileEdit = [{ command: l.cursorUnstamped, timeout: 10 }, { command: l.cursorNew, timeout: 10 }];
  const devinDoc = devinRaw(root);
  devinDoc.hooks.SessionEnd = [devinDoc.hooks.SessionEnd[0]!, devinDoc.hooks.SessionEnd[0]!];
  devinDoc.hooks.Stop = [devinDoc.hooks.Stop[1]!, devinDoc.hooks.Stop[1]!];
  devinDoc.hooks.PermissionRequest = [devinDoc.hooks.PermissionRequest[1]!, devinDoc.hooks.PermissionRequest[1]!];
  const cmd = (command: string, timeout: number) => ({ hooks: [{ type: "command", command, timeout }] });
  devinDoc.hooks.PostToolUse = [cmd(l.devinStatusUnstamped, 10), cmd(l.devinStatusNew, 10)];
  sb.write(CURSOR, JSON.stringify(cursorDoc, null, 2));
  sb.write(DEVIN, JSON.stringify(devinDoc, null, 2), { mode: 0o600 });
  expect((await sb.run("status-cmd", { args: ["cursor"] })).stdout).toContain("installed twice in Cursor");

  const c = await install("cursor");
  expect(c.exitCode).toBe(0);
  const d = await install("devin");
  expect(d.exitCode).toBe(0);

  const cursor = JSON.parse(sb.file(CURSOR).text);
  for (const e of CURSOR_EVENTS) expect(cursor.hooks[e]).toEqual([{ command: l.cursorNew, timeout: 10 }]);
  const devin = JSON.parse(sb.file(DEVIN).text);
  expect(devin.theme_mode).toBe("dark");
  for (const [event, entries] of Object.entries(devin.hooks as Record<string, { hooks: { command: string }[] }[]>)) {
    expect({ event, count: entries.length }).toEqual({ event, count: 1 });
    const want = event === "PreToolUse" || event === "PermissionRequest" ? l.devinApproveNew : l.devinStatusNew;
    expect(entries[0]!.hooks.map((h) => h.command)).toEqual([want]);
  }

  for (const who of ["cursor", "devin"]) {
    const r = await sb.run("status-cmd", { args: [who] });
    expect(r.stdout).not.toContain("installed twice");
  }
});
