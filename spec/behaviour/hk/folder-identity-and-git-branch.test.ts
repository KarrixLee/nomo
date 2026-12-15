// HK: Folder identity and git branch — label and folderKey pinned to the first-seen cwd, the branch
// re-read live from that folder's HEAD on every event.
import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { type Sandbox, spec } from "../../harness";

const opts = { env: { NOMO_OUTBOX: "0" } };
const sha12 = (s: string) => createHash("sha256").update(s, "utf8").digest("hex").slice(0, 12);
/** A stored path as the engine writes it: with `/` on Windows too (`node` path rules, NOM-320). */
const stored = (p: string) => (process.platform === "win32" ? p.replaceAll("\\", "/") : p);

/** One event for `id` in `cwd`; returns the blob it sealed. */
async function blobAt(sb: Sandbox, id: string, cwd: string) {
  await sb.run("cc-status", { stdin: { session_id: id, hook_event_name: "PreToolUse", tool_name: "Bash", cwd, transcript_path: "" } });
  return sb.phone.open(sb.relay.events().at(-1).blob);
}

spec("BS-HK-33", "label/folderKey pin to the first cwd; branch follows HEAD (detached → 7 chars, capped at 60); no repo → no branch", { ...opts, entries: ["cc-status"] }, async (sb) => {
  const repo = sb.path("~/repo");
  const head = `${repo}/.git/HEAD`;
  sb.write(head, "ref: refs/heads/feat/x\n");
  const server = `${repo}/server`;
  sb.write(`${server}/.keep`, "");

  const first = await blobAt(sb, "s1", server);
  expect(first).toMatchObject({ label: "server", folderKey: sha12(server), branch: "feat/x" });
  expect(Object.keys(first).indexOf("branch")).toBe(Object.keys(first).indexOf("folderKey") + 1);
  expect(sb.file("sessions/s1.json").json()).toMatchObject({ label: "server", folderKey: sha12(server), cwd: server, gitDir: stored(`${repo}/.git`) });

  // A `cd` never moves the row; a checkout shows up on the next event.
  sb.write(head, "ref: refs/heads/main\n");
  expect(await blobAt(sb, "s1", sb.path("~"))).toMatchObject({ label: "server", folderKey: sha12(server), branch: "main" });

  sb.write(head, "0123456789abcdef0123456789abcdef01234567\n");
  expect((await blobAt(sb, "s1", server)).branch).toBe("0123456");
  const long = `feat/${"b".repeat(80)}`;
  sb.write(head, `ref: refs/heads/${long}\n`);
  expect((await blobAt(sb, "s1", server)).branch).toBe(long.slice(0, 60));

  // A worktree's `.git` file points at its real git dir.
  sb.write(`${repo}/.git/worktrees/wt/HEAD`, "ref: refs/heads/wt-branch\n");
  const wt = sb.path("~/wt");
  sb.write(`${wt}/.git`, `gitdir: ${repo}/.git/worktrees/wt\n`);
  expect(await blobAt(sb, "s2", wt)).toMatchObject({ label: "wt", branch: "wt-branch" });

  const plain = sb.path("~/plain");
  sb.write(`${plain}/.keep`, "");
  const noRepo = await blobAt(sb, "s3", plain);
  expect(noRepo).toMatchObject({ label: "plain", folderKey: sha12(plain) });
  expect(noRepo).not.toHaveProperty("branch");
});
