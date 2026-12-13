//! Facts about what the binary is built from, checked on every `cargo test`.

use std::path::PathBuf;

mod support;

/// build.rs compiled as a module, so its file walk is tested as written, not as re-typed here.
#[path = "../build.rs"]
#[allow(dead_code, reason = "only collect() is used here")]
#[allow(clippy::print_stdout, reason = "build.rs talks to cargo on stdout")]
mod build_script;

fn engine_file(rel: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The 1-based lines of `text` holding an `unsafe` construct (a block, fn, impl, trait or extern block)
/// or an override of the `unsafe_code` lint (`allow(..)` or `expect(..)`, alone or in a list). Comments
/// and string literals are ignored.
fn unsafe_lines(text: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let code = code_only(line);
        let lint_override =
            code.contains("unsafe_code") && (code.contains("allow(") || code.contains("expect("));
        let keyword = code.match_indices("unsafe").any(|(at, _)| {
            let before = code[..at].chars().next_back();
            let after = code[at + "unsafe".len()..].trim_start();
            !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
                && ["{", "fn ", "impl", "extern", "trait"]
                    .iter()
                    .any(|t| after.starts_with(t))
        });
        if lint_override || keyword {
            lines.push(n + 1);
        }
    }
    lines
}

/// `line` without its `//` comment and with every string literal's contents blanked (escapes honoured).
fn code_only(line: &str) -> String {
    let mut out = String::new();
    let (mut in_string, mut escaped) = (false, false);
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_string {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => {
                    in_string = false;
                    out.push('"');
                }
                _ => {}
            }
        } else if c == '"' {
            in_string = true;
            out.push('"');
        } else if c == '/' && chars.peek() == Some(&'/') {
            break;
        } else {
            out.push(c);
        }
    }
    out
}

/// Every spelling of an unsafe opt-in is caught, including `expect(unsafe_code)` (re-review nit 4), which
/// the old fixed pattern list missed, as it missed `allow(dead_code, unsafe_code)` and `unsafe{`.
#[test]
fn the_unsafe_scan_sees_every_spelling() {
    let caught = [
        "#[expect(unsafe_code)]",
        "#[expect(unsafe_code, reason = \"x\")]",
        "#[allow(dead_code, unsafe_code)]",
        "#![allow(unsafe_code)]",
        "let r = unsafe { f() };",
        "    unsafe{ g() }",
        "pub unsafe fn f() {}",
        "unsafe impl Send for X {}",
        "unsafe extern \"C\" {",
        "unsafe trait T {}",
    ];
    let ignored = [
        "// unsafe { f() }",
        "/// The ONLY `unsafe` in the engine.",
        "let s = \"unsafe { #[allow(unsafe_code)]\";",
        "#![deny(unsafe_code)]",
        "unsafe_op_in_unsafe_fn = \"deny\"",
        "fn is_unsafe() { not_unsafe {} }",
    ];
    for line in caught {
        assert_eq!(unsafe_lines(line), [1], "missed: {line}");
    }
    for line in ignored {
        assert!(unsafe_lines(line).is_empty(), "false hit: {line}");
    }
}

/// HTTP/2 was dropped (owner decision, NOM-227): no `h2` crate may come back through a feature.
#[test]
fn no_http2_in_the_dependency_tree() {
    let lock = engine_file("Cargo.lock");
    assert!(
        !lock.contains("name = \"h2\""),
        "the h2 crate is in Cargo.lock again"
    );
}

