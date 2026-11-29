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
- **No `unsafe`.** It's forbidden by lint. Kernel facts come from vetted crates (plan D2).
- **No clever macros, trait gymnastics or generic layers with one user.** Boring and obvious wins.

## 5. Tests

- **The behaviour suite in `spec/` is the contract.** Rust unit tests cover the pure logic: parsers,
  planners, crypto vectors.
- **A case that disagrees with the Rust code gets reported, never weakened.**

## 6. Review checklist (every Rust PR or milestone)

- [ ] `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` all clean
- [ ] Every `clone()`, `Arc`, `Mutex` and `#[expect]` has a reason a reviewer agrees with
- [ ] No `serde_json::Value` or string-typed enum inside the engine
- [ ] Hot-path allocations looked at for hook entries
- [ ] Each long-lived collection has a bound and a test
- [ ] Module and function names are honest, and comments explain why
