# M1 blockers — collected for one harness fix round (after all 9 builders report)

> **Since the M13 switch-over (plugin 2.5.5) the TypeScript engine is gone from the tree.** Every `src/core/…`, `src/entries/…` and `src/qr/…` path below names that engine; read it at `2131024` (the last commit of `feat/2.5.5-rust-engine` before the switch-over) or at the `v2.5.4` tag.

## From NEW (spec/m1-new, b00ca90 caee863 da759b5; 13/23 covered)
- Harness option `engines: ["rust"]` (skip under ts with reason). Unblocks BS-NEW-01/04/05/14/23 (drafts: scratchpad/rust-only-drafts.test.ts).
- BS-NEW-15: needs (a) a way to tell hook POST vs courier POST at the fake relay, (b) child-process observation helper; and TS spawns ~37 ps children (planned diff D2) → rust-only.
- BS-NEW-16…22 (OpenCode bridge, M10): JSON-lines framing spec, plugin-driver harness, recorded TS run — defer to M10.
- Vectors: `record-roundtrip` (NEW-11) in shared gen-vectors.ts; `truncate-utf16` (NEW-22) is planned diff D1 → hand-written expected values, not TS-generated.
- NEW-23 cites BS-AD-41 (owned by AD).
- HARNESS BUG: `sb.helperProcesses()` misses helpers spawned from an in-sandbox plugin copy — real path /private/var vs sb.root /var. Fix: also match realpathSync(sb.root). (BS-NEW-08 has a local ps workaround to remove after.)
- BS-NEW-08 under rust needs a second build with another stamp (harness to supply).
- Row wording NEW-13 ("no behaviour depends on argv containing `test`") false on TS (D3; cc-watchdog.ts:503,1336,1388,1433,3804,4335; lan-listener.ts:341) → architect to confirm wording.

## From HK (spec/m1-hk 78d515f..9fbd35a; 153/153 covered, 66 cases, none blocked)
- Export `entryArgv` from spec/harness or add run option `stdout: "closed"` (BS-HK-17 EPIPE builds its own argv → wrong under rust pre-M11).
- `sb.phone.claim()` always claims the FIRST /pair/start → should claim the latest (HK-58/59 have a local workaround to remove).
- Bun 1.4.4 `toMatchObject` with asymmetric matchers MUTATES the received object → README: recommend toEqual/expectJson, warn against toMatchObject+expect.any.
- README rule 6 (classify ledger) clashes with builder brief (never edit ledger) → coordinator classifies the ledger centrally; fix README wording.
- Env exposure: Claude creation cases walk 12 ancestors into the developer's process tree (claude-mem / -p ancestors would suppress) → harness should launch hooks under a clean parent chain by default (e.g. parentArgv default) so cases don't depend on the dev's tree.

## Merge-time finding (coordinator)
- After merging HK+NEW: 35 fails once under heavy load (7 builders running), then 99/99 ×2 when quieter. Suite must be robust under load/concurrency. Likely root cause below (discovery cross-talk). HIGH PRIORITY.

