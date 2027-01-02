use super::*;

#[test]
fn codex_plugin_state_is_a_line_scan() {
    let toml = "[plugins.\"nomo@nomo\"]\n  enabled = false # off\n[hooks.state.\"nomo@nomo:a\"]\n[hooks.state.\"nomo@nomo:b\"]\n[hooks.state.\"nomo-cc@nomo:c\"]\nenabled = true\n";
    assert_eq!(
        parse_codex_plugin_state(toml),
        CodexPlugin {
            installed: true,
            enabled: false,
            trusted: 2,
            cc_trusted: 1,
            cc_disabled: false,
        }
    );
    assert_eq!(parse_codex_plugin_state("garbage ["), NO_CODEX_PLUGIN);
    // `\b`: `enabled = falsey` is no value; a plugin section with no key is enabled.
    assert!(parse_codex_plugin_state("[plugins.\"nomo@x\"]\nenabled = falsey\n").enabled);
    assert_eq!(enabled_value("enabled=true"), Some(true));
    assert_eq!(enabled_value("enabled =\tfalse,"), Some(false));
    assert_eq!(enabled_value("enabled = true_"), None);
}

#[test]
fn codex_hook_events_count_only_our_command() {
    let ours = r#"[{"hooks":[{"command":"node /x/codex-status.mjs"}]}]"#;
    let raw = format!(
        r#"{{"hooks":{{"Stop":{ours},"Start":{ours},"Other":[{{"hooks":[{{"command":"x"}}]}}],"Bad":5}}}}"#
    );
    assert_eq!(count_codex_hook_events(&raw), 2);
    assert_eq!(
        count_codex_hook_events(&format!(r#"{{"hooks":[{ours}]}}"#)),
        1
    );
    for bad in [
        "",
        "null",
        "5",
        r#"{"hooks":null}"#,
        r#"{"hooks":"x"}"#,
        "{",
    ] {
        assert_eq!(count_codex_hook_events(bad), 0, "{bad}");
    }
}

#[test]
fn ages_floor() {
    assert_eq!(human_age(-5.0), "0s ago");
    assert_eq!(human_age(59_999.0), "59s ago");
    assert_eq!(human_age(60_000.0), "1m ago");
    assert_eq!(human_age(3_600_000.0 * 23.9), "23h ago");
    assert_eq!(human_age(86_400_000.0 * 2.5), "2d ago");
    assert_eq!(plain_age(59_000.0), "just now");
    assert_eq!(plain_age(120_000.0), "2 min ago");
    assert_eq!(plain_age(3_600_000.0), "1 hour ago");
    assert_eq!(plain_age(7_200_000.0), "2 hours ago");
    assert_eq!(plain_age(86_400_000.0), "1 day ago");
    assert_eq!(plain_age(3.0 * 86_400_000.0), "3 days ago");
}

#[test]
fn hooks_stale_rule() {
    let now = 1_000_000_000_000.0;
    let min = 60_000.0;
    assert!(!hooks_appear_stale(now, 0.0, 0.0));
    assert!(!hooks_appear_stale(now, now - 8.0 * 1440.0 * min, 0.0));
    assert!(hooks_appear_stale(now, now - min, 0.0));
    assert!(hooks_appear_stale(now, now - min, now - 12.0 * min));
    assert!(!hooks_appear_stale(now, now - min, now - 10.0 * min));
    assert!(!hooks_appear_stale(now, now - min, now));
}

#[test]
fn runtime_floor() {
    let fix = |n: &str, v: &str| runtime_floor_warning(n, v).and_then(|p| p.fix);
    assert_eq!(
        runtime_floor_warning("bun", "1.4.3").map(|p| p.what),
        Some("bun 1.4.3 is affected by CVE-2026-111497 (brotli decompression)".to_owned())
    );
    assert!(fix("bun", "1.4.3").is_some());
    assert!(fix("bun", "1.3.99").is_some());
    assert!(fix("bun", "1.4.4").is_none());
    assert!(fix("bun", "1.5.0-canary.1").is_none());
    assert_eq!(
        fix("node", "v22.23.3").as_deref(),
        Some("upgrade Node.js to 22.23.4 or newer")
    );
    assert!(fix("node", "v22.23.4").is_none());
    assert!(fix("node", "v20.1.0").is_none());
    assert!(fix("bun", "1.4").is_none());
    assert!(fix("bun", "1.x.0").is_none());
    // Number("") is 0, so an empty component is a 0, as in JavaScript.
    assert!(fix("bun", "1..4").is_some());
    assert!(
        hook_runtime().is_none(),
        "the Rust engine reports no JS runtime"
    );
}

#[test]
fn lan_trace_round_trip() {
    let t = 10_000_000.0;
    let line =
        |ago: f64, rest: &str| format!(r#"{{"ts":{},"pid":1,"event":"lan",{rest}}}"#, t - ago);
    let raw = [
        "torn\"lan\"line".to_owned(),
        line(
            300_000.0,
            r#""result":"bound","port":51234,"lid":"abcdef12-3456""#,
        ),
        line(120_000.0, r#""result":"hint","hosts":2"#),
        line(30_000.0, r#""result":"ok","op":"ping""#),
        line(10_000.0, r#""result":"reject","why":"decrypt""#),
    ]
    .join("\n");
    assert_eq!(
        render_lan_trace(&parse_lan_trace(&raw), t),
        [
            "listening on port 51234 (id abcdef12) since 5m ago",
            &format!("phone last reached {THIS_MACHINE} 30s ago (ping)"),
            "address last advertised 2m ago (2 interfaces)",
            "last request REFUSED 10s ago: decrypt",
        ]
    );
    assert_eq!(
        render_lan_trace(&parse_lan_trace(""), t),
        Vec::<String>::new()
    );
    let failed = [
        line(7_200_000.0, r#""result":"bind-failed","why":"EADDRINUSE""#),
        line(60_000.0, r#""result":"reject","why":"stale""#),
        line(5_000.0, r#""result":"ok","op":"""#),
    ]
    .join("\n");
    assert_eq!(
        render_lan_trace(&parse_lan_trace(&failed), t),
        [
            "NOT listening — bind failed 2h ago (EADDRINUSE)",
            &format!("phone last reached {THIS_MACHINE} 5s ago"),
            "address NEVER advertised — it rides on watchdog POSTs, so this needs an active session",
        ]
    );
    // Advertised, never reached; a hold's loopback answer-poll is not the phone.
    let hint = [
        line(60_000.0, r#""result":"hint","hosts":1"#),
        line(1_000.0, r#""result":"ok","op":"answer-poll""#),
    ]
    .join("\n");
    let mut want = vec!["not listening"];
    want.extend(NEVER_REACHED);
    want.push("address last advertised 1m ago (1 interface)");
    assert_eq!(render_lan_trace(&parse_lan_trace(&hint), t), want);
    if cfg!(windows) {
        assert!(NEVER_REACHED.concat().contains("Windows Firewall"));
    }
    // Windows, not the installed engine: no socket this start, whatever an earlier start bound.
    let not_installed = [
        line(
            600_000.0,
            r#""result":"bound","port":51234,"lid":"abcdef12""#,
        ),
        line(500_000.0, r#""result":"hint","hosts":1"#),
        line(2_000.0, r#""result":"bind-failed","why":"not-installed""#),
    ]
    .join("\n");
    assert_eq!(
        render_lan_trace(&parse_lan_trace(&not_installed), t),
        [NOT_INSTALLED]
    );
    // `String(lid)` for a non-string lid.
    let numeric = line(0.0, r#""result":"bound","port":1,"lid":123456789012"#);
    assert_eq!(
        parse_lan_trace(&numeric).bound.map(|b| b.2).as_deref(),
        Some("123456789012")
    );
}

#[test]
fn plain_lines() {
    let base = Plain {
        paired: true,
        pending: false,
        machine: Some("Mac"),
        approvals_on: false,
        last_activity_ago: Some(120_000.0),
        agent_set_up: true,
        agent_problem: true,
    };
    assert_eq!(
        plain_status_lines(&base),
        [
            "✅ Connected to your phone as “Mac” · Phone approvals: paused · Last activity: 2 min ago",
            "⚠️ Nomo hasn't heard from Antigravity lately. Restart Antigravity — if that doesn't help, run the Nomo installer again (bunx nomo-ai --antigravity).",
            "⏸️ Phone approvals are paused. Type /nomo-approvals on to turn them back on.",
        ]
    );
    let unpaired = Plain {
        paired: false,
        pending: true,
        agent_set_up: false,
        ..base
    };
    assert_eq!(plain_status_lines(&unpaired).len(), 2);
}

#[test]
fn audience_is_the_first_agent_word() {
    let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        parse_audience(&args(&["--plain", "codex", "claude"])),
        Some(Agent::Codex)
    );
    assert_eq!(parse_audience(&args(&["gemini"])), None);
}

#[test]
fn layout_columns() {
    assert_eq!(row("Phone", "x"), "Phone         x");
    assert_eq!(sub_row("Hooks", "x"), "  Hooks       x");
    assert_eq!(cont("! y"), format!("{}! y", " ".repeat(14)));
}

/// `spec/vectors/ledger-status-cmd.json`: `parseCodexPluginState`, `parseLanTrace` (numbers compared as
/// JavaScript prints them), `hooksAppearStale`, `runtimeFloorWarning`, `humanAge` and `plainAge`.
#[test]
fn ledger_status_cmd_vectors() {
    use crate::crypto::vectors::{rows, str_at};
    use serde_json::{Value, json};
    let num = |x: f64| -> Value { serde_json::from_str(&js_number_text(x)).unwrap() };
    let with_text = |ts: f64, key: &str, text: Option<&String>| {
        let mut v = json!({ "ts": num(ts) });
        if let Some(t) = text {
            v[key] = json!(t);
        }
        v
    };
    for r in rows("ledger-status-cmd.json") {
        let name = str_at(&r, "/name");
        let i = &r["input"];
        let f = |k: &str| i[k].as_f64().unwrap();
        let got = match name.split(' ').next().unwrap() {
            "parseCodexPluginState" => {
                let s = parse_codex_plugin_state(str_at(&r, "/input/toml"));
                json!({ "installed": s.installed, "enabled": s.enabled, "trusted": s.trusted, "ccTrusted": s.cc_trusted })
            }
            "parseLanTrace" => {
                let t = parse_lan_trace(str_at(&r, "/input/raw"));
                let mut v = json!({});
                if let Some((ts, port, lid)) = &t.bound {
                    v["bound"] = json!({ "ts": num(*ts), "port": serde_json::from_str::<Value>(port).unwrap(), "lid": lid });
                }
                if let Some((ts, hosts)) = t.hint {
                    v["hint"] = json!({ "ts": num(ts), "hosts": num(hosts) });
                }
                if let Some((ts, why)) = &t.reject {
                    v["reject"] = with_text(*ts, "why", why.as_ref());
                }
                if let Some((ts, op)) = &t.served {
                    v["served"] = with_text(*ts, "op", op.as_ref());
                }
                if let Some((ts, why)) = &t.bind_failed {
                    v["bindFailed"] = with_text(*ts, "why", why.as_ref());
                }
                v
            }
            "hooksAppearStale" => json!(hooks_appear_stale(
                f("now"),
                f("sessionMtime"),
                f("hookStamp")
            )),
            "runtimeFloorWarning" => {
                runtime_floor_warning(str_at(&r, "/input/name"), str_at(&r, "/input/version"))
                    .map_or(Value::Null, |p| json!({ "what": p.what, "fix": p.fix }))
            }
            "humanAge" => json!(human_age(f("ms"))),
            "plainAge" => json!(plain_age(f("ms"))),
            other => panic!("unhandled status row {other}"),
        };
        assert_eq!(got, r["expected"], "{name}");
    }
}

/// AG-149 (the Cursor adapter's status seams): `hooksNotFiringHint` is Cursor's own text; the
/// hooks-not-firing check looks for `.jsonl` transcripts under `<cursorHome>/projects` and for the
/// `last-hook-cursor` stamp.
#[test]
fn cursor_hooks_not_firing_seams() {
    use crate::base::fsx::testdir::TestDir;
    let hint = "run `bunx nomo-ai --cursor` again, then restart Cursor (Settings → Hooks shows what it loaded)";
    assert_eq!(not_firing_hint(Agent::Cursor), hint);

    let dir = TestDir::new("status-cursor");
    let root = dir.path().to_string_lossy().into_owned();
    let cursor = format!("{root}/cursor");
    let paths = StatePaths::at(dir.path().join("state"));
    std::fs::create_dir_all(paths.sessions_dir()).unwrap();
    std::fs::write(
        paths.config(),
        r#"{"url":"http://127.0.0.1:9","pairingId":"0123456789abcdef0123456789abcdef","pcSecret":"s","e2eKeyB64":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
    )
    .unwrap();
    let env = |k: &str| match k {
        "HOME" => Some(format!("{root}/home")),
        "CURSOR_CONFIG_DIR" => Some(cursor.clone()),
        _ => None,
    };
    let no_socket = || false;
    let lines = || {
        let inputs = Inputs {
            paths: &paths,
            env: &env,
            now: ms_f64(Seams::from_env(&|_: &str| None).clock.now()),
            outbox_env_off: false,
            codex_socket: &no_socket,
        };
        status_lines(&inputs, Some(Agent::Cursor), false)
    };
    let not_firing = |out: &[String]| out.iter().any(|l| l.contains("NOT FIRING"));
    let hinted = |out: &[String]| out.iter().any(|l| l.ends_with(&format!("→ {hint}")));

    let project = format!("{cursor}/projects/p");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(format!("{project}/chat.json"), "{}").unwrap();
    std::fs::create_dir_all(format!("{cursor}/sessions")).unwrap();
    std::fs::write(format!("{cursor}/sessions/chat.jsonl"), "{}").unwrap();
    let out = lines();
    assert!(
        !not_firing(&out),
        "only a .jsonl under <cursorHome>/projects counts: {out:#?}"
    );

    std::fs::write(format!("{project}/chat.jsonl"), "{}").unwrap();
    let out = lines();
    assert!(not_firing(&out), "{out:#?}");
    assert!(hinted(&out), "{out:#?}");

    std::fs::write(
        paths.last_hook(Agent::Cursor),
        ms_f64(Seams::from_env(&|_: &str| None).clock.now()).to_string(),
    )
    .unwrap();
    assert!(paths.last_hook(Agent::Cursor).ends_with("last-hook-cursor"));
    let out = lines();
    assert!(
        !not_firing(&out),
        "the last-hook-cursor stamp is the liveness proof: {out:#?}"
    );
    assert!(out.iter().any(|l| l.contains("firing · last")), "{out:#?}");
}

/// The Approvals row follows the switch and the plan on every OS: Windows holds Claude Code and OpenCode
/// prompts too since 2.5.8, so its old "not on Windows yet" row is gone.
#[test]
fn the_approvals_row_follows_the_switch_on_every_os() {
    use crate::base::fsx::testdir::TestDir;
    let dir = TestDir::new("status-approvals");
    let root = dir.path().to_string_lossy().into_owned();
    let paths = StatePaths::at(dir.path().join("state"));
    std::fs::create_dir_all(paths.sessions_dir()).unwrap();
    std::fs::write(
        paths.config(),
        r#"{"url":"http://127.0.0.1:9","pairingId":"0123456789abcdef0123456789abcdef","pcSecret":"s","e2eKeyB64":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
    )
    .unwrap();
    let env = |k: &str| (k == "HOME").then(|| format!("{root}/home"));
    let no_socket = || false;
    let now = ms_f64(Seams::from_env(&|_: &str| None).clock.now());
    let approvals = || {
        let inputs = Inputs {
            paths: &paths,
            env: &env,
            now,
            outbox_env_off: false,
            codex_socket: &no_socket,
        };
        let out = status_lines(&inputs, Some(Agent::Claude), false);
        let at = out.iter().position(|l| l.starts_with("Approvals")).unwrap();
        out[at..].iter().take(2).cloned().collect::<Vec<_>>()
    };

    assert_eq!(
        approvals()[0],
        row(
            "Approvals",
            "on — permission prompts are held and sent to your phone"
        )
    );
    std::fs::write(paths.no_hold(), "").unwrap();
    assert_eq!(
        approvals(),
        [
            row(
                "Approvals",
                "PAUSED — prompts stay in this terminal, your phone is never asked"
            ),
            cont("→ run /nomo-cc:approvals on"),
        ]
    );
    std::fs::write(paths.free_mode(), (now - 60_000.0).to_string()).unwrap();
    assert_eq!(
        approvals()[0],
        row(
            "Approvals",
            "off — free pairing, prompts stay in this terminal"
        )
    );
}

/// The LAN trace's `lid` is shown through `String(v)`, which walks nested arrays: a trace value as deep as a
/// parse allows (the line object, then 511 arrays) is written out on the smallest stack.
#[test]
fn a_trace_value_nested_to_the_depth_limit_is_written_on_a_small_stack() {
    use crate::base::json::{MAX_DEPTH, deep};
    let lid = deep::on_small_stack(|| js_string(&deep::value(&deep::arrays(MAX_DEPTH - 1))));
    assert_eq!(lid, "1");
}

#[test]
fn the_cloud_push_row_reads_the_last_socket_line() {
    let t = 10_000_000.0;
    let at = |ago: f64, rest: &str| {
        format!(
            r#"{{"ts":{},"pid":1,"event":"cmd-socket",{rest}}}"#,
            t - ago
        )
    };
    assert_eq!(render_cmd_socket("", t), None);
    let open = [
        at(90_000.0, r#""result":"backoff","why":"network","ms":1000"#),
        at(60_000.0, r#""result":"open""#),
    ]
    .join("\n");
    assert_eq!(
        render_cmd_socket(&open, t).as_deref(),
        Some("open since 1m ago — phone commands arrive at once")
    );
    let refused = [
        open,
        at(5_000.0, r#""result":"refused","status":403"#),
        "{torn".to_owned(),
    ]
    .join("\n");
    assert_eq!(
        render_cmd_socket(&refused, t).as_deref(),
        Some(
            "refused 5s ago (HTTP 403) — not retried until re-paired; commands ride the check-ins"
        )
    );
    assert_eq!(
        render_cmd_socket(
            &at(2_000.0, r#""result":"backoff","code":4409,"ms":4000"#),
            t
        )
        .as_deref(),
        Some("reconnecting (code 4409), next try 4 s after 2s ago; commands ride the check-ins")
    );
}

/// NOM-307: the `Usage` row names the last reading, its source, the error state and the last upload.
#[test]
fn the_usage_row_says_what_was_read_how_and_when_it_reached_the_phone() {
    use crate::usage::{Read, ReadState, UsageState, Why};
    let now = 1_765_100_000_000_i64;
    #[expect(clippy::cast_precision_loss, reason = "test epoch ms")]
    let at = |ms: i64| ms as f64;
    assert_eq!(
        usage_rows(&UsageState::default(), true, at(now)),
        ["off (no-usage file) — usage limits are not read or sent"]
    );
    assert_eq!(
        usage_rows(&UsageState::default(), false, at(now)),
        [
            "Antigravity: not read yet (the watchdog runs `agy usage` while it is up)",
            "Muse Code: not read yet (the watchdog runs `muse usage` while it is up)"
        ]
    );
    let mut state = UsageState::default();
    state
        .muse
        .apply(Read::failed(ReadState::NotInstalled, None, None), now);
    state.antigravity.apply(
        Read {
            ver: Some("1.5.22".to_owned()),
            ..Read::ok(Vec::new())
        },
        now - 4 * 60_000,
    );
    state.upload.at = Some(now - 4 * 60_000);
    state.upload.tried = state.upload.at;
    assert_eq!(
        usage_rows(&state, false, at(now)),
        [
            "Antigravity: read 4m ago with agy 1.5.22",
            "Muse Code: muse not found (checked 0s ago)",
            "sent to your phone 4m ago"
        ]
    );
    state.antigravity.apply(
        Read::failed(ReadState::Error, Some(Why::Timeout), None),
        now - 60_000,
    );
    state.upload.tried = Some(now - 60_000);
    state.upload.status = Some(404);
    assert_eq!(
        usage_rows(&state, false, at(now)),
        [
            "Antigravity: last read failed 1m ago (timeout), retrying within 15 min; last good reading 4m ago",
            "Muse Code: muse not found (checked 0s ago)",
            "last send to your phone failed 1m ago (HTTP 404), last sent 4m ago"
        ]
    );
    state.antigravity.apply(
        Read::failed(ReadState::TooOld, None, Some("1.5.5".to_owned())),
        now,
    );
    assert_eq!(
        usage_rows(&state, false, at(now))
            .first()
            .map(String::as_str),
        Some("Antigravity: needs agy 1.5.22 or newer (found 1.5.5) — update agy")
    );
    state
        .antigravity
        .apply(Read::failed(ReadState::SignedOut, None, None), now);
    assert_eq!(
        usage_rows(&state, false, at(now))
            .first()
            .map(String::as_str),
        Some("Antigravity: agy is not signed in (checked 0s ago) — run agy once to sign in")
    );
    state
        .antigravity
        .apply(Read::failed(ReadState::NotInstalled, None, None), now);
    assert_eq!(
        usage_rows(&state, false, at(now))
            .first()
            .map(String::as_str),
        Some("Antigravity: agy not found (checked 0s ago)")
    );
}

/// The same row for Muse Code: too old, no limits yet (not a failure), and a failed read.
#[test]
fn the_usage_row_of_muse_code() {
    use crate::usage::{Read, ReadState, UsageState, Why};
    let now = 1_765_100_000_000_i64;
    #[expect(clippy::cast_precision_loss, reason = "test epoch ms")]
    let at = |ms: i64| ms as f64;
    let muse = |read: Read| {
        let mut state = UsageState::default();
        state.muse.apply(read, now);
        usage_rows(&state, false, at(now)).into_iter().nth(1)
    };
    assert_eq!(
        muse(Read::failed(
            ReadState::TooOld,
            None,
            Some("1.4.12".to_owned())
        ))
        .as_deref(),
        Some("Muse Code: needs muse 1.4.13 or newer (found 1.4.12) — update muse")
    );
    assert_eq!(
        muse(Read::failed(ReadState::Error, Some(Why::NoData), None)).as_deref(),
        Some(
            "Muse Code: no limits from Meta yet (asked 0s ago) — they come after your next message in muse"
        )
    );
    assert_eq!(
        muse(Read::failed(ReadState::Error, Some(Why::Timeout), None)).as_deref(),
        Some("Muse Code: last read failed 0s ago (timeout), retrying within 15 min")
    );
}

/// NOM-338: the Desktop row exists only on a computer that runs (or ran) Nomo Desktop, and says whether it
/// runs and what start at login is.
#[test]
fn the_desktop_row() {
    let dir = crate::base::fsx::testdir::TestDir::new("status-desktop");
    let paths = StatePaths::at(dir.path());
    assert_eq!(desktop_row(&paths), None, "never ran: no row");
    std::fs::write(paths.login_item(), "turned-off").unwrap();
    let (off, at) = if cfg!(windows) {
        (
            format!(
                "turned off — switch it on in Task Manager > Startup apps (Startup on Windows 10), or run {} if Nomo is not listed",
                terminal_command(&paths, "reset")
            ),
            "sign-in",
        )
    } else {
        ("turned off in System Settings".to_owned(), "login")
    };
    assert_eq!(
        desktop_row(&paths).as_deref(),
        Some(
            format!("Nomo app not running — the helper stops when idle · start at {at} {off}")
                .as_str()
        )
    );
    std::fs::write(paths.no_login_item(), "").unwrap();
    let claim = crate::desktop::claim_companion(&paths);
    assert!(claim.is_ok());
    assert_eq!(
        desktop_row(&paths),
        Some(format!(
            "Nomo app running (pid {}) — keeps the helper running while paired · start at {at} off",
            std::process::id()
        ))
    );
}
