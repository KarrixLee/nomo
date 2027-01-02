//! The blocking approval hold (`core/permission.ts`, `core/decision-poll.ts`). Fail-open is absolute: any
//! error, timeout, signal or panic ends the hold with exit 0 and nothing on stdout, so the agent's own
//! dialog appears and the agent is never blocked on our infrastructure. The ONLY thing ever written to
//! stdout is one decision line on a genuine phone answer.
//!
//! This file holds the hold's trace vocabulary (`permission-trace.log`), shared by every hold module: one
//! typed event per line, never a message or a payload (a hook payload can hold secrets).

pub mod approvals;
pub mod card;
pub mod codex_policy;
pub mod diff;
pub mod emit;
pub mod grant;
pub mod local_answer;
pub mod loopback;
pub mod poll;
pub mod questions;
pub mod run;

use serde::Serialize;

use crate::base::clock::Clock;
use crate::base::trace::TraceFile;

/// One `permission-trace.log` line after `{ts, pid}`. Key names and order are TypeScript's.
#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
pub enum Trace<'a> {
    StdinRead {
        /// UTF-16 length of the stdin text (`raw.length`).
        bytes: usize,
    },
    Exit(Exit<'a>),
    Start {
        session_id: &'a str,
        tool_name: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        permission_mode: Option<&'a str>,
        /// NOM-234: the subagent boolean is `hasAgentId`, never `agent` (that key is the agent KIND).
        #[serde(rename = "hasAgentId")]
        has_agent_id: bool,
    },
    ModeGateBypass {
        reason: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        mode: Option<&'a str>,
        tool_name: &'a str,
    },
    CodexReviewer {
        disposition: &'a str,
        reason: &'a str,
    },
    Posted {
        #[serde(rename = "requestId")]
        request_id: &'a str,
        round: u8,
        attempt: u8,
        status: u16,
        ts: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        hold: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<&'a str>,
    },
    Withdraw(Withdraw<'a>),
    PollBegin {
        seq: u32,
        #[serde(rename = "budgetMs")]
        budget_ms: u64,
    },
    PollEnd {
        seq: u32,
        outcome: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
        #[serde(skip_serializing_if = "Option::is_none")]
        ms: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<&'a str>,
    },
    PostTimeoutLanded {
        status: &'a str,
    },
    Hold {
        hold: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<&'a str>,
    },
    HoldRetryWait {
        #[serde(rename = "delayMs")]
        delay_ms: u64,
    },
    Release {
        reason: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_name: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reads: Option<u32>,
    },
    Emit {
        decision: &'a str,
        #[serde(rename = "hasMessage", skip_serializing_if = "Option::is_none")]
        has_message: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        mode: Option<&'a str>,
    },
    AnswerUnknownDecision {},
    /// An opened blob that is not a phone answer (plan D84).
    AnswerForeign {
        src: &'a str,
    },
    Answered {
        #[serde(rename = "match")]
        matched: bool,
        outcome: &'a str,
        src: &'a str,
    },
    LocalAnswer {
        seq: u32,
        /// `tool-result`: the call's own result in the transcript ([`local_answer::ToolResultProbe`]).
        #[serde(skip_serializing_if = "Option::is_none")]
        via: Option<&'a str>,
    },
    /// No resolve frame was left for the courier after a terminal answer (`outbox/resolve.rs`): `switch`,
    /// `untrusted` or `write-failed`. The hook resolves directly.
    ResolveFrame {
        refused: &'a str,
    },
    /// The terminal-answer watch found this prompt's call waiting (`seq` 0: before the card went up).
    LocalAnswerWatch {
        seq: u32,
    },
    Giveup {
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
        #[serde(skip_serializing_if = "Option::is_none")]
        strikes: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        misses: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stalled: Option<bool>,
    },
    Expired {
        status: &'a str,
    },
    Superseded {
        status: &'a str,
    },
    LanPoll {
        result: &'a str,
    },
    FullText {
        what: &'a str,
        chars: usize,
        status: u16,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<&'a str>,
    },
    Signal {
        signal: &'a str,
    },
    ExitEvent {
        code: i32,
    },
}

/// The `exit` line: why the hold ended. Each reason carries only its own keys (the field order here is
/// TypeScript's for every combination that occurs).
#[derive(Debug, Default, Serialize)]
pub struct Exit<'a> {
    pub reason: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_dialog_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<&'a str>,
    /// An error's CLASS only, never its message (a parse error quotes the payload it choked on).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'a str>,
    /// Digits only: where a JSON syntax error was reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pos: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stalled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub src: Option<&'a str>,
}