/// The engine's only `unsafe` lives in four audited places, each with its lint opt-ins counted here:
/// - `base/procs/macos_argv.rs` (owner decision, NOM-227): one opt-in, one block (`sysctl(KERN_PROCARGS2)`).
/// - `base/no_inherit.rs` (NOM-328, until `Command::inherit_handles` at Rust 1.101): one opt-in, one block
///   (`SetHandleInformation`).
/// - `base/procs/windows_direct.rs` (owner decision 2026-12-11, NOM-374; AV audit items 1 and 4; NOM-347):
///   thirteen opt-ins (twelve functions and one measuring test), thirty-six blocks, one block per FFI call, and
///   one type line (`GetAdaptersAddressesFn`, the `unsafe extern "system" fn` iphlpapi exports):
///   - `read`, the one-pid process read: 7 blocks (`OpenProcess`, two `OwnedHandle::from_raw_handle`, two
///     `NtQueryInformationProcess`, `OpenProcessToken`, `GetTokenInformation`);
///   - `created_of`: 1 block (`GetProcessTimes`);
///   - `image_of`: 1 block (`QueryFullProcessImageNameW`);
///   - `list`: 4 blocks (`CreateToolhelp32Snapshot`, `OwnedHandle::from_raw_handle`, `Process32FirstW`,
///     `Process32NextW`);
///   - `terminate`: 3 blocks (`OpenProcess`, `OwnedHandle::from_raw_handle`, `TerminateProcess`);
///   - `own_token_elevated`: 1 block (`GetTokenInformation` on our own token's pseudo-handle);
///   - `new_job`: 3 blocks (`CreateJobObjectW`, `OwnedHandle::from_raw_handle`, `SetInformationJobObject`);
///   - `make_inheritable`: 1 block (`SetHandleInformation`);
///   - `spawn_in_job`: 6 blocks (two `InitializeProcThreadAttributeList`, `UpdateProcThreadAttribute`,
///     `CreateProcessW`, `DeleteProcThreadAttributeList`, one `from_raw_handle` block for the process and thread);
///   - `wait_for_exit`: 2 blocks (`WaitForSingleObject`, `GetExitCodeProcess`);
///   - `get_adapters_addresses`: 3 blocks (`LoadLibraryExW`, `GetProcAddress`, the `transmute` to its signature);
///   - `adapter_networks`: 1 block (`GetAdaptersAddresses`);
///   - the test `hook_lookups_timing_iphlpapi_load`: 3 blocks (`GetModuleHandleW`, `LoadLibraryExW`,
///     `FreeLibrary`).
/// - `bin/nomo-desktop/tray/windows_balloon.rs` (NOM-398): one opt-in, one block (`Shell_NotifyIconW`, the
///   first-launch balloon).
///
/// A new block or opt-in anywhere fails here.
#[test]
fn unsafe_lives_only_in_the_audited_places() {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in ["src", "tests", "fuzz/fuzz_targets"] {
        if root.join(dir).is_dir() {
            walk(&root.join(dir), &mut files);
        }
    }
    files.push(root.join("build.rs"));
    let mut hits = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        for n in unsafe_lines(&text) {
            let line = text.lines().nth(n - 1).unwrap_or("");
            hits.push(format!(
                "{}:{n}: {}",
                file.strip_prefix(&root)
                    .unwrap()
                    .display()
                    .to_string()
                    .replace(std::path::MAIN_SEPARATOR, "/"),
                line.trim()
            ));
        }
    }
    // Each place: its opt-in lines plus its blocks.
    let audited = [
        ("src/base/procs/macos_argv.rs:", 1 + 1),
        ("src/base/no_inherit.rs:", 1 + 1),
        // 13 opt-ins; blocks: read 7, created_of 1, image_of 1, list 4, terminate 3, own_token_elevated 1,
        // new_job 3, make_inheritable 1, spawn_in_job 6, wait_for_exit 2, get_adapters_addresses 3,
        // adapter_networks 1, the load-cost test 3; plus the `GetAdaptersAddressesFn` type line.
        (
            "src/base/procs/windows_direct.rs:",
            13 + 7 + 1 + 1 + 4 + 3 + 1 + 3 + 1 + 6 + 2 + 3 + 1 + 3 + 1,
        ),
        ("src/bin/nomo-desktop/tray/windows_balloon.rs:", 1 + 1),
    ];
    for (place, lines) in audited {
        assert_eq!(
            hits.iter().filter(|h| h.starts_with(place)).count(),
            lines,
            "{place} holds other than one opt-in and its audited blocks:\n{}",
            hits.join("\n")
        );
    }
    assert_eq!(
        hits.len(),
        audited.iter().map(|(_, lines)| lines).sum::<usize>(),
        "unsafe outside the audited places:\n{}",
        hits.join("\n")
    );
    assert!(engine_file("Cargo.toml").contains("unsafe_code = \"deny\""));
}

