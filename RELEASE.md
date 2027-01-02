# Releasing

Two parts: the npm package `nomo-ai` ([Releasing `nomo-ai` to npm](#releasing-nomo-ai-to-npm)) and, from 2.5.5,
the engine binaries ([Engine binaries](#engine-binaries)).

> **Never rename, transfer or make private `KarrixLee/nomo`.** Installed copies download from it by that
> exact name: `npx nomo-ai` fetches the release binaries from `raw.githubusercontent.com/KarrixLee/nomo`, and
> The Nomo app's self-update (NOM-368) falls back to the same path when nomo.gg cannot serve its update file.
> A renamed or private repo breaks both for every installed computer, and old copies cannot be told the new
> name. The nomo.gg download redirects point into its releases ([Publish the downloads](#publish-the-downloads))
> and break the same way.

## Releasing `nomo-ai` to npm

The steps are in [Each release](#each-release): the PR into `main` (6, 7), the signed tag (8), the GitHub
release (9), then the owner's `npm publish` from a worktree at the tag (10). This section holds the npm side:
why that order, and the checklist before `npm publish`.

### Why it is done this way

- **Merge first, publish second.** `bunx nomo-ai` drives every leg off `main`, the default branch: Claude Code
  and Codex read `main`'s marketplace files, and the checkout legs clone `main`. A package published before
  `main` has the release installs the old plugin, or fails. [Publish order](#publish-order-enforced) says what
  `tools/check-publish.ts` enforces.
- **One version for the plugin and the package.** `package.json` is one of the manifests `build.ts`
  cross-checks (README, "Releasing"), so every release publishes `nomo-ai@<version>`, and the publish guard
  wants tag `v<version>` on origin. Plugin bug reports have a second number too: the engine sends the plugin
  version in `x-cc-version` (`engine/build.rs` bakes it in from `engine/VERSION`, written from `plugin.json`).
- **Clone `main`, not a tag.** `claude plugin marketplace add KarrixLee/nomo` and
  `codex plugin marketplace add KarrixLee/nomo` take an owner/repo and read the default branch, with no tag
  argument, so pinning only the checkout legs would install different versions from one command. And
  `Ctx::update_git` (`engine/src/setup/checkout.rs`) runs `git pull --ff-only` on an existing `~/.nomo`, which
  fails on the detached HEAD of a tag clone. `--ref <branch-or-tag>` pins on purpose: that checkout is
  detached and reconciles with `git fetch --depth 1 origin <ref> && git checkout --detach FETCH_HEAD`, and a
  plain run that finds a detached `~/.nomo` refuses and names the pin instead of failing inside git. The
  cost: `main` must always be installable, so releases land on it as one merge.
- **The owner publishes by hand.** 2FA needs a real terminal. No workflow publishes to npm, and no npm token
  is stored in GitHub. If CI publishing is ever added: trusted publishing (OIDC) needs npm CLI ≥ 11.5.1 and
  Node ≥ 22.14 on the runner and adds provenance itself; `bun publish` has no `--provenance` flag; a granular
  token's "Bypass 2FA" switch is off by default, so such a token fails a CI publish on an account that
  requires 2FA for writes.
- **A published version is permanent.** Unpublish is unrestricted only within 72 hours; `name@version` can
  never be reused, even after an unpublish, and unpublishing the whole package blocks new publishes for 24
  hours. After the window the only tool is `npm deprecate`, which leaves the version installable. So the
  checklist runs before every publish, and releases publish straight to `latest`.

### Publish order (enforced)

From 2.5.8 the package downloads its engine from `raw.githubusercontent.com/KarrixLee/nomo/v<version>/plugin/bin`
and checks it against the `plugin/bin/SHA256SUMS` it ships, and the checkout legs (OpenCode, Cursor,
Antigravity, Devin) clone `main` and run its engine. A publish that goes out early breaks every fresh
`bunx nomo-ai` on every OS. So, always in this order:

1. `release/<version>` merged to `main`, with the release workflow's binaries and SHA256SUMS.
2. Tag `v<version>` (signed, annotated) on that merge commit, and push the tag. A pushed `v*` tag can never
   move, so never tag before `main` holds the commit.
3. From 2.5.8, a release that ships the Nomo app: its files uploaded and the GitHub release published
   ([Publish the downloads](#publish-the-downloads)).
4. `npm publish`, by the owner, from a worktree at the tag ([Each release](#each-release) step 10).

`package.json`'s `prepublishOnly` runs `tools/check-publish.ts`, which refuses the publish unless
`plugin/bin/SHA256SUMS` lists exactly the five release engines and each matches the local file, tag
`v<version>` exists on origin, `origin/main` contains it, and the tag's SHA256SUMS equals the local one.
It asks origin directly and refuses when it cannot reach it. Emergency only (say why in the release
notes): `NOMO_PUBLISH_SKIP_GUARD=1 npm publish` skips every check.

### Checklist

Every time, in the worktree at the tag. Roughly two minutes.

```sh
# 1. On the right code, clean tree, and main already has it
git status --porcelain                    # empty
git describe --exact-match HEAD           # v<version>: a worktree at the tag
git log --oneline origin/main -1          # contains this release

# 2. Manifests agree and dist/ is reproducible from source
bun build.ts                              # refuses on manifest disagreement
git diff --exit-code plugin/dist          # empty: committed dist/ == freshly built
bun test

# 3. Tarball: exactly 6 files with the Mac app (5 without), nothing else (package.json "files")
npm pack --dry-run                        # LICENSE, README.md, bin/nomo-ai.mjs, package.json,
                                          # plugin/bin/SHA256SUMS,
                                          # plugin/bin/nomo-desktop-macos.sha256 (a release with the Mac app)
                                          # bun pm pack also works; npm's listing is clearer

# 4. Run the ARTIFACT, not the working tree
npm pack && npm i -g ./nomo-ai-<v>.tgz
nomo-ai --version && nomo-ai --dry-run --all
npm rm -g nomo-ai && rm nomo-ai-<v>.tgz

# 5. Publish (Each release step 10); prepublishOnly runs tools/check-publish.ts (Publish order)
npm whoami                                # not ENEEDAUTH
npm publish --dry-run                     # runs prepublishOnly too
npm publish
```

Notes on each:

- **Step 3 is a secret check, not a size check.** `files` in `package.json` is a whitelist, so the failure
  mode is not a stray dotfile — it is someone adding a directory to `files` later. Read the file
  list, do not just confirm the count. (`bin/nomo-ai.mjs` is mode `100755` in git.)
- **Step 4 is the one people skip.** `node bin/nomo-ai.mjs` proves the working tree runs; it does not
  prove the *tarball* runs. The installer reads `../package.json` at runtime for its version — that
  resolves inside the tarball only because npm always includes `package.json`. Install the tarball and
  run the installed binary.
- **The name check is free**: `npm view nomo-ai version` after publishing tells you `latest` is what
  you think it is.

### Settled

**Name: `nomo-ai`, public, unscoped.** `nomo` is taken on npm. Unscoped keeps `bunx nomo-ai` shorter than
`bunx @karrixlee/nomo`, and a scoped package would need `--access public` on every publish.

**npm, not bun, for publishing.** `npm publish` is the publish command ([Each release](#each-release) step 10).
bun has no provenance flag. `npm pack --dry-run` is preferred over `bun pm pack` only because its
file listing is easier to read at a glance.

## Engine binaries

From 2.5.5, hooks run the compiled engine in `plugin/bin/` (plan `docs/rust-engine-plan.md` section 4).
`plugin/bin/` is git-ignored, and CI fails any branch other than `release/*` and `main` that adds a file
there. The binaries reach users only through the release workflow, `.github/workflows/release.yml`.
Nobody builds a release binary on a laptop.

**`main` must never ship without them.** Every Claude Code and Codex user auto-updates from `main`. A hook
that finds no runnable binary exits 0 in silence, so a `main` without the binaries is Nomo dead for every
agent, with no error anywhere. CI's `shipped-binaries` job guards it (NOM-249, NOM-266): on every push to
`main` and every pull request into `main` it runs `tools/check-shipped-binaries.sh` on Linux x86_64, Linux
aarch64 and macOS. It fails unless:

- the five binaries (`nomo-darwin`, `nomo-linux-x86_64`, `nomo-linux-aarch64`, and since 2.5.8
  `nomo-windows-x86_64.exe`, NOM-320, and the Nomo app for Windows, `nomo-desktop-windows-x86_64.exe`,
  NOM-331) are committed with mode 755, and `plugin/bin` holds nothing else but
  `SHA256SUMS` and Claude Code's hook launcher pair (NOM-333, since 2.5.8): `nomo-hook`, a byte copy of
  `engine/nomo-hook.sh`, and `nomo-hook.exe`, a byte copy of `nomo-windows-x86_64.exe`, both mode 755, and
  `BUILD_STAMP` (NOM-368, since 2.5.8): the build stamp, which must equal the checked-out `engine/`'s
  (`tools/source-stamp.pl`), for `tools/sign-update.sh`, and, when the release made the Mac app,
  `nomo-desktop-macos.sha256` (NOM-341, since 2.5.8): one SHA-256 each for `nomo-desktop-macos.dmg` and
  `nomo-desktop-macos.zip`, which are not in git (Each release, step 5). Without it the check passes with a
  notice: the Mac app never holds back the engines;
- `SHA256SUMS` lists exactly them and matches;
- `engine/` (tests aside), `rust-toolchain.toml` and `plugin/` (`bin/` aside) are unchanged since the
  commit that last touched `SHA256SUMS`, so the binaries are the build of the source beside them (any change
  there needs the release workflow again). `plugin/` counts because the Windows engine carries the whole
  plugin copy (NOM-378);
- each runner's own binary prints `plugin.json`'s version and is not a developer's build;
- on macOS, `nomo-darwin` passes `codesign --verify --strict`, is signed by the release team, and has the
  hardened runtime (both read from `codesign -dv --verbose=4`). The team is **H79Y35YW74**, from the
  certificate `Developer ID Application: Pok Man Li (H79Y35YW74)`; the repository variable `NOMO_TEAM_ID`
  overrides it if the certificate ever moves to another team. A laptop build fails here.

`SHA256SUMS` sits next to the files it lists, so it catches a corrupted file, not a tampered tree: whoever can
change a binary in a commit can change its line too. The protection is the ruleset and the `release`
environment below, and on macOS the signature.

The ruleset in step 3 below makes these three jobs required on `main`.

### One-time setup (owner)

Do these once, **in this order**, on the `KarrixLee/nomo` repository, and finish steps 1 to 3 **before you
add any secret**. A secret added first sits in a repository where an unprotected `main` and an environment
without a reviewer would let a run reach it unapproved. Nobody else can apply these: they need the owner's
account. Until they are done, the safeguards this file describes are requirements, not facts.

1. **Create the `release` environment.** Settings → Environments → **New environment** → name it
   `release` → **Configure environment**. On that page:
   - **Required reviewers:** tick it, type `KarrixLee` in the box, pick yourself. Leave **Prevent
     self-review** unticked: you are the only reviewer, and with it ticked nobody could approve your own
     run.
   - **Allow administrators to bypass configured protection rules:** untick it, so no run skips the
     approval, yours included.
   - **Deployment branches and tags:** choose **Selected branches and tags** → **Add deployment branch or
     tag rule** → Ref type **Branch**, name pattern `release/*` → **Add rule**.
   - Click **Save protection rules**.
2. **Turn off pull-request powers for Actions.** Settings → Actions → General → **Workflow permissions**:
   - Choose **Read repository contents and packages permissions**.
   - Untick **Allow GitHub Actions to create and approve pull requests**.
   - Click **Save**.
3. **Protect `main` with a branch ruleset.**
   - Settings → Rules → Rulesets → **Add branch ruleset**, named `protect-main`.
   - **Enforcement status:** Active.
   - **Bypass list:** leave it empty.
   - **Target branches:** **Add target** → **Include default branch**.
   - Tick these rules:
     - **Restrict deletions**.
     - **Block force pushes**.
     - **Require a pull request before merging**, with **Required approvals** set to 0 (you are the only
       maintainer).
     - **Require status checks to pass**, with the one check named exactly `shipped-binaries`. It is green
       only when all three platform legs (`shipped-binaries leg (…)`) passed, so adding a platform never
       needs a ruleset change.
   - Leave these rules off:
     - **Require linear history**: release merges use merge commits.
     - **Require signed commits**: the release workflow's binaries commit is not signed.
   - Click **Create**.
4. **Add the secrets to the environment.** Settings → Environments → `release` → **Environment
   secrets** → **Add environment secret**, once for each row below. Never add them as repository secrets.
   All six come from your Apple Developer account. Never paste their values anywhere else.

   | Secret | What it is | Where it comes from |
   | -- | -- | -- |
   | `MACOS_CERT_P12_BASE64` | your "Developer ID Application" certificate with its private key, as a `.p12`, base64-encoded (`base64 -i cert.p12 \| pbcopy`) | developer.apple.com → Certificates → + → Developer ID Application; then Keychain Access → export the certificate with its key as `.p12` |
   | `MACOS_CERT_PASSWORD` | the password you set when exporting that `.p12` | you chose it |
   | `NOMO_SIGN_IDENTITY` | the identity string, exactly `Developer ID Application: <Name> (<TEAMID>)` | `security find-identity -v -p codesigning` |
   | `NOTARY_KEY_P8_BASE64` | the App Store Connect API key file `AuthKey_<KEYID>.p8`, base64-encoded | App Store Connect → Users and Access → Integrations → Team Keys → + (role "Developer"); the file downloads once |
   | `NOTARY_KEY_ID` | that key's Key ID | same page |
   | `NOTARY_ISSUER_ID` | the Issuer ID shown above the keys list | same page |

   The Team ID is the part in brackets in `NOMO_SIGN_IDENTITY`: `H79Y35YW74`, the team the macOS
   `shipped-binaries` check expects. If you ever sign with a certificate of another team, set that team as
   the repository variable `NOMO_TEAM_ID` (Settings → Secrets and variables → Actions → **Variables**; a Team
   ID is printed in every signature, so it is not a secret). No other secret is needed: the commit job pushes
   with the workflow's own token.

To check it later: Settings → Environments → `release` should show "1 reviewer" and "release/*";
Settings → Actions → General should show the PR box unticked; Settings → Rules → Rulesets should show
`protect-main` as Active with no bypass.

### Each release

1. Finish the release branch as usual (manifests agree, `bun build.ts`, tests green). Push it as
   `release/<version>`.
2. Start the release workflow by pushing a commit whose message has `[release-build]` on a line of its own
   (the second `-m` makes it its own paragraph):

   ```
   git commit --allow-empty -m "release: build engine binaries" -m "[release-build]" && git push
   ```

   A message that only mentions the marker inside another line starts nothing, so a commit that talks about
   it (like this paragraph would) can never start a signing run by accident.

   A manual run (Actions → **release** → Run workflow) only works once `release.yml` is on `main`, which
   happens with the first release PR, so the push trigger is the way in. Either way it refuses any branch
   but `release/*`.
3. When the build jobs are green, the run stops at **sign** with "Waiting for review". Open the run,
   click **Review deployments**, tick `release`, **Approve and deploy**.

   **Your approval is the only barrier in front of the signing keys**, and GitHub's approval screen does not
   show the workflow file the run uses (a push runs the pushed branch's own copy). Before you approve, check
   all three, and reject the run if any one fails:
   - the run is on the `release/<version>` branch you just pushed;
   - its head commit is the one you expect (the run page shows the commit; compare it with
     `git rev-parse --short HEAD` on your machine);
   - `.github/workflows/` is unchanged from the reviewed branch:
     `git diff <reviewed-commit> <run-commit> -- .github/workflows/` prints nothing, where the reviewed
     commit is the last one the release review read.
4. Pull the branch. Check the files: `cd plugin/bin && shasum -a 256 -c SHA256SUMS`, and
   `codesign --verify --strict --verbose=2 nomo-darwin`. `tools/check-shipped-binaries.sh` runs the same
   check as CI.
   The binaries commit is pushed with the workflow's own token, and GitHub starts no workflow for such a
   push. Opening the release pull request afterwards (step 6) runs its checks on that head. Only if the pull
   request is already open does it show no checks on the new head: then push one commit of your own on top
   (any change outside `engine/` (tests aside), `rust-toolchain.toml` and `plugin/` (`bin/` aside), or an empty
   commit) and the pull request's checks, `shipped-binaries` included, run on the signed files.
5. Check the Nomo app. No tag yet: the tag goes on `main`'s merge commit (step 8).
   The Nomo app for macOS (NOM-341, from 2.5.8) is not in git: the run's `nomo-desktop-macos` artifact holds
   the signed, notarised `nomo-desktop-macos.dmg` and `nomo-desktop-macos.zip` (kept 90 days). If the run
   warned "No Mac app in this release" (an Apple rejection or an `hdiutil` failure on the leg whose
   `nomo-darwin` was committed), the engines shipped without it: read that leg's Nomo.app step, fix,
   and run the release workflow again. The same holds for "Mac app not attested" (the app's attestation or its
   Sigstore call failed): the engines are committed and attested, the app's sums are not. Otherwise download it
   (`gh run download <run-id> -n nomo-desktop-macos`), check it against the committed sums (`shasum -a 256 -c plugin/bin/nomo-desktop-macos.sha256`, run beside
   the two files) and against the attestation, with the same strict identity `tools/sign-update.sh` uses
   (`<built>` is the commit the run built, the parent of its binaries commit):

   ```
   for f in nomo-desktop-macos.dmg nomo-desktop-macos.zip; do
     gh attestation verify "$f" --repo KarrixLee/nomo \
       --cert-identity "https://github.com/KarrixLee/nomo/.github/workflows/release.yml@refs/heads/release/<version>" \
       --source-ref refs/heads/release/<version> --source-digest <built> --deny-self-hosted-runners
   done
   ```

   Then attach them, with the Windows installer and a `.sha256` for each, to the draft GitHub release (step 6).
6. **Before the app's Release press**, open the pull request `release/<version>` → `main` and get every check
   green, `shipped-binaries` included (red until step 2's run has committed the binaries: never merge it red):

   ```
   gh pr create -R KarrixLee/nomo --base main --head release/<version> \
     --title "Plugin <version> release" --body "Merge after the app is live."
   ```

   `main` takes changes only by PR (ruleset `protect-main`, no bypass). The head must start with `release/`:
   ci.yml's `plugin-bin-guard` skips only a `release/*` head. Make the draft GitHub release now too
   ([Publish the downloads](#publish-the-downloads), steps 1 and 2).
7. **After the app is live**, merge with a merge commit, not a squash, at the head CI checked:

   ```
   gh pr merge <n> -R KarrixLee/nomo --merge --match-head-commit <sha> \
     --subject "Merge branch 'release/<version>' into main (plugin <version> release)"
   ```
8. Tag the PR's merge commit (not `origin/main`, which may have moved), annotated and SSH-signed
   (`tools/sign-update.sh` checks the signature); check the signature, then push it:

   ```
   git fetch origin
   git tag -s v<version> "$(gh pr view <n> -R KarrixLee/nomo --json mergeCommit -q .mergeCommit.oid)" -m "v<version> — <summary>"
   git cat-file tag v<version> | grep -q 'BEGIN SSH SIGNATURE' && git push origin v<version>
   ```

   A pushed `v*` tag is final (ruleset "v* tags: no move or delete": creating one is allowed, moving or deleting
   it is not), so tag only a commit `origin/main` already holds. If a tag went out early, push a branch `release/<version>-main` at the tagged commit and open the
   step 6 PR from it instead (the `release/` prefix keeps the `plugin-bin-guard` skip). 2.5.8 did this: #225.
9. Publish the draft, only once the signed tag is on GitHub. If it is not, publishing makes GitHub create an
   unsigned lightweight `v<version>` at `release/<version>`, which the tag ruleset then keeps for good. `gh`
   checks `--verify-tag` only when `--tag` is passed too, so check first and pass both:

   ```
   git ls-remote --exit-code origin refs/tags/v<version>   # stop if this fails
   gh release edit v<version> -R KarrixLee/nomo --tag v<version> --verify-tag --draft=false --latest
   ```
10. Only now publish npm (the owner: 2FA needs a real terminal), from a fresh worktree at the tag, never a shared
    checkout ([Publish order](#publish-order-enforced); `tools/check-publish.ts` refuses until `origin/main`
    contains the tag):

    ```
    git fetch origin --tags && git worktree add <dir> v<version>
    cd <dir> && npm publish
    ```
11. Sign and publish the Nomo app's self-update file ([Self-update file](#self-update-file-go-live)), from the
    same worktree. Every release from 2.5.8 carries the owner's self-update key.
12. Merge main → dev with the script, never a plain `git merge main` (NOM-251), in a worktree on `dev`:

    ```
    git worktree add <dir> dev && cd <dir> && git pull --ff-only
    tools/merge-main-into-dev.sh        # merges origin/main; `tools/merge-main-into-dev.sh main` for a local main
    git push
    ```

    Why: `main` tracks the binaries (the release workflow `git add -f`s them), and `.gitignore` never
    untracks a file that arrives by merge. A plain merge would track them on `dev`. Then `plugin-bin-guard`
    fails on `dev`, `tools/dev-bin.sh` overwrites tracked files on `dev` and every branch cut from it, and a
    developer's build can be committed by accident. The script makes the merge commit without them
    (`git rm --cached`, so the files stay on disk, ignored) and runs the guard. From the second release on,
    the merge also brings a modify/delete conflict on those files (`dev` deleted them, `main` changed them);
    the script settles it the same way. Any other conflict stops it with the merge in progress: resolve it,
    then `git rm -q --cached -r --ignore-unmatch plugin/bin && git commit --no-edit`.

    A `release/<next>` branch cut from `dev` therefore has no binaries until its own release workflow run.
    If it reached `main` without that run, the merge would delete them from `main`: that is exactly what
    `shipped-binaries` turns red.
13. Merge nomo-site's `website/<version>` PR into its `main` and deploy it (for a release that ships the Nomo app,
    it carries the download redirect flip: [Publish the downloads](#publish-the-downloads), step 4). From its clean
    `main`: `git pull && bun run build && bun run check && bun run deploy`.

The jobs (review F2: building and signing never share a job, NOM-231):

```
gate ──> build (release-build.yml: linux x86_64, linux aarch64, macos, windows, size-budget) ──> sign [release] ──> commit
```

- **gate:** `cargo deny`, `cargo audit`, fmt, clippy and the tests.
- **build** (`.github/workflows/release-build.yml`, called without secrets):
  - **linux** (x86_64 and aarch64, each on its own runner): a static musl build through
    `engine/build-release.sh` with cargo-zigbuild, the builder-path check, `--version` equals
    `plugin.json`, and `--dev-build` must say "release".
  - **macos:** `tools/sign-macos.sh build` builds both architectures, unsigned, with the same checks on
    each (the x86_64 file runs under Rosetta). It builds the Nomo app too, and `tools/sign-macos.sh assemble`
    makes the unsigned `Nomo.app` (NOM-341: `nomo-desktop` and `nomo` universal in `Contents/MacOS`,
    `LSUIElement`, the plugin's version, the programs' minimum macOS, the icon from `engine/macos`, the plugin
    without `bin/` in `Contents/Resources/plugin`).
  - **dmg-layout** (NOM-398, dry run only, needed by no job): `.github/workflows/dmg-layout.yml`, which also
    runs on every pull request that touches `installer/macos`. It regenerates the dmg window's committed
    layout and fails if it differs from `installer/macos/dmg-layout/` (see [The dmg window](#the-dmg-window)).
    A release never runs it, so a PyPI or Astral outage cannot block one.
  - **macos-app-dry-run:** on ci.yml's dry run (input `app-dry-run`, off when
    release.yml calls it) the sign job's app steps run on the macos job's files and the committed dmg layout with ad-hoc signatures (`app --unsigned`):
    the seal, the zip and the dmg are proven on every dry run; only the Developer ID, notarisation and
    stapling wait for the real one. The ad-hoc app is uploaded as `nomo-desktop-macos-adhoc` to look at
    (never shipped).
  - **windows** (NOM-320): `engine/build-release.sh --target x86_64-pc-windows-msvc` on `windows-latest`
    (Git Bash; the C runtime linked in, so no Visual C++ Redistributable), the same checks, and no
    `vcruntime`/`msvcp` DLL named in the file. **Unsigned** until NOM-324 (Authenticode, OV certificate):
    release.yml marks where that signing job goes (`TODO(NOM-324)`).
    Its `update keys` step fails an exe without the owner's self-update key (NOM-368, see
    [Self-update keys](#self-update-keys)). Its `desktop links no AWS-LC` step fails a Nomo app that
    carries AWS-LC (NOM-371: only `nomo.exe` verifies and downloads).
  - **size-budget:** the Windows exe may be at most the Linux x86_64 file plus 1 MB, and the Nomo app at most
    1 MiB (NOM-371); the sizes go to the run summary.
  - Each uploads its files with a `.sha256` beside them.
  - ci.yml also calls this workflow on every `[spec-gate]` commit (`release-build-dry-run`), so a release
    branch learns about a broken build or budget before its `[release-build]` commit.
- **sign:** checks the macOS files' SHA-256, then `tools/sign-macos.sh sign` joins them with `lipo`, runs
  the path check, signs with hardened runtime and notarises. Then `codesign --verify`, `--version` and
  `--dev-build` on the signed file, and its upload. Between the signature and that check, in steps that
  cannot fail the leg (`continue-on-error`; the app step is capped at 60 minutes), `tools/sign-macos.sh app`
  (NOM-341) puts that signed `nomo-darwin`, byte for byte, into the app, signs the app (hardened runtime;
  this signs `nomo-desktop`), notarises and staples it, zips it, makes the dmg from a folder with
  `hdiutil create` (the layout's two files from its own checkout, `installer/macos/dmg-layout`, checked: exactly those two, plain files under a size cap,
  extended attributes stripped; an Applications link it makes itself; the app), checks its own image (exactly
  those four entries, the app byte for byte), and signs, notarises and staples that. No image a build job made
  is ever attached next to the secrets, and no Python runs there. Its own check (`codesign --verify --deep --strict`, `stapler
  validate`, the inner `nomo` equal to `nomo-darwin`) gates the separate `nomo-desktop-macos-signed-on-<leg>`
  upload. The order is the F2 rule: every step holding a secret ends before the first step that runs
  anything the build made (the check's `--version`), so build output never runs while a secret exists.
- **commit:** checks every file's SHA-256, writes `plugin/bin/SHA256SUMS` and `plugin/bin/BUILD_STAMP` (the
  Linux x86_64 engine's `--build-stamp`, which must equal the source's), copies the hook launcher pair
  (`engine/nomo-hook.sh` to `nomo-hook`, the Windows engine to `nomo-hook.exe`), then `git add -f` the five
  files, the pair, the sums and the stamp, commits `release: engine binaries for <version>` to the branch and pushes. A push
  made with the workflow's token starts no other workflow. Before the commit it makes a build provenance
  attestation for the five binaries (`actions/attest-build-provenance`, NOM-368): Sigstore-signed, it names
  this workflow file, the `release/<version>` ref and the commit built. `tools/sign-update.sh` checks it.
  The Nomo app for macOS (NOM-341) comes only from the same sign leg as `nomo-darwin`, never the other one:
  the job checks its sums and that the app's `nomo` is the committed `nomo-darwin`, commits only
  `plugin/bin/nomo-desktop-macos.sha256` (the dmg and the zip are about 11 MB each, the zip a second copy of
  `nomo-darwin`: too big for every plugin update), attests both files and uploads them as the
  `nomo-desktop-macos` artifact (step 5). When that leg made no app, the engines are committed anyway, with a
  warning on the run and no app sums (an earlier release's are removed).

What each job can reach:

| Job | Runs | Secrets | Token | Environment |
| -- | -- | -- | -- | -- |
| gate | cargo (deny, audit, fmt, clippy, test) | none | read, not left on disk | none |
| build: linux ×2, macos, windows | cargo, cargo-zigbuild, zig, every dependency build script | none (no `secrets:` passed) | read, not left on disk | none |
| sign | `shasum`, `lipo`, `codesign`, `security`, `notarytool`, the two `tools/` scripts; no cargo, no package manager | the six above, in one step's `env:` only | read, not left on disk | `release` (owner approval, `release/*` only) |
| commit | `sha256sum`, the path check, `git`, the attestation action | none | `contents: write` (the only one), `id-token` and `attestations: write` for the attestation | none |

How sign handles the secrets:

- The `.p12` and `.p8` are decoded into `$RUNNER_TEMP` with mode 0600 and removed when the step ends.
- The keychain is created right before `codesign` and deleted right after it. An `if: always()` step
  deletes the keychain and both files again, even when signing failed or the run was cancelled.
- No password is ever an argument: `tools/sign-macos.sh` feeds the `.p12` password and the throwaway
  keychain password to `security` on stdin (`security -i`). The private key is imported non-exportable
  (`-x`).
- The one place a tool takes credentials as arguments: `notarytool --key-id --issuer`. Those name the key
  and are not secret; the key itself is the 0600 file.
- `ci.yml`'s `release-guard` job fails any push where a job that builds can reach a secret or an
  environment.

Downloaded tools are pinned (review I3): actions by commit; cargo-deny, cargo-audit and cargo-zigbuild by
exact version with `--locked` (crates.io checks every crate's checksum); zig as the `ziglang` PyPI wheel,
installed with `pip install --require-hashes` against the SHA-256 of each Linux runner's wheel. To bump
zig, change the version and both hashes in `release-build.yml` together, from the wheel list on
`pypi.org/project/ziglang/<version>/#files` (the `manylinux` x86_64 and aarch64 files).

### Publish the downloads

From 2.5.8 (NOM-341), nomo.gg/download and docs.nomo.gg/setup/mac and /setup/windows link to
`https://nomo.gg/download/mac`, `/download/windows` and their `.sha256`. Those are 302 redirects in nomo-site's
`website/_redirects`, each pinned to one tag: `https://github.com/KarrixLee/nomo/releases/download/v<version>/<asset>`.
Bump them only at a release that ships the Nomo app, and only after its files are checked and published on the new
tag (below). A plugin-only release doesn't touch the redirects and needs none of these files.

| Asset | Comes from |
| --- | --- |
| `nomo-desktop-macos.dmg`, `nomo-desktop-macos.zip` | the release run's `nomo-desktop-macos` artifact (step 5) |
| `nomo-desktop-setup-windows-x86_64.exe` | the release run's `nomo-desktop-setup-windows-x86_64` artifact: `Nomo-Setup-<version>.exe`, renamed so every release has the same asset names |
| `nomo-desktop-macos.dmg.sha256`, `nomo-desktop-macos.zip.sha256`, `nomo-desktop-setup-windows-x86_64.exe.sha256` | written by the block below, one `<sha256>  <asset>` line each, after the checks |

The artifacts expire after 90 days, so publish within that time of the release run. If an artifact is missing
(the run warned "No Mac app in this release", "Mac app not attested" or "No Windows installer"), run the release
workflow again before you publish the Nomo app, or ship the release as plugin-only and leave the redirects alone.

What the block checks:
- the Mac files against `plugin/bin/nomo-desktop-macos.sha256`, the sums the binaries commit holds;
- the installer against its own `.sha256` from the same artifact, which only proves the download wasn't damaged
  (both came from the same place);
- every file's attestation, with the strict identity step 5 uses. This is the real check: it ties each file to
  `release.yml` on `release/<version>` at `<built>`. The attestation names the file's SHA-256, not its name, so the
  renamed installer verifies the same.

**npm comes last.** On a Mac, `npx nomo-ai` downloads `nomo-desktop-macos.zip` from the `v<version>` GitHub
release and checks it against the sums file inside the npm package (NOM-341 slice 7). Publish npm only after
step 3 below: a package published earlier gives new users a hash with no zip behind it, and the Mac app install
is refused (their agents are still set up).

In order:

1. Before the app's Release press, create the release as a draft. There is no tag yet (it goes on `main`'s
   merge commit, [Each release](#each-release) step 8), so no `--verify-tag` and never push `v<version>` now:
   `gh release create v<version> -R KarrixLee/nomo --draft --target release/<version> --title v<version> --notes-file <notes.md>`.
2. In a fresh worktree at the release branch (`git fetch origin && git worktree add <dir> origin/release/<version>`),
   fill in `<run-id>` (the release run), `<version>` and `<built>` (as in step 5),
   then paste the block whole: it stops at the first failed check and uploads nothing.

   ```sh
   (
   set -eu
   repo=$(git rev-parse --show-toplevel); cd "$(mktemp -d)"
   gh run download <run-id> -R KarrixLee/nomo -n nomo-desktop-macos -D mac
   gh run download <run-id> -R KarrixLee/nomo -n nomo-desktop-setup-windows-x86_64 -D win
   (cd mac && shasum -a 256 -c "$repo/plugin/bin/nomo-desktop-macos.sha256")
   (cd win && shasum -a 256 -c nomo-desktop-setup-windows-x86_64.sha256)
   cp mac/nomo-desktop-macos.dmg mac/nomo-desktop-macos.zip .
   cp win/Nomo-Setup-<version>.exe nomo-desktop-setup-windows-x86_64.exe
   for f in nomo-desktop-macos.dmg nomo-desktop-macos.zip nomo-desktop-setup-windows-x86_64.exe; do
     gh attestation verify "$f" --repo KarrixLee/nomo \
       --cert-identity "https://github.com/KarrixLee/nomo/.github/workflows/release.yml@refs/heads/release/<version>" \
       --source-ref refs/heads/release/<version> --source-digest <built> --deny-self-hosted-runners
     shasum -a 256 "$f" >"$f.sha256"
   done
   gh release upload v<version> -R KarrixLee/nomo \
     nomo-desktop-macos.dmg nomo-desktop-macos.zip nomo-desktop-setup-windows-x86_64.exe \
     nomo-desktop-macos.dmg.sha256 nomo-desktop-macos.zip.sha256 nomo-desktop-setup-windows-x86_64.exe.sha256
   )
   ```

3. After the tag is pushed ([Each release](#each-release) step 8), publish it as Each release step 9 says
   (`git ls-remote --exit-code origin refs/tags/v<version>` first; `gh` checks `--verify-tag` only with `--tag`):
   `gh release edit v<version> -R KarrixLee/nomo --tag v<version> --verify-tag --draft=false --latest`.
4. Bump the redirects: change `v<old>` to `v<version>` on all four lines of nomo-site's `website/_redirects`.
   The change rides on nomo-site's `website/<version>` PR, prepared before the Release press and merged and
   deployed after npm, the self-update file and main → dev ([Each release](#each-release) step 13). Then `curl -sI https://nomo.gg/download/mac` shows
   `location: https://github.com/KarrixLee/nomo/releases/download/v<version>/nomo-desktop-macos.dmg`, and the file
   behind `https://nomo.gg/download/mac.sha256` matches the line you uploaded.

The docs pages tell users to check a download with `shasum -a 256` / `Get-FileHash` against these `.sha256`
files, and with `gh attestation verify <file> --repo KarrixLee/nomo --signer-workflow
KarrixLee/nomo/.github/workflows/release.yml`.

### The dmg window

The Mac dmg opens on the window the owner chose (NOM-398, design v6-a). Its layout is two COMMITTED files in
`installer/macos/dmg-layout/`: `DS_Store` (window size and position, no toolbar or sidebar, 128 pt icons, the
two icon positions, the background picture) and `background.tiff` (the 1x and 2x pictures in one TIFF). The
sign job copies them, checked, into the folder it makes the dmg from; nothing on the release path runs Python
or downloads a package.

Their source: `installer/macos/background.html` (the picture; `render-background.sh` draws `background.png` and
`background@2x.png` from it with headless Chrome) and `installer/macos/settings.py` (dmgbuild's layout). After
changing either:

```sh
installer/macos/render-background.sh          # only if background.html changed
installer/macos/layout.sh installer/macos/dmg-layout
git add installer/macos/background*.png installer/macos/dmg-layout
```

`layout.sh` needs uv; it installs dmgbuild, ds-store and mac-alias by hash (`requirements.txt`) into a throwaway
venv and checks what it wrote (`check-layout.py`). `DS_Store` differs from the last commit on every run even
with no change (the background alias records the layout image's creation dates); commit it only with a real
change. The `dmg-layout` check (`.github/workflows/dmg-layout.yml`) regenerates both on every pull request that
touches `installer/macos` and compares: `background.tiff` byte for byte, `DS_Store` byte for byte except the
alias's four creation-date fields. Whether Finder shows the background is for the device pass.

Every `hdiutil` call in `tools/sign-macos.sh` and `layout.sh` is killed after 300 s, and their cleanup detaches
anything still attached from their temp folder before deleting it (a stuck `hdiutil create` once hung a local
test run). The two tests in `test/release-flow.test.ts` that make and attach a real dmg run only with
`NOMO_TEST_HDIUTIL=1` on a Mac; CI's macOS release-build dry run (`macos-app-dry-run`) makes the real one.

### Self-update keys

The Nomo app on Windows updates itself (`nomo update`, NOM-368) only from a file signed with the owner's key.
The public keys are compiled into `engine/src/desktop/update_keys.rs` (`MAIN_KEY`, `BACKUP_KEY`).

- **Main key:** made in the owner's Mac's Secure Enclave with `tools/update-key` on 2026-12-12 (the steps in
  PR #124), in since 2.5.8. SHA-256 of its 65 bytes:
  `ee5497ea54eadc798393ba833a5ba7d1db3b300cbdb5782d30b56cd5f4ebd317`. The unit test
  `the_main_key_is_the_owners` pins it: "a real point" is not "the owner's point", and the test catches a valid
  key that is not his.
- **Backup key:** none yet. Its slot is all zeros, which is not a point on the curve, so it verifies nothing.
  One can be added later (PR #124, part B), in a release signed by the main key; pin its fingerprint the
  same way.

The release build checks the main key. `nomo --update-keys` prints `configured` (a real P-256 point),
`placeholder` (all zeros) or `invalid` (anything else: a mistyped paste), and the `update keys` step of
`release-build.yml`'s windows job passes only `configured`; the macos job's `check` step requires
`configured` from each Mac engine it can run. `NOMO_UPDATE_KEYS: required`, at the top of
`release-build.yml`, is the only value the windows step takes. The old `warn` mode (a placeholder passed with
a warning, for a 2.5.8 before the key) is gone: never bring it back. Without these checks, a release that lost
the key (say, a merge that brings back the zeros) would leave installed copies unable to update, with no
error at release time; the `update keys` checks are what stop it.

- **Before the first signing:** check one real attestation. The first `release/2.5.8` run after #137 attests its
  binaries; on a clean checkout of that branch, run
  `gh attestation verify plugin/bin/nomo-windows-x86_64.exe --repo KarrixLee/nomo --cert-identity https://github.com/KarrixLee/nomo/.github/workflows/release.yml@refs/heads/release/2.5.8 --source-ref refs/heads/release/2.5.8 --source-digest "$(git rev-parse <binaries commit>^)" --deny-self-hosted-runners`.
  It must pass, so the first real signing does not find a broken attestation step.
- The test-key check (`tools/check-release-binary.sh`, NOM-368 L8) runs on every release build.
- When self-update goes live, the privacy page gets its line (nomo-site `website/privacy/index.html`,
  NOM-368 L6): the updater's requests carry no Nomo ids and no pairing data.

### Self-update file (go-live)

Do this for each release from 2.5.8 (the first with the owner's key). Do it after step 10 of
[Each release](#each-release): `main` merged with a merge commit, the signed tag pushed, npm published. The
signed file names a version whose binaries must already be on GitHub at its tag, so never sign earlier.

You need `~/.nomo-release-keys/` from the one-time steps (PR #124): `update-key` (built from
`tools/update-key/main.swift`), `update-key.sha256`, `update-main.se`, and `allowed_signers` (your tag key's
public line). `update-key.sha256` pins the tool you built: right after `swiftc`, run
`shasum -a 256 ~/.nomo-release-keys/update-key > ~/.nomo-release-keys/update-key.sha256` (once; again after
each rebuild). The script refuses an `update-key` that does not match it. Both live in the same folder, so
the pin catches a swapped binary, not someone who can rewrite the folder.

Sign with the MacBook's lid open. The Secure Enclave key is biometry-only, and in closed clamshell mode the
signing fails with "Touch ID is not available in closed clamshell mode".

1. **Sign.** On your Mac, from a fresh worktree of this repo **at the tag**
   (`git fetch origin --tags && git worktree add <dir> v<version>`, or step 10's; never switch a shared
   checkout), run `tools/sign-update.sh <version>`. The script
   refuses any other `HEAD`, and refuses to run unless it is, byte for byte, the tag's own
   `tools/sign-update.sh`. Every git object it reads comes from a fresh, empty repository in a temp folder,
   fetched straight from `https://github.com/KarrixLee/nomo.git` with a config the script writes, so no hook,
   filter, fsmonitor, URL rewrite or attribute in the checkout (or in `~/.gitconfig`) ever runs. Before
   anything is signed it checks:
   - the tag: GitHub's, named `v<version>` inside the tag object, with an SSH signature that verifies
     against `~/.nomo-release-keys/allowed_signers` (an OpenPGP or X.509 signature is refused, whatever gpg
     says);
   - that `HEAD` is the tag's commit, this script is the tag's copy, and `package.json`, `plugin.json` and
     `engine/Cargo.toml` at the tag say `<version>`;
   - that the tag is on GitHub's `main`;
   - that no commit after the newest `release: engine binaries for <version>` commit by the author text
     `github-actions[bot]` changed `plugin/bin`, and that this commit has one parent. Anyone who can push can
     write that author text, so this alone proves nothing about who built the files;
   - that both Windows files carry the build provenance attestation the release workflow's commit job makes,
     with the exact certificate identity
     `https://github.com/KarrixLee/nomo/.github/workflows/release.yml@refs/heads/release/<version>`, built
     from the binaries commit's parent on a GitHub-hosted runner (`gh attestation verify --cert-identity`;
     `--signer-workflow` would match a prefix only). This is the tie to the workflow. Also, `release.yml`,
     `release-build.yml`, `tools/check-release-binary.sh`, `tools/source-stamp.pl` and
     `tools/check-windows-imports.sh` at the tag must be the ones that built the files. `gh` must be signed
     in. The script refuses a `gh` that another account could change: the file and its folder must be owned
     by you or root and not group- or world-writable (Homebrew's link is followed to its Cellar file). That
     does not protect against a program already running as you, which could change `gh`, `cargo` or the
     script itself just as well;
   - that the tag's `SHA256SUMS` is the one inside `nomo-ai@<version>` on npm, and both files match it;
   - that `BUILD_STAMP` is the stamp of the tag's `engine/` (the tag's `tools/source-stamp.pl` on a `git archive` of the
     tag: Rust sources, `Cargo.toml`, `Cargo.lock`, `build.rs`, the toolchain file). Files the engine compiles in from `plugin/` or the repo root are not in
     the stamp; the attestation (it names the commit built) and `shipped-binaries` cover those;
   - only when the release shipped the Mac app (the tag's `plugin/bin/nomo-desktop-macos.sha256`, NOM-341):
     that `nomo-desktop-macos.zip`, downloaded from the tag's GitHub release (so attach it first: "Publish the
     downloads"), has that SHA-256 and the same attestation, and that its `Contents/MacOS/nomo` is byte for
     byte the tag's `nomo-darwin`, which matches `SHA256SUMS` and carries the stamp.

   It prints the hashes, sizes and the build stamp: read them. Then it asks for **Touch ID once (twice when it
   signs the Mac file too): touch the sensor only then.** It signs from the checked values alone, before any code from the
   tag's `engine/` has run. Only after that does it build a developer's engine from the tag, in a fresh
   build folder each time (a minute or so), inside `sandbox-exec`:
   - `cargo fetch` of the locked crates runs from outside the tag's tree, so the tag's cargo config and
     toolchain file are not read. It may write only cargo's crate cache and reach the network, but no Unix
     socket except name lookups;
   - the build (the tag's build scripts, proc macros and cargo config) runs `--offline` with no network at
     all, and may write only its build folder and a temp folder;
   - the verifier may write only its own state folders, with no network.

   No step may read `~/.nomo-release-keys`, reach the 1Password or `SSH_AUTH_SOCK` agent, or write the keys,
   the nomo-site checkout, this checkout, its git folder or the signed file. No step may look up any macOS
   service (`(deny mach-lookup)`, with no exception: none of the three needs one). That shuts LaunchServices,
   which could start an app outside the sandbox, and cfprefsd, which writes preferences. Apple Events and
   running `open`, `osascript` or `launchctl` are denied too. The script probes each sandbox first: a denied
   write, a key read, a Unix socket, a network connect (build and verify), LaunchServices and `osascript`
   must all be refused, or it stops. (sandbox-exec's man page calls it deprecated; macOS 27 still enforces
   it.) The pinned toolchain must be installed (`rustup toolchain install` it if the build says so). Outside
   the sandbox, every tool runs from `/usr/bin`. **Any Touch ID or 1Password prompt after the signing is not
   the script: cancel it.** The engine's own parser
   (`nomo update --verify-file`, developer builds only) reads the signed file back, field by field, and the
   file's SHA-256 must still be the one signed. Last, it writes
   `~/nomo-site/website/update/v1/windows-x86_64.signed`, and `macos-universal.signed` beside it when it signed
   the Mac file (`NOMO_SITE_DIR` for another checkout). It deploys nothing. In steps 2 to 4, do for
   `macos-universal.signed` what they say for the Windows file.
2. **nomo.gg.** Commit that file in nomo-site and get it into nomo-site `main` (that repo's PR rule). Then,
   from its clean `main`: `git pull && bun run build && bun run check && bun run deploy`.
3. **GitHub, the fallback URL.** Open a PR into this repo's `main` that adds `update/v1/windows-x86_64.signed`,
   a byte copy of the same file. `main` takes changes only by PR (ruleset `protect-main`). The file is
   outside `engine/`, so `shipped-binaries` stays green. Merge it, then merge main → dev with the script as
   usual.
4. **Verify.** Fetch the file from both URLs and compare each with the signed file; the script prints the
   loop. Both must be the same bytes. Then, on a Windows PC with an older Nomo app, `nomo update --check`
   offers the new version; on a Mac with an older Nomo.app, `"/Applications/Nomo.app/Contents/MacOS/nomo"
   update --check` does (or the app's path in `~/Applications`).

The file expires after 180 days (clients then show it as stale). Running the script again for the same
version signs a fresh file with a later `issued`, which clients accept.

### Windows installer

`Nomo-Setup-<version>.exe` (NOM-341, Inno Setup) is built and tested in release-build.yml's windows job
from the same two files the release commits (install over the last release's files, reinstall, uninstall, all
silent). It is never committed: the release run keeps it in its `nomo-desktop-setup-windows-x86_64` artifact, beside
its `.sha256`, and the commit job attests it. It is optional: it is built after the core files, and a failure
(build, test, check or attestation) never stops the release; the run then shows a "No Windows installer" warning,
and running the release workflow again makes it. At go-live, download that artifact, check it, and verify the
attestation:
`gh attestation verify Nomo-Setup-<version>.exe --repo KarrixLee/nomo --signer-workflow KarrixLee/nomo/.github/workflows/release.yml`.
Then put it on the download page and on the GitHub release with its SHA-256. It is unsigned until NOM-324
(SmartScreen shows "More info > Run anyway"; NOM-329's checks apply). Artifacts expire after 90 days: publish the
installer from the release run before then.

### A dry run without the secrets

On a scratch branch that is never pushed:

- `tools/sign-macos.sh --unsigned` runs every macOS step up to the signature.
- The two CI halves on their own: `tools/sign-macos.sh build <dir>`, then
  `tools/sign-macos.sh sign <dir>/nomo-darwin-arm64 <dir>/nomo-darwin-x86_64 <out> --unsigned`.
- `NOMO_CARGO_BUILD=zigbuild engine/build-release.sh --locked --target <arch>-unknown-linux-musl` builds a
  Linux file. It needs `cargo install --locked cargo-zigbuild@0.24.1`, zig 0.17.1 on `PATH` (the
  `ziglang` wheel in a venv, as `release-build.yml` installs it), and
  `rustup target add <arch>-unknown-linux-musl`.
- `tools/check-release-binary.sh plugin/bin/nomo-*` checks for builder paths.

Never commit a binary from a dry run.

### Codex users on a `git` marketplace

A plain `codex plugin marketplace add KarrixLee/nomo` clones the whole history, every binary of every
release included, on add and on every upgrade. Document the sparse form instead:

```
codex plugin marketplace add KarrixLee/nomo --sparse .agents --sparse plugin
codex plugin add nomo@nomo
codex plugin marketplace upgrade nomo
```

- It makes a blobless clone (`--filter=blob:none`): old binaries are never fetched.
- `plugin/` (with `plugin/bin/`) is checked out in full, so `codex plugin add` installs the complete
  plugin with every file mode kept. Verified on codex-cli 0.172.0.
- `marketplace upgrade` makes a fresh blobless sparse clone each time, so it downloads the current
  binaries again, about 5–6 MB, but never the old ones.
