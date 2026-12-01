# Upgrade test on a real Mac (plan §6.7, NOM-231)

The sandbox run (`bun tools/upgrade-test/upgrade-test.ts`) proves everything a script can check. This
checklist covers what only a real Mac can show: a signed build, real Gatekeeper and firewall checks, real
Codex re-trust, and real updates through Claude's and Codex's plugin managers.

Do it on Apple silicon, then on an Intel Mac. Tick each step. Write down anything that differs.

## 0. Before you start (still on 2.5.4)

- [ ] **No developer checkout is wired.** Run:
  ```sh
  cat ~/.config/cc-status/hook-shim.stamp
  ```
  It must name an installed plugin folder (`…/plugins/cache/nomo/…/2.5.4`), not a checkout such as
  `~/nomo-approval-parity/plugin`. If it names a checkout, unwire that checkout from every agent first,
  then run `/nomo-cc:reset` (plan §5.5, "Same version, TypeScript and Rust").
- [ ] **Save the pairing fingerprint:**
  ```sh
  shasum -a 256 ~/.config/cc-status/config.json
  ```
- [ ] **Save the token history:**
  ```sh
  cp ~/.config/cc-status/activity-days.json /tmp/act-before.json
  ```
- [ ] **Save the status readout:** run `/nomo-cc:status` in Claude Code and keep the text.
- [ ] **Start a long Claude turn** in one Claude Code window (for example, ask it to run `sleep 120` in Bash).
  Leave it running.
- [ ] **Open one Codex session** and leave it open (this keeps its daemon alive with the old paths).

## 1. Update Claude Code's plugin

- [ ] In Claude Code, open `/plugin`, update the `nomo` marketplace, then update `nomo-cc`.
- [ ] Check the new folder is there:
  ```sh
  ls ~/.claude/plugins/cache/nomo/nomo-cc/
  ```
  You should see `2.5.5`.
- [ ] Let the long turn from step 0 finish. On the phone it should go **working → done**.

## 2. Update Codex's plugin (do not restart Codex)

- [ ] Run:
  ```sh
  codex plugin add nomo@nomo
  ```
- [ ] In the Codex session you left open, send a short prompt. It should show on the phone (the old daemon
  path still delivers, through the shim).
- [ ] Open a **new** Codex window. Codex should say the hooks changed, **once**.
- [ ] Type `/hooks`, approve the Nomo entries, then type `/hooks` again: all 10 Nomo entries are trusted.

## 3. Gatekeeper and firewall (signed build)

- [ ] Set the path:
  ```sh
  B=~/.claude/plugins/cache/nomo/nomo-cc/2.5.5/bin/nomo-darwin
  ```
- [ ] Signature:
  ```sh
  codesign --verify --strict --verbose=2 "$B"
  ```
  It must say `valid on disk` and `satisfies its Designated Requirement`.
- [ ] Signer:
  ```sh
  codesign -dvv "$B" 2>&1 | grep -E 'Authority|TeamIdentifier|Timestamp'
  ```
  Expect `Developer ID Application`, the team id, and a timestamp. Save the output.
- [ ] Both architectures:
  ```sh
  lipo -archs "$B"
  ```
  Expect `x86_64 arm64`.
- [ ] No quarantine flag:
  ```sh
  xattr -l "$B"
  ```
  Expect no `com.apple.quarantine`.
- [ ] Firewall state:
  ```sh
  /usr/libexec/ApplicationFirewall/socketfilterfw --getglobalstate
  ```
  Repeat the steps below once with the firewall **on**.
- [ ] While the first hook and the first helper start, watch the screen. There must be **no** dialog:
  - no "cannot be opened" (Gatekeeper);
  - no "accept incoming network connections" (firewall);
  - no "find devices on your local network" (Local Network).
- [ ] On the phone, tap **Open on Mac** for a session. Check whether an Automation dialog appears, and note it.

## 4. After the update

- [ ] `/nomo-cc:status` shows the same lines as in step 0, plus one new `Engine` row.
- [ ] The helper is the new engine:
  ```sh
  cat ~/.config/cc-status/watchdog.pid
  ```
  Expect `<pid> 2.5.5 <build>`. Then:
  ```sh
  ps -o args= -p "$(cut -d' ' -f1 ~/.config/cc-status/watchdog.pid)"
  ```
  Expect `…/2.5.5/bin/nomo-darwin cc-watchdog`.
- [ ] The pairing did not change:
  ```sh
  shasum -a 256 ~/.config/cc-status/config.json
  ```
  It must equal step 0.
- [ ] One approval each from the phone: Claude Code, Codex, Devin, Antigravity. Each one shows one card
  and the agent continues.

## 5. Token history

- [ ] Run `/nomo-cc:reset`.
- [ ] Compare (from this repo):
  ```sh
  bun tools/activity-compare.ts /tmp/act-before.json ~/.config/cc-status/activity-days.json
  ```
  Rows older than 40 days must be the same, and `tz` unchanged. Recent days may only grow by the work
  you did since step 0.

## 6. Cursor, Devin and Antigravity installers

- [ ] Run `bunx nomo-ai` (it updates `~/.nomo` and runs the installers again).
- [ ] One Nomo line per event:
  ```sh
  grep -c cursor-status ~/.cursor/hooks.json
  grep -c devin-approve ~/.config/devin/config.json
  ```
  Expect 8 for Cursor (one per event) and 2 for Devin (PermissionRequest and the question hook).
- [ ] Use Cursor, Devin and Antigravity once each: each session shows on the phone.

## 7. Leave it running

- [ ] Use the Mac normally for a day. Note anything odd on the phone (stuck rows, missing done, double cards).

## 8. Downgrade to 2.5.4 (the rollback recipe)

Do the steps in this order. Step 8.1 must run while `~/.nomo` is still on 2.5.5.

- [ ] **8.1** Remove Nomo's Cursor and Devin lines with 2.5.5's uninstall:
  ```sh
  bunx nomo-ai@2.5.5 uninstall --cursor --devin
  ```
- [ ] **8.2** Check nothing of Nomo's is left there (both should print `0`):
  ```sh
  grep -c cursor-status ~/.cursor/hooks.json
  grep -c devin- ~/.config/devin/config.json
  ```
- [ ] **8.3** Install 2.5.4 for Claude Code and Codex (the marketplace pinned to `v2.5.4`), and set up
  Cursor, Devin and Antigravity from 2.5.4:
  ```sh
  bunx nomo-ai@2.5.4 --ref v2.5.4 --cursor --devin --antigravity
  ```
- [ ] **8.4** One line each again (expect 8 and 2):
  ```sh
  grep -c cursor-status ~/.cursor/hooks.json
  grep -c devin-approve ~/.config/devin/config.json
  ```
- [ ] **8.5** Still paired: the `config.json` fingerprint equals step 0.
- [ ] **8.6** Use each agent once: one session per agent on the phone, no doubles. One Devin approval
  shows **one** card.
- [ ] **8.7** The 2.5.5 helper keeps running next to 2.5.4 hooks (`watchdog.pid` still says 2.5.5).
- [ ] **8.8** Run `/nomo-cc:reset`, then use Claude once. `watchdog.pid` now says `2.5.4`.

Known limitation (owner decision): skipping 8.1 makes 2.5.4's installer add a second line next to 2.5.5's,
so every Cursor and Devin hook fires twice and a Devin approval shows two cards. To fix that afterwards,
remove both lines with 2.5.5's uninstall (`bunx nomo-ai@2.5.5 uninstall --cursor --devin`, with `~/.nomo`
back on 2.5.5), then run 2.5.4's installer again.