/// Plan D86 (security review F3): engine code never hands `Command::new` a bare program name, which
/// `execvp` would look up through an empty or relative `PATH` entry, i.e. in the agent's project folder.
/// A name goes through `base::program::find_program`; a literal must be an absolute path. Test code (each
/// file's tail from its first `#[cfg(test)]`, and `tests.rs` files) is not scanned.
#[test]
fn no_program_is_spawned_by_bare_name() {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs")
                && path.file_name().is_some_and(|n| n != "tests.rs")
            {
                out.push(path);
            }
        }
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    walk(&root.join("src"), &mut files);
    let mut hits = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        let engine_code = text.split("#[cfg(test)]").next().unwrap_or("");
        for (n, line) in engine_code.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for (at, _) in line.match_indices("Command::new(\"") {
                let rest = &line[at + "Command::new(\"".len()..];
                if !rest.starts_with('/') {
                    hits.push(format!(
                        "{}:{}: {}",
                        file.strip_prefix(&root).unwrap().display(),
                        n + 1,
                        line.trim()
                    ));
                }
            }
        }
    }
    assert!(hits.is_empty(), "bare program names:\n{}", hits.join("\n"));
}

/// The crypto crates are pinned exactly: one changes only in a reviewed commit that moves the pin.
#[test]
fn crypto_crates_are_pinned_exactly() {
    let manifest = engine_file("Cargo.toml");
    for krate in [
        "aes-gcm",
        "hkdf",
        "hmac",
        "sha2",
        "pbkdf2",
        "p256",
        "rustls",
        "aws-lc-rs",
        "reqwest",
    ] {
        let line = manifest
            .lines()
            .find(|l| l.starts_with(&format!("{krate} = ")))
            .unwrap_or_else(|| panic!("{krate} is not a direct dependency"));
        assert!(
            line.contains("version = \"="),
            "{krate} is not pinned with '=': {line}"
        );
    }
}

/// No engine code reads another process's memory (AV audit item 1: an LSASS open with `PROCESS_VM_READ` is the
/// classic credential-theft signal to a behaviour engine, even when it fails): none of these names appears
/// outside a comment in `src`. tools/check-windows-imports.sh checks the built exes' import tables too.
#[test]
fn no_code_reads_another_process_memory() {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut hits = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            for name in [
                "PROCESS_VM_READ",
                "ReadProcessMemory",
                "ReadVirtualMemory",
                "GetModuleFileNameEx",
            ] {
                if code.contains(name) {
                    hits.push(format!("{}:{}: {}", file.display(), n + 1, line.trim()));
                }
            }
        }
    }
    assert!(hits.is_empty(), "{}", hits.join("\n"));
}

/// The supply-chain policy exists and keeps its teeth: advisories and yanked crates fail, duplicate
/// versions fail, OpenSSL and ring (a second TLS provider, NOM-300) are banned, sysinfo is allowed only as
/// our own direct dependency, and the Windows graph is checked too (`cargo deny check` enforces it in CI).
#[test]
fn cargo_deny_policy_is_in_place() {
    let policy = engine_file("deny.toml");
    for rule in [
        "yanked = \"deny\"",
        "multiple-versions = \"deny\"",
        "wildcards = \"deny\"",
        "unknown-git = \"deny\"",
        "crate = \"openssl\"",
        "crate = \"sysinfo\", wrappers = [\"nomo\"]",
        "crate = \"ring\"",
        "\"x86_64-pc-windows-msvc\"",
    ] {
        assert!(policy.contains(rule), "deny.toml lost: {rule}");
    }
}