impl<'a> Exit<'a> {
    pub fn reason(reason: &'a str) -> Self {
        Exit {
            reason,
            ..Exit::default()
        }
    }
}

/// The `withdraw` line after an exit that retires the phone card (nomo #65): the exit's own tag, then the
/// outcome of `POST /v1/cc/decision/resolve`. No withdraw line after an exit = the process died mid-try.
#[derive(Debug, Default, Serialize)]
pub struct Withdraw<'a> {
    pub reason: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub src: Option<&'a str>,
    /// The relay answered 2xx.
    #[serde(rename = "resolveSent")]
    pub resolve_sent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// `timeout` / `network` when nothing answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'a str>,
    /// `no-card`: nothing was ever posted, so nothing was sent. `courier`: the helper's courier claimed the
    /// resolve frame and sends it (`outbox/resolve.rs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<&'a str>,
}

/// Which of two raced futures finished first.
#[derive(Debug)]
pub enum Either<A, B> {
    Left(A),
    Right(B),
}

/// Poll two futures and return the first to finish; the other is left as it was, so the caller may keep
/// awaiting it (`Promise.race` without losing the loser). Pass pinned references (`std::pin::pin!`), and
/// never race a future that already finished.
pub async fn race<A, B>(a: &mut A, b: &mut B) -> Either<A::Output, B::Output>
where
    A: std::future::Future + Unpin,
    B: std::future::Future + Unpin,
{
    use std::task::Poll;
    std::future::poll_fn(|cx| {
        if let Poll::Ready(v) = std::pin::Pin::new(&mut *a).poll(cx) {
            return Poll::Ready(Either::Left(v));
        }
        if let Poll::Ready(v) = std::pin::Pin::new(&mut *b).poll(cx) {
            return Poll::Ready(Either::Right(v));
        }
        Poll::Pending
    })
    .await
}

/// The hold's trace sink: `permission-trace.log`, stamped with the engine clock (`NOMO_TEST_NOW_MS`).
#[derive(Debug)]
pub struct Tracer {
    file: TraceFile,
    clock: Clock,
    /// Set last on every line: `"opencode"` for the OpenCode bridge's holds (`ocTrace`), else nothing.
    agent: Option<&'static str>,
}

impl Tracer {
    pub fn new(file: TraceFile, clock: Clock) -> Self {
        Self {
            file,
            clock,
            agent: None,
        }
    }

    /// The same sink, tagging every line with `agent` last.
    #[must_use]
    pub fn tagged(self, agent: Option<&'static str>) -> Self {
        Self { agent, ..self }
    }

    /// Append one event. Best-effort: a trace write never fails the hold.
    pub fn trace(&self, event: &Trace<'_>) {
        self.file.write_tagged(self.clock.now(), event, self.agent);
    }
}

/// The tag a hold's trace lines carry for `agent`: only OpenCode's are tagged (its TypeScript sink,
/// `ocTrace`, wrote `agent:"opencode"` last on every line; the hook agents' lines carry none).
pub fn trace_agent_tag(agent: crate::agents::Agent) -> Option<&'static str> {
    (agent == crate::agents::Agent::OpenCode).then_some("opencode")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::json::to_js_json;

    #[test]
    fn trace_lines_keep_typescripts_keys() {
        let line = |t: &Trace<'_>| to_js_json(t).unwrap();
        assert_eq!(
            line(&Trace::Exit(Exit {
                mode: Some("auto"),
                codex_dialog_mode: Some(true),
                ..Exit::reason("mode")
            })),
            r#"{"event":"exit","reason":"mode","mode":"auto","codex_dialog_mode":true}"#
        );
        assert_eq!(
            line(&Trace::Withdraw(Withdraw {
                reason: "abandoned",
                seq: Some(0),
                skipped: Some("no-card"),
                ..Withdraw::default()
            })),
            r#"{"event":"withdraw","reason":"abandoned","seq":0,"resolveSent":false,"skipped":"no-card"}"#
        );
        assert_eq!(
            line(&Trace::AnswerUnknownDecision {}),
            r#"{"event":"answer-unknown-decision"}"#
        );
        assert_eq!(
            line(&Trace::PollBegin {
                seq: 1,
                budget_ms: 4000
            }),
            r#"{"event":"poll-begin","seq":1,"budgetMs":4000}"#
        );
        assert_eq!(
            line(&Trace::ExitEvent { code: 0 }),
            r#"{"event":"exit-event","code":0}"#
        );
        assert_eq!(
            line(&Trace::Start {
                session_id: "s1",
                tool_name: "Bash",
                permission_mode: None,
                has_agent_id: false
            }),
            r#"{"event":"start","session_id":"s1","tool_name":"Bash","hasAgentId":false}"#
        );
    }
}

