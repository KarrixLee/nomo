// check-publish.ts — package.json's `prepublishOnly` (RELEASE.md "Publish order"). A published nomo-ai
// downloads its engine from raw.githubusercontent.com/<repo>/v<version>/plugin/bin and checks it against the
// SHA256SUMS inside the package; the checkout legs clone main and run its engine. So npm may only go live
// once main carries this release and tag v<version> has the same binaries. Refuses `npm publish` unless:
//   (a) plugin/bin/SHA256SUMS lists exactly the five release engines and each matches the local file;
//   (b) tag v<version> exists on origin;  (c) origin/main contains it;
//   (d) the SHA256SUMS at the tag equals the local one.
// Cannot reach origin: refuses (fail closed). Emergency only: NOMO_PUBLISH_SKIP_GUARD=1 skips every check.

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { spawnSync } from "node:child_process";

/** The files release.yml's commit job writes into SHA256SUMS. */
export const ENGINES = [
  "nomo-darwin",
  "nomo-desktop-windows-x86_64.exe",
  "nomo-linux-aarch64",
  "nomo-linux-x86_64",
  "nomo-windows-x86_64.exe",
];

/** `sha256sum` output (text or `*binary` mode) as name -> hash, plus a line per malformed or repeated entry. */
export function parseSums(text: string): { sums: Map<string, string>; bad: string[] } {
  const sums = new Map<string, string>();
  const bad: string[] = [];
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    const m = /^([0-9a-f]{64}) [ *](\S.*)$/.exec(line.trimEnd());
    if (!m) bad.push(`plugin/bin/SHA256SUMS has a line that is not "<sha256>  <file>": ${line.trim()}`);
    else if (sums.has(m[2]!)) bad.push(`plugin/bin/SHA256SUMS lists ${m[2]} twice`);
    else sums.set(m[2]!, m[1]!);
  }
  return { sums, bad };
}

/** Check (a). `hashOf(name)` is the SHA-256 of plugin/bin/<name>, or null when the file is missing. */
export function sumProblems(text: string, hashOf: (name: string) => string | null): string[] {
  const { sums, bad } = parseSums(text);
  const listed = [...sums.keys()].sort();
  if (listed.join(" ") !== ENGINES.join(" ")) {
    bad.push(`plugin/bin/SHA256SUMS lists ${listed.join(", ") || "nothing"}, not exactly the five release engines (${ENGINES.join(", ")})`);
  }
  for (const name of ENGINES) {
    const want = sums.get(name);
    if (!want) continue;
    const got = hashOf(name);
    if (got === null) bad.push(`plugin/bin/${name} is missing`);
    else if (got !== want) bad.push(`plugin/bin/${name} does not match its SHA256SUMS line`);
  }
  return bad;
}

function main(): number {
  if (process.env.NOMO_PUBLISH_SKIP_GUARD === "1") {
    console.error("check-publish: NOMO_PUBLISH_SKIP_GUARD=1, publishing WITHOUT the release-order checks");
    return 0;
  }
  const root = join(import.meta.dirname, "..");
  const bin = join(root, "plugin", "bin");
  const git = (...args: string[]) => spawnSync("git", ["-C", root, ...args], { encoding: "utf8" });
  const version = (JSON.parse(readFileSync(join(root, "package.json"), "utf8")) as { version: string }).version;
  const tag = `v${version}`;
  const failed: string[] = [];

  let local = "";
  try {
    local = readFileSync(join(bin, "SHA256SUMS"), "utf8");
  } catch {
    failed.push("plugin/bin/SHA256SUMS is missing");
  }
  if (local) {
    failed.push(...sumProblems(local, (name) => {
      try {
        return createHash("sha256").update(readFileSync(join(bin, name))).digest("hex");
      } catch {
        return null;
      }
    }));
  }

  // (b)-(d): ask origin itself, never a local tag or a stale origin/main.
  const remote = git("ls-remote", "origin", "refs/heads/main", `refs/tags/${tag}`);
  if (remote.status !== 0) {
    failed.push(`cannot reach origin to check tag ${tag} and main (${remote.stderr.trim().split("\n").pop() || "git ls-remote failed"}); refusing to publish blind`);
  } else {
    const refs = new Map(remote.stdout.trim().split("\n").filter(Boolean).map((l) => l.split("\t").reverse() as [string, string]));
    const tagCommit = refs.get(`refs/tags/${tag}^{}`) ?? refs.get(`refs/tags/${tag}`);
    const mainCommit = refs.get("refs/heads/main");
    if (!tagCommit) {
      failed.push(`tag ${tag} does not exist on origin`);
    } else if (!mainCommit || git("fetch", "-q", "--no-tags", "origin", "refs/heads/main").status !== 0) {
      failed.push(`cannot fetch origin/main to check that it contains ${tag}; refusing to publish blind`);
    } else if (git("merge-base", "--is-ancestor", tagCommit, mainCommit).status !== 0) {
      failed.push(`tag ${tag} is not in origin/main`);
    } else {
      const atTag = git("show", `${tagCommit}:plugin/bin/SHA256SUMS`);
      if (atTag.status !== 0) failed.push(`tag ${tag} has no plugin/bin/SHA256SUMS`);
      else if (atTag.stdout !== local) failed.push(`plugin/bin/SHA256SUMS at ${tag} differs from the local one`);
    }
  }

  if (failed.length === 0) {
    console.error(`check-publish: ${tag} is on main with the five engines; OK to publish`);
    return 0;
  }
  for (const line of failed) console.error(`check-publish: ${line}`);
  console.error("check-publish: merge to main and tag first; see RELEASE.md \"Publish order\" (emergency only: NOMO_PUBLISH_SKIP_GUARD=1)");
  return 1;
}

if (import.meta.main) process.exit(main());