/// The other half of deny.toml's sysinfo exception, which cargo-deny cannot scope to a target: sysinfo is
/// in the resolved graph on Windows only (NOM-359), and there only as a dev-dependency, never in a shipped
/// build: it opened every process, `lsass.exe` included, with `PROCESS_VM_READ` (AV audit item 1). On macOS and
/// Linux its argv parser reads environment strings as arguments (NOM-227). Checked for the platform the tests
/// run on (each CI engine job covers its own), with the lock file and no network: `--offline` can only
/// resolve the crates this machine fetched.
#[test]
fn sysinfo_is_a_windows_only_dependency() {
    let os = match std::env::consts::OS {
        "macos" => "apple-darwin",
        "linux" => "unknown-linux-gnu",
        "windows" => "pc-windows-msvc",
        other => panic!("no target triple for {other}"),
    };
    let triple = format!("{}-{os}", std::env::consts::ARCH);
    let out = std::process::Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--locked", "--offline"])
        .args(["--filter-platform", &triple])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap_or_else(|e| panic!("cargo metadata: {e}"));
    assert!(
        out.status.success(),
        "cargo metadata: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("cargo metadata output: {e}"));
    let linked = meta["resolve"]["nodes"].as_array().is_some_and(|nodes| {
        nodes
            .iter()
            .any(|n| n["id"].as_str().is_some_and(|id| id.contains("#sysinfo@")))
    });
    assert_eq!(linked, cfg!(windows), "sysinfo in the {triple} graph");
    // How the engine depends on it: dev only.
    let kinds: Vec<&str> = meta["resolve"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| n["id"].as_str().is_some_and(|id| id.contains("#nomo@")))
        .flat_map(|n| n["deps"].as_array().into_iter().flatten())
        .filter(|d| d["name"] == "sysinfo")
        .flat_map(|d| d["dep_kinds"].as_array().into_iter().flatten())
        .map(|k| k["kind"].as_str().unwrap_or("normal"))
        .collect();
    assert!(
        kinds.iter().all(|k| *k == "dev") && kinds.is_empty() != cfg!(windows),
        "sysinfo must be a Windows dev-dependency only: {kinds:?}"
    );
}

/// The build stamp covers everything that decides what the binary does (review N1): every file under
/// src, the manifest and lock, build.rs itself and the pinned toolchain.
#[test]
fn build_stamp_inputs_are_complete() {
    let script = engine_file("build.rs");
    for input in [
        "\"Cargo.toml\"",
        "\"Cargo.lock\"",
        "\"build.rs\"",
        "\"../rust-toolchain.toml\"",
        "collect(Path::new(\"src\")",
    ] {
        assert!(script.contains(input), "build.rs no longer stamps {input}");
    }
    assert!(
        !script.contains("extension().is_some_and(|e| e == \"rs\")"),
        "only .rs files are stamped"
    );
}

/// tools/source-stamp.pl (what tools/check-shipped-binaries.sh compares a shipped binary's `--build-stamp`
/// with, NOM-266) computes exactly the stamp build.rs baked into this binary from this tree. The tree has
/// `x.rs` beside `x/` (src/lan/listener.rs and src/lan/listener/), where Rust's Path order and a byte sort
/// disagree, so a re-typed walk that sorts differently fails here.
#[test]
fn the_release_check_recomputes_the_baked_stamp() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    assert!(root.join("src/lan/listener.rs").is_file() && root.join("src/lan/listener").is_dir());
    let run = |cmd: &mut std::process::Command| {
        let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
        assert!(out.status.success(), "{cmd:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let baked = run(support::Sandbox::new("build-stamp")
        .nomo()
        .arg("--build-stamp"));
    let recomputed = run(std::process::Command::new("perl")
        .arg(root.join("../tools/source-stamp.pl"))
        .arg(&root));
    assert_ne!(baked, "");
    assert_eq!(recomputed, baked);
}

/// Finder and editor droppings (`.DS_Store`, vim's `.x.rs.swp`, emacs's `x.rs~` and `#x.rs#`) do not
/// change what the binary does, so they must not change the stamp (a changed stamp evicts the installed
/// helper: re-review nit 3).
#[test]
fn build_stamp_ignores_finder_and_editor_files() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("stamp-walk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub/.hidden")).unwrap();
    for name in [
        "a.rs",
        "sub/b.rs",
        "sub/asset.txt",
        ".DS_Store",
        "sub/.DS_Store",
        "sub/.b.rs.swp",
        "a.rs~",
        "#a.rs#",
        "sub/.hidden/c.rs",
    ] {
        std::fs::write(dir.join(name), "x").unwrap();
    }
    let mut found = Vec::new();
    build_script::collect(&dir, &mut found);
    let mut found: Vec<String> = found
        .iter()
        .map(|p| {
            p.strip_prefix(&dir)
                .unwrap()
                .display()
                .to_string()
                .replace(std::path::MAIN_SEPARATOR, "/")
        })
        .collect();
    found.sort();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(found, ["a.rs", "sub/asset.txt", "sub/b.rs"]);
}

/// One node of a version resource read back (`VS_VERSIONINFO` and every block in it): its key, its value and its
/// children, each checked against the length it says, as `VerQueryValue` walks them.
fn version_node(bytes: &[u8]) -> (String, &[u8], Vec<&[u8]>) {
    let word = |at: usize| usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
    let len = word(0);
    let (value_len, text) = (word(2), word(4) == 1);
    let key: Vec<u16> = bytes[6..len]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    let mut at = (6 + 2 * (key.len() + 1)).next_multiple_of(4);
    let value_end = at + if text { 2 * value_len } else { value_len };
    let value = &bytes[at..value_end];
    at = value_end;
    let mut children = Vec::new();
    while at.next_multiple_of(4) < len {
        at = at.next_multiple_of(4);
        let end = at + word(at);
        children.push(&bytes[at..end]);
        at = end;
    }
    assert_eq!(at, len, "a node's children end where it does");
    (String::from_utf16(&key).unwrap(), value, children)
}

