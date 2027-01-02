<p align="center"><img src="assets/icon.png" width="120" alt="Nomo"></p>

# Nomo — Live Activity on your iPhone

<p align="center">
<img src="assets/claude.png" height="26" alt="Claude Code">&nbsp;&nbsp;
<img src="assets/codex.png" height="26" alt="OpenAI Codex">&nbsp;&nbsp;
<picture><source media="(prefers-color-scheme: dark)" srcset="assets/opencode-dark.png"><img src="assets/opencode-light.png" height="26" alt="OpenCode"></picture>&nbsp;&nbsp;
<picture><source media="(prefers-color-scheme: dark)" srcset="assets/cursor-dark.png"><img src="assets/cursor-light.png" height="26" alt="Cursor"></picture>&nbsp;&nbsp;
<img src="assets/antigravity.png" height="26" alt="Antigravity">&nbsp;&nbsp;
<picture><source media="(prefers-color-scheme: dark)" srcset="assets/devin-dark.png"><img src="assets/devin-light.png" height="26" alt="Devin"></picture>&nbsp;&nbsp;
<img src="assets/muse.png" height="26" alt="Muse Code">&nbsp;&nbsp;
<img src="https://img.shields.io/badge/License-MIT-blue" alt="License: MIT">
</p>

<p align="center">
<a href="https://apps.apple.com/app/nomo-ai-status-usage/id6779366830"><img src="assets/app-store-badge.svg" height="48" alt="Download Nomo on the App Store"></a>
</p>

Nomo mirrors your **Claude Code**, **OpenAI Codex** (CLI and desktop app), **OpenCode**, **Cursor**,
**Antigravity**, **Devin** and **Muse Code** sessions to the Nomo iPhone app as a Live Activity — working, needs you,
done — and lets you answer permission prompts and questions from the phone. Everything is end-to-end
encrypted; one pairing covers every agent on a computer.