/// The M4 golden vectors (`spec/vectors/m4-*.json`, generated from the TypeScript engine's REAL
/// `runPermissionHook` before M13; frozen fixtures since).
#[cfg(test)]
mod vector_tests {
    use serde_json::Value;

    use crate::agents::Agent;
    use crate::base::json::{JsonObject, from_object_text, parse_object};
    use crate::crypto::vectors::{rows, str_at};
    use crate::wire::blob::format_decision_hold_debug;

    fn agent(v: &Value) -> Agent {
        Agent::parse(str_at(v, "/input/agent")).unwrap()
    }

    fn object(v: &Value) -> JsonObject {
        parse_object(&v.to_string()).unwrap()
    }

    #[test]
    fn card_vectors() {
        for r in rows("m4-card.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let base = parse_object(str_at(&r, "/input/base")).unwrap();
            let tool_input = object(&i["toolInput"]);
            let request_id = str_at(&r, "/input/requestId");
            let pid = u32::try_from(i["pid"].as_u64().unwrap()).unwrap();
            let assembled = super::card::assemble(&super::card::CardInput {
                base: &base,
                tool_name: str_at(&r, "/input/toolName"),
                tool_input: &tool_input,
                request_id,
                grant: i["grant"].as_str(),
                card_extra: None,
                exact: None,
                detail: None,
                marker_dbg: &format_decision_hold_debug(request_id, pid, None),
            })
            .unwrap();
            let e = &r["expected"];
            assert_eq!(assembled.card, str_at(&r, "/expected/card"), "{name}: card");
            assert_eq!(
                assembled.marker,
                str_at(&r, "/expected/marker"),
                "{name}: marker"
            );
            assert_eq!(
                assembled.detail_full.as_deref(),
                e["detailFull"].as_str(),
                "{name}: detailFull"
            );
            assert_eq!(
                assembled.questions_full_text.as_deref(),
                e["questionsFull"].as_str(),
                "{name}: questionsFull"
            );
        }
    }

    #[test]
    fn decision_line_vectors() {
        let dir = crate::base::fsx::testdir::TestDir::new("m4-lines");
        let tracer = super::Tracer::new(
            crate::base::trace::TraceFile::new(dir.path().join("t.log")),
            crate::base::clock::Clock::real(),
        );
        for r in rows("m4-lines.json") {
            let name = str_at(&r, "/name");
            // A raw text (when given) is read exactly as the hold reads stdin, so JSON.parse's key order counts.
            let tool_input = r["input"]["toolInputRaw"].as_str().map_or_else(
                || object(&r["input"]["toolInput"]),
                |raw| parse_object(raw).unwrap(),
            );
            let raw_suggestions: Option<Value> = r["input"]["suggestionsRaw"].as_str().map(|raw| {
                let mut v: Value = serde_json::from_str(raw).unwrap();
                crate::base::json::js_property_order(&mut v);
                v
            });
            let suggestions = raw_suggestions
                .as_ref()
                .or_else(|| Some(&r["input"]["suggestions"]).filter(|s| !s.is_null()));
            let answer_text = r["input"]["answer"].to_string();
            let mut scratch = None;
            let answer: super::emit::PhoneAnswer<'_> =
                from_object_text(&answer_text, &mut scratch).unwrap();
            let outcome = super::emit::decide(
                &super::emit::Request {
                    agent: agent(&r),
                    tool_name: str_at(&r, "/input/toolName"),
                    tool_input: &tool_input,
                    suggestions,
                },
                &answer,
                &tracer,
            );
            let (kind, line) = match &outcome {
                super::emit::Outcome::Emitted(l) => ("emitted", Some(l.as_str())),
                super::emit::Outcome::Released => ("released", None),
                super::emit::Outcome::KeepPolling => ("keep-polling", None),
            };
            assert_eq!(kind, str_at(&r, "/expected/outcome"), "{name}");
            // Plan 5.6 D1: where TypeScript's UTF-16 cut keeps half an emoji (sealed as a `\udXXX` escape),
            // Rust keeps U+FFFD.
            let want = r["expected"]["line"]
                .as_str()
                .map(|l| l.replace("\\ud83d", "\u{FFFD}"));
            assert_eq!(line, want.as_deref(), "{name}");
        }
    }