/// The AV audit of 2026-12-12: build.rs's version resource reads back as rc.exe's would, with the crate version
/// in both the fixed part and the strings; a version that is not three numbers fails the build.
#[test]
fn the_version_resource_reads_back() {
    let info = build_script::version_info("nomo", "Nomo engine", "2.5.8").unwrap();
    let (key, fixed, children) = version_node(&info);
    assert_eq!(key, "VS_VERSION_INFO");
    let dword = |i: usize| u32::from_le_bytes(fixed[4 * i..4 * i + 4].try_into().unwrap());
    assert_eq!(fixed.len(), 52);
    assert_eq!(dword(0), 0xFEEF_04BD);
    assert_eq!(
        [dword(2), dword(3)],
        [0x0002_0005, 0x0008_0000],
        "file version"
    );
    assert_eq!(
        [dword(4), dword(5)],
        [0x0002_0005, 0x0008_0000],
        "product version"
    );
    assert_eq!([dword(11), dword(12)], [0, 0], "no file date");
    let [string_info, var_info] = children[..] else {
        panic!("{} children", children.len())
    };
    let (key, _, tables) = version_node(string_info);
    assert_eq!((key.as_str(), tables.len()), ("StringFileInfo", 1));
    let (key, _, strings) = version_node(tables[0]);
    assert_eq!(key, "040904B0");
    let strings: Vec<(String, String)> = strings
        .iter()
        .map(|s| {
            let (key, value, _) = version_node(s);
            let units: Vec<u16> = value
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            let (text, nul) = units.split_at(units.len() - 1);
            assert_eq!(nul, [0], "{key}'s value ends in its NUL");
            (key, String::from_utf16(text).unwrap())
        })
        .collect();
    let want = [
        ("CompanyName", "Nomo"),
        ("FileDescription", "Nomo engine"),
        ("FileVersion", "2.5.8"),
        ("InternalName", "nomo"),
        ("LegalCopyright", "Copyright (c) 2026 KarrixLee"),
        ("OriginalFilename", "nomo.exe"),
        ("ProductName", "Nomo"),
        ("ProductVersion", "2.5.8"),
    ];
    assert_eq!(
        strings,
        want.map(|(k, v)| (k.to_owned(), v.to_owned())),
        "the string table"
    );
    let licence = engine_file("../LICENSE");
    assert!(
        licence.contains("Copyright (c) 2026 KarrixLee"),
        "LegalCopyright no longer matches LICENSE's holder"
    );
    let (key, _, vars) = version_node(var_info);
    assert_eq!(key, "VarFileInfo");
    let (key, translation, _) = version_node(vars[0]);
    assert_eq!(
        (key.as_str(), translation),
        ("Translation", &[0x09, 0x04, 0xB0, 0x04][..])
    );
    for bad in ["2.5", "2.5.8.1", "2.5.8-dev", "70000.0.0", ""] {
        assert_eq!(
            build_script::version_info("nomo", "Nomo engine", bad),
            None,
            "{bad:?}"
        );
    }
}

/// The resource files build.rs hands link.exe: each opens with the empty entry, then `nomo` has its manifest and
/// version, Nomo Desktop its icon frames, the icon group and its version. Each entry's header and data read back
/// at the sizes it states, 4-byte aligned, to the file's last byte.
#[test]
fn the_resource_files_list_what_each_binary_carries() {
    let ico = std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/bin/nomo-desktop/glyphs/app-icon.ico"),
    )
    .unwrap();
    let entries = |res: &[u8]| {
        let mut at = 0;
        let mut found = Vec::new();
        while at < res.len() {
            let dword = |i: usize| {
                usize::try_from(u32::from_le_bytes(
                    res[at + 4 * i..at + 4 * i + 4].try_into().unwrap(),
                ))
                .unwrap()
            };
            let (size, header) = (dword(0), dword(1));
            assert_eq!(header, 32);
            let word = |i: usize| u16::from_le_bytes([res[at + i], res[at + i + 1]]);
            found.push((word(10), word(14)));
            at = (at + header + size).next_multiple_of(4);
        }
        assert_eq!(at, res.len());
        found
    };
    let nomo = build_script::windows_res("nomo", "2.5.8", &ico).unwrap();
    assert_eq!(entries(&nomo), [(0, 0), (24, 1), (16, 1)]);
    assert!(
        build_script::ENGINE_MANIFEST.contains(r#"level="asInvoker""#),
        "nomo.exe runs as its caller"
    );
    let desktop = build_script::windows_res("nomo-desktop", "2.5.8", &ico).unwrap();
    let kinds: Vec<u16> = entries(&desktop).iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds.first(), Some(&0));
    assert!(kinds.contains(&3), "icon frames");
    assert_eq!(
        kinds[kinds.len() - 2..],
        [14, 16],
        "the icon group, then the version"
    );
    assert!(
        !kinds.contains(&24),
        "Nomo Desktop's manifest is link.exe's"
    );
    assert_eq!(
        build_script::windows_res("nomo-desktop", "2.5.8", b"not an icon"),
        None
    );
}

