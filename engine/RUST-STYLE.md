# Rust style for the Nomo engine

The owner's rule: **do it the best way first, not the shortcut.** Shortcuts aren't banned outright,
but each one has to be a decision with a written reason, never a reflex to make the compiler quiet.
Every builder follows this, and every reviewer checks against it. `cargo clippy -- -D warnings`
enforces the mechanical half (see `[lints]` in `Cargo.toml`).

## 1. Ownership and memory

- **Borrow by default.** Functions take `&str`, `&[T]` and `&T`. They take ownership only when they
  keep the value.
- **No `.clone()` to get past the borrow checker.** If a clone feels needed, the design is usually
  asking for one of these instead:
  - a shorter borrow
  - restructured data, so one owner holds it
  - passing a reference down instead of a copy
  - `Cow<'_, str>` when a value is usually borrowed and only sometimes changed
  - moving the value (`std::mem::take`, `Option::take`) when the old place no longer needs it
- **Clone on purpose, where ownership really must split:** a value sent to another task, or a small
  `Copy`-like config struct. Write `Arc::clone(&x)` so shared ownership is visible.
- **No `Rc<RefCell<…>>` or `Arc<Mutex<…>>` as the default way to share state.** The helper is one
  single-threaded Tokio runtime (plan §3.3). State is owned by one task, and other tasks talk to it
  through channels or plain `&mut` access. A lock needs a comment saying what contends for it.
- **Keep allocation off the hook's hot path.** A status hook runs hundreds of times an hour. Parse
  into borrowed structures where the format allows (`serde` with `&'a str` fields), and avoid
  building intermediate `String`s or `Vec`s just to throw them away.
- **Bounded memory.** Every cache or map that lives in the helper has a stated bound or pruning rule,
  with a test. Lesson from NOM-224: the activity scan's peak came from loading a whole state file
  into sets every cycle.

## 2. Errors

- **No `unwrap()`, `expect()` or `panic!` in engine code.** They're denied by lint. Exception: tests,
  plus provably impossible cases written as `#[expect(clippy::unwrap_used, reason = "…")]` with the
  proof in the reason.
- **Errors are values.** Use one error enum per module with `thiserror`, and `?` to pass it up. At
  the top of each entry, every error becomes the same silent, traced outcome the TypeScript engine
  has (exit 0, one trace line). A hook must never fail loudly.
- **Never swallow an error silently in the middle of the code.** Handle it, pass it up, or trace it
  and say why it's safe to continue.

## 3. Types say what things are

- **Use newtypes for identifiers and units:** `SessionId`, `PairingId`, `UnixMillis`, `Duration`
  (not a bare `u64` of milliseconds). Mixing up two string ids should be a compile error.
- **Use enums, not strings, for closed sets:** ops, prios, agents, statuses. Parse at the boundary,
  then use the enum everywhere inside.
- **Wire formats are explicit `serde` structs** whose field order matches the TypeScript output byte
  for byte (the key order matters; see the facts doc). No `serde_json::Value` passed around inside
  the engine, except at the one place a format really is open.

## 4. Structure

- **One job per module.** The module layout mirrors the plan (§3.2), and each file opens with one
  line saying its job and which TypeScript file it replaces.
- **Small functions with honest names.** A function that may spawn a helper says so in its name.
- **Comments explain why** (a trap, a field incident, a frozen name), never what the next line does.
  Carry over the TypeScript comments that record incidents; that history is the point.