## From AD (spec/m1-ad b05c0a5..1ac2b0f; 124/125 covered)
- HIGH: Codex discovery reads the whole Mac process table → concurrent cases' TUIs leak in as extra codex-pid-* rows (BS-AD-10 flaked 1/6). Need a `discovery` NOMO_NO_SERVICES name and/or scope discovery to the sandbox. AD's 4 sweep files filter foreign codex-pid-* as a workaround; WDA/WDB exemplars exposed too.
- BS-AD-24 (AD-112) blocked: platform seam needed (NOMO_TEST_PLATFORM for terminal-focus.ts:521 deps.platform) or Linux runner.
- Promote AD's local `under()` helper (perl chain detached to launchd, optional pty via script(1)) to harness: parent-chain option for sb.tty/sb.liveProcess — the test runner's real ancestors (herdr/Ghostty) leak into terminal-focus/headless guards. (Same as HK's env-exposure note → default clean parent chain.)
- `sb.fakeCalls` splits on newlines → breaks multi-line args (AppleScript).
- Linux path variant for BS-AD-30 (XDG_CONFIG_HOME state.vscdb) when Linux CI exists.
- Decision for architect: BS-AD-41 zst / cx:th vs cx:u trap (facts doc).
- POSSIBLE ENGINE BUG (no case depends): watchdog `record.agent ?? "claude"` (cc-watchdog.ts:2010) treats agent:"" as unknown, adapterFor treats "" as Claude → an agent:"" row is never idle-reaped. File a Linear issue.

## From TR (spec/m1-tr 350e976..846921f; 150/153 covered)
- REAL 2.5.4 BUG (BS-TR-09, rows TR-16/TR-51): helper exit writes no final outbox-stats line and leaves outbox-fallbacks.<pid>.reading behind (renamed, never read/deleted) — leaks one file per exit. courier.stop() stats async (courier.ts:421-450) not awaited before process.exit(0) (cc-watchdog.ts:4888); SIGTERM path never calls courier.stop(). → fixed in 2.5.4 (NOM-233). Draft case: scratchpad/BS-TR-09.blocked.ts — land after fix. **Resolved:** fixed by NOM-233 (nomo #60), merged into this line at efc21da; BS-TR-09 landed.
- BS-TR-10 (TR-17): seam to pause the hook between helper-confirm and frame write (or make post-write check see no helper).
- Scale with NOMO_TIME_SCALE: answer TTL 120 s (TR-86), 60 s finished-session frame grace (TR-96), 5-min hint refresh (TR-90) → then assert them.
- BS-TR-45 case text reword (no greet with zero sessions; cc-watchdog.ts:4117).
- BS-TR-37 off-loopback answer-poll depends on a LAN IPv4 interface → robustness.
- BS-TR-46 reads src/core/cc-e2e-test-vectors.json → move to spec/fixtures before src/ deletion.
- Cross-case leakage confirmed again (discovery posts codex-pid-* from other suites' sb.tty; helperProcesses counts helpers from other cases in same checkout).

## From WDA (spec/m1-wda bf06232..2a97036; 93/95 covered)
- BS-WDA-44 (WDA-64/65) blocked: sb.tty inherits the runner's ancestry (ghostty→herdr→claude→bun) → terminal-focus takes herdr path. Need detached tty (setsid + double fork → parent launchd) or settable ancestor chain. Draft: scratchpad/bs-wda-44-draft.ts. (Same root as AD's under() + HK env exposure → ONE harness feature: clean/settable parent chain for sb.run/sb.tty/sb.liveProcess, default detached.)
- Row wording vs TS engine (architect): BS-WDA-27 (greet heartbeat re-sends blob), BS-WDA-31 (dead-owner refusal unreachable — dead owner always reaped with op:end), BS-WDA-40 (re-pair reseal net posts rebuilt frame), BS-WDA-10, -15, -45 (unix socket 104-byte cap → short /tmp CODEX_HOME).
- Discovery cross-talk again (foreign codex-pid-* with cwd "w"); WDA keyed assertions on own ids.
- BS-WDA-41 needs ~6 s real time (2 s POST timeout never scales) — fine.

## From WDB (spec/m1-wdb 12c5767..f0e3eab; 97/97 covered, none blocked)
- DECIDED (coordinator): BS-WDB-19/20 rows → reword "after the pairing's greet" (fresh helper sends stale beat + greet ~170 ms apart; one harmless extra POST; Rust must match TS). Keep greetedHelper() setup. Architect to edit rows WDB-47/48/49/51/52/93 wording.
- BS-WDB-37 row text: presence gone needs body {"error":"not found"} (bare 404 ignored, presence.ts isGoneResponse) → name the body in the row.
- Unscaled waits leave sub-claims unobserved: 60 s back-off cap (WDB-11), 300 s daemon cooldown second half (WDB-38); slow cases WDB-20 (~11 s, 5 s waiting-beat clock), WDB-10 (~9 s, 5 s post timeout). Consider scaling these with NOMO_TIME_SCALE.
- Discovery cross-talk again (consumed scripted replies, reset gone strikes, held off idle exit).

## From HD (spec/m1-hd 9eab77b..469ea5f; 108/110 covered)
- DECIDED (coordinator): BS-HD-06 / rows HD-10, HD-73 → reword to "`pos` (digits only) when the parser reports a position" (bun's JSON.parse gives no position; node does; serde_json always does). Then land BS-HD-06.
- Harness: add `codexAppServer()` (plan §6.2) — the fake-codex.ts stand-in setup is copied into 4 HD Codex files; promote spec/behaviour/hd/fake-codex.ts into the harness.
- Harness: transport-level failure for one route at the fake relay (BS-HD-57 uses its own TCP front to drop decision POSTs).
- Unix socket 104-byte cap: sandbox CODEX_HOME too long → harness should provide a short CODEX_HOME dir helper (HD + WDA both hand-roll /tmp/nomo-cx-*).
- Watch: BS-HD-41 relies on /v1/cc/full arriving before the decision POST (arrival order).

## From AG launch half (spec/m1-ag-launch dd94040..eddce4e; 99/104 of its rows)
- Seams: env override for run.sh fixed runtime candidate list (BS-AG-04..08 / AG-03..06; also v2.ts resolveRuntime BS-AG-322); env flag forcing the numbered fallback prompt (BS-AG-72).
- BS-AG-59 node 22 case not covered (needs node 22 binary or runtime override) though tool counts row covered → mark partial.
- BS-AG-71 row wording: 28 chars + "…" = 29 visible at 30 cols — confirm reading.
- Move BS-AG-09/-19 out of launch-and-agents.test.ts into launch-run-sh-shim-upkeep / launch-hook-shim at merge (and BS-AG-157 to an antigravity file).
- Harness: promote cli-kit.ts (installer sandbox + expect-driven pty) → sb.pty; /usr/bin/expect not on Linux CI; macOS expect 5.45 SIGBUS on long multibyte patterns.
- Installer sandbox hazards to bake into harness: sb.fakeBin("bun") wrote THROUGH the symlink to the real bun (harness bin symlinks!) → harness must never symlink real runtimes where fakeBin can overwrite; refusing fake git; remove empty ~/.codex.

## From AG agents half (spec/m1-ag-agents 77f4b61..d14f94d; 380/395 of its rows)
- ENGINE BUG (BS-AG-265 / AG-321): SIGTERM mid Devin hold exits without POST /v1/cc/decision/resolve — permission.ts:777-778 trace setup's own handler process.exit(0) runs before markDevinApprovalTerminated. → Linear issue. **Resolved:** NOM-234 (nomo #61, one signal path in defaultTrace), merged at efc21da; BS-AG-265 landed, BS-HD-59 covers all four entries.
- ENGINE BUG minor (BS-AG-313 / AG-465,469): OpenCode hold start trace has "agent":false — permission.ts:2031 traces agent: agentId.length>0 and ocTrace spread lets the boolean win. → Linear issue. **Resolved:** NOM-234 (`hasAgentId`, ocTrace writes its tag last), merged at efc21da; BS-AG-313 landed.
- Row vs engine: BS-AG-241 (Devin label "session" sticks via folderIdentity shared.ts:1096), BS-AG-274 (two Devin installer refusals don't say "nothing was changed", devin-install.mjs:381-383) → architect decides row vs engine.
- Seams: AGY/Devin hold deadline 85,800 s + entry cap 86,100 s (BS-AG-204, -268); watchdog identity check count + 60 s trust window (BS-AG-323); os.hostname() override (BS-AG-329).
- Harness: promote opencode-driver.mjs + oc() into sb.opencode(scenario) (45 cases duplicate a 10-line wrapper).
- AG-150 cites BS-AG-154 (installer uninstall only) — check citation; BS-AG-262/263 uncited.
- Rule exception: BS-AG-325 PATH lsof stand-in (OpenCode stays JS; checklist seams section asks for it) — accept.
- Slow: BS-AG-324/325 ~30 s each on real 15 s/10 s timers → scale.

## Coordinator (30 Nov)
- LEAK: 3 sandbox helpers from the TR builder (nomo-spec-tr) were still running 2 h later — some TR case does not stop its helper(s) on teardown (likely the two-courier BS-TR-25/28 or idle-exit cases). Harness must track and kill every spawned helper even on case failure/timeout; add a suite-level after-all check that no sandbox cc-watchdog survives.