/// The data of the first resource of type `kind` in the PE file `exe`, found through its resource directory
/// (type, then name, then language), as the loader and Explorer find it.
#[cfg(windows)]
fn pe_resource(exe: &[u8], kind: u32) -> Option<&[u8]> {
    let word = |at: usize| usize::from(u16::from_le_bytes([exe[at], exe[at + 1]]));
    let dword = |at: usize| u32::from_le_bytes(exe[at..at + 4].try_into().unwrap());
    let at = |at: usize| usize::try_from(dword(at)).unwrap();
    let pe = at(0x3C);
    assert_eq!(&exe[pe..pe + 4], b"PE\0\0");
    let (sections, optional) = (word(pe + 6), pe + 24);
    assert_eq!(word(optional), 0x20B, "PE32+");
    // Data directory 2, the resource table, of a PE32+ optional header.
    let rva = at(optional + 112 + 2 * 8);
    let table = optional + word(pe + 20);
    let (va, raw) = (0..sections)
        .map(|i| table + 40 * i)
        .map(|s| (at(s + 12), at(s + 20), at(s + 8)))
        .find(|&(va, _, size)| (va..va + size).contains(&rva))
        .map(|(va, raw, _)| (va, raw))?;
    let file = |rva: usize| rva - va + raw;
    let root = file(rva);
    // A directory's entries (8 bytes: id, then the offset from the root; high bit: another directory) follow
    // its 16-byte header, named ones first.
    let entry = |dir: usize, id: Option<u32>| {
        let count = word(dir + 12) + word(dir + 14);
        (0..count)
            .map(|i| dir + 16 + 8 * i)
            .find(|&e| id.is_none_or(|id| dword(e) == id))
            .map(|e| dword(e + 4))
    };
    let mut dir = root;
    for id in [Some(kind), None] {
        let next = entry(dir, id)?;
        assert!(next & 0x8000_0000 != 0, "a directory");
        dir = root + usize::try_from(next & 0x7FFF_FFFF).unwrap();
    }
    let leaf = root + usize::try_from(entry(dir, None)?).unwrap();
    let (data, size) = (file(at(leaf)), at(leaf + 4));
    Some(&exe[data..data + size])
}

/// The AV audit of 2026-12-12, on the files cargo linked: `nomo.exe` carries its version resource and its
/// `asInvoker` manifest, Nomo Desktop its version resource beside its icon and link.exe's manifest, byte for byte
/// what build.rs wrote.
#[cfg(windows)]
#[test]
fn the_windows_exes_carry_their_version_and_manifest() {
    let version = env!("CARGO_PKG_VERSION");
    let nomo = std::fs::read(support::nomo_file()).unwrap();
    assert_eq!(
        pe_resource(&nomo, 16),
        build_script::version_info("nomo", "Nomo engine", version).as_deref()
    );
    assert_eq!(
        pe_resource(&nomo, 24),
        Some(build_script::ENGINE_MANIFEST.as_bytes())
    );
    let desktop = std::fs::read(support::nomo_desktop_file()).unwrap();
    assert_eq!(
        pe_resource(&desktop, 16),
        build_script::version_info("nomo-desktop", "Nomo Desktop", version).as_deref()
    );
    assert!(pe_resource(&desktop, 14).is_some(), "the icon");
    let manifest = String::from_utf8_lossy(pe_resource(&desktop, 24).unwrap()).into_owned();
    assert!(
        manifest.contains("asInvoker") && manifest.contains("PerMonitorV2"),
        "{manifest}"
    );
}