- **No `unsafe`, with exactly four audited exceptions.** Kernel facts come from vetted crates (plan D2).
  The first (owner decision, NOM-227) is the `sysctl(KERN_PROCARGS2)` call that reads another
  process's argv on macOS, because no vetted crate exposes it safely. It lives in one isolated module,
  `engine/src/base/procs/macos_argv.rs`: one private function carries `#[allow(unsafe_code)]`, its block
  holds the one FFI call with a written `SAFETY` argument, the parser around it is safe, Miri-checked and
  fuzzed. The crate lint is `unsafe_code = "deny"` (not `forbid`) only so these audited functions can opt in;
  `undocumented_unsafe_blocks`, `multiple_unsafe_ops_per_block` and `unsafe_op_in_unsafe_fn` are denied,
  and `engine/tests/supply_chain.rs` fails if `unsafe` appears anywhere else. The second (owner decision,
  NOM-328) is Windows only: `engine/src/base/no_inherit.rs`, one `pub fn keep_std_handles_from_children`
  carrying `#[expect(unsafe_code, reason = ..)]` (a public function, called first thing in both
  binaries' `main`), whose one block calls `SetHandleInformation` to clear the inherit flag on our three
  standard handles, with a written `SAFETY` argument. Without it every child inherits a caller's output
  pipes and a long-lived one makes the caller hang. std's `Command::inherit_handles(false)` does not replace it:
  the child would get standard handle values it never inherited (NOM-361; `base/no_inherit.rs` says why). The third (owner decision
  2026-12-11, NOM-374) is Windows only too: `engine/src/base/procs/windows_direct.rs`, one `fn read` carrying
  `#[expect(unsafe_code, reason = ..)]`, which opens ONE process by its pid with
  `PROCESS_QUERY_LIMITED_INFORMATION` and asks the kernel for its pid and parent, start time, owner SID and
  command line: one block per FFI call (`OpenProcess`, `NtQueryInformationProcess` twice,
  `OpenProcessToken`, `GetTokenInformation`, and the two `OwnedHandle::from_raw_handle` that close both handles
  on every path), each with its `SAFETY` argument, every write into a local whose exact size is passed, every
  answer decoded by safe code that checks each offset against the bytes written. sysinfo answered a one-pid
  question with a snapshot of every process and split command lines with shell32, about 12 ms of a 20 ms hook
  on a runner. The same module (AV audit item 1, 2026-12-12) holds the process list, `fn list` (one Toolhelp
  snapshot: `CreateToolhelp32Snapshot`, `Process32FirstW`/`NextW`, opening no process), the program file,
  `fn image_of` (`QueryFullProcessImageNameW` on `read`'s handle, same limited right), the start time,
  `fn created_of` (`GetProcessTimes`, shared by `read` and the stop), and the hard stop, `fn terminate`
  (`OpenProcess` with `PROCESS_TERMINATE` and the limited right only, the start checked on that same handle, then
  `TerminateProcess`), so sysinfo left the shipped build: its whole-table reads opened every process,
  `lsass.exe` included, with `PROCESS_VM_READ`, and its working-folder read used `ReadProcessMemory`, which a
  behaviour engine scores as credential theft (Bitdefender deleted Nomo Desktop on the owner's test PC). No
  `PROCESS_VM_READ` and no `ReadProcessMemory`, ever. It holds `fn own_token_elevated` (one block,
  `GetTokenInformation(TokenElevation)` on our own token's never-closed pseudo-handle), which replaced a
  write-access open of `HKLM\SOFTWARE` as the elevation probe (behaviour engines score that open). And it starts
  the usage collector's child inside its own kill-on-close job (AV audit item 4): `fn spawn_in_job`
  (`CreateProcessW` with `PROC_THREAD_ATTRIBUTE_JOB_LIST`, so the child is never started suspended and no thread
  snapshot finds it to resume, the pattern behaviour engines score as process hollowing), its helpers
  `fn new_job` and `fn make_inheritable`, and `fn wait_for_exit`; std cannot pass the attribute (`raw_attribute`
  is unstable). It lists the network adapters' IPv4 addresses for LAN (NOM-347): `fn adapter_networks`
  (`GetAdaptersAddresses` into an aligned buffer, retried on `ERROR_BUFFER_OVERFLOW`, the linked list walked by
  safe code that follows only pointers landing inside that buffer) and its loader `fn get_adapters_addresses`
  (`LoadLibraryExW` of iphlpapi.dll from System32, `GetProcAddress`, one `transmute` to the documented
  signature), so iphlpapi is loaded in the helper only and no hook start maps it; sysinfo's `network` feature
  would have linked it statically. Twelve functions in all (`read`, `created_of`, `image_of`, `list`,
  `terminate`, `own_token_elevated`, `spawn_in_job`, `new_job`, `make_inheritable`, `wait_for_exit`,
  `get_adapters_addresses`, `adapter_networks`), each with its own `#[expect(unsafe_code, ..)]` and one block
  per FFI call, plus one measuring test. The fourth (NOM-398) is Windows only and in Nomo Desktop alone:
  `engine/src/bin/nomo-desktop/tray/windows_balloon.rs`, one `pub fn show` carrying
  `#[expect(unsafe_code, reason = ..)]`, whose one block calls `Shell_NotifyIconW(NIM_MODIFY)` to put the
  first-launch balloon on the tray icon. The shell only reads a whole `NOTIFYICONDATAW` on our stack; tray-icon
  makes the icon with the same call and exposes no balloon. `supply_chain.rs` pins each place's block count.
  Nowhere else, ever.
- **No clever macros, trait gymnastics or generic layers with one user.** Boring and obvious wins.

## 5. Tests

- **The behaviour suite in `spec/` is the contract.** Rust unit tests cover the pure logic: parsers,
  planners, crypto vectors.
- **A case that disagrees with the Rust code gets reported, never weakened.**

## 6. Security: user trust is not traded for speed

Owner, 30 Nov: "performance is important, but security also a trust from user measure." A security
property is never given up for a faster number.

- **Crypto stays byte-compatible and boring.** Use the same algorithms as today (see the facts doc)
  from audited RustCrypto crates. No hand-rolled crypto. Authenticity is decided only by the AES-GCM
  tag check inside `aes-gcm`, which compares in constant time; engine code never compares a MAC
  itself. Where engine code compares a secret (today only the LAN listener's echo credentials, a
  local copy against a local copy), it uses `subtle`, never `==`. Keys and secrets live in
  `zeroize`-on-drop types, are never formatted into a scratch `String`, and never appear in logs,
  traces, panics or `Debug` output (write a redacting `Debug` by hand).
- **Every input is hostile until parsed:** hook stdin, env, files in the state folder, relay
  responses, and above all LAN requests from the network. Parse into typed structs with size limits
  first. Every rejected LAN request returns the same `400 {}`, so nothing leaks. No path built from
  input without normalising and checking it. A sealed blob is checked for the shape of the type it
  must be (plan D84): the pairing key seals both directions with no AAD.
- **Nothing a stranger sends is unbounded:** connections, trace lines, replay windows and every cache
  have a cap that holds before the key is checked (`lan/guard.rs`, plan D81-D83).
- **Files on disk:** 0600 files in a 0700 folder (a folder the engine creates is made 0700 by
  `fsx::create_private_dir_all`, plan D88), atomic writes. Never follow a symlink an attacker could plant
  where today's code doesn't. Never write a secret anywhere new.
- **Programs:** every program the engine runs is resolved by `base/program.rs` (absolute `PATH` entries
  only) or is a fixed absolute path, never a bare name handed to `Command::new` (plan D86). A
  long-lived process never keeps the agent's project folder as its working folder (the helper moves
  into its state folder).
- **The network:** TLS by rustls, with certificate verification always on. No new endpoints, and
  nothing new leaves the computer. The wire contract is frozen.
- **Supply chain:**
  - every dependency is justified in the plan, with as few as possible
  - `Cargo.lock` is committed
  - `cargo deny` (licences, advisories, duplicate and banned crates) and `cargo audit` run in CI
  - a new crate needs a reason in its PR
- **Fuzz the parsers** a stranger can reach: hook stdin JSON, LAN frames, relay replies, the state
  files (`cargo fuzz`, run before release). A fuzz crash is a release blocker.
- **The binary:** signed and notarised with hardened runtime, checksums published, and built by CI
  from a tagged commit, never on a laptop for release.
- **README security notes** are updated in the same PR as any security-relevant change.

## 7. Review checklist (every Rust PR or milestone)

- [ ] `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` all clean
- [ ] Every `clone()`, `Arc`, `Mutex` and `#[expect]` has a reason a reviewer agrees with
- [ ] No `serde_json::Value` or string-typed enum inside the engine
- [ ] Hot-path allocations looked at for hook entries
- [ ] Each long-lived collection has a bound and a test
- [ ] Module and function names are honest, and comments explain why
- [ ] Security (section 6):
  - no secret in logs, traces or `Debug`
  - constant-time compares on secrets (`subtle`); no secret in a scratch `String`
  - no bare program name in `Command::new`; caps on anything a stranger can grow
  - inputs parsed with limits
  - file modes as today
  - no new network endpoints
  - any new dependency justified, and `cargo deny` clean