This README is the **technical and security reference**. How to install, pair, use the commands,
update and uninstall lives at **[docs.nomo.gg](https://docs.nomo.gg)**.

## Security at a glance

- **End-to-end encrypted.** Every session update is sealed with **AES-256-GCM** on your computer and
  opened only on your iPhone. The key comes from pairing (QR secret or six-word code, then a per-pairing
  ephemeral **ECDH P-256** exchange) and never passes through a server. [Encryption](#encryption)
- **The relay is blind.** The Cloudflare Worker that forwards pushes sees routing metadata only — never a
  title, machine name, status text, command or answer. The one thing it sees in the clear is the
  presence ping (once a minute, and when it changes): which agents have a turn open, and whether one is
  waiting for approval.
  A free (not Pro) pairing sends only that ping, the sealed daily activity summary and the sealed usage
  reading, except that after
  a quiet spell the first prompt's requests still go out (end-to-end encrypted, as always) and are refused.
  [What leaves your computer](#what-leaves-your-computer)
- **The command socket carries nothing new.** Since 2.5.6 the computer keeps one sleeping WebSocket to
  the relay (`/v1/cc/commands/ws`, the computer's pairing auth), so phone commands and Allow/Deny answers
  arrive at once. Down it come only the same sealed commands the event replies already carried, checked
  exactly as before (your phone's seal, a fresh timestamp, a never-seen nonce), and a "decided" frame when
  an approval is answered. That frame carries the answer still sealed by your phone, the same bytes the
  waiting approval would read from the relay, and it is opened and checked the same way. The relay still
  sees nothing readable. Up it go only command ids, the sealed connection-test answer and a keepalive. A
  free pairing opens no socket. Bad auth, unpair or a lapsed plan close it, and it is not retried until
  the pairing changes or the helper restarts.
- **Post-quantum TLS to the relay.** Since 2.5.6 the engine's HTTPS uses the hybrid post-quantum key
  exchange `X25519MLKEM768`. [Encryption](#encryption)
- **No telemetry, no credentials.** The plugin's only network peer is that relay (`https://api.nomo.gg`
  by default). It never reads your agents' API keys or logins, and has no analytics. The installer and
  `/nomo-update` also run `git` against `github.com/KarrixLee/nomo`, and `bunx nomo-ai` downloads the
  installer program from there, run only when its SHA-256 matches the one shipped in the npm package.
  [Network](#network)
- **Hooks can only do what you answered.** A phone Allow, Deny or answer is acted on only when it is
  sealed by your paired phone for that exact request. Every failure — unpaired, offline, timeout,
  crash — **fails open** to the agent's own prompt (the one exception: Cursor's opt-in shell gate blocks
  the command if the hook itself crashes, see [Cursor hooks](#cursor-hooks)). Nomo can delay a decision; it never makes one for
  you, except auto-approving its **own** status commands, matched byte for byte. Nomo's own pair,
  unpair, reset and uninstall commands always ask. (In Muse Code Nomo approves nothing by itself, not even
  its own commands, and Muse's own rules decide what asks: see [Muse Code hooks](#muse-code-hooks).)
  [Hooks security](#hooks-security)
- **Phone commands are sealed and narrow.** Interrupt, Reply (Antigravity, OpenCode 2.x, Muse Code) and Open on Mac
  run only when sealed by your paired phone, fresh (under 2 minutes) and never replayed, for a session
  this computer tracks. A reply is handed to the agent as a user message; nothing from the phone is
  ever run as a shell command. [OpenCode 2.x remote control](#opencode-plugin)
  The connection test's `ping` command does nothing but acknowledge: it names no session, and the
  watchdog only answers it with a sealed receipt (at most 10 a minute). The usage `usage-refresh`
  command (2.5.8) names no session either: it only asks for one fresh usage reading, at most once a minute.
  `activity-refresh` is the same for the daily activity summary: one scan and one upload, at most
  once a minute and 8 an hour.
  `app-agents` (2.5.10) tells this computer which agents your app can draw, and nothing else.
- **Usage limits come from the tool itself, sealed.** Since 2.5.8 the watchdog (never a hook) runs
  Antigravity's own `agy usage --json` about every 15 minutes while you use Antigravity, and since 2.5.10
  Muse Code's own `muse usage --json` the same way (macOS and Linux), and seals the result for your phone like the activity
  summary. agy and muse read their own sign-in inside their own process: Nomo never reads it, nor the
  Antigravity app's process or token, nor the Keychain. The child runs locked down: a cleared
  environment, a private folder, a time limit and a size limit. `/nomo-cc:usage off`, `nomo usage off`
  (`npx nomo-ai usage off` on Windows) or the Nomo app's menu (macOS, Windows) turns it off.
  [Usage limits](#what-leaves-your-computer)
- **Local files are owner-only.** Pairing keys and session records live in `~/.config/cc-status/`,
  written `0600` in a `0700` folder. Nomo uses that folder only when it is a real folder (never a link)
  owned by the user it runs as, tightens it to `0700` if other users could enter it, and never follows a
  link inside it. On Windows the folder stays inside your user folder, whose access list keeps it yours, and
  junctions are refused like links ([State folder guard](#files-on-your-computer)). Every file Nomo writes
  into an agent's config is listed below, and the installers merge rather than overwrite.
  [Files on your computer](#files-on-your-computer)
- **Unpair revokes the pairing on the server** and deletes the local keys (even when the server is
  unreachable); uninstall removes only Nomo's own entries. Steps: [docs.nomo.gg/sessions/commands](https://docs.nomo.gg/sessions/commands).
- **A signed, checkable engine.** Hooks run one compiled program, `plugin/bin/nomo-<platform>`, built by CI
  from the release commit (never on a laptop) with no builder paths inside. The macOS file is signed with
  a Developer ID and hardened runtime and notarised by Apple. The plugin arrives as a git checkout, so
  macOS Gatekeeper never checks it at install time: the signature is there for you (and CI) to check.
  Every release commits `plugin/bin/SHA256SUMS`, which catches a corrupted file, not a tampered one (it
  travels with the files it lists), and `status` prints the running file's SHA-256 so you can compare it
  with the list at the release tag on GitHub. [Runtime and launch](#runtime-and-launch)
- **Windows: per user, guarded, not yet signed.** Two programs in your own `%LOCALAPPDATA%`, no
  administrator rights; the state folder stays inside your user folder; one sign-in entry you can switch
  off in Task Manager; self-update only from a file signed by the owner's key. The `.exe` files carry no
  Authenticode signature yet: check them with `SHA256SUMS` and `gh attestation verify`. [Windows](#windows)
- **Open source (MIT), zero npm dependencies.** The engine is built from `engine/` (Rust, `Cargo.lock`
  committed, `cargo deny` and `cargo audit` on every push); `plugin/dist/` holds the OpenCode plugin and
  small forwarding files. [Development](#development)

## Install

**Nomo for your computer** is a free app for Mac and Windows, downloaded from
[nomo.gg/download](https://nomo.gg/download), no terminal. It lives in the menu bar on a Mac and in the
system tray on Windows, and sets Nomo up for the coding agents it finds. Steps:
[Mac](https://docs.nomo.gg/setup/mac), [Windows](https://docs.nomo.gg/setup/windows). Linux has no app: use
the command below. The command works on a Mac and on Windows too (`npx nomo-ai` there, in PowerShell).

**Works on** macOS 12 or newer (one universal engine for Apple silicon and Intel) and Linux on x86_64 and
arm64 (static builds, no glibc version to match). On Windows 10 and 11 (x86_64), `npx nomo-ai` (PowerShell
or cmd) installs Nomo, pairs your phone and starts the Nomo app at sign-in, so the app shows usage limits
(Antigravity's through `agy`) and the activity summary. It also sets up Claude Code (2.1.139 or newer: its
hooks start the engine with no shell), OpenCode and Muse Code (Allow, Deny and Deny with note; their `~/.nomo` checkout needs Git for Windows); the other
agents' sessions are not on Windows yet, and the installer says so per agent. Under Git Bash, commands that go
through `scripts/run.sh` point to `npx nomo-ai`. What runs on Windows and how it is kept safe:
[Windows](#windows). On macOS 11 or older the hooks
stay silent and every command says `Nomo needs macOS 12 or newer.` The installer is the engine's own
`nomo setup`; `bunx nomo-ai` needs bun or node ≥ 18 only to fetch and check it, and the hooks it sets up
need neither ([Runtime and launch](#runtime-and-launch), [Installer](#installer-nomo-setup)).

```sh
bunx nomo-ai     # or: npx nomo-ai
```

It detects which agents are on this computer, opens a picker with those agents already ticked, and on
Enter installs Nomo for each through that agent's own install path (`--claude` `--codex` `--opencode`
`--cursor` `--antigravity` `--devin` `--muse` pick agents; `-n` prints the plan and runs nothing). There is no
`postinstall` hook.

**Pairing stays an explicit yes.** In an interactive terminal (stdin and stdout both a TTY), once at
least one agent is installed and this computer is not already paired, the installer asks
`Pair your phone now? [Y/n]`; yes runs exactly `nomo pair`. It never pairs without that answer:
`--yes`, `--dry-run`, `CI=…` and piped or scripted runs never ask and never pair, and a computer that is
already paired is never re-paired (re-pairing revokes the old pairing). Pair any time with `nomo pair`
or the pair command inside your agent. Pairing before restarting the agents is fine for all of them,
and OpenCode needs it that way round: it reads the pairing once, at start. Devin
can instead use the plugin: `devin plugins install KarrixLee/nomo`. The four agent config files it
merges into directly are undone with `nomo uninstall --cursor`, `nomo uninstall --antigravity`,
`nomo uninstall --devin` and `nomo uninstall --muse` (also spelled `--uninstall`; the same as
`nomo setup <agent>-install --uninstall`). `nomo uninstall --opencode` deletes the
plugin stub and the `/nomo-*` command files `nomo setup opencode-install` wrote (only files carrying its marker;
your other plugins, commands and `opencode.json` are untouched), then asks you to restart OpenCode
(`opencode service restart` for the 2.x background service). `--dry-run` lists what it would remove. An
agent flag is required. For Claude Code and Codex, uninstall only prints the host's own removal command.

**Commands**, from any folder, for any agent:

```sh
nomo pair       # pair with your phone (QR page, then waits for the scan); `pair code` for the typeable code
nomo status     # is this computer paired, and is each agent set up
nomo reset      # clear stuck sessions and send your activity summary now
nomo unpair     # disconnect this computer from your phone (every agent on it)
nomo usage off  # stop sending usage limits from this computer (`usage on` resumes, `usage` shows which)
nomo approvals off  # keep permission prompts on this computer (`approvals on` resumes, `approvals` shows which)
nomo uninstall --cursor   # remove Nomo from an agent you name
```

They run the same plugin code as the in-agent commands (`/nomo-cc:pair`, `$nomo-reset`, `/nomo-status`,
…), and pairing, sessions and the watchdog are shared by every agent on a computer, so one `reset` or
`pair` here covers all of them.

**Short `nomo` command.** The installer also adds a short `nomo` command (`bun add -g nomo-ai`, or
`npm install -g nomo-ai` when not run from bun; no `sudo`), so `nomo pair`, `nomo status`, … work from
any folder; pass `--no-global` to skip it, and remove it with `bun remove -g nomo-ai` (or
`npm uninstall -g nomo-ai`). Without it, every command works the same as `bunx nomo-ai pair`,
`bunx nomo-ai status`, … (`npx nomo-ai …` when you ran the installer with npx; its hints name that form) Never type `bunx nomo` or `npx nomo`: the npm package named `nomo` is
someone else's.

### Uninstall / rollback

**Rolling back from 2.5.5 to 2.5.4 when Cursor or Devin is set up:** run
`bunx nomo-ai@2.5.5 uninstall --cursor --devin` first, while `~/.nomo` is still on 2.5.5, then install
2.5.4. 2.5.5 writes faster Cursor and Devin hook lines (they start the engine directly), and 2.5.4's
installer does not recognise them as Nomo's: run over them, it adds a second line, so every Cursor and
Devin hook fires twice and a Devin approval shows two cards. 2.5.5's uninstall recognises both line
shapes and removes only Nomo's entries; your own hooks stay as they were. Claude Code, Codex and
Antigravity need no extra step, and pairing, sessions and activity history are kept either way.

The full guides live at [docs.nomo.gg](https://docs.nomo.gg):

| | |
| --- | --- |
| **Get started** | [Install](https://docs.nomo.gg/setup/install) · [Pair your iPhone](https://docs.nomo.gg/setup/pairing) |
| **Everyday use** | [Answer from your phone](https://docs.nomo.gg/sessions/approvals) · [Commands, update and uninstall](https://docs.nomo.gg/sessions/commands) |
| **Each agent** | [Codex](https://docs.nomo.gg/sessions/codex) · [OpenCode](https://docs.nomo.gg/sessions/opencode) · [Cursor](https://docs.nomo.gg/sessions/cursor) · [Antigravity](https://docs.nomo.gg/sessions/antigravity) · [Devin](https://docs.nomo.gg/sessions/devin) |
| **Help** | [Troubleshooting](https://docs.nomo.gg/sessions/troubleshooting) |

## Architecture

Pairing establishes **one shared key** that only your phone and computer hold. It can be handed over
two ways, both keeping it off every server:

- **Scan the QR** on the local pairing page. The QR carries a random pairing secret that exists only in
  the code image; the phone mixes it with its own nonce (HKDF-SHA256).
- **Type the one-time code** — six words and a channel number (e.g.
  `7-ocean-sunset-mango-river-atlas-cabin`). The phone runs PBKDF2-SHA256 over the words to rebuild the
  same secret, then the same HKDF step. The words never leave the pairing page; the channel is a
  one-time routing handle that burns on first use and expires in 10 minutes.

The plugin seals every update before it leaves the machine; the relay Worker and Apple's push service
carry ciphertext only, and the iPhone decrypts (for the Live Activity, in the widget at render time).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/architecture-dark.png">
  <img src="assets/architecture-light.png" alt="End-to-end encryption architecture: hooks on your computer feed the nomo plugin, which encrypts with a key shared only at pair time — by scanning the QR or typing the one-time code, never through a server; the Cloudflare Worker relay and APNs carry ciphertext they cannot read; your iPhone decrypts on device and renders the Live Activity.">
</picture>

<sub>Diagram source: [`assets/architecture.excalidraw`](assets/architecture.excalidraw) — open it at [excalidraw.com](https://excalidraw.com) to edit.</sub>

### The pairing code is never printed

By default the one-time code is shown **only on the pairing page** (a local `file://` page, `0600`,
with no fonts, remote images, analytics or CDN), behind "Tap to reveal code". It is never printed to the
terminal, so it cannot land in shell history, a screen recording or an AI transcript. `pair.mjs
--show-code` (the `pair code` form of each agent's pair command) is the deliberate opt-out for a
headless or SSH-only box: it prints the code to stdout, where it is sensitive for the ~10 minutes it is
valid. The page is deleted when pairing completes.

## Encryption

- **AES-256-GCM** seals every session update, approval card and answer. The relay can route by pairing
  id but cannot read a field.
- **Six BIP39 words (~66 bits)**, stretched with **PBKDF2-SHA256 at 600,000 iterations** (salted with
  the pairing id), put an offline brute-force of the code — what a logging relay could try against the
  known-plaintext pairing blob — out of reach.
- **Forward secrecy via a per-pairing ephemeral ECDH (P-256) ratchet.** The QR secret or code only
  bootstraps a handshake key. Computer and phone each generate a throwaway keypair, do an ECDH, and mix
  the result with the bootstrap key into the key that encrypts your sessions; the throwaway private
  keys are discarded after pairing. A code leaked **after** pairing cannot decrypt anything, and mixing
  it into the handshake means a relay that swaps the public keys (man-in-the-middle) makes pairing
  fail rather than succeed under its key. Only public keys transit the relay in the clear.
- **Hybrid post-quantum pairing (plugin 2.5.6 and later, iPhone on iOS 26 and later).** Pairing adds
  **ML-KEM-768** (NIST FIPS 203) next to the P-256 exchange. The computer makes an ML-KEM key, the phone
  encapsulates a secret to it, and both secrets go into one key derivation together with the QR secret or
  code. To rebuild your key later, an attacker would have to break P-256 **and** ML-KEM **and** learn the
  QR secret or code. A relay that strips the post-quantum part makes pairing fail; it cannot quietly fall
  back to the older pairing. The ML-KEM private key stays on your computer (`0600`) and is deleted when
  pairing completes.
- **Older iPhones and existing pairings keep the current pairing.** iPhones before iOS 26, older app
  versions and older plugins pair exactly as before. That pairing is still protected by the QR secret or
  the six-word code, even if P-256 were broken. What it misses is only the extra forward secrecy.
  Pairings you already have are not changed. To upgrade one, re-pair from an iPhone on iOS 26 or later.
- **Each sealed update names its own session.** The session id travels in the clear for routing, so
  the sealed blob repeats it (`sid`). The app treats a blob whose sealed `sid` differs from the session
  it is listed under as unreadable, so a relay cannot relabel one session's update as another's and
  steer an approval or interrupt onto the wrong session. (Plugins older than this send no `sid`; their
  updates are still shown.)
- **Post-quantum TLS to the relay (2.5.6).** The engine's HTTPS (rustls with the aws-lc-rs provider)
  offers the hybrid key exchange `X25519MLKEM768` first, and the relay's Cloudflare edge accepts it in
  one round trip. It protects what TLS alone carries: the pairing auth headers and the routing metadata
  listed under [Network](#network). Someone who records that traffic today cannot read it later, even
  if a quantum computer breaks X25519. Message contents never depended on TLS: they are sealed end to
  end. A server without the hybrid exchange still gets classical X25519.
- **LAN fast path has its own seal.** Local-network traffic is sealed under `K_lan` =
  HKDF-SHA256(pairing key, info `nomo-lan-v1|<pairing id>`), so nobody on the Wi-Fi can read even the
  metadata, and a relay ciphertext will not open on the LAN channel (or vice versa).
  See [LAN fast path](#lan-fast-path).

## What leaves your computer

### Network

| Destination | When | What |
|---|---|---|
| Relay Worker (`https://api.nomo.gg`; a developer's build can pair elsewhere with `NOMO_WORKER_URL`) | every session event; approval holds; pairing; unpair; the activity summary; the sealed usage reading (plugin 2.5.8); presence about once a minute while an agent session is open, plus one when it changes (at most every ~27 s); the sealed answer to a connection-test ping; one long-lived WebSocket, held while the helper runs and the computer is paired (plugin 2.5.6), that the relay pushes sealed phone commands down | `/v1/cc/event`, `/v1/cc/decision*`, `/v1/cc/full`, `/v1/cc/pair/*`, `/v1/cc/presence`, `/v1/cc/pong`, `GET /v1/cc/commands/ws` |
| Your iPhone, on the same network (only if LAN is turned on in the app) | commands and answers | `POST /v1/lan`, sealed under `K_lan` |
| `github.com/KarrixLee/nomo` via `git` | `bunx nomo-ai` (OpenCode, Cursor, Antigravity, Devin, Muse Code legs) and `/nomo-update`; never when `~/.nomo` is the Nomo app's copy | clone / fetch / pull of this repo |
| `raw.githubusercontent.com/KarrixLee/nomo` | `bunx nomo-ai`, when the installer program for this computer is not cached yet | `GET /v<version>/plugin/bin/<engine>` of the release the npm package came from; run only if its SHA-256 matches the package's `SHA256SUMS` |
| `nomo.gg`, then `raw.githubusercontent.com/KarrixLee/nomo`; on the Mac also `github.com` (the release's app zip, redirected to `release-assets.githubusercontent.com` or `objects.githubusercontent.com`) | `nomo update` on Windows (plugin 2.5.8) and in the Mac app (`GET /update/v1/macos-universal.signed`, then the version's `nomo-desktop-macos.zip`; the Mac app's zip alone follows up to 3 redirects to GitHub's hosts), run by you or by the installed Nomo app (a few minutes after it starts, then about once a day, only while no session is busy; `nomo update --off` stops the automatic checks at once, `NOMO_DISABLE_AUTOUPDATE=1` from the next sign-in), beside any agent plugin (none updates itself by default there) | `GET /update/v1/windows-x86_64.signed`, a file signed by the owner's key; when it offers a newer version, the two programs of that version from the signed host, installed only after their size and SHA-256 match the signed ones. No Nomo header, id or pairing data; no other redirect followed |
| The npm registry, via your package manager | `bunx nomo-ai`, for the short `nomo` command (skip with `--no-global`) | `bun add -g nomo-ai` or `npm install -g nomo-ai` |

Nothing else: no analytics, no crash reporting, no reads of agent credentials.

**In the clear to the relay** (needed to route and authenticate): the pairing id and the computer's
pairing secret (headers), the plugin version, the computer's OS and CPU type (since 2.5.8, the
`x-cc-os` header beside the version, for example `macos-aarch64`: the relay stores it on the pairing so
we can count computers by OS, and keeps only a fixed list of values), whether remote approvals are on,
and per event the
session id, the op (`start` / `update` / `done` / `end`), a priority, timestamps, and — for a Codex
`request_user_input` question only — `attentionKind: "userInput"`. **Sealed**: everything else —
title, machine name, folder, status, model, tool name, command, file path, plan text, questions,
answers, and which agent produced the event. The title is the agent's own name for the session or your first
prompt; in Claude Code, a name you give it with `/rename` replaces both and is sent, sealed, the same way. The diff on an edit approval (patch or edit content,
line counts) is sealed the same way as a command, in the card and in a full-text pull. For an
overwrite (a whole-file write onto an existing file) the plugin reads that file from disk — a regular
UTF-8 text file up to 2 MiB, never a device, FIFO or directory — so the diff also carries the current
file's changed lines.

**Long text.** A plan, command, diff or question set too long for one sealed card keeps a shortened
copy in the card, and the whole text is sealed with the same pairing key and parked at `/v1/cc/full`
(or read over the local network when the phone is on it). The relay sees only the session id, which
kind of text it is (`plan`, `permission-detail`, `permission-questions`) and roughly how long it is.
Inside the seal the text names its session, its kind and the approval request it belongs to, and the
phone refuses a copy whose names don't match the card it is showing, so the relay can't swap one
card's text for another's. A free pairing uploads none of it.

**Daily activity summary — counts only, sealed.** While paired, the watchdog reads your agents' local
history read-only — Claude Code transcripts (`~/.claude/projects`, and Claude Desktop's agent-mode
`.claude/projects` folders, found without following links and at most three folders deep), Codex rollouts and its
`state_5.sqlite` / `thread_history_1.sqlite`, OpenCode's `opencode.db`, and since 2.5.10 Muse Code's session
logs (`~/.local/share/muse/sessions/**/session.jsonl`, macOS and Linux) — and builds one row per day per
agent: session count, prompt count, which 5-minute slots had activity, and token totals per model.
The last 40 days also carry those token totals per 15 minutes, so the summary says how many
tokens each agent and model used in each quarter hour; like the rest it is numbers only and sealed end to
end, so only your phone can read it. The
folders under those roots are listed without following a link to another folder; a history file that is itself
a link is read, except Muse Code's, which is skipped. A compressed `.jsonl.zst` rollout is decoded as it is read and at most 256 MB of it (a larger one
counts nothing). The scan runs off the watchdog's main loop, so it never holds up approvals. It
**never** puts prompt or reply text, project names or paths into the summary. Muse Code's logs also hold what
you typed and what it answered: Nomo searches each line for the few records it counts, and keeps from those
only record ids, times, model names and token counts.
Its rows travel in a list of their own (`more`) inside the seal, because an app older than 2.5.10 would show
them as Claude's. Rows are kept in
`~/.config/cc-status/activity-days.json` (at most 400 days) and, at most every 6 hours and only when
changed, sealed and uploaded to `/v1/cc/full` (`what: "activity"`); right after pairing a new phone the
existing rows go up once within about a minute, and after a plugin update new rows go up at the next
scan instead of waiting the 6 hours. The watchdog also sends changed rows once before it stops
for being idle, the relay's answer to an upload may ask for the next one sooner (every 1 to 6 hours, then
also when nothing changed), and your phone can ask for one with its sealed `activity-refresh`. To send it
right away, run `nomo reset` (or reset inside your
agent: `/nomo-cc:reset`, `$nomo-reset`, `/nomo-reset`): it scans and uploads once, then says whether it
was sent. The relay cannot read them and deletes them after
**35 days**. The summary carries a random per-computer id (`mid`) so the phone does not count a
computer twice — a UUID made once and kept in `~/.config/cc-status/machine-id` (owner-only), **never**
derived from serial, MAC, hostname or user name; delete the file for a new one.

**Usage limits — read by the tool itself, sealed (plugin 2.5.8).** While paired, the watchdog asks
Antigravity's own command-line tool for your usage limits: `agy usage --json` (agy 1.5.22 or newer; an
older agy, or one that is signed out, is reported as just that, and nothing else is tried; a computer
without agy sends nothing).
It never runs inside a hook, so no agent waits for it, and it runs only while the watchdog does. It reads
about every 15 minutes while Antigravity was used in the last 2 hours, otherwise every 3 hours, once more a
minute after a limit's reset time passes, and backs off up to 6 hours after a failure (1 hour while agy is
signed out, so signing back in shows within the hour). It never reads more often than every 5 minutes on
its own; only your phone's refresh can ask sooner.
A missing or too-old agy is looked at once a day. **agy reads its own
sign-in, inside its own process.** Nomo never reads agy's or the Antigravity app's credentials, and never
talks to the Antigravity app or its local server. The one child runs at a time, with no environment but
`HOME`, `PATH`, the user and locale names, and on Linux the `XDG_*` folders and D-Bus address (how agy finds
your keyring), your proxy and CA settings when set (`HTTPS_PROXY`, `HTTP_PROXY`, `NO_PROXY` in either
case, `SSL_CERT_FILE`, `SSL_CERT_DIR`: agy talks only to Google, and behind a proxy it would otherwise just
time out; their values are never written to a log, since a proxy URL can hold a password), plus
`AGY_CLI_DISABLE_AUTO_UPDATE=true` and `BROWSER=/usr/bin/false`. It gets a private
folder (`~/.config/cc-status/usage-tmp`, `0700` on macOS and Linux, on Windows the profile folder's own
access list; emptied before and after each read) as its temp and
working folder, no stdin, at most 1 MiB of output, a lower CPU priority and 90 seconds. Its whole process
group is killed when the read ends, on success too, so nothing agy started outlives the read. On Windows
the same read runs `agy.exe`, found only on absolute `PATH` folders or in `%LOCALAPPDATA%\agy\bin` (where
Google's installer puts it), and only as an `.exe` or `.com` file: a `.cmd` or `.bat` file named agy is never
run (batch files go through `cmd.exe` and its own quoting rules). Its environment is the Windows
counterpart of the list above: `SystemRoot`, `SystemDrive`, `windir`, `ComSpec`, `PATHEXT`, `PATH`, your
user folders (`USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `HOMEDRIVE`, `HOMEPATH`), `ProgramData`,
`ProgramFiles`, `USERNAME`, `USERDOMAIN`, the same proxy and CA settings, and
`AGY_CLI_DISABLE_AUTO_UPDATE=true`. `TEMP` and `TMP` point to the private folder. It starts with no console
window, at below-normal priority, inside its own Windows job object: it is created inside the job (never
started suspended and resumed later), so does everything it starts, and nothing can leave it. When the read ends the whole job
is stopped, a process whose own parent already exited included, and if the helper itself dies Windows
closes the job and stops them too. Its answer is read as untrusted input: limited to 8 groups and 32 limits,
each name cut to 64 characters, nothing else kept. Each limit's group, name, window, fraction left and reset
time, plus the agy version, when it was read, your computer's name (`machine`) and its random per-computer
id (`mid`, the same one the activity summary carries), are sealed with the pairing key and uploaded to
`/v1/cc/full` (`what: "usage"`). That happens when the numbers or the computer's name change, or every 3 hours so the phone can
tell "quiet" from "gone". The relay keeps the blob 7 days and cannot read it. Inside the seal it is marked
`kind: "usage"`, so the relay can't pass another blob off as usage. No email, account id or plan is sent for
Antigravity: agy does not report them. Your phone's pull-to-refresh can ask for one fresh reading with a sealed
`usage-refresh` command. It is checked like every phone command (your phone's seal, under 2 minutes old,
never replayed), names no session, does nothing else, and is honored at most once a minute.

**Muse Code is read the same way (plugin 2.5.10)**, on macOS, Linux and Windows (there not yet tried with a real
Muse), one tool after the other: `muse usage --json` (Muse Code
1.4.13 or newer). On Windows Meta's installer puts only a batch file, `muse.cmd`, on `PATH`, which Nomo never runs:
it starts a `muse.exe` on `PATH`, else `%LOCALAPPDATA%\Programs\muse\muse-bin-<version>.exe` itself. The version comes
from `.muse-version` in that folder, read as untrusted text (a short plain version, and that file must be in the folder). The version is checked first with `muse --version`, because an older muse could take the word
`usage` for a prompt: it is reported as too old and never asked. Another program that is also named `muse` is
asked nothing else and counts as not installed. **muse reads (and when needed renews) its own
sign-in, inside its own process**, and muse, not Nomo, makes the request for the numbers: Nomo never opens Muse's sign-in file or the
Keychain. Everything above about the child holds: the same cleared environment, private folder, size limit,
schedule and `usage off`, with `MUSE_NO_AUTO_UPDATE=1`, `MUSE_LOGIN=0` (no update and no sign-in
started by a background read) and `BROWSER=/usr/bin/false` as its own variables, and 30 seconds at most. Whether you used Muse Code
lately, and whether you signed in again, comes from file times alone (`session-index.db` and
`tui-history.jsonl` in its data folder, and its settings folder). Sent, sealed: the fraction left and the
reset time of the 5-hour and weekly limits, Muse's version, when the numbers are from, and the plan's name
(for example "Muse Code Everyday Usage"). No email or account id: muse does not print them. When muse has no
numbers, the last ones stay with their time; "no data" is never shown as 0% used.

Your agent's usage command (`/nomo-cc:usage off`, `$nomo-usage off`, `/nomo-usage off`, `/nomo:usage off`),
`nomo usage off` (on Windows, which has no short command yet: `npx nomo-ai usage off`), or Nomo
Desktop's "Send usage from this computer" (macOS menu bar, Windows tray) turns all of this off; each writes the
same `no-usage` file (`touch ~/.config/cc-status/no-usage` still works). A running watchdog notices the
change within one loop: one last sealed upload with an empty list then tells your phone this computer no
longer reports usage, and turning it back on reads and sends at once. `status` shows the last reading, its source,
and any error.

**Presence — two fields, every pairing.** About once a minute while the watchdog runs (an agent session
is open), and as soon as the answer changes (never more than once per ~27 s), the plugin POSTs `/v1/cc/presence` with `{ "coding": [agent ids], "waiting": true|false }` plus one `"agent"` + `"pluginVersion"` pair (each agent's own Nomo integration version, one agent per POST in turn; left off against a relay that does not take them yet):
which agents (`claude`, `codex`, …) have a turn open, and whether any session is waiting for an
approval. No session id, title, folder, command or text. It is not sealed (the relay keeps it about 3
minutes so the phone can show "Claude is coding"), and the reply tells the plugin whether the pairing is
Pro. One header rides along: `x-cc-codex-hooks: trusted | needs-retrust | untrusted | unknown`, whether
Codex runs Nomo's hooks or holds them for a re-trust (see [Codex hooks](#codex-hooks)).

**Free pairing (not Pro) — only presence, the activity summary and the usage reading leave the computer.** When the relay
says a pairing is not Pro (the presence reply, or a 403 `{"error":"entitlement suspended"}` on any
session route — or, from a relay that says so, the claim itself at pairing time), the plugin writes
`~/.config/cc-status/free-mode` (removed on unpair, re-pair and a revoke teardown) and, while it is fresh (15 minutes,
refreshed by each presence reply), sends **no** session events, opens **no** approval holds (every prompt
goes straight to the agent's own dialog), uploads **no** plan or permission text, and keys the LAN
listener off. Sessions are still tracked on disk so presence stays accurate. After a quiet spell (15
minutes with no presence reply) the marker has expired, so the first prompt's sealed requests go out (one
event; on a permission prompt also the full text and the approval request), the relay refuses them and
stores nothing, and free mode resumes. The LAN listener does not come back when the marker expires: it
stays keyed off until the relay says the pairing is Pro (a presence reply, or an accepted session
request), which deletes the marker. A 403 is never treated as an unpair (only a 404/410 is), and neither
is a `409` (a pairing the relay has not seen claimed yet): a session event is retried later, and a
prompt's approval request falls open to the agent's own prompt, as on any other relay error.

**On the iPhone,** the Live Agents widget (Nomo Pro) reads a snapshot of decrypted titles, states and
computer names from the app's own App Group container. It never leaves the device.

### Files on your computer

| Path | What | Written by |
|---|---|---|
| `~/.config/cc-status/config.json` (`0600`) | pairing id, computer secret, 32-byte key; deleted by unpair (after a server revoke) | pair |
| `~/.config/cc-status/sessions/*.json` (`0600`) | one record per live session (agent pid, last sealed blob, and the agent's command line reduced to its program and the few flags Nomo checks, every argument and value replaced by `‹…›`) | hooks, watchdog |
| `~/.config/cc-status/sessions/<id>.devin-allow` (owner-only) | Devin "Always allow (this session)" grants; deleted by unpair, reset and pairing again | Devin approval hook |
| `~/.config/cc-status/sessions/<id>.muse-ask` (owner-only, empty) | a lock: one process per Muse Code session has its requests on your phone; deleted with the session | Muse Code hook |
| `~/.config/cc-status/sessions-waiting/*.json` (`0600`) | the same record for a Muse Code session your app cannot draw yet; never sent, moved to `sessions/` once the app can; deleted by unpair | Muse Code hook, watchdog |
| `~/.config/cc-status/app-agents.json` (`0600`) | which newer agents your paired app said it can draw, and for which pairing; deleted by unpair | watchdog |
| `~/.config/cc-status/sessions/<conv>.<id>.agy-inbox` (owner-only) | queued Antigravity and OpenCode 2.x phone replies, deleted after a day | watchdog |
| `~/.config/cc-status/sessions/<id>.oc-interrupt` (owner-only) | an OpenCode 2.x Interrupt waiting for the plugin (consumed within ~1 s; ignored after 2 minutes) | watchdog |
| `~/.config/cc-status/hook-shim.sh` (`0700`) | version-stable hook launcher | `run.sh`, the engine, pair |
| `~/.config/cc-status/hook-shim.stamp` (`0600`) | `<shim revision> <plugin folder>`: the copy that last ran, so the shim finds it after an update; rewritten only when either changes | `run.sh`, the engine |
| `~/.config/cc-status/engine-ok/<plugin folder>/bin/nomo-<platform>` (`0600`) | a marker (`ok`): that copy's engine answered `--version`, so its hook lines may start it directly; a copy whose marker is missing or older than its engine goes through `run.sh`, which asks again, so a corrupt or foreign binary never blocks a hook. Never in the plugin folder (Codex trusts a plugin by its content hash) | `run.sh` |
| `~/.config/cc-status/activity-days.json`, `machine-id` | activity summary, per-computer id | watchdog |
| `~/.config/cc-status/usage-state.json` (`0600`) | the usage collector's last reading (limit names, fractions left, reset times, the plan's name when the tool names it), agy's and muse's version and path, when it last read and uploaded; a missing or damaged file starts over | watchdog |
| `~/.config/cc-status/usage-tmp/` (`0700`) | the usage read's private temp and working folder, emptied before and after each read | watchdog |
| `~/.config/cc-status/companion.lock`, `companion.pid` (`0600`) | The Nomo app's lock, held while it runs (the watchdog skips its idle exit while it is held), and which Nomo app holds it (`<pid> <version> <build>`) | The Nomo app |
| `~/.config/cc-status/watchdog.lock` (`0600`) | held by the running watchdog; the Nomo app waits on it to learn that the watchdog stopped | watchdog |
| `~/.config/cc-status/watchdog.stop`, `companion.stop` (`0600`, Windows) | asks the watchdog, or the Nomo app, named by pid and start time to stop (Windows has no signal to ask with); that process removes it as it exits, any other ignores it, and the asker removes it once its target is gone | reset, a newer watchdog, a newer Nomo app |
| `~/.config/cc-status/reset.lock` (`0600`) | held while `reset` runs; the Nomo app starts no watchdog until it is let go | reset, the Nomo app |
| `~/.config/cc-status/no-login-item` | opt-out: while it exists, the Nomo app never adds itself to start at login | you, the Nomo app |
| `~/.config/cc-status/login-item` (`0600`) | The Nomo app added its login item, and what the OS said about it last (`on`, `needs-approval`, `turned-off`); an item you turned off in the OS is never added again | The Nomo app |
| `~/.config/cc-status/update-state.json` (`0600`, Windows and the Mac app) | `nomo update`'s memory (on the Mac also a newer version this account cannot install, for the menu's "Update available"): the highest version installed, the newest signed update file verified (an older one is refused as a replay), the install tries for the latest version (two at most, recorded before each try), a version whose new engine or the Nomo app failed to come up twice in a row, when it last checked, last updated and what happened. Never the file's bytes or signature; a damaged file stops updates until it is deleted, rather than starting over | `nomo update` |
| `~/.config/cc-status/no-auto-update` (Windows and the Mac app) | opt-out: while it exists, the Nomo app starts no automatic update check; `nomo update` run by hand still checks (Windows: `nomo update --off` / `--on`; the Mac app: `touch` / delete it) | you, `nomo update` |
| `~/.config/cc-status/update/` (`0700`, Windows and the Mac app) | `nomo update`'s two downloads, in a folder of each run's own (`<pid>-<time>/<name>.download`, a name Windows will not run); deleted at the end of each run, and a killed run's folder after an hour | `nomo update` |
| `~/.config/cc-status/no-usage` | opt-out: while it exists, no usage is read or sent (`usage off` / `usage on`, or `touch` / delete it) | you, `usage`, the Nomo app |
| `~/.config/cc-status/outbox/*.json` (`0600`, folder `0700`) | one sealed event per file, waiting for the watchdog to upload it (the same envelope the hook used to send; no keys or secrets); deleted once sent, tried, or older than 10 minutes, a malformed one at once, and all of them when the pairing ends; unpair deletes the folder | hooks (written), watchdog (sent) |
| `~/.config/cc-status/outbox/*.json` resolve frames (`0600`) | a hook's "this phone card was answered at the terminal", in plain text: `{"v":2,"kind":"resolve","requestId","pairingId","version","writtenAt"}` (no question, answer, keys or secrets); deleted when the watchdog sends the resolve or the hook takes it back (within 300 ms), or unsent after 30 s (10 s when the pairing it names is gone) | hooks (written), watchdog (sent) |
| `~/.config/cc-status/outbox-locks/*.lock` (`0600`) | which watchdog is uploading a session's events right now (pid + random token), so two never send the same one while one hands over to the next; removed after each upload, and swept up if a crashed watchdog left one behind (or a run under `sudo` left one this user cannot open); unpair deletes the folder | watchdog |
| `~/.config/cc-status/outbox-locks/*.lock.<pid>.<token>.tmp`, `….broken` (`0600`) | a lock being created or taken over, normally gone within milliseconds; one a crashed watchdog left is deleted by the next watchdog after a minute (the only names it deletes there besides stale locks) | watchdog |
| `~/.config/cc-status/outbox-fallbacks` (`0600`) | one line per event a hook uploaded directly instead of through the outbox, naming only the reason (`no-helper`, `stuck`, …; at most 16 KB); the watchdog counts it into a local trace line every 10 minutes and on exit, then deletes it (while counting it is renamed `outbox-fallbacks.<pid>.reading.<n>`; one a crashed watchdog left is counted and deleted by the next) | hooks (written), watchdog (deleted) |
| `~/.config/cc-status/outbox-stuck` | the time of the oldest stuck outbox file already reported, so one stuck episode is traced once; a few bytes, overwritten by the next episode, never deleted | hooks |
| `~/.config/cc-status/no-outbox` | kill switch: while it exists, hooks upload directly instead of using the outbox (`touch` to turn on, delete to turn off) | you |
| `~/.config/cc-status/free-mode` | time the relay last said this pairing is not Pro (counts for 15 minutes for sending; keeps the LAN listener off until the relay says Pro) | hooks, watchdog |
| `~/.config/cc-status/short-command` | `1` or `0`: whether the short `nomo` command is installed, so status and reset name `nomo …` or `bunx nomo-ai …` | `bunx nomo-ai` |
| `~/.config/cc-status/folder-was-open` (`0600`) | which state folders were writable by other users until Nomo made them private, and their old mode, so `status` can recommend pairing again; deleted by the next pair | hooks, watchdog |
| `~/.config/cc-status/command-nonces.json` (`0600`) | the phone commands already run (a hash of each command's one-time nonce and when it expires, at most 512, gone after 150 seconds), so a replayed command is refused even after the watchdog restarts; a missing or damaged file starts empty | watchdog |
| `~/.config/cc-status/*-trace.log` (`0600`) | local diagnostics; never uploaded; never a full process command line (the watchdog redacts any an older version wrote); emptied whenever it passes 256 KB | hooks, watchdog |
| `~/.codex/config.toml` | Codex `notify` backstop (your existing `notify` is chained, mode kept, one-time `config.toml.bak-nomo`; a symbolic link, such as a dotfile manager's, is written through to its file and stays a link); refuses an unparseable `notify` line or a link to nothing | Codex pair; `nomo pair` (and the installer's pair question) when Codex has Nomo |
| `~/.config/opencode/plugins/nomo.js`, `commands/nomo-*.md` | OpenCode stub + commands | `nomo setup opencode-install` |
| `~/.cursor/hooks.json` (merged), `~/.cursor/skills/nomo-*/` | Cursor hooks + skills (`$CURSOR_CONFIG_DIR` if set) | `nomo setup cursor-install` |
| `~/.gemini/config/hooks.json` (`"nomo"` block), `~/.gemini/config/plugins/nomo/` | Antigravity hooks + plugin | `nomo setup antigravity-install` |
| `~/.config/devin/config.json` (`"hooks"` key, merged), `~/.config/devin/skills/nomo-*/` | Devin hooks + skills | `nomo setup devin-install` |
| `~/.config/muse/settings.json` (`"hooks"` key, merged; `$XDG_CONFIG_HOME/muse` if set) | Muse Code hooks | `nomo setup muse-install` |
| `~/.nomo/` | the plugin folder OpenCode, Cursor, Antigravity, Devin and Muse Code run from: a git checkout of this repo, or the Nomo app's copy of `plugin/` (then `~/.nomo/.nomo-app` says so) | `bunx nomo-ai`, the Nomo app (`nomo setup --from`) |
| `~/.cache/nomo-ai/<sha256>/<engine>` (`$XDG_CACHE_HOME`; Windows: `%LOCALAPPDATA%\nomo-ai\<sha256>\` only, with the Nomo app beside the engine, and no owner or mode checks: the folder is yours by its access list) | the checked installer program `bunx nomo-ai` runs; re-checked against `SHA256SUMS` on every run. `nomo-ai` and `<sha256>` are made `0700` when Nomo creates them, and either one that is a symbolic link, belongs to another user or can be written by others is refused, never used. The cache folder itself must be a real folder owned by you or root, writable by others only with the sticky bit (as `/tmp`), and by its group only when that is your own private group (Fedora's umask 002). If it is not, `bunx nomo-ai` stops and says to run `chmod go-w` on it or to set `$XDG_CACHE_HOME` to a folder only you can write (it never tells you to delete it: other apps keep their caches there). A relative `$XDG_CACHE_HOME` is ignored. Older `<sha256>` folders are removed after a new download | `bunx nomo-ai` |

Every folder Nomo creates for these files (`~/.config/cc-status` and the folders inside it) is created
owner-only (`0700`).

**State folder guard.** Before any hook, the watchdog or a command reads or writes there, the engine checks
`~/.config/cc-status`, `sessions/`, `sessions-waiting/` and `cursor-ignored/`: each must be a real folder, not a symbolic link,
owned by the user Nomo runs as. A folder of yours that other users can enter (a `umask` of `002` makes it
group-writable, and on macOS every local user shares the `staff` group) is tightened to `0700` on the spot,
so nobody else can reach, let alone swap, a file in it. If the check fails (say an agent started with
`sudo` that keeps `HOME`, or a link put in the folder's place), Nomo does nothing there: hooks exit
silently and the agent behaves as if Nomo were not paired (its own approval prompts included), the
watchdog does not start, and `status`, `pair`, `unpair` and `reset` say which folder and why. Inside the
folder no file is ever opened through a link, for reading or writing. That includes `config.json`: one a
dotfile manager links in is not read, so the computer reads as unpaired. `status` and `pair` say so in
plain words and how to fix it (replace the link with the file itself, `cp -L`); `pair` then changes
nothing rather than replace your link. A file in the folder that belongs to another user is never read or
written either; a log file of someone else's (root's, left by an earlier run under `sudo`) is replaced with
a fresh one of yours, even when it cannot be opened at all. When the folder itself, or `sessions/`, was left owned by root that way, `status`
says so and gives the command that hands it back (`sudo chown -R "$USER" ~/.config/cc-status`, or remove
the folder). If the folder was writable by other users before Nomo tightened it, Nomo also reinstalls
its hook launcher (`hook-shim.sh`), or removes it when it cannot, and `status` says so and recommends
pairing again, since a file put there while it was open could still be someone else's; pairing again
clears the warning. The hook lines, slash commands and skills run that launcher only when it is your own
file, and the launcher reads only its own `hook-shim.stamp` and runs only a plugin copy whose
`scripts/run.sh` is your own file. `run.sh` likewise
never writes into, or changes the mode of, a state folder that is a link, a relative one, or one spelled
with a trailing `/`, and never creates its own small records there through a link at any level.

**On Windows.** Windows has no `0600`/`0700` modes and no uid, so the owner check above has this
counterpart there. The state folder is `%USERPROFILE%\.config\cc-status`, inside your user folder (the one
`USERPROFILE` names; Windows sets it when you sign in), whose
access list Windows already limits to your account, SYSTEM and the Administrators group. Nomo changes no
access list: every folder and file it creates there inherits your user folder's. Instead, Nomo uses the state
folder only when it lies inside your user folder (a `NOMO_CC_DIR` elsewhere is refused, and so is one spelled
with a `.` or `..` folder name, a name made only of dots and spaces, or another kind of path prefix than your user
folder's, such as `\\?\` or `\\server\share`, so no key is ever written where other users could read it), and only when no folder on the way from your user folder to it is a
symbolic link or a junction (a folder link any user can make without administrator rights) or any other
reparse point. The state folder, `sessions/`, `sessions-waiting/`, `cursor-ignored/`, `outbox/` and `outbox-locks/` must each be a
real folder, and every file in them is opened as itself, never through a link or junction: Nomo refuses
junctions on Windows everywhere it refuses symbolic links on macOS and Linux. Nomo does not check who owns (by SID) the folder
or its files: that needs Windows calls Rust reaches only through `unsafe` code or another library, and inside
your user folder only you, SYSTEM and administrators can create files anyway. The activity summary on
Windows reads only the agents whose Windows folders are known (Claude Code's `%USERPROFILE%\.claude`, Codex's
`%USERPROFILE%\.codex` or `CODEX_HOME`, Antigravity's `%USERPROFILE%\.gemini`); OpenCode, Devin and Claude
Desktop are not read there until their Windows folders are verified.

A hook never takes over another agent's session: if a session id already belongs to a different agent's
row, the hook changes nothing and sends nothing.

Claude Code and Codex install through their own marketplaces; Nomo writes nothing into `~/.claude` or
`~/.codex` except the Codex `notify` line above. `NOMO_CC_DIR` (testing only) moves the state folder;
real installs never set it, and anything that can set your agent's environment could already change
`HOME`.

## Hooks security

<a id="hooks-on-your-computer--security"></a>

### Approval holds (all agents)

- **Only sessions your phone is showing are answerable.** The hook holds the agent's prompt while the
  phone shows the card; the answer rides back sealed, so the relay never learns what you chose.
- **Fail-open.** A network error, timeout or unpaired state before the hold is granted drops straight
  to the agent's own dialog. Once granted, a failed poll counts as a miss; ~5 minutes of consecutive
  misses gives up the same way. While the relay is reachable the hold has no ceiling of its own — it
  waits until you answer, the request expires or is superseded server-side, or the hook is killed (Esc
  at the terminal, or the agent's hook timeout).
- **Only the phone's answer is an answer.** An opened answer must have exactly the shape the phone
  seals (request id, decision and its optional fields); anything else sealed under the pairing key, such
  as a blob this computer sealed and a relay replayed, is never applied, and the agent asks on the
  computer.
- **A signal never yields a decision.** Once the hook gets SIGTERM, SIGINT or SIGHUP it posts no card,
  applies no answer (not even one already on its way back from the relay or over the LAN) and prints
  nothing; a card already on the phone is withdrawn.
- **Approvals switch.** One machine-wide flag pauses remote approvals for every agent; prompts then go
  straight to the computer.
- **Free pairings never hold.** While the pairing is not Pro (see
  [What leaves your computer](#what-leaves-your-computer)) every prompt goes straight to the agent's own
  dialog, exactly like the paused switch, and nothing is posted.
- **Shell cards keep the command.** The model-written one-line description is a caption: shortened
  first, and dropped before the command when space runs out.
- **The "Always allow" label is display-only.** At hold time the plugin seals what an Always-allow tap
  would grant into the card as `permissionGrant`: structured data, never prose, so the phone builds the
  label in its own language. Format: `""`, or one or more entries joined by `\n`, each `kind` or
  `kind:literal` (the literal is everything after the first `:`, has no control characters, is capped at
  80 characters, and the phone shows it verbatim in monospace, never as Markdown). Kinds: `cmd:<prefix>`
  (commands starting with it, or a Claude Code rule with a `*` wildcard shown as written), `exact` (this
  exact command), `domain:<host>`, `edit:<glob>`,
  `dir:<path>` (one folder), `dirs:<N>` (N folders), `edits`, `reads`, `fetches`, `searches`, `commands`
  (every one of that kind), `planmode`, `automode`, `plans` (plan approvals), `tool:<tool id>` (the whole
  tool) and `similar` (a rule the plugin can't name; also how the phone shows a kind it doesn't know).
  Any unnamed part, or a value over 240 characters, collapses to `similar`, never a shorter list. It is
  built from the same input as the answer: Claude Code's own suggestions (after the filter below),
  OpenCode's `always` patterns, or Devin's Nomo-side grant rule. `""` means the tap would only be a
  one-time allow, and the phone hides the option; absent (Codex, Antigravity, questions, older plugins)
  means unknown. It only labels the button: the rule itself is still decided and enforced by the agent.
- **Claude Code Computer Use** app-access dialogs fire no answerable hook, so the phone shows a sealed
  heads-up naming the apps with no Allow/Deny; approve it on the computer.

### Claude Code hooks

- Wired by the plugin's `hooks.json` (no `settings.json` edits). Status hooks are silent: unpaired → no-op;
  relay down → 2 s POST timeout, exit 0. They cannot affect the session.
- One `hooks.json` for macOS, Linux and Windows (NOM-333, 2.5.8). Each hook is exec form: Claude Code
  starts `bin/nomo-hook` with the entry as its one argument, with no shell. On macOS and Linux that file is
  a small sh launcher (`engine/nomo-hook.sh`) that execs the engine, or `scripts/run.sh` when the engine is
  not proven yet, or the hook shim; on Windows Claude Code completes the name to `bin/nomo-hook.exe`,
  which is the engine itself. Claude Code 2.1.139 or newer (the first with `args`) gets everything. An
  older one drops `args` and runs the launcher with no argument: on macOS and Linux it then reports status
  for every event (`cc-status`), and approvals stay in the terminal; it cannot work when the plugin's path
  has a space (`sh -c` splits it, exit 127). On Windows an older one runs nothing.
- `PermissionRequest` (timeout 24 h) is the only hook that answers. **"Always allow (this session)"
  stays in this session:** Claude Code often marks its suggested rules (e.g. `Bash(bun test:*)`) to be
  saved to `.claude/settings.local.json`; Nomo keeps the allow rules, extra directories and mode
  switches it suggested, rewrites every one to `destination: "session"`, and drops deny rules and the
  `bypassPermissions` / `dontAsk` modes. A phone tap never writes a settings file and the grant ends
  with the session. It never widens the suggestion: the whole-tool rule (e.g. plain `Read`) is used only
  when nothing was suggested; if everything suggested was dropped, the tap is a one-time allow.
- Inside Devin (which also runs `~/.claude` hooks), Nomo's Claude Code hooks stand down, so a Devin
  session is never a Claude Code row and never answered by them. The same inside Grok's CLI, which loads
  Claude Code plugins: they stand down when `GROK_SESSION_ID` is set and the event has Grok's own
  `sessionId` field. A `claude` you start from inside Devin or Grok is reported as usual.

### Codex hooks

- The ten hooks ship in `plugin/hooks/codex-hooks.json` and stay **inert until you trust them** in
  Codex's `/hooks` review — Codex's own gate, which Nomo cannot pre-approve. Codex (0.167+) also hashes
  the whole plugin folder, so every Nomo update pauses the hooks until you trust them again.
- Nomo reads Codex's hook trust state from `~/.codex/config.toml` and hashes its own plugin folder the
  way Codex does, to tell you when a re-trust is pending (`status`, and one word to your phone); it never
  changes trust itself. The check runs in the background helper, never in a hook.
- `PermissionRequest` (timeout 1 h) is the answering hook; status hooks are fail-silent like Claude
  Code's. Pairing also chains a `notify` backstop into `~/.codex/config.toml` (see
  [Files](#files-on-your-computer)).

### OpenCode plugin

- One resident module inside OpenCode's server process; it must never throw, block, print or install
  process-wide signal handlers. One file serves OpenCode 1.x (`server`) and 2.x (`setup`).
- **OpenCode 1.x:** it answers `permission.asked` (Allow / Always / Deny) and `question.asked`.
  **Always** is OpenCode's own `always` reply: it allows the request's `always` patterns (e.g.
  `git status *`, or `*` for every edit) for that project **until OpenCode restarts**, across its
  sessions — OpenCode keeps the rule in memory, never on disk.
- **OpenCode 2.x:** it answers permissions through OpenCode's in-process `ctx.permission.reply`:
  Allow, **Always allow (saved for this project)**, Deny and **Deny with note**. 2.x saves an Always
  rule (the request's `save` patterns, e.g. `git status *`) to the project **on disk**, where it
  outlives restarts, so the card states it as `permissionProjectGrant` and only a phone that labels it
  "saved for this project" (app 2.5.3+) offers it; `permissionGrant` stays `""`, so an older app, whose
  OpenCode label says "until OpenCode restarts", keeps hiding Always. A note rides on the reject as
  OpenCode's `message`: the model reads it and keeps working (a plain Deny ends the step). A Deny
  rejects that request and every other one OpenCode raised in the same step (the same assistant
  message).
- **OpenCode 2.x questions.** From OpenCode 2.4.5 the phone can answer the question tool, through
  OpenCode's in-process `ctx.session.form.reply` (a Deny is `form.cancel`, which ends the step). This puts
  your phone's answer into the session, so the plugin checks it again after the usual seal and request
  checks: the question must still be open and be one it sent to your phone itself; it is answered once;
  every question needs an answer; and each pick must be, word for word, one of that question's own options
  (one, or several different ones where the question allows it). Where the question also takes your own
  words (OpenCode's `custom`), one answer you typed on your phone is passed on as you wrote it (spaces at the ends cut), on 1.x too:
  it reaches the agent like text typed on the computer. Elsewhere text that is not an option is never passed
  on. A refused, late or expired answer changes
  nothing: the question stays open on the computer. If you answer there first, the card goes away and a
  phone answer still on its way is dropped. Forms from MCP servers or other plugins, a question with
  anything the card cannot show (a condition, a limit, a link, two equal options), and every question
  before 2.4.5 are never sent: the phone shows the session as waiting and you answer on the computer. No
  answer, question or option is written to a log.
- **OpenCode 2.x remote control — Reply and Interrupt.** These are new powers for your phone: **Reply**
  types a message into a session (as if you typed it in OpenCode), and **Interrupt** stops its running
  turn. Both arrive only as commands sealed by your paired phone and pass the watchdog's usual gates
  (decrypted under the pairing key, a kind on the allow-list, sealed less than 2 minutes ago, nonce
  never seen before, naming a session this computer tracks). The watchdog then leaves them as
  owner-only files in `~/.config/cc-status/sessions/`: a reply as one `.agy-inbox` file (at most 4,000
  characters, no control characters but line breaks), an interrupt as `<session>.oc-interrupt`. The
  plugin, inside OpenCode, checks once a second and asks only for sessions in its own folder; its bridge
  hands over a session's files only while that session's record says it belongs to this OpenCode server,
  and deletes them only after the plugin has been handed them (so a crash in between loses nothing; an
  interrupt written meanwhile is kept for the next check). The
  plugin calls only `ctx.session.prompt` (`delivery:
  "steer"`, with a fixed message id so a retry is never added twice) or `ctx.session.interrupt`. An
  interrupt flag older than 2 minutes is dropped unread; unclaimed messages are deleted after a day.
  Interrupt needs the local link, like every agent's; Reply also works over the relay. The plugin
  advertises what this OpenCode can do in the sealed blob (`controls`), and OpenCode 1.x never does,
  so the phone offers neither there. Nothing is executed as a shell command, and no process is started.
  Only a watchdog of this version or newer can route these commands, so while OpenCode runs the
  plugin checks every 15 s (one pidfile read and a `kill(pid, 0)`) and, when an older plugin's
  watchdog holds the queue, replaces it through the usual highest-version-wins handoff. It never stops
  a watchdog it could not replace. A message a watchdog cannot route gets an `x` (refused) receipt.
- `/nomo-update` acts only on Nomo's own checkout: the stub's target must be an absolute
  `<checkout>/plugin/dist/opencode.js` and the checkout's `origin` must be this repo on github.com
  (`https://`, `ssh://` or `git@github.com:`), or it refuses before running anything there.
  `bunx nomo-ai` updates global scope only, from your home directory, so the folder you run it in can
  never pick the checkout. After the pull, the checkout's engine runs the installer only if it is the file
  the pulled `plugin/bin/SHA256SUMS` lists; otherwise nothing of it runs and the pull is undone.
- `nomo setup opencode-install` refuses to overwrite a same-named file it did not write (`--force` overrides).

### Cursor hooks

- **The status hook is read-only by construction.** Eight events, **no permission hook**; it prints
  nothing and always exits 0, so it cannot allow, deny or redirect anything. `beforeSubmitPrompt` is
  awaited by Cursor, so a prompt can be **delayed** by one HTTPS request — at most ~2 s when the relay is
  unreachable.
- **Phone approvals are opt-in and off by default.** `bunx nomo-ai --cursor --approvals on` (it runs
  `nomo setup cursor-install --approvals on` from `~/.nomo`) adds one more entry, `cursor-approve` on
  `beforeShellExecution` (timeout 86400 s, `failClosed: true`); `bunx nomo-ai --cursor --approvals off`
  removes only that entry (where Nomo is not set up yet, either one is a full install), and a plain
  re-install keeps whichever you chose (the installer asks once on first install, in a terminal; Enter
  keeps it off). With it on, each shell
  command's text goes sealed to the phone. It prints only one of three answers: `{"permission":"deny"}`
  with a message, for a Deny sealed by your paired phone for that exact request; `{"permission":"allow"}`
  for such an Allow; and `{"permission":"ask"}` (Cursor's own prompt) on **every** other path: unpaired,
  approvals paused (`/nomo-approvals off`), a free pairing, session id unsafe, offline, expiry, the hold's
  own deadline, or a payload it can't read. Cursor ignores a hook's `allow`, so the command then runs only
  if Cursor is in **Run Everything** mode; in any other mode Cursor asks again on the computer. Nomo does
  not read Cursor's mode from disk (it lives in Cursor's app state and team policies, and a wrong read
  would run a command silently), so `--approvals on` and `status` state the requirement instead.
  **This entry fails closed, not open:** if the hook itself crashes or is killed before it answers,
  Cursor blocks that one command (without `failClosed`, a crash would let it run in Run Everything). The
  same entry is read by Grok Build, which gets `{"decision":"allow"}` ("no objection"; Grok's own checks
  still run). Steps: [docs.nomo.gg/sessions/cursor](https://docs.nomo.gg/sessions/cursor).
- **`hooks.json` is merged, never clobbered.** The installer refuses before writing if the file is not
  valid JSON of the expected shape, is a dangling symlink, has more than one hard link, or it or the
  skills directory is not writable; if a same-named skill it did not write exists (`--force`
  overrides); if the Cursor config directory is missing; or if `plugin/dist/` is not built. A live
  symlink is written through. It appends an entry only if that exact entry is absent, adds
  `"version": 1` only if missing, and never edits, reorders or removes an entry it did not write — an
  entry is Nomo's only if it is on one of its eight events, its command is exactly Nomo's line for one
  checkout, and it has no keys besides `command` and `timeout` (the approval entry: on
  `beforeShellExecution`, plus `failClosed`). A changed file is
  re-serialised as 2-space JSON (entries, key order and positions kept); an unchanged file is not
  rewritten. Writes are atomic (temp + rename) with the file's existing mode, re-reading just before
  the rename so another tool's concurrent write is merged. A checkout path containing `'`, `"`, `$`,
  `\` or a backtick is refused. Uninstall removes exactly Nomo's entries and skills.
- The account email in Cursor's hook payloads is never read and is in no frame, record or log.
- **Questions panel (read-only).** Cursor fires no hook for its Questions panel, so while a Cursor session
  is live the watchdog reads Cursor's own `state.vscdb` (`~/Library/Application Support/Cursor/User/globalStorage`,
  Linux `~/.config/Cursor/…`) about every 300 ms: opened read-only (never created, no busy wait), only the
  live chats' tool-call keys through the table's index, and nothing while the file and its `-wal` are
  unchanged. Only whether a question is open leaves that read: the phone shows a yellow hand with "Answer on
  your computer" (only for a question the agent waits on, not an async one), never the question's
  text. Nomo never writes Cursor's database. When Cursor changes how it stores questions, the hand stays
  off, `status cursor` says so, and one trace line names Cursor's version.

### Antigravity hooks

- **Status hooks observe only, except to end a turn you interrupted or hand over a message you sent.**
  Nomo's `"nomo"` block answers every status event with `{}` before running anything — except
  `PostInvocation`, whose wrapper prints `{"terminationBehavior":"terminate"}` only when the engine
  printed exactly that, which it does only after consuming a fresh interrupt flag the watchdog wrote
  from an `interrupt-session` command sealed by your paired phone (decrypted, fresh, never replayed,
  naming a session this computer tracks).
- **Phone replies** take the same path: a sealed `send-message` command (same gates, a message id, at
  most 4,000 characters, no control characters but line breaks) becomes one owner-only `.agy-inbox`
  file. Only while such a file exists for the hook's own conversation do `PreInvocation` and `Stop` run
  in the foreground (capped at 4 s; the wrapper stops waiting at the engine's first line, before any
  network call) and the wrapper prints that line only if it is exactly
  `{"injectSteps":[{"userMessage":"…"}…]}` (PreInvocation) or `{"decision":"continue","reason":"…"}`
  (Stop), else `{}`. A Stop continues at most once a minute, never for a turn your phone is stopping;
  unclaimed messages are deleted after a day. The only process Nomo ever starts for a reply is
  `agy --conversation <id> --print=<message>` (message as one argument, never shell-parsed), for a
  tracked `agy` CLI conversation whose `agy` has exited, in that conversation's folder. `agy` is found
  via `NOMO_AGY_BIN` (a developer's build only; a release build ignores it), else the first **absolute** `PATH` entry holding one, else the usual install
  folders (`~/.local/bin`, `~/.bun/bin`, `~/.npm-global/bin`, `/opt/homebrew/bin`, `/usr/local/bin`), the
  same lookup every program Nomo starts goes through.
  Nomo never signals the `agy` process.
- **The approval hook can only defer, approve what you approved, or deny what you denied or
  interrupted.** One `PreToolUse` entry, matched only to `run_command`, `write_file`, `write_to_file`,
  `edit_file`, `replace_file_content`, `multi_replace_file_content`. Antigravity up to 1.5.24 treats a
  failing `PreToolUse` hook as a block (later versions carry on with their own checks), so
  `antigravity-approve.sh` passes through only Nomo's three replies
  (`allow`, `auto_approve`, `deny` with a reason) and answers `{"decision":"allow"}` — "no opinion":
  Antigravity's own settings and prompt — for anything else (crash, no engine for this system, malformed output,
  missing script, or a hold outliving its internal kill guard, which fires before the 24 h timeout). A
  signal mid-hold ends the hold, withdraws the card and leaves no process. `auto_approve` is sent only
  for an Allow sealed by your paired phone for that exact request id. Nomo never sends
  `permissionOverrides`, `overwrite` or a changed tool input. An interrupt flag makes it answer `deny`
  ("Stopped from phone").
- **In Auto mode Antigravity decides, not your phone.** When `~/.gemini/antigravity-cli/settings.json`
  says `"agentMode": "auto"`, the hook sends no card and answers "no opinion": `agy` runs what its Auto
  mode allows and asks **on the computer** about the rest, so nothing it would ask is approved by Nomo,
  and nothing waits for the phone. A pending Stop from the phone still answers `deny`, and a write into
  Nomo's own checkout or state folder, also through a link or in another letter case, still asks your phone. Anything unclear keeps the card: no saved
  mode, an unreadable file, any other value, a `toolPermission` other than `request-review`,
  `always-proceed` or `proceed-in-sandbox`, a conversation not known to be
  the CLI's, the desktop app. The hook is not told the mode a session really runs in, so Nomo **cannot
  see** a mode switched with Shift+Tab or given with `--mode`: with Auto saved, a session you switch to a
  stricter mode, or one where `agy` can't offer Auto, asks on the computer only; without it saved, one you switch to Auto (or that starts in
  Auto, `agy`'s default since 1.5.7) still sends cards.
- **Your `permissions` rules come first** (`settings.json` in that conversation's Antigravity data dir;
  both CLI and desktop dirs when unclear; read-only), in Antigravity's order Deny > Ask > Allow. Deny
  and ask rules are read **loosely**: a command rule matches when its command appears anywhere as
  something that runs — after `sudo`/`env`/`xargs`/`timeout`/`watch`/`stdbuf`/`nice`/`nohup`, inside
  `sh -c`/`bash -c`/`zsh -c` or `eval`, after `find -exec`, `then` or `!`, as `/bin/rm`, quoted, behind
  `FOO=1`, after `;`/`&&`/`|`, or inside `$(…)`; a `regex:` rule that does not compile matches
  everything. A call a deny rule may match never reaches the phone, and a phone Allow can never override
  it. File paths are normalized (`..`, `.`, repeated `/`) first. Allow rules are read **strictly**: only
  a single plain command (no separators, subshells, quotes or line breaks) whose words start with the
  rule's passes straight through, and never a write into Nomo's checkout or state folder.
- **One exact-retry exception:** after a phone Allow on a shell command, the next call in the same
  conversation and workspace within 90 s whose arguments are identical except the one-line summary and
  the async wait time is answered `auto_approve` once, without a new card. Any other difference gets a
  fresh card, and so does the same command re-sent with `BypassSandbox` switched on: an Allow you gave a
  sandboxed command never runs it outside the sandbox. Never after a Deny; the one-use ticket is a `0600`
  file in the sessions folder.
- **Own commands:** so that `/nomo-status` doesn't put a card on your phone, the approval hook answers
  `auto_approve` — on a paired computer, after the deny rules and a pending Stop — for exactly four
  command lines rebuilt in code from the template the installer writes the skills from (never read from
  the skill files): status (plain and verbose), approvals status and approvals **on**. Byte-for-byte
  match (one trailing newline forgiven; a second line, a `cd`, `&& …` or other quoting goes to the
  phone). Approvals **off**, pair, the pair wait, reset, unpair and the typed pairing code still ask your
  phone: on a paired computer, pairing again first revokes the current pairing.
- **What it reads.** The approval hook: tool name, `CommandLine` or file path, and the model's
  `toolSummary` (sent sealed). Status events: only `conversationId`, the first `workspacePaths` entry,
  `transcriptPath` (its mtime and first line) and `modelName` — never tool arguments. From
  `conversation_summaries.db`: only `title`, `status` and `last_modified_time` of that conversation,
  read-only; the id must be UUID-shaped before it enters the query, and only the two Antigravity data
  dirs are read.
- **Installer.** Owns exactly the `"nomo"` block in `~/.gemini/config/hooks.json` (rewritten whole;
  other blocks untouched; file created as `{}` if absent; refuses a file that is not a JSON object;
  writes through a symlink). Each registered command first checks its script exists and otherwise
  answers on its own (`{}`, or `{"decision":"allow"}` for `PreToolUse`), so a moved or deleted `~/.nomo`
  never blocks a tool. The plugin folder carries a marker file; an unmarked `nomo` folder is someone
  else's and the installer refuses. The `/nomo-*` skills run only Nomo's own local commands and never
  print the pairing link or QR secret. Uninstall deletes only that block and the marked folder.

### Devin hooks

- **The status hook observes only, except to end a turn you interrupted.** It prints nothing — except
  that after you tap **Interrupt**, its next `PostToolUse` prints
  `{"continue":false,"stopReason":"Interrupted from Nomo"}` (the watchdog writes the flag only for an
  interrupt sealed by your paired phone; the next prompt clears it). From each event it reads only
  `session_id`, `prompt_id`, the event and tool names, the first prompt (for the title) and
  `DEVIN_PROJECT_DIR`; from Devin's `sessions.db` only that session's `title`, `model` and
  `working_directory`, read-only (the id must be a plain slug before it enters the query).
- **The approval hook can only defer, approve what you approved, deny what you denied, or pass on your
  answer.** On `PermissionRequest` it sends the tool name and command or file path sealed, and prints
  `{"decision":"approve"}` only for an Allow sealed by your paired phone for that exact request id
  (`{"decision":"block"}` with your note, or "Denied from phone", for a Deny). On `PreToolUse` it holds
  only `ask_user_question`: questions and options go sealed to the phone, and your answer comes back as
  `{"decision":"block","reason":"The user answered from their phone (Nomo): …"}` — Devin has no way to
  take an answer from a hook, so the model reads the decline reason as your answer and the transcript
  shows the question as rejected. A Deny is a block saying you chose not to answer. **Fail-open:**
  unpaired, approvals paused, session not on the phone, offline, expiry, crash or timeout all print
  nothing, leaving Devin's own prompt. If Devin stops waiting (its timeout, Ctrl-C, session end), the
  hook notices its parent shell is gone, withdraws the card and exits.
- **"Always allow (this session)"** is stored only on this computer in
  `~/.config/cc-status/sessions/<session>.devin-allow` and forgotten when the session ends (or Nomo
  retires its quiet row), and every one is deleted by unpair, by reset, and when you pair again. While it exists, and only
  while this computer is paired, a matching request in that session is approved at once, even with
  approvals paused. A shell grant covers the command's name only for a short list of tools whose
  arguments cannot run code (`ls`, `cat`, `head`, `tail`, `wc`, `touch`, `mkdir`, `grep`, `echo`,
  `pwd`, `which`, `file`, `stat`, `du`, `cut`, `tr`, `jq`), typed as the bare name, with no shell
  operators, no glob (`*`, `?`, `[`) and no Devin Desktop `workdir` (`touch` covers `touch b.txt`, not
  `touchy` or `./touch`). Such a grant still lets `cat`, `grep` or `jq` read any file you can read.
  Every other command — shells, interpreters, `git`, `make`, `rg`, build tools, agents, `cp`, `rm`,
  anything with `&&`, `;`, `|`, `$(…)`, backticks or a redirect — is covered only by a grant for that
  exact text: `git status` does not
  cover `git -c core.fsmonitor=… status`, and `touch x && rm -rf ~` still asks. An exact grant re-runs
  that text as-is, in any folder, and does not pin what it runs (`make test` runs whatever the Makefile
  says then). A shell grant never matches a request carrying any key besides the command and `workdir`.
  Nomo's own pair, unpair, reset, disable and uninstall commands, and commands whose text or `workdir`
  names its state folders (`~/.config/cc-status`, `~/.nomo`), are never approved by a grant; quoting
  tricks are normalized, but a glob can still slip past that check in an exact grant's text (a glob
  never gets or uses a name grant). For any other tool it covers that tool for the session.
- **Own commands:** on a paired computer, before any card, Nomo auto-approves exactly three command
  lines, rebuilt in code and matched byte for byte against what the skills run (the plugin's `/nomo:*`
  and the installer's `/nomo-*` forms, with at most Devin Desktop's `workdir` beside them): status,
  approvals status and approvals **on**. One trailing newline is forgiven; any other difference (`&& …`,
  `;`, `|`, a redirect, a second line, another script or path, an extra argument) goes to the phone.
  Approvals **off**, pair, the pair wait, reset, unpair and the typed pairing code still ask your phone:
  on a paired computer, pairing again first revokes the current pairing.
- **Writes.** Devin's own config files are never written by the hooks. The installer writes only its
  entries in the `"hooks"` key and the marked `nomo-*` skills (which run only Nomo's local commands and
  never print the pairing link or QR secret); a same-named skill of yours is left alone. A
  `config.json` with comments is first copied to `config.json.nomo-backup`, then written back without
  them. The plugin registers the same two entries through its `hooks.json`, adds no rules, MCP servers
  or agents, and declares `"platforms": ["local"]`; while the installer's entries are present its copies
  exit without sending anything. Uninstall removes only Nomo's entries and marked skills.
- Devin Desktop's **Restricted Mode** turns hooks off, and Nomo with them.

### Muse Code hooks

- **The status hook observes only.** It prints nothing. From each event it reads `session_id`, `turn_id`,
  `agent_id`, the event and tool name, `cwd`, `model` and the first prompt (for the title). At each prompt it
  runs `muse sessions --json` (3 s at most) to learn whether this session can be attached to. Every `muse`
  Nomo starts runs in Nomo's own state folder, never in your project.
- **A plan that waits for your go-ahead is sent, and no other answer of Muse's.** At the end of a turn Muse gives the
  hook its last message (`last_assistant_message` of `Stop`). Nomo looks only at whether it has the frame of Muse's
  built-in plan skill: the closing line names `` `go` `` and repeats how the message began. Then the whole message goes
  to your phone as the plan, sealed like every plan, and the row needs you. It is also kept in that session's
  record on this computer (`0600`) for as long as the plan waits. Any other message is dropped:
  not stored, sent or logged. Nomo does not open Muse's session log for this. Muse has no
  request to approve here, so the phone has no Approve button: you answer with a message.
- **Muse is asked about only when it needs a person** (macOS and Linux). Muse's `PermissionRequest` hook runs
  before its own Auto-review, so Nomo does not use it there. Its `Notification` hook runs once the dialog is
  on your screen: only then does Nomo attach to that session with Muse's own `muse attach --stdio <session>`,
  read what is pending and send it sealed to your phone. The dialog stays in the terminal; whoever answers
  first wins, and the other side clears. Your phone therefore hears of it a moment after the dialog has
  appeared, and an answer you give in the terminal meanwhile never reaches it. Nomo stays attached only while a request is open, also one your
  phone did not get (paused, a free pairing), so that the row stops saying "needs you" when you have
  answered. It leaves when nothing is pending or your Muse has quit, and it asks Muse not to send the
  conversation (`excludeItems`). If it cannot attach, the row says "needs you" and nothing else happens.
- **An answer reaches only the request on the card.** It must be sealed by your paired phone for that exact
  card, and goes back with Muse's own ids for that request and that part of the command. Nomo picks only
  among the choices Muse offered: Allow (this once), Deny with your note, or Always allow. A command with
  several parts asks once: the first card says "All 3 parts", and its Allow answers every part while the
  command is unchanged. When Muse is already past the first one, the card says which are left ("Parts 2–3 of
  3"). If the request changes, its card is withdrawn and a new one goes up. A multiple-choice answer that can
  be read two ways (labels with commas) is not sent.
- **Always allow is Muse's own rule**, which **Muse** saves for this project on this computer (remove it in
  Muse). It is there only when Muse says itself what it would save and for which folder, and the card shows
  exactly that; a rule that also lets its commands run outside Muse's sandbox says so on the card, in a field of
  its own. Just before choosing it Nomo asks Muse once more, and saves nothing if the rule is no longer the one the
  card named. It is never there for a program that runs whatever it is given (a shell, an interpreter, `env`, `sudo`,
  `find`, `watch`, `npx`, `npm exec` and the like) or for Nomo itself. Outside the sandbox it is there only for
  `touch`, `mkdir`, `ls`, `pwd`, `stat`, `wc`, `du` and `df`, by that bare name: `make`, `npm test` or a script would
  run what Muse can edit in your project. There Muse asks about the command as a whole, so it must also be one
  simple command, with no redirect, pipe, substitution or second command. Every other command outside the sandbox has Allow for this once.
- **The card shows the thing itself, alone.** The command, the change, the target, or for a tool Nomo does not
  know all its arguments: nothing else stands in that place, and the headline is the command's first line or
  the target, never Muse's own description. What Muse says about the request (a protected
  file, its reviewer's reason, the subagent or page it comes from, another folder, its own description) and the
  call's other arguments are sealed as fields of their own, and the app writes their labels, so no argument can
  pass for a warning or for the command. When a path leads somewhere else through a link, the card says where (a
  project folder that is itself a link is not somewhere else).
  When a card is full the arguments give way first, then what Muse says, and the command last; whatever is cut
  or left out is counted. What says that the request reaches further than it looks always stays: a protected
  file, a command that asks to leave Muse's sandbox, the real file, another folder. A tool that merely has the
  name of one of Nomo's cards says "(tool)". Everything read from Muse is untrusted: counts and ids are capped,
  and characters that hide, turn text around or look like other letters in a name are written out (`⟨U+202E⟩`).
- **No card when nobody could judge it**: no tool name, arguments Nomo cannot read, nothing to show, a kind of
  request Nomo does not know, or Computer Use's takeover. The row says it needs you, and the terminal asks.
  When Nomo could not find the session's process (usual on Windows), a row that still waits for you is finished after
  30 quiet minutes, like a working one.
- **Messages and Interrupt** (watchdog) use the same short connection, apart from other phone commands, so a
  Muse that does not answer delays none of them. A message becomes your message in that session, at once or
  not at all, and is sent at most once. Several for one session wait for each other. An Interrupt refuses
  the ones you sent before it that still wait, and goes ahead of later ones. At most 16 wait or run at once; an
  Interrupt always gets in. One whose turn comes more than 2 minutes after you sent it, or after this computer was paired
  with another phone, is refused. If Muse does not confirm it within 5 seconds, Nomo cannot know whether
  it arrived: it is neither sent again nor called refused. Nomo first checks that the session is running:
  attaching to one that is not would start a copy of it.
- **On Windows the `PermissionRequest` hook is held instead**, because a session cannot be attached to there.
  It can only print Muse's allow, deny or deny with your note, and has no Always allow, questions, messages or Interrupt. It waits
  **under 5 minutes** (275 seconds). Meanwhile Muse shows "Waiting for your phone. Esc stops this turn." and no dialog of
  its own, and it also asks about requests Auto-review would have approved. **Fail-open:** unpaired, paused, a
  free pairing, offline, expiry, crash or timeout print nothing, and Muse asks as usual. If the time is over or
  Muse stops waiting (Esc, session end), the card clears.
- **What is logged.** In the local trace logs: the session and command ids, what became of a request or
  message, and a short word for an error. Never a command, an argument, a question, an answer, a note, a
  message or Muse's error text.
- **An older app never sees Muse.** An app before 2.5.10 would draw a Muse session as Claude Code, so nothing
  about it is sent or held until your paired app has said, in a sealed command, that it can draw Muse. Until
  then, and on a free pairing, the session is only kept on this computer (`sessions-waiting/`), and "coding
  now" counts `muse` among the agents at work, as it does for every other agent. Once the app says so, a
  session that is running appears at once. Such a row follows the usual clocks: after 30 minutes without an
  event it no longer counts, after 75 it is deleted, and at once when its session ends. (Going back to an older app afterwards is not noticed: pair again to
  start over.)
- **Writes.** The installer writes only its entries under `"hooks"` in Muse's `settings.json`, atomically,
  and leaves every other key and other tools' hooks alone (Contributor mode and `managed_hooks_path`
  included). Uninstall removes only those entries.

### Runtime and launch

- **Hooks start the engine directly.** Each hook line picks `plugin/bin/nomo-darwin` (one universal file
  for Apple silicon and Intel) or `nomo-linux-x86_64` / `nomo-linux-aarch64`, using shell built-ins only, and
  runs it. If that copy is gone (an update deleted a folder a long-running agent still names), the line
  falls back to the copy's `run.sh`, then to the version-stable hook shim. If there is no engine for your
  system, hooks stay silent and the commands say so. On Windows, Claude Code starts `bin/nomo-hook.exe`, the
  engine itself, with no shell ([Claude Code hooks](#claude-code-hooks), [Windows](#windows)).
- **No JavaScript runtime for hooks.** Claude Code, Codex, Cursor, Devin, Antigravity and Muse Code hooks need no
  bun or node. OpenCode's plugin runs inside OpenCode and talks to the engine over a pipe.
- **Your project's files are never loaded or run.** Hooks run with your project as working folder. The
  engine reads no config from it, and the working folder is left alone. Every program the engine runs
  (`codex`, `osascript`, `herdr`, `git`, `agy`, `muse`, `xdg-open`, and the agents and `git` that `nomo setup`
  runs) is looked up only in the absolute folders of your `PATH`, then in the usual install folders, which
  are the system's or your own (macOS and Linux: `~/.local/bin`, `~/.bun/bin`, `~/.npm-global/bin`,
  `/opt/homebrew/bin`, `/usr/local/bin`; Windows: `%USERPROFILE%\.local\bin`, `%USERPROFILE%\.bun\bin`,
  `%LOCALAPPDATA%\agy\bin`, `%APPDATA%\npm`), never through an empty or relative entry, so a program planted
  in a repository is never started. The install folders are there for an app started from Finder or the
  Start menu, or an installer, whose `PATH` is minimal. The watchdog also moves into its own state folder the
  moment it starts.
- **Only installed copies run.** The version-stable hook shim runs the copy that last ran, or the newest
  installed copy in the Claude Code / Codex plugin cache — never code from a marketplace you added but
  did not install. The engine keeps the shim and its stamp current on each start, writing only when
  something changed. A developer's build never touches them.
- **Runtime floor.** The `nomo-ai` bootstrap and OpenCode still run on bun or node. bun before 1.4.4 and
  Node.js 22 before 22.23.4 are affected by CVE-2026-111497 (brotli decompression), and the installer prints
  a warning naming the runtime and how to upgrade.
- **How the engine is built and checked.**
  - CI builds the release files from the release commit only, with every builder path stripped from the
    binary; a check refuses any file that still carries `/Users/` or `/home/`.
  - The macOS file is signed (Developer ID, hardened runtime, no entitlements) and notarised. Nothing asks
    Gatekeeper about files that arrive by git, so the signature protects you when you, or CI, check it.
  - The Linux files are static (musl) and unsigned; `SHA256SUMS` sits beside them. It shows a copy is
    intact, not that it is genuine: compare it with the one at the release tag on GitHub.
  - [`RELEASE.md`](RELEASE.md#one-time-setup-owner) requires the signing keys to live only in a protected
    CI environment (owner approval, `release/*` only), which a pull request (from a fork or not) can never
    reach, and `main` to be protected by a ruleset with no bypass.
  - CI's `shipped-binaries` check refuses a `main` whose binaries were built from another source than the
    one beside them, that ships any other file in `plugin/bin`, or whose macOS file is not signed by the
    expected team with the hardened runtime.
  - Check a copy yourself: [below](#check-the-engine-yourself).
- **LAN listener.** Plain HTTP on the local network; the `K_lan` seal is the security boundary. Every
  rejection is an empty `400` so a prober cannot tell wrong key from stale timestamp from "no pairing
  here" (an unpaired listener still does the decryption work, so even its timing matches); requests carry
  a timestamp and nonce, body size is capped, and commands are still validated (allow-list, freshness,
  replay dedupe) exactly as on the relay path.
  - **Local peers only.** A connection is accepted only from this computer, a private or link-local
    address (home Wi-Fi, a phone hotspot, a cable), the shared `100.64.0.0/10` range (some carrier
    hotspots and overlay VPNs), or a network this computer is attached to; anything that can only be
    coming from the internet is closed unread. A phone the listener refuses still works over the relay.
  - **Bounded.** At most 64 connections from the network (8 per address) and 64 from this computer, each
    closed after any rejected request. When one of those budgets is full, the oldest connection there that
    has never carried a correctly sealed request makes room for the newcomer, so a stranger who cannot
    seal a request can only push out other such connections, never the phone's or an approval's. A budget
    full of sealed connections refuses the newcomer before a byte is read. A request's headers may use at
    most 16 KB before anything is checked.
  - **Replay window.** Each request nonce is remembered until the request could no longer pass the
    freshness check; when the window is full a new request is refused, never an old nonce forgotten.
    That window starts empty when the watchdog restarts (not when pairing pauses and resumes with the
    same key: the key keeps its window), but a phone command's own sealed nonce is kept
    on disk until the command is too old to run (saved before the command acts), so a command recorded
    off the Wi-Fi or re-sent by the relay never runs twice, even right after a restart.
  - **Quiet trace.** At most 20 rejection lines a minute go to the local trace, then one summary line,
    and every trace file is emptied once it passes 256 KB, so nothing on the network can fill your disk.

#### Check the engine yourself

`status` prints the file it runs on, its version and the first 12 hex digits of its SHA-256:

```
Engine        /Users/you/.claude/plugins/cache/nomo/nomo-cc/2.5.5/bin/nomo-darwin 2.5.5 (sha256 3f9a1c0e7b2d…)
```

To check the whole copy, go to that `bin/` folder and compare the files with the `SHA256SUMS` the release
workflow committed beside them:

```sh
cd /Users/you/.claude/plugins/cache/nomo/nomo-cc/2.5.5/bin   # the folder status printed
shasum -a 256 -c SHA256SUMS                                     # Linux: sha256sum -c SHA256SUMS
```

That proves the files match the list next to them, which catches a corrupted copy. It does not prove they
are genuine: the list came with them. To tie the list to the release, compare it with
`plugin/bin/SHA256SUMS` at the release tag on GitHub (`https://github.com/KarrixLee/nomo/blob/v<version>/plugin/bin/SHA256SUMS`).
On macOS, also check the signature (Gatekeeper never does for files that arrive by git):

```sh
codesign --verify --strict --verbose=2 nomo-darwin           # "valid on disk", "satisfies its Designated Requirement"
codesign -dv --verbose=4 nomo-darwin 2>&1 | grep -E '^(Identifier|TeamIdentifier|CodeDirectory)'
```

The identifier is `gg.nomo.engine` and the flags include `runtime` (hardened runtime). The Linux files are
not signed: the checksums are their check. For Windows, see [below](#check-a-windows-file).

## Windows

Windows 10 and 11 (x86_64), plugin 2.5.8. What works there is under [Install](#install); how to set it up,
the tray icon included, is at [docs.nomo.gg/setup/windows](https://docs.nomo.gg/setup/windows). This
section is what runs and how it is kept safe.

- **Two programs, per user.** `nomo.exe` (the engine: the helper, the commands) and `nomo-desktop.exe`
  (the Nomo app) live in `%LOCALAPPDATA%\Programs\Nomo`. No administrator rights, no service, no
  driver. From an Administrator terminal the installer refuses before changing anything, with the
  exceptions under [Installer](#installer-nomo-setup). Claude Code's hooks run `bin/nomo-hook.exe`, the
  same engine, with no shell ([Claude Code hooks](#claude-code-hooks)). Nothing Nomo starts goes through
  `cmd.exe` or PowerShell.
- **The LAN listener and Windows Firewall.** The helper opens its LAN socket (`0.0.0.0`, the same sealed
  `POST /v1/lan` as on the Mac, with the same guards) only on the first sweep with a completed Nomo
  Pro pairing, never while unpaired, mid-pairing or free, at most once per start, and only as the installed
  engine (`%LOCALAPPDATA%\Programs\Nomo\nomo.exe`): a helper started from the plugin's own versioned
  file stays off the network (`nomo status` says so) and the phone uses the relay. That bind is when Windows
  Defender Firewall asks whether to allow **Nomo engine** (`nomo.exe`), so it comes a few seconds after the QR is scanned, and
  the pairing page says to tick Private networks only. Nomo adds no firewall rule itself (no `netsh`, no
  administrator), reads none, and never asks again: whatever the answer, Windows keeps a rule for the program's
  path, which updates never change. Declined or blocked, the phone uses the relay. The addresses the phone is
  told (sealed, [LAN fast path](#lan-fast-path)) come from the adapters Windows lists as up, without loopback
  and without adapters that have no hardware address (VPN tunnels).
- **Paths on another computer.** Before you have answered, Nomo looks a file up for its card: what a Write
  replaces, and where a path in a Muse Code request really leads. On Windows, looking at a path that starts with two
  slashes (`\\server\share`) connects to that computer and may offer it your sign-in proof, so Nomo never looks
  one up, and never follows a link that leads to one: a Write there has no diff, and a Muse Code card always names the
  place (plugin 2.5.10). The same holds for the branch name on a session's row: a project's `.git` file can name such a
  path, so the row then shows no branch, and neither does a project that is itself opened from `\\server\share` or
  `\\wsl.localhost` (a mapped drive letter is fine). `opencode-update` refuses a project's plugin stub that names one.
- **State folder privacy.** Windows has no `0600`/`0700` modes. Nomo changes no access list either: it
  relies on the one Windows already gives your user folder (your account, SYSTEM and the Administrators
  group). It uses the state folder only inside your user folder, and only when no folder on the way is a
  symbolic link, a junction or any other reparse point. Every file there is opened as itself, never
  through a link ([State folder guard](#files-on-your-computer)).
- **The sign-in entry.** While paired, the Nomo app writes one value, `Nomo`, under
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, in-process (no `reg.exe`). Its data is the quoted
  path of `nomo-desktop.exe` and nothing else. Windows keeps the on/off switch for it apart, under
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run`. Turn it off in Task
  Manager (Startup apps on Windows 11, Startup on Windows 10) or in Settings > Apps > Startup, and Nomo never
  switches it back on. Nomo writes that switch only to put an item back switched off, after an unpair or
  uninstall had removed it while you had it off; uninstall deletes it along with the value. Turning
  "Start with Windows" off in the tray menu removes the value and closes the Nomo app. Unpairing and
  `npx nomo-ai uninstall` remove the value too. Details: [How it works](#how-it-works) (the Nomo app
  part of "Liveness watchdog").
- **The Nomo app and its tray icon.** It keeps the helper running while paired and shows a tray
  icon with the same menu as the macOS menu bar icon (link status, usage and approvals switches, pair and
  unpair, reset, "Start with Windows", help). No window, no web view, no taskbar button. Every action
  (pair, unpair, reset, usage, approvals) is also a command and writes the same files. Quit closes Nomo
  Desktop only and keeps the pairing.
- **Self-update** (`npx nomo-ai update`, NOM-368). The Nomo app updates itself only from a file signed by
  the owner's key (ECDSA P-256). The public keys are compiled into
  [`engine/src/desktop/update_keys.rs`](engine/src/desktop/update_keys.rs) (`MAIN_KEY`, `BACKUP_KEY`).
  The owner's main key is in since 2.5.8; the backup slot is empty (all zeros, which verifies nothing). A
  build with an all-zero main key has self-update off: `npx nomo-ai update` says self-update is not set up
  yet and makes no network call. With the key, the Nomo app checks 5 to 30 minutes after it
  starts, then about once a day, only while no session is busy. It fetches the signed file from
  `nomo.gg`, then `raw.githubusercontent.com`, follows no redirect, and checks the signature before
  reading the file. It refuses an older signed file than one it already verified. Each program it offers
  is installed only after its size and SHA-256 match the signed ones. The requests carry no Nomo header,
  id or pairing data ([Network](#network)). To stop the automatic checks: `npx nomo-ai update --off`
  (`--on` undoes it), or set `NOMO_DISABLE_AUTOUPDATE=1` (read from the next sign-in). Running
  `npx nomo-ai update` by hand still works. Signing steps: [`RELEASE.md`](RELEASE.md#self-update-keys).
- **Unsigned for now** (NOM-329). The two `.exe` files carry no Authenticode signature yet; a code-signing
  certificate comes later. `npx nomo-ai` downloads them with Node (or Windows' own curl), so they carry no
  "downloaded from the internet" mark and SmartScreen usually stays quiet. Defender, another antivirus or
  Smart App Control may still flag or block a new unsigned program. The installer downloaded from
  [nomo.gg/download](https://nomo.gg/download) does carry that mark, so SmartScreen shows "Windows protected
  your PC": choose More info, then Run anyway. Check the files as below; never turn
  your antivirus off for Nomo.
- **WSL.** A plugin inside WSL is the Linux plugin and pairs as its own computer.

### Check a Windows file

The bootstrap only runs the files whose SHA-256 matches the `SHA256SUMS` in the npm package
([Installer](#installer-nomo-setup)). To check them yourself, in PowerShell:

```powershell
cd "$env:LOCALAPPDATA\Programs\Nomo"
Get-FileHash nomo.exe, nomo-desktop.exe -Algorithm SHA256
```

Compare the hashes with `plugin/bin/SHA256SUMS` at the release tag on GitHub
(`https://github.com/KarrixLee/nomo/blob/v<version>/plugin/bin/SHA256SUMS`): `nomo.exe` is
`nomo-windows-x86_64.exe` there, `nomo-desktop.exe` is `nomo-desktop-windows-x86_64.exe`. The `Engine`
line of `npx nomo-ai status` shows the installed `<version>`.

That ties the files to the list, not the list to the build. To check that GitHub's release workflow built
a file from the release branch, verify its build provenance attestation with the GitHub CLI (signed in):

```sh
gh attestation verify nomo.exe --repo KarrixLee/nomo \
  --cert-identity https://github.com/KarrixLee/nomo/.github/workflows/release.yml@refs/heads/release/<version> \
  --source-ref refs/heads/release/<version> --deny-self-hosted-runners
```

The same command checks `nomo-desktop.exe`, Claude Code's `bin/nomo-hook.exe` (a copy of the engine) and
the macOS and Linux engines. `--cert-identity` names the exact workflow file and branch. A file the
workflow did not build has no attestation, and the command fails.

## How it works

Every integration runs from one shared `plugin/` directory: a **Claude Code plugin**
(`nomo-cc`), a **native Codex plugin** (`nomo`), an **OpenCode plugin module**, and hooks merged into
**Cursor**, **Antigravity**, **Devin** and **Muse Code** config (Devin can also use a native plugin). The hooks,
watchdog and commands are one compiled program, `plugin/bin/nomo-<platform>`, whose first argument names
the job (`nomo cc-status`, `nomo pair`, …); OpenCode loads one resident `.js` bundle that talks to it.
**Zero npm dependencies.**

- **Pairing.** `pair` writes a themed local page with a QR and one-time code, derives the key as in
  [Architecture](#architecture), and writes `~/.config/cc-status/config.json` (`0600`). Every agent
  reads that same file, so one pairing covers them all and an unpaired hook is a no-op.
- **Hook.** Each lifecycle event plans a v2 op (`start` / `update` / `done` / `end` with a `working` /
  `needsAttention` / `done` status) and seals the payload. It then writes the sealed envelope to
  `outbox/` (one `0600` file, written atomically) and exits, so the agent never waits on the network;
  the watchdog uploads it to the relay, which pushes via APNs. When no watchdog of 2.5.4 or newer is
  confirmed running, a file in the outbox is older than 15 s, the write fails, or `no-outbox` exists,
  the hook POSTs directly instead, as before. A POST that gets no answer marks the record
  `updatePending`. Every agent's upload, direct or through the outbox, counts the relay's "pairing
  gone" answers the same way: two in a row (404/410) remove the local pairing. Since 2.5.4 that
  includes Cursor, Devin and Antigravity, which used to ignore them, and each answer counts only
  toward the pairing its request was sent for, so a late answer for a removed pairing can never
  remove the next one. Approval holds still wait for the
  phone.
- **Outbox file safety.** The outbox is used only when `outbox/` and `outbox-locks/` are real folders
  (not links) owned by the user the hook or watchdog runs as; if not, hooks upload directly and the
  watchdog never touches the outbox. (A state folder that fails the same check is not used at all: see
  [State folder guard](#files-on-your-computer).) Outbox files are opened without following links and read only when they are
  regular files: an event file is at most 64 KB, may carry only the envelope's own fields and a plain
  version string, and is otherwise deleted unsent; only the known reasons in `outbox-fallbacks` are
  counted, from its first 16 KB. The watchdog deletes only the outbox and lock files it writes itself.
- **Liveness watchdog.** Closing a terminal kills the agent with no end event. Each event records
  `sessions/<id>.json` with the agent's pid; one detached `nomo cc-watchdog` polls every 5 s and POSTs a
  corrective `end` once that pid is dead (Codex interrupts are read from the rollout transcript). It
  uploads the hooks' outbox files about 25 ms after they appear, on one kept-open connection with a 5 s
  timeout, oldest first per session; a plain "still working" update is skipped when a newer one is
  already waiting, and a "needs you", start, finish or end is never skipped. The uploads carry the
  hook's own headers, never the watchdog's. It re-sends `updatePending` records with a 5 s timeout, backing off 5 s → 60 s after a failure and holding
  back while an approval hold is live. With no sessions it lingers, while paired, up to 30 min
  (`IDLE_GRACE_MS`), and the next hook re-spawns it. While **the Nomo app** runs (plugin 2.5.8; the
  companion program next to `nomo`, `nomo-desktop`), a paired watchdog does not idle-exit, and the Nomo app
  starts it again if it stops. It learns that from OS file locks only: the Nomo app holds `companion.lock`
  for as long as it runs, the watchdog holds `watchdog.lock`, and the OS releases either one however the
  process ends. No polling timer, socket or network call is involved: it sleeps on those locks and on the
  state folder's change notifications. Quitting the Nomo app never stops, signals or unpairs the watchdog: it
  goes back to stopping when idle. Unpaired, the Nomo app starts nothing. A watchdog the Nomo app started
  runs in the login session's environment (its `watchdog.pid` ends in `desktop`), so the next hook replaces
  it once with one started in the hook's own environment; no environment is copied or written to disk.
  `reset` holds `reset.lock` while it runs, and the Nomo app starts no watchdog until it is let go.
  **On Windows** the Nomo app is what starts the watchdog, since no hook does yet. It lives with its own
  copy of `nomo.exe` in `%LOCALAPPDATA%\Programs\Nomo` (per user, no administrator rights). The
  watchdog runs from that copy whenever its `build-stamp` file names the same build, so the plugin folder's
  file is not kept in use: Windows cannot replace a running program, so an update renames the running copy
  aside, puts the new one in its place and deletes old copies once nothing runs them. While paired, the
  Nomo app adds itself to start at sign-in with a `Nomo` value under
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, written by the Nomo app itself (no `reg.exe`, no
  script): its data is the quoted path of `nomo-desktop.exe` and nothing else, and the Nomo app starts
  `nomo.exe` directly, never through `cmd.exe` or PowerShell. If you turn it off in Task Manager or in
  Settings > Apps > Startup (or delete it), it is never added again, not even after you pair again, unless
  you run `reset`. Once unpaired, the Nomo app removes the value, so after you turned it off and unpaired,
  Startup apps no longer lists it: run `reset` (it starts the Nomo app when none runs and this computer is
  paired) and the Nomo app adds it back, with the on/off switch you left
  in Task Manager (Windows keeps that switch apart from the value; if another tool deleted the switch too,
  the item comes back on).
  **On macOS** the Nomo app starts at login through Apple's `SMAppService` (macOS 13 or later), so System
  Settings > General > Login Items ("Login Items & Extensions" from macOS 15) lists it as "Nomo";
  there is no LaunchAgent file anywhere. Only
  the copy inside an installed `Nomo.app` adds it: never one opened straight from the disk image or
  from a translocated copy (a downloaded app macOS runs from a temporary place until you move it), and
  never on macOS 12. The rule is the same as on Windows: on while paired, unless you turned it off. If you
  switch it off in Login Items, the menu says "turned off in System Settings" and Nomo never switches it
  back on, not after an update and not after you pair again; switch it on there again. Unpairing removes it
  from Login Items; once it is no longer listed there, the menu shows plain off and ticking it adds it back.
  If macOS asks you to allow it first, the menu says where. If it was still waiting for your OK when you
  unpaired, it is not added again by itself (macOS reports "allowed, then switched off" the same way); tick
  it in the menu.
  **Mac self-update** (NOM-341). `Nomo.app` updates itself through the same signed file and keys as
  Windows, from `update/v1/macos-universal.signed`. The app's
  zip comes from the release tag on GitHub (the one download that follows a redirect, and only over HTTPS to
  GitHub's own hosts), installed only when its size and SHA-256 match the signed ones. The app inside must
  pass `codesign --verify --strict` as a Developer ID app of team `H79Y35YW74` with the identifier
  `gg.nomo.desktop` and Gatekeeper's `spctl --assess` (notarised), its `nomo` must have the signed engine hash,
  and that `nomo --version` must print the signed version. Then the whole bundle is swapped in one step: the
  new one is unpacked beside the old one (a `.Nomo.app.<pid>.tmp` folder) and the two trade places
  (`renameatx_np` with `RENAME_SWAP`), so the path always holds a whole app; nothing inside a signed bundle is
  edited. The Nomo app opens again on it and the old one hands over; if the new one does not come up, it is
  stopped, the old app goes back and opens again. The login item stays (same path, identifier and team). If
  this account cannot change the app where it is (a folder like `/Applications` that a standard account cannot
  write, or an app another account installed), or the bundle there is not the Nomo app, Nomo never asks for an
  administrator password: nothing is downloaded, and the menu shows "Update available", which opens
  `https://nomo.gg/download/mac`.
  Both programs start with no console window. A watchdog is asked to stop through `watchdog.stop`, an older
  Nomo app through `companion.stop`, and either is stopped hard only if it is still running 5 s later.
  The Nomo app shows a menu bar icon on macOS and a tray icon on Windows (no Dock or taskbar button, no
  window, no web view), with one menu, the same code on both: the link status, usage and approvals
  switches, pair and unpair, reset, start at login ("Start with Windows") and help. Every item is also a
  command (`pair`, `unpair`, `reset`, `usage`, your agent's approvals command), and the menu writes the
  same files they do; the commands it starts run with no console window. Quit closes the icon and Nomo
  Desktop only; the watchdog goes back to stopping when idle. On Windows, turning "Start with Windows" off
  removes the `Run` value and closes the Nomo app too. If you turned it off in Task Manager, the menu says
  "turned off in Windows Settings" and Nomo never switches it back on; a `Run` value deleted some other way
  (regedit, a cleaner) reads plain off, and ticking it adds it back (Task Manager's own switch still
  applies). A copy running outside the install folder has no "Start with Windows" item. Windows 11 puts a new tray icon among
  the hidden icons, and no program can promote it (Nomo never writes the undocumented `IsPromoted` value):
  click ^ by the clock, or turn it on in Settings > Personalization > Taskbar > Other system tray icons.
  The icon's two `.ico` files are copied into the state folder (`tray-connected.ico`,
  `tray-disconnected.ico`), because Windows picks the frame for the screen's scaling only from a file.
- <a id="lan-fast-path"></a>**LAN fast path.** When the phone is on the same network, the watchdog hosts
  a small HTTP listener so commands and answers arrive in <200 ms instead of riding the next relay
  response (~5–12 s). It is strictly additive: the relay leg runs in parallel and stays canonical, so
  any LAN failure means "the relay wins", never a lost command. Off by default; turned on in the app.

State lives under `~/.config/cc-status/`. `NOMO_WORKER_URL` at pair time points a developer's build
(`tools/dev-bin.sh`) at a staging Worker; a release build always pairs with `https://api.nomo.gg`.

### Claude Code integration

Hooks: `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Notification`,
`PermissionRequest`, `Stop`, `SessionEnd`, `StopFailure`, `PostToolUseFailure`, `PreCompact`,
`PostCompact`, `Elicitation`, `ElicitationResult`, and on Claude Code **≥ 2.1.335** `Interrupt` — wired by
the plugin. `Interrupt` tells the phone about an Esc at once and shows the turn as Interrupted; without it
(older versions) the watchdog finds the Esc in the transcript a little later and shows the same. It sits in its
own file, `plugin/hooks/interrupt-hooks.json`, because older versions reject a whole hooks file over one
event name they do not know. `StopFailure` shows the turn as Failed; its error code adds "Limit reached" or
"Sign in again", our own words, sealed like the rest: the agent's error text is never read into a frame.
When Claude Code's own wait for a limit is over, its `Notification` shows the row working again, or asks for
Enter on the computer. Claude Code auto-updates
third-party marketplaces only when their `autoUpdate` flag is on (off by default), so
`claude plugin update nomo-cc@nomo` is what moves an install.

### Codex integration

Codex **≥ 0.142** native plugin `nomo`, sharing `plugin/` with the Claude manifest. Hooks:
`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`, `Stop`,
`SessionEnd`, `PreCompact`, `PostCompact`, `Interrupt` (an Esc shows as Interrupted; the watchdog finds
one no hook told about in the session file). A request that fails fires no hook, so the watchdog
reads the end of the session file and closes the row as Failed, with "Limit reached" (and the reset time when
the file has one) or "Sign in again"; it reads the error's code, never its text. In a turn Codex reviews
by itself ("Approve for me") every frame says so (`approvals: "auto"`), from the turn's first tool call on:
most prompts then never reach the phone, but questions and MCP tools still do. Its blob is tagged
`agent: "codex"` inside the seal. `request_user_input` questions need the Codex task and the Nomo watchdog
to share one app-server process. Codex has no plugin update verb: with a `local` marketplace (`source_type` in
`~/.codex/config.toml`, the common case) Codex reads the plugin live from the path; with `git`,
`codex plugin marketplace upgrade <marketplace>` refreshes the snapshot.

### OpenCode integration

- No marketplace, no hooks: OpenCode auto-discovers `{plugin,plugins}/*.{ts,js}`, so
  `nomo setup opencode-install` writes `~/.config/opencode/plugins/nomo.js` — a one-line stub **re-exporting**
  `<checkout>/plugin/dist/opencode.js` (so the bundle finds its own checkout's `scripts/run.sh`) — and
  the six `commands/nomo-*.md` with the plugin path baked in. `--project` targets `./.opencode/`.
- The plugin runs inside OpenCode's process and carries **no engine**: no pairing key, no sealing, no
  relay requests, no writes under `~/.config/cc-status`. It starts one `opencode-bridge` child per OpenCode
  server — its root's `bin/nomo-<platform>`, directly (`scripts/run.sh` only for a root without one) — and
  talks JSON lines to it over that child's stdin/stdout — a pipe, no
  socket or port. The child does all of that work (the same engine as the hooks) and exits when its stdin
  closes, i.e. with OpenCode; if it dies, the plugin starts it again on the next event, and a phone
  approval that was waiting falls back to OpenCode's own prompt.
- Deliberately **no npm-resolved plugin**: OpenCode's `Npm.add` short-circuits on an existing cache
  directory, so a package spec resolves `@latest` once and never updates. The **checkout is the
  version**, which is why the installer needs a durable `~/.nomo` clone rather than a `bunx` cache.
- `/nomo-update` reads its checkout back out of the stub, fetches, reads the target version with
  `git show <upstream>:plugin/.claude-plugin/plugin.json` (nothing checked out), and only if behind
  fast-forwards and re-runs the installer. It refuses on a `--ref` pin (detached), a dirty tree, no
  upstream, diverged history, unreachable remote, or a moved stub.
- Plugins are imported once at server start (no hot reload), and the plugin reads the pairing then — so
  pairing from inside OpenCode needs a restart. The blob is tagged `agent: "opencode"`. Todo lists ride
  along as plan detail. "Open on Mac" works for the desktop app only (`opencodeLocateTuiPid` walks the
  server's ancestry for `/OpenCode.app/Contents/MacOS/`). Auto vs. manual approval mode is TUI state
  that never crosses HTTP, so it is not shown. With `OPENCODE_EXPERIMENTAL_PLAN_MODE` off a plan turn
  shows only "Planning"; with it on, `plan_exit` arrives as a normal question. Liveness is the OpenCode
  server process. `opencode --pure` starts without external plugins.
- **2.x:** events come from `ctx.event.subscribe` and are translated into the 1.x shapes the plugin
  already handles (`src/opencode/v2.ts`), so the phone sees the same records either way. The stream is
  server-wide, so events for other folders are dropped. By default 2.x runs plugins in its background
  service, not the TUI, so the row's liveness is that service: closing the TUI leaves a finished row,
  ended when the service stops. A row waiting on a question or a permission the phone cannot answer is
  closed (`end`, no "finished" alert) about 10–20 s after the last OpenCode window detaches from that
  service (or from a plain `opencode serve`): the plugin counts the connections into the server's own
  listening port (`lsof`), since 2.x has no client-presence event. OpenCode keeps the prompt pending; answer
  it in a reopened window and the row comes back. An Allow/Deny card on the phone is never closed this
  way, and a running turn is left alone. A background subagent can still be running after the parent's
  turn shows done; the done frame counts them (`bgAgents`). Other 2.x states ride sealed too: a retry's
  next attempt time and whether it is rate limiting (`retryAt`, `retryReason`), compaction (`phase`), and
  a failed or interrupted turn (`outcome`, and for a used-up limit or a refused sign-in `stopCode` with the
  time the limit resets, `resetAt`); see
  [docs/opencode-2x-remote-contract.md](docs/opencode-2x-remote-contract.md). 2.x only produces todos when its `todo` flag is on (`OPENCODE_FLAGS=todo` or
  `experimental.todo: true`).

### Cursor integration

- One user-level `hooks.json` serves both the desktop app and `cursor-agent`. Events: `sessionStart`,
  `beforeSubmitPrompt`, `postToolUse`, `postToolUseFailure`, `afterShellExecution`, `afterFileEdit`,
  `stop`, `sessionEnd`. Commands are Cursor skills (`~/.cursor/skills/nomo-*/SKILL.md`).
- Status-only by default: no `locateTuiPid` seam, so a session is *working* or *done*. With phone
  approvals on (`bunx nomo-ai --cursor --approvals on`), a held shell command shows as waiting for approval and settles back to
  working after the answer. Cursor's questions fire no hook and stay on the computer.
- A row starts at `beforeSubmitPrompt`, and only a new prompt reopens a stopped turn.
- The title is Cursor's own chat name, one field read read-only with the system `sqlite3` from the
  desktop app's state database; until then, and for `cursor-agent` chats, the first prompt.
- A turn with no `stop` is marked done after 30 quiet minutes; a finished row retires after a little
  over an hour and returns to working on new activity.
- Updating is a `git pull --ff-only` of `~/.nomo` plus a re-run of `nomo setup cursor-install` (the app's copy: an app update refreshes it).

### Antigravity integration

- `~/.gemini/config/hooks.json` serves both the desktop app and the `agy` CLI. Status events
  `SessionStart`, `PreInvocation`, `PostInvocation`, `Stop`, `PostToolUse` run
  `antigravity-hook.sh <Event>` (10 s timeout); `PreToolUse` runs `antigravity-approve.sh` (24 h). The
  plugin in `~/.gemini/config/plugins/nomo` carries only skills — plugin-packaged hooks reach only the
  CLI. An imported `nomo-cc` would report every session twice; the installer says so but never removes
  it.
- A row starts at `PreInvocation`. `PreInvocation`, `PostInvocation` and `PostToolUse` keep it working
  (throttled); `Stop` marks it done. A turn that ends with no event is settled by the watchdog once the
  hook's parent process is gone and Antigravity's conversation index shows the run idle after the last
  event; the 30-minute reap is the last resort.
- **Interrupt** stamps a one-shot flag for that conversation (needs the local link); the next
  `PostInvocation` ends the turn after the current model call or tool. Flags unused within an hour, or
  left when the turn ended on its own, are dropped; Antigravity's flags are separate from Claude
  Code's.
- **Reply** (up to 4,000 characters, sealed, over LAN and relay) is queued per conversation and handed
  over at the next `PreInvocation`; a message arriving during the last step makes that turn's `Stop`
  continue once. The phone shows *Queued* then *Delivered* and can cancel until then. A finished,
  exited `agy` conversation is resumed with `agy --conversation <id> --print=…`; an `agy` still open
  keeps the message for your next turn; a finished desktop conversation continues only on the Mac. An
  Interrupt always wins.
- Approval outcomes: Allow → `auto_approve`; Deny → `deny` with your note; everything else → `allow`
  ("no opinion"). "Always allow" is not offered. If Antigravity cancels the hook mid-hold, the card is
  withdrawn within seconds and the row returns to working.
- The title is `title` from `conversation_summaries.db` in `~/.gemini/antigravity` (desktop) or
  `~/.gemini/antigravity-cli` (`agy`), available after the first turn; before that, the first prompt
  from the transcript, then the workspace folder. The model badge is `modelName`.

### Devin integration

- Two install routes for the Devin CLI and Devin Desktop's Devin Local: the installer (hooks merged into
  `~/.config/devin/config.json`, read by both) or the native plugin (`.devin-plugin/plugin.json`,
  `"platforms": ["local"]`, never runs in Devin cloud sessions). If both are present the installer's
  entries win and the plugin stands down ("both installed — plugin idle" in status).
- Hooks: status on `UserPromptSubmit`, `PostToolUse`, `Stop`, `SessionEnd` (10 s); approval on
  `PermissionRequest` and `PreToolUse` matched to `^ask_user_question$` (24 h). Commands are skills —
  `/nomo:*` from the plugin, `/nomo-*` from the installer.
- Interrupt (local link) ends the turn after the current step; Devin cannot cut a command or reply off
  halfway. While the phone holds a prompt, Devin Desktop shows no buttons of its own for it (like
  Claude Code's terminal). In Desktop's default Code mode Devin asks only for commands, web fetches and
  writes outside the project.

### Muse Code integration

- Install: `bunx nomo-ai --muse`, then restart muse. Hooks: `muse-status` on `UserPromptSubmit`,
  `PostToolUse`, `PostToolUseFailure`, `Stop`, `StopFailure`, `SessionEnd` and `Interrupt` (10 s), `muse-ask`
  on `Notification` (in the background, 24 h) and, on Windows only, `muse-approve` on `PermissionRequest`
  (5 minutes). Muse Code has no Nomo skills: use `nomo pair`,
  `nomo status muse` and `nomo approvals on` (or `off`) in a terminal.
- `StopFailure` shows the turn as Failed; its `error` code adds "Limit reached" or "Sign in again", our own words.
  `error_details` is never read.
- With `/goal`, Muse goes on by itself after a turn. Such a turn has a later `turn_id` and no prompt, so the
  row works again from its first tool on, and one that uses no tool stays "done". The reminder Muse runs in
  between (`submit_reminder_decision`) changes nothing. A session that starts with `/goal` has no title until
  the first prompt you type: Muse gives the hook no text for it.
- A turn that ends with a plan from Muse's own plan skill (`/plan`, or when you ask for a plan) shows "needs you" with the
  plan, until the next turn, an Interrupt or the session's end. A plan that Muse writes without that skill, saves
  only to a file, or closes in other words than it began with shows as "done".
- Attaching needs Muse 1.5.5 or newer on macOS or Linux and a feature Meta turns on per account; until then the
  row only says "needs you". The next request tries again. The helper finds a session only under Muse's default folders: with your own
  `XDG_*` folders set only in a shell, messages and Interrupt from the phone fail with a receipt.

### Installer (`nomo setup`)

- **One installer, in the engine.** `nomo setup` (Rust, since 2.5.8) is what `bunx nomo-ai`, the Nomo app
  and the Windows installer all run. The npm package ships only `bin/nomo-ai.mjs` and `plugin/bin/SHA256SUMS`:
  the script picks the engine for this computer, takes its SHA-256 from that file, uses the cached copy
  only if it matches, otherwise downloads it from the release tag of the package's own version and refuses
  to run it unless it matches (`curl` fetches it when `HTTPS_PROXY` or `ALL_PROXY` is set). The check
  catches a file changed on GitHub or on the way, and a corrupted cache; it cannot catch a compromised npm
  package, which carries the script and the sums: as with any npm CLI, the npm package is what you trust.
  An engine without `nomo setup` is refused. It then runs `<engine> setup <your arguments>`; nothing else in
  JavaScript.
- **Windows (2.5.8).** The bootstrap downloads `nomo-windows-x86_64.exe` and the Nomo app
  (`nomo-desktop-windows-x86_64.exe`), each checked against `SHA256SUMS`, into `%LOCALAPPDATA%\nomo-ai`, and
  runs only that `.exe` (no shell, no `.cmd`, no git; behind a proxy, `%SystemRoot%\System32\curl.exe` by its
  full path). A `LOCALAPPDATA` that is missing or not a full path (`C:\…` or `\\server\share\…`) is refused
  before anything is downloaded, and `XDG_CACHE_HOME` is ignored there. `nomo setup` sets up Claude Code
  through `claude.exe`'s own `plugin marketplace add`, `marketplace update` and `plugin install` (only a
  `.exe` is ever started: npm's `claude.cmd` never is, the native `claude.exe` npm puts behind it in
  `node_modules\@anthropic-ai\claude-code\bin` is; Claude Code older than 2.1.139 gets a warning, because it
  drops the hooks' exec-form `args` and Nomo stays silent there) and OpenCode (the `~/.nomo` checkout through
  `git.exe`, then a stub in `%USERPROFILE%\.config\opencode\plugins`, or `%XDG_CONFIG_HOME%\opencode\plugins`,
  that re-exports the checkout's bundle by a `file:///C:/…` URL, the only absolute form Node's ESM loader takes
  on Windows, with `%` and `#` encoded; no `/nomo-*` commands there, `npx nomo-ai pair|status|…` stand in).
  OpenCode's bridge runs the engine in the install folder, as the helper does, so nothing runs `~/.nomo`'s
  file; an update of that checkout first moves each `.exe` it changes into the git folder (Windows can rename
  a running file but not replace it), so a bridge started from it before Nomo was installed never blocks one. It prints one line for every other agent
  ("not on Windows yet"; Antigravity: usage limits only), copies both programs into the install folder
  under `%LOCALAPPDATA%\Programs`, checking each copy there against the hash the bootstrap verified
  (`NOMO_AI_SHA256`; a file that does not match is refused and the old pair kept), starts the Nomo app there
  (it keeps the helper running while paired and adds itself to sign-in, NOM-328), then asks to pair. From
  an Administrator terminal it refuses before changing anything (the Nomo app and the helper would run
  elevated, out of reach of a normal uninstall), and `pair` and `reset` start no Nomo app there; over SSH,
  or with UAC off, there is no other kind, so it goes ahead. An account that always runs as administrator (the
  built-in Administrator on EC2, Azure or Windows Server; WinRM or PowerShell remoting) sets
  `NOMO_ALLOW_ELEVATED=1` to go ahead anyway. `nomo-ai uninstall` removes OpenCode's stub, prints Claude
  Code's own `claude plugin uninstall nomo-cc@nomo` when Claude Code lists Nomo, stops the Nomo app and the
  helper, removes the sign-in entry (in-process, no `reg.exe`) and the install folder; the pairing stays
  (`unpair` ends it). **The Windows installer** (`Nomo-Setup-<version>.exe`, NOM-341; unsigned for now;
  `nomo-desktop-setup-windows-x86_64.exe` on the GitHub release and nomo.gg/download) is the same install
  without a terminal: per user, no administrator prompt, `/VERYSILENT` for a silent run. It
  unpacks the two programs into its own temp folder and runs that engine's `setup --desktop-only --json`, which
  installs them into the folder above (each copy checked against the SHA-256 built into the installer); once
  Setup's own files are in place, the installed engine starts the Nomo app (`setup --desktop-only --start-only`).
  Over a running copy it is an upgrade in place, the same path. It installs only into that folder
  (`/DIR=` elsewhere is refused) and refuses "Run as administrator". Inno Setup itself writes only a Start-menu
  shortcut (`Nomo`), its uninstaller (`unins000.exe`, `unins000.dat`) and `plugin\` (the plugin's files
  as git has them, without `bin/`: what the Nomo app sets your agents up from when it starts) in that folder,
  and the Settings > Apps entry (`HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\{196F6724-26C9-41A1-B2BF-2D8268353018}_is1`).
  Uninstall from Settings > Apps runs a temp copy of the engine's `setup uninstall --desktop-only --json` (Nomo
  Desktop and the helper stopped, the sign-in entry and Nomo's files removed), then removes `plugin\`, the
  shortcut, the entry and the folder. Your agents' setup, the pairing and `~/.config/cc-status` stay: `unpair` first to end
  the pairing, `nomo-ai uninstall --<agent>` for an agent. Nothing in it starts
  `cmd.exe` or PowerShell. `nomo-ai uninstall --opencode`
  removes OpenCode's stub, and `--claude` prints Claude Code's own `claude plugin uninstall nomo-cc@nomo`. The checked download in
  `%LOCALAPPDATA%\nomo-ai` (about 20 MB, the program uninstall itself runs from) stays; delete that folder by
  hand if you want it gone. `nomo setup pair|status|reset|unpair` run the installed
  engine. The pairing page opens in your default browser through `explorer.exe` (fixed path under
  `%SystemRoot%`); `pair code` prints the six-word code instead. Colour only in terminals that show it
  (Windows Terminal; the classic console window gets plain text).
- A **bootstrapper, not a package manager**: it drives each host's own install path and never writes
  into `~/.claude` or `~/.codex` itself — a second writer racing `claude plugin update` is how two
  versions end up fighting over one watchdog.
- **`~/.nomo` has one owner.** With the Nomo app installed, it fills `~/.nomo` from its own copy of
  `plugin/` (no git: `nomo setup --from Contents/Resources/plugin` in the Mac app; on Windows
  `nomo setup --from-engine`, the copy built into `nomo.exe` itself) and refreshes it at the first start of
  each newer version, for the agents set up then. On Windows the copy is part of the engine's bytes (NOM-378),
  so every update of the engine (the installer, the signed self-update, a newer plugin's `desktop-update`)
  updates it in the same file, under the same SHA-256: `~/.nomo` never pairs an old plugin with a new engine.
  The copies have no `bin/`: the engine put into `~/.nomo/plugin/bin` is a copy
  of the one running setup (the app's own signed `nomo`, beside the Nomo app), written after removing
  whatever the copied folder had at that name, so a link there is never written through. The copy
  is built beside `~/.nomo` and swapped in, so hook paths never change. On macOS and Linux the swap is one
  atomic folder exchange and a crash leaves no half folder; where the kernel cannot exchange folders
  (Windows) it is two renames, and the next run puts back what a crash between them left. A git checkout
  of this repo (origin read from `.git/config`, without running git) is never deleted: it is moved to
  `~/.nomo.git-backup-<time>`, once, and the run says where. Any other folder there is refused, and two
  runs at once take turns (a lock in `~/.config/cc-status`; a run that waits over a minute, say for a git
  prompt in another terminal, stops and says so). A plain run then leaves the app's copy alone, and `--ref`
  refuses it. Without the app, `~/.nomo` stays a git checkout.
- **The Nomo app's first launch** (no window): with no agent set up yet it runs `nomo setup --json --yes
  --agents-only` for every detected agent (opening the app is the consent) and, when not paired, opens the
  pairing page; it never pairs by itself. Every agent install records its version in
  `~/.config/cc-status/desktop-setup`, so a computer set up from a terminal (or before 2.5.8) is not set up
  again: only its set-up agents are refreshed, and an agent you removed Nomo from is never put back. The
  menu's "Coding agents" list shows each agent and offers "Set up" or "Try again" (one run at a time,
  stopped after 10 minutes). `--agents-only` keeps a run from touching Nomo itself (the Windows install folder,
  the Mac app).
- **`npx nomo-ai` on a Mac installs Nomo.app** (NOM-341), after the agents, so npx users get the same
  app and the same start at login as the .dmg. The bootstrap passes the zip's SHA-256 from
  `plugin/bin/nomo-desktop-macos.sha256` in its npm package (`NOMO_AI_APP_SHA256`); setup downloads
  `nomo-desktop-macos.zip` from the GitHub release of its own version (`v<version>`, never "latest"; only
  `github.com`, `release-assets.githubusercontent.com` and `objects.githubusercontent.com`, over HTTPS, no other
  port, the list the self-update uses too), into a temp folder beside the install
  location, and deletes it unopened when the hash differs. Then `ditto -x -k` unpacks it, and `codesign --verify
  --deep --strict` must accept it against Apple's Developer ID chain, team `H79Y35YW74` and identifier
  `gg.nomo.desktop`, and `spctl --assess` (Gatekeeper) too; only then is it renamed into
  `~/Applications/Nomo.app`, or swapped over the copy already in `/Applications` when you may write
  there (one you may not, or a newer version, is left as it is; never sudo, never a second copy). What is
  already there counts only as far as it proves: a link there is never followed, replaced or removed, a bundle
  whose identifier is not `gg.nomo.desktop` is another app and is never replaced, removed or started, and a copy's
  claims (this build, a newer version) count only when its signature passes. It is started
  through Launch Services (`open -n -g`, not as a child of the terminal), and only when its signature passes
  `codesign --verify --strict` against the same requirement; the app adds its own login item once
  paired. A package without the sums file installs no app and says so; the agents are set up either way. An
  engine run by hand (no bootstrap) never downloads it. A bare `nomo-ai uninstall` quits the Nomo app and
  removes the app (agents still need their flags); the pairing and `~/.config/cc-status` stay.
- **`--json`** (the app, the Windows installer): never asks, never pairs, installs no short command; one
  JSON result per agent on stdout (`installed`, `updated`, `already-installed`, `skipped`, `unsupported`,
  `failed` with the error and the hand-run hint), every human line on stderr.
- With no flags and no terminal it refuses rather than guessing; every failure names the step, exit code
  and the command to run by hand, and the exit status is non-zero if any agent failed.
- Updates: OpenCode, Cursor, Antigravity and Devin legs update `~/.nomo` themselves (the checkout is the
  version). Claude Code and Codex rows only **print** the host command, because install begins with
  `marketplace add`, which would silently repoint a marketplace you aimed elsewhere (a fork, a local
  checkout). A Codex `local` marketplace prints nothing, since there is nothing to run.
- **Commands** (`pair`, `status`, `reset`, `unpair`) run the INSTALLED plugin's own entry, not code from the npm
  package: the highest plugin version among every installed copy — the copy named in the hook shim's
  stamp (`~/.config/cc-status`), `~/.nomo`, and each version in the Claude Code / Codex plugin caches
  (the same copies the hook shim considers; superseded Codex copies are skipped) — through that copy's
  `run.sh`, so the runtime rules in [Runtime and launch](#runtime-and-launch) apply. Nothing installed → one line saying
  to run `bunx nomo-ai` first. Output and exit status are the entry's own. An unknown word is refused,
  never treated as an install.
- **Short command.** Installed without asking once Nomo is installed (also under `-y`), skipped with
  `--no-global`, and not reinstalled when this version is already on PATH. It runs exactly `bun add -g nomo-ai` or `npm install -g nomo-ai` (shown first; `-n` only shows it),
  never with `sudo`, and a failure never changes the exit status. A `nomo` already on PATH counts as
  this package only if it resolves to `bin/nomo-ai.mjs` beside a `package.json` named `nomo-ai`; any
  other `nomo` is left alone and never run. The outcome goes to `~/.config/cc-status/short-command`,
  which the plugin's own output reads (no PATH probe); with no record it names both forms.
- `--ref <branch|tag>` applies only to the `~/.nomo` checkout (Claude/Codex marketplaces read the
  default branch, and the installer says so). The checkout is left **detached** so a later plain run
  recognises the pin and refuses to fast-forward it.

## Development

The engine is Rust, in `engine/` (crate layout and rules: `docs/rust-engine-plan.md`, `engine/RUST-STYLE.md`).
What is still JavaScript ships unbuilt or bundled from here: `src/opencode/` (the OpenCode plugin, bundled
to `plugin/dist/opencode.js`), `bin/nomo-ai.mjs` (the npm bootstrap of `nomo setup`) and `plugin/scripts/`
(shell wrappers). They run unmodified under **bun and node ≥ 18**, with no npm dependencies.

### Tests

```
tools/dev-bin.sh            # the engine the suite runs, at plugin/bin/nomo-<platform>
bun test spec/              # the behaviour suite: the engine as a black box (stdin, env, files, a fake relay)
bun test test/ src/         # the installers, the shell wrappers, the manifests and the OpenCode plugin
cd engine && cargo test     # the engine's unit and integration tests, and the golden vectors in spec/vectors/
```

The behaviour suite is the release gate (three sequential runs per platform on CI). How to write and debug
a case: `spec/README.md`. The golden vectors in `spec/vectors/` were generated from the TypeScript engine
before the switch-over and are frozen fixtures now; `bun spec/gen-vectors.ts --check` checks their shape and
that a Rust test still loads each one. The suite uses these test switches. Each does nothing unless set, and
no real install sets them. The engine reads every `NOMO_TEST_*` and `NOMO_*_TEST_*` one, and every one in
`UNNAMED_SEAMS` (engine/src/base/paths.rs: the timings, `NOMO_NO_SERVICES`, `NOMO_SKIP_WATCHDOG`, `NOMO_OUTBOX`,
`NOMO_NOTIFY_DEFER_MS`, `NOMO_DEVIN_CONFIG`, `NOMO_WORKER_URL`, `NOMO_NO_OPEN`…), in a developer's build only
(`NOMO_DEV_BUILD=1`, as `tools/dev-bin.sh` builds); a release engine reads them as unset (NOM-388, NOM-389):

| Switch | Effect |
| -- | -- |
| `cc-watchdog --sweep-once` | the helper runs one loop iteration, drains the outbox and exits 0 |
| `NOMO_POLL_MS=<ms>` | the helper's sweep interval (default 5000) |
| `NOMO_IDLE_GRACE_MS=<ms>` | the helper's idle exit (default 30 minutes) |
| `NOMO_NO_SERVICES=lan,bridge,activity,presence,cmdsocket,usage` | start the helper without the named services |
| `NOMO_TEST_NOW_MS=<ms>` | the process clock starts at `<ms>` and then advances normally |
| `NOMO_HOLD_POLL_MS=<ms>` | an approval hold's decision poll (default 3000); its jitter, re-ask delay and POST retry pause scale with it |
| `NOMO_TIME_SCALE=<0..1>` | multiplies background waits (default 1): presence, activity ticks, the LAN answer echo, TTL, frame grace and hint refresh, the Antigravity settle tick, Codex reconnect back-off and daemon cooldown, the resend back-off cap, the waiting-beat clock, the OpenCode bridge's helper trust window and idle guard, and the OpenCode plugin's window watcher. The full list is in `engine/src/base/seams.rs` |
| `NOMO_CODEX_REQUIREMENTS_PATH=<path>` | the Codex `requirements.toml` the approval gate reads (default `/etc/codex/requirements.toml`) |
| `NOMO_TEST_PLATFORM=<platform>` | terminal focus treats the machine as `<platform>` |
| `NOMO_TEST_NUMBERED_PROMPT=1` | the installer uses its numbered fallback prompt instead of the arrow picker |
| `NOMO_APPROVE_HOLD_DEADLINE_MS`, `NOMO_APPROVE_ENTRY_CAP_MS` | lower the Antigravity / Devin approval hold's deadline and entry cap |
| `NOMO_TEST_WATCHDOG_CHECK_LOG=<file>` | the OpenCode bridge logs each full helper check to `<file>` |
| `NOMO_TEST_OPENCODE_BRIDGE=<bin>` | the OpenCode plugin starts `<bin> opencode-bridge` instead of its root's `bin/nomo-<platform>` (an absolute `<bin>` only; anything else is ignored) |
| `NOMO_TEST_HOSTNAME=<name>` | the hostname used when `config.json` has no machine name |
| `NOMO_TEST_WRITE_GATE=<file>` | a hook pauses between confirming the helper and writing its outbox frame while `<file>` exists |
| `NOMO_TEST_HOLD_GATE=<file>` | an approval hold pauses right before its first card POST while `<file>` exists (at most 10 s), so a case can land a signal between the stdin read and the card |
| `NOMO_TEST_RESOLVE_GRACE_MS=<ms>` | after a terminal answer, a hook waits this long (not under 300, at most 5000) for the helper's courier to claim its resolve frame before resolving itself, so a slow test machine cannot lose that race |
| `NOMO_TEST_UID=<uid>` | the state-folder owner checks compare against `<uid>` instead of the process's own uid: the engine's whole-folder guard (the state dir, `sessions/`, `cursor-ignored/`) and the outbox's (`outbox/`, `outbox-locks/`) |
| `NOMO_DEV_UPKEEP=1` | a developer's engine build keeps the hook shim current (it skips that otherwise) |
| `NOMO_WORKER_URL=<url>` | `nomo pair` pairs with this relay instead of `https://api.nomo.gg` (the spec suite's fake relay, the staging rig) |
| `NOMO_TEST_PROC_TAG=<tag>` | process-table scans (Codex discovery and locate, herdr clients) see only processes whose command line starts with `<tag>`, tag removed |
| `NOMO_TEST_INSTALL_DIRS=<dirs>` | a developer's build searches these `PATH`-style folders (absolute only, empty for none) instead of `/opt/homebrew/bin` and `/usr/local/bin` after `PATH` and the folders in your home; a release build ignores it |

The scaling switches only shorten waits; request timeouts and age limits (24 h, 30 min, 6 h, the 2 s POST timeout) never change.

### Building the engine

```
tools/dev-bin.sh            # build engine/ and put it at plugin/bin/nomo-<platform> (release profile)
tools/dev-bin.sh --debug    # faster to build
cd engine && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

Run cargo from `engine/` so `engine/.cargo/config.toml` applies (the bundled SQLite's options, the macOS 12
floor). `plugin/bin/` is git-ignored: binaries are committed only on `release/*`, by the release workflow,
and CI fails a branch that adds one. `tools/dev-bin.sh` makes a **developer's build** (`NOMO_DEV_BUILD=1`).
Such a build never rewrites your real hook shim when you run it by hand from a checkout, and only such a
build honours the test seams `NOMO_AGY_BIN` and `NOMO_MUSE_BIN` (which `agy` and `muse` to run);
`NOMO_DEV_UPKEEP=1` turns its shim upkeep back on, for sandboxes only. `tests/companion.rs` and
`tests/helper_windows.rs` run on the fast seams, so they pass without running unless `NOMO_DEV_BUILD=1 cargo test
--test companion` (CI runs them that way). Release builds go through
`engine/build-release.sh`, which strips builder paths from the binary and stamps the plugin version from
`plugin.json`.

### Building `plugin/dist/`

```
bun build.ts
```

Writes `plugin/dist/`, which holds only what must stay JavaScript:

- one **forwarding file** per engine entry (`dist/<entry>.mjs`). Older callers still name these paths: hook
  lines held by a long-running Codex daemon, the installed hook shim, Cursor and Devin installs not re-run,
  and old `nomo-ai` (`node dist/opencode-update.mjs`). Run by node or bun, a forwarding file hands its
  arguments and stdio to `scripts/run.sh`, which starts the engine. They carry no engine code.
- the OpenCode plugin, `dist/opencode.js` (from `src/opencode/plugin.ts`) — **`.js`, not `.mjs`**, because
  OpenCode's discovery glob is `{plugin,plugins}/*.{ts,js}`; it has no `hooks.json` entry and no
  `hook-shim.sh` row.

The OpenCode commands are templates: `plugin/opencode-commands/*.md` (filename = command name) carry a
`__NOMO_ROOT__` placeholder that `nomo setup opencode-install` replaces with the plugin path — OpenCode offers no
`${CLAUDE_PLUGIN_ROOT}` equivalent. A new `.md` there is picked up with no code change.

`plugin/dist/` **is committed.** Marketplace installs are a plain `git clone` with no build step, so the
committed files are what runs. Re-run `bun build.ts` after changing `src/opencode/` or a version and commit
the result; `git diff --exit-code plugin/dist` after a fresh build must be empty.

### Releasing

The version lives in manifests that must move together (deliberately not repeated here — prose drifts,
and `build.ts` checks only the JSON):

- `.claude-plugin/marketplace.json` (Claude Code marketplace)
- `.agents/plugins/marketplace.json` (Codex marketplace)
- `plugin/.claude-plugin/plugin.json` (`nomo-cc`)
- `plugin/.codex-plugin/plugin.json` (`nomo`)
- `package.json` (the `nomo-ai` npm bootstrapper)
- `.devin-plugin/plugin.json` (the native Devin plugin, `nomo`)
- `plugin/antigravity-plugin/plugin.json` (the Antigravity plugin, `nomo`)

OpenCode has no manifest; its checkout is its version. `bun build.ts` refuses to build when the seven
disagree. `package.json` carries the version only so `bunx nomo-ai --version` is quotable in a bug
report. The npm publish is manual — `npm pack --dry-run` first: the tarball is `bin/nomo-ai.mjs`,
`plugin/bin/SHA256SUMS`, `package.json`, `README.md` and `LICENSE`, nothing else. Publish only after
`main` has the release and tag `v<version>` has its binaries; `prepublishOnly` (`tools/check-publish.ts`)
refuses otherwise ([`RELEASE.md`](RELEASE.md#publish-order-enforced)).

#### Engine binaries

The five release files (four engines and the Nomo app for Windows) are built, checked, signed and committed by `.github/workflows/release.yml`.
Nobody builds a release binary on a laptop. The steps are in [`RELEASE.md`](RELEASE.md#engine-binaries);
in short:

1. Push the release commit to `release/<version>`.
2. Run the workflow by hand on that branch.
3. It commits `plugin/bin/nomo-darwin`, `nomo-linux-x86_64`, `nomo-linux-aarch64`, `nomo-windows-x86_64.exe`,
   `nomo-desktop-windows-x86_64.exe` and `SHA256SUMS` back to the branch.
4. Merge to `main`, tag `v<version>` after that commit, then publish npm.

The workflow cannot run from a pull request. [`RELEASE.md`](RELEASE.md#one-time-setup-owner) puts its
signing secrets in the `release` environment, which only `release/*` can use and only after the owner
approves the run, and has that environment and `main`'s ruleset set up before any secret is added. The jobs that build (and so run every
dependency's build script) never see them: signing is a separate job that runs no cargo.


## Contributors

Thank you to everyone who helped make Nomo better:

- [@tecandrew](https://github.com/tecandrew): worked out the OpenCode 2.x plugin migration and shared a working adapter, which became OpenCode 2.x support in plugin 2.5.2.

## License — MIT

Released under the [MIT License](LICENSE). © 2026 KarrixLee.
