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
    Answered {
        #[serde(rename = "match")]
        matched: bool,
        outcome: &'a str,
        src: &'a str,
    },
    LocalAnswer {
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
    /// `no-card`: nothing was ever posted, so nothing was sent.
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
}

impl Tracer {
    pub fn new(file: TraceFile, clock: Clock) -> Self {
        Self { file, clock }
    }

    /// Append one event. Best-effort: a trace write never fails the hold.
    pub fn trace(&self, event: &Trace<'_>) {
        self.file.write(self.clock.now(), event);
    }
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
