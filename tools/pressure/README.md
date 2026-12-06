# Pressure test

The performance and pressure test of NOM-246 (plan §7, M12): "fast" is not enough, the engine has to be correct
under load. Every round runs the Rust engine and judges it against the plan's targets (§1 and §7), then prints the
tables and the checks.

The side-by-side rounds against the TypeScript engine (same machine noise for both) ran on
`feat/2.5.5-rust-engine` before the M13 switch-over deleted that engine; their 1 Dec numbers are in the plan
(section 8, M12). On this branch the engine is measured alone.

```
tools/dev-bin.sh                               # the engine, from this checkout
bun tools/pressure/run.ts                      # all four rounds, full length (about 75 minutes)
bun tools/pressure/run.ts --rounds pressure,storm --scale 0.2 --out /tmp/nomo-pressure-x
bun tools/pressure/analyze.ts <out> [round…]   # print the tables of a kept run again
```

Exit 0 when every check passes. Run it on mains power, and leave `plugin/` alone while it runs (each driver
starts the plugin's current files). `run.json` in the output records `pmset -g`, the load average and the
commit; `finished.json` the load at the end and every failure.

## Sandbox only

Each round is one driver (`bun tools/pressure/<round>.ts <dir>`, writing `rust.*` files) built on the
behaviour suite's sandbox (`spec/harness`): a temp `HOME` and state dir, the test pairing, the fake relay on
`127.0.0.1`, the helper with LAN off (`NOMO_NO_SERVICES=lan`). The real `~/.config/cc-status`, agent configs and
relay are never touched, and closing the sandbox kills everything it started. Hooks are spawned through the
real hook line: the engine binary directly (option B, NOM-245).

## The rounds

| Round | What runs | Checks |
| -- | -- | -- |
| `steady` (~31 min) | two Claude sessions, a hook every 5 s; active 0-8 and 15-22 min, quiet otherwise | helper footprint ≤ 12 MB, RSS ≤ 25 MB; idle CPU in each quiet window under 0.5%; no hook error, no helper exit, no relay contract violation |
| `mixed` (~31 min) | Claude, Codex (status and notify), Cursor, Devin, Antigravity and an OpenCode turn through the plugin and `opencode-bridge`: each alone, quiet, all interleaved, quiet | the same as `steady`; the per-agent block shows which agent moves memory |
| `pressure` (~11 min) | 40 workers, 5 agents, sessions starting and ending, hooks back to back for 5 min; relay slow (2 s) for 60 s, then 503 for 30 s, then recovered; 5 min idle tail | per session: `start` first, `done` before `end`, `end` last, `ts` rising (a retry or a prio-0 update overtaken by an important frame excepted), no unexplained stale drop; nothing lost (each frame delivered, coalesced or re-sent under the planner's rules); nothing duplicated (a second 200 only after a failed attempt); latest state wins; the relay matches the disk; the outbox drains to empty. Tables: hook p50/p95/p99 per agent, CPU in the burst and the tail, outbox depth and drain time |
| `storm` (~2 min) | ten holds at once — Claude Bash, a two-question AskUserQuestion, ExitPlanMode, one answered at the Mac, one left to expire; Codex ×2; Devin allowed and killed mid-hold; Antigravity — while 12 sessions keep ~20 hooks/s flowing behind a slowed relay; the phone answers in a shuffled order | every card reaches the phone and its `.hold` copy is identical; each card reaches the relay within 3 s (cards jump the backlog); each hold prints the agent's exact line; the Mac answer and the kill withdraw exactly once; the row ends in the expected state, no marker left, no decision left pending (purple); no hold outlives its answer by 10 s |

`--scale` shrinks every duration (a smoke run); the targets are judged on a full run.