    #[test]
    fn json_order_vectors() {
        for r in rows("m4-json-order.json") {
            let name = str_at(&r, "/name");
            let mut obj = parse_object(str_at(&r, "/input/text")).unwrap();
            for entry in r["input"]["spread"].as_array().unwrap() {
                crate::base::json::set_key(
                    &mut obj,
                    entry["key"].as_str().unwrap(),
                    entry["value"].clone(),
                );
            }
            assert_eq!(
                crate::base::json::to_js_json(&obj).unwrap(),
                str_at(&r, "/expected"),
                "{name}"
            );
        }
    }

    #[test]
    fn grant_vectors() {
        for r in rows("m4-grant.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let got = match str_at(&r, "/input/kind") {
                "claude" => super::grant::claude_grant_text(
                    str_at(&r, "/input/toolName"),
                    Some(&i["suggestions"]).filter(|s| !s.is_null()),
                    str_at(&r, "/input/home"),
                ),
                "entry" => {
                    super::grant::grant_entry(str_at(&r, "/input/entryKind"), i["literal"].as_str())
                }
                _ => super::grant::join_grant(
                    &i["entries"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|e| e.as_str().unwrap().to_owned())
                        .collect::<Vec<_>>(),
                ),
            };
            assert_eq!(got, str_at(&r, "/expected"), "{name}");
        }
    }

    #[test]
    fn codex_policy_vectors() {
        use super::codex_policy::{
            ApprovalPolicy, prompt_user_rule_matches_text, turn_policy_from_rollout,
        };
        for r in rows("m4-codex-policy.json") {
            let name = str_at(&r, "/name");
            if str_at(&r, "/input/kind") == "prompt-user" {
                assert_eq!(
                    prompt_user_rule_matches_text(
                        str_at(&r, "/input/command"),
                        str_at(&r, "/input/text")
                    ),
                    r["expected"].as_bool().unwrap(),
                    "{name}"
                );
                continue;
            }
            let got =
                turn_policy_from_rollout(str_at(&r, "/input/text"), str_at(&r, "/input/turnId"));
            let e = &r["expected"];
            let Some(got) = got else {
                assert!(e.is_null(), "{name}");
                continue;
            };
            let policy = match &e["approvalPolicy"] {
                Value::String(s) if s == "never" => ApprovalPolicy::Never,
                Value::String(s) if s == "on-request" => ApprovalPolicy::OnRequest,
                Value::String(s) if s == "granular" => ApprovalPolicy::Granular,
                Value::String(s) if s == "untrusted" => ApprovalPolicy::Untrusted,
                Value::Object(_) => ApprovalPolicy::Structured,
                _ => ApprovalPolicy::Other,
            };
            assert_eq!(got.approval_policy, policy, "{name}");
            assert_eq!(
                got.approvals_reviewer.as_deref(),
                e["approvalsReviewer"].as_str(),
                "{name}"
            );
        }
    }

    #[test]
    fn misc_vectors() {
        for r in rows("m4-misc.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            match str_at(&r, "/input/kind") {
                "pending" => assert_eq!(
                    crate::agents::claude::tail_pending_approval(str_at(&r, "/input/tail")),
                    r["expected"].as_bool().unwrap(),
                    "{name}"
                ),
                "budget" => {
                    let mut b = super::poll::PollBudget::default();
                    for ms in i["observe"].as_array().unwrap() {
                        b.observe(ms.as_i64().unwrap());
                    }
                    let got: Vec<u64> = i["seqs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| {
                            u64::try_from(
                                b.next(u32::try_from(s.as_u64().unwrap()).unwrap())
                                    .as_millis(),
                            )
                            .unwrap()
                        })
                        .collect();
                    let want: Vec<u64> = r["expected"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_u64().unwrap())
                        .collect();
                    assert_eq!(got, want, "{name}");
                }
                _ => assert_eq!(
                    super::loopback::parse_lan_state(str_at(&r, "/input/raw"))
                        .map(|s| u64::from(s.port)),
                    r["expected"].as_u64(),
                    "{name}"
                ),
            }
        }
    }
}
