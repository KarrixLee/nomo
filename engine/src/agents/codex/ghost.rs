//! Codex sessions that must not become phone rows: app-server child ghosts, subagent / headless /
//! promptless rollouts, top-level internal jobs, and the openai-codex companion broker
//! (`adapter.ts` `codexChildSessionGhost`, `codexRolloutCreationEvidence`,
//! `codexSessionCreationSuppression`; `shared.ts` `codexCompanionBrokerEvidence`).
//!
//! Every guard here is consulted only for a NEVER-tracked id (except the broker, which also retires an
//! existing row), and each is a DEFER: a later hook with real evidence creates the row normally.

use serde::Deserialize;
use serde_json::value::RawValue;

use super::rollout::{self, EventPayload};
use crate::agents::TrackedSession;
use crate::base::json::{LenientStr, Present, from_json_text, from_object_text};
use crate::base::jsstr::{is_js_whitespace, js_trim};
use crate::base::procs::Pid;

/// Why a never-tracked session's row was deferred, traced verbatim as `guard` and `reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Suppression {
    pub guard: &'static str,
    pub reason: &'static str,
}

/// `codexChildSessionGhost`: the ChatGPT.app `codex app-server` spawns child session ids with NO rollout
/// content that share their pid with the real session. Ghost iff the transcript prefix is blank AND some
/// OTHER non-provisional Codex session is tracked on the same pid.
pub fn child_session_ghost(
    session_id: &str,
    prefix: &str,
    hook_pid: Pid,
    tracked: &[TrackedSession],
) -> bool {
    js_trim(prefix).is_empty()
        && tracked.iter().any(|t| {
            t.session_id.as_str() != session_id
                && !t.provisional
                && t.is_codex()
                && t.pid == Some(hook_pid)
        })
}

/// What a bounded rollout prefix proves about how the session was created.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CreationEvidence {
    /// `session_meta` names a subagent source: sticky, wins even over a later user message.
    pub subagent: bool,
    /// A real user message, in either rollout form, that was not imported from another agent.
    pub has_user_message: bool,
    /// `session_meta` says `originator:"codex_exec"` or `source:"exec"`: a non-interactive one-shot.
    pub headless_exec: bool,
}

/// Is a `session_meta` source a subagent variant? Codex serialises enum variants as `{"subagent":{…}}`;
/// the bare string form is accepted too. Only the source variant itself counts, never a nested key.
fn subagent_source(source: &RawValue) -> bool {
    #[derive(Deserialize)]
    struct Variant {
        #[serde(default)]
        subagent: Present,
    }
    let text = source.get();
    let mut scratch = None;
    if text.starts_with('"') {
        return from_json_text::<String>(text, &mut scratch).as_deref() == Some("subagent");
    }
    from_object_text::<Variant>(text, &mut scratch).is_some_and(|v| v.subagent.0)
}

/// `codexRolloutCreationEvidence`.
pub fn creation_evidence(prefix: &str) -> CreationEvidence {
    #[derive(Deserialize)]
    struct Row<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: LenientStr<'a>,
        #[serde(borrow, default)]
        payload: Option<&'a RawValue>,
        #[serde(borrow, default)]
        source: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Meta<'a> {
        #[serde(borrow, default)]
        source: Option<&'a RawValue>,
        #[serde(borrow, default)]
        originator: LenientStr<'a>,
    }
    let mut evidence = CreationEvidence::default();
    for line in prefix.split('\n') {
        if js_trim(line).is_empty()
            || (!line.contains("session_meta") && !rollout::may_hold_user_message(line))
        {
            continue;
        }
        let mut scratch = None;
        let Some(row) = from_object_text::<Row<'_>>(line, &mut scratch) else {
            continue;
        };
        let mut payload_scratch = None;
        match row.kind.get() {
            Some("session_meta") => {
                let payload = row
                    .payload
                    .and_then(|p| from_object_text::<Meta<'_>>(p.get(), &mut payload_scratch));
                let is_null = |v: &&RawValue| v.get() == "null";
                // `payload?.source ?? r.source`: a null or absent payload source falls back.
                let payload_source = payload
                    .as_ref()
                    .and_then(|p| p.source)
                    .filter(|v| !is_null(v));
                let source = payload_source.or(row.source.filter(|v| !is_null(v)));
                if source.is_some_and(subagent_source) {
                    evidence.subagent = true;
                }
                let exec_source = payload_source.is_some_and(|s| {
                    let mut s_scratch = None;
                    from_json_text::<String>(s.get(), &mut s_scratch).as_deref() == Some("exec")
                });
                if payload.as_ref().and_then(|p| p.originator.get()) == Some("codex_exec")
                    || exec_source
                {
                    evidence.headless_exec = true;
                }
            }
            Some("event_msg") => {
                evidence.has_user_message |= row
                    .payload
                    .and_then(|p| {
                        from_object_text::<EventPayload<'_>>(p.get(), &mut payload_scratch)
                    })
                    .is_some_and(|e| e.is_user_message() && !e.is_imported());
            }
            _ => {}
        }
    }
    evidence
}

/// `codexSessionCreationSuppression`: a subagent rollout is suppressed for good; a headless exec too; any
/// other rollout waits for a REAL user message (the current `UserPromptSubmit`'s non-blank prompt counts,
/// as race-proof evidence before the JSONL flush). With a prompt but no rollout at all (blank prefix, no
/// file at `transcript_path`, no rollout named for the id) it is an app-server internal job.
pub fn creation_suppression(
    session_id: &str,
    prefix: &str,
    transcript_path: &str,
    hook_prompt: bool,
    codex_home: &str,
) -> Option<Suppression> {
    let evidence = creation_evidence(prefix);
    if evidence.subagent {
        return Some(Suppression {
            guard: "codex-subagent-rollout",
            reason: "session_meta.source is a subagent variant",
        });
    }
    if evidence.headless_exec {
        return Some(Suppression {
            guard: "codex-headless-exec",
            reason: "session_meta identifies a non-interactive codex exec run",
        });
    }
    if !evidence.has_user_message && !hook_prompt {
        return Some(Suppression {
            guard: "codex-promptless-rollout",
            reason: "no rollout user_message or UserPromptSubmit prompt yet",
        });
    }
    if !js_trim(prefix).is_empty() {
        return None;
    }
    if !transcript_path.is_empty() && std::fs::metadata(transcript_path).is_ok() {
        return None;
    }
    if rollout::rollout_exists_for_session(session_id, codex_home) {
        return None;
    }
    Some(Suppression {
        guard: "codex-internal-no-rollout",
        reason: "hook prompt exists but no transcript file or rollout can be found",
    })
}

// ---- the openai-codex companion broker ---------------------------------------------------------------

/// Which structural fingerprint proved a companion broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerMatch {
    /// An argv token whose basename is exactly `app-server-broker.mjs`.
    Script,
    /// The broker endpoint `unix://…/cxc-<…>/broker.sock`.
    Socket,
}

impl BrokerMatch {
    pub const fn as_str(self) -> &'static str {
        match self {
            BrokerMatch::Script => "app-server-broker.mjs",
            BrokerMatch::Socket => "cxc-broker-socket",
        }
    }
}

/// Proof that a Codex hook belongs to Claude's openai-codex companion broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrokerEvidence {
    pub pid: Pid,
    pub matched_by: BrokerMatch,
}

fn is_quote(c: char) -> bool {
    c == '"' || c == '\''
}

fn prev_char(s: &str, at: usize) -> Option<char> {
    s.get(..at).and_then(|h| h.chars().next_back())
}

/// Every byte offset where `needle` occurs in `hay`.
fn occurrences<'a>(hay: &'a str, needle: &'a str) -> impl Iterator<Item = usize> + 'a {
    hay.match_indices(needle).map(|(i, _)| i)
}

/// `/(?:^|[\/\s"'])codex(?:\.exe)?(?:["']?)\s+app-server(?:$|\s)/`.
pub fn is_codex_app_server(command: &str) -> bool {
    occurrences(command, "codex").any(|at| {
        let ok_before =
            prev_char(command, at).is_none_or(|c| c == '/' || is_js_whitespace(c) || is_quote(c));
        if !ok_before {
            return false;
        }
        let mut rest = command.get(at + "codex".len()..).unwrap_or("");
        rest = rest.strip_prefix(".exe").unwrap_or(rest);
        rest = rest.strip_prefix(is_quote).unwrap_or(rest);
        let after_ws = rest.trim_start_matches(is_js_whitespace);
        if after_ws.len() == rest.len() {
            return false;
        }
        after_ws
            .strip_prefix("app-server")
            .is_some_and(|tail| tail.chars().next().is_none_or(is_js_whitespace))
    })
}

/// `/(?:^|[\/\s"'=])app-server-broker\.mjs(?:$|[\s"'])/`.
fn has_broker_script(command: &str) -> bool {
    const NAME: &str = "app-server-broker.mjs";
    occurrences(command, NAME).any(|at| {
        prev_char(command, at)
            .is_none_or(|c| c == '/' || c == '=' || is_js_whitespace(c) || is_quote(c))
            && command
                .get(at + NAME.len()..)
                .and_then(|t| t.chars().next())
                .is_none_or(|c| is_js_whitespace(c) || is_quote(c))
    })
}

/// `/unix:\/\/[^\s"'<>]*\/cxc-[^/\s"'<>]+\/broker\.sock(?:$|[\s"'])/`: inside the token that follows
/// `unix://` (no whitespace, quotes or angle brackets), a `/cxc-<name>/broker.sock` ending the token, the
/// token itself ending at the end of the text, whitespace or a quote.
fn has_broker_socket(command: &str) -> bool {
    let token_char = |c: char| !(is_js_whitespace(c) || is_quote(c) || c == '<' || c == '>');
    occurrences(command, "unix://").any(|at| {
        let after = command.get(at + "unix://".len()..).unwrap_or("");
        let token_len = after.find(|c| !token_char(c)).unwrap_or(after.len());
        let token = after.get(..token_len).unwrap_or("");
        let terminator_ok = after
            .get(token_len..)
            .and_then(|t| t.chars().next())
            .is_none_or(|c| is_js_whitespace(c) || is_quote(c));
        terminator_ok
            && occurrences(token, "/cxc-").any(|k| {
                let name = token.get(k + "/cxc-".len()..).unwrap_or("");
                let name_len = name.find('/').unwrap_or(name.len());
                name_len > 0 && name.get(name_len..) == Some("/broker.sock")
            })
    })
}

/// `codexCompanionBrokerEvidence`: the invoking pid must itself be a `codex app-server` (so an unrelated
/// descendant of a broker-owned host never inherits the verdict); then it and its ancestors are searched
/// for either broker fingerprint. Missing command lines are no evidence: the guard fails OPEN.
pub fn companion_broker_evidence(
    pid: Pid,
    owner_command: Option<&str>,
    ancestors: &[(Pid, Option<String>)],
) -> Option<BrokerEvidence> {
    let owner = owner_command.filter(|c| is_codex_app_server(c))?;
    std::iter::once((pid, Some(owner)))
        .chain(ancestors.iter().map(|(p, c)| (*p, c.as_deref())))
        .find_map(|(candidate, command)| {
            let command = command.filter(|c| !c.is_empty())?;
            if has_broker_script(command) {
                Some(BrokerEvidence {
                    pid: candidate,
                    matched_by: BrokerMatch::Script,
                })
            } else if has_broker_socket(command) {
                Some(BrokerEvidence {
                    pid: candidate,
                    matched_by: BrokerMatch::Socket,
                })
            } else {
                None
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionId;

    #[test]
    fn broker_fingerprints() {
        assert!(is_codex_app_server("/opt/bin/codex app-server --listen x"));
        assert!(is_codex_app_server("\"codex.exe\" app-server"));
        assert!(!is_codex_app_server("mycodex app-server"));
        assert!(!is_codex_app_server("codex app-servers"));
        assert!(has_broker_script("node /x/app-server-broker.mjs serve"));
        assert!(has_broker_script("--script=app-server-broker.mjs"));
        assert!(!has_broker_script("node /x/app-server-broker.mjsx"));
        assert!(has_broker_socket(
            "x --endpoint unix:///tmp/cxc-abc/broker.sock"
        ));
        assert!(has_broker_socket("unix:///a/b/cxc-1/broker.sock'"));
        assert!(!has_broker_socket("unix:///tmp/cxc-/broker.sock"));
        assert!(!has_broker_socket("unix:///tmp/cxc-a/b/broker.sock"));
        assert!(!has_broker_socket("unix:///tmp/cxc-a/broker.sock>"));
        let ancestors = [(Pid(2), Some("node /x/app-server-broker.mjs".to_owned()))];
        let ev = companion_broker_evidence(Pid(1), Some("codex app-server"), &ancestors).unwrap();
        assert_eq!((ev.pid, ev.matched_by), (Pid(2), BrokerMatch::Script));
        assert_eq!(
            companion_broker_evidence(Pid(1), Some("bash"), &ancestors),
            None
        );
        assert_eq!(companion_broker_evidence(Pid(1), None, &ancestors), None);
    }

    #[test]
    fn creation_guards() {
        let meta = |payload: &str| format!(r#"{{"type":"session_meta","payload":{payload}}}"#);
        assert!(creation_evidence(&meta(r#"{"source":{"subagent":{"x":1}}}"#)).subagent);
        assert!(creation_evidence(&meta(r#"{"source":"subagent"}"#)).subagent);
        assert!(!creation_evidence(&meta(r#"{"source":{"other":{"subagent":1}}}"#)).subagent);
        assert!(
            creation_evidence(
                r#"{"type":"session_meta","payload":{"source":null},"source":"subagent"}"#
            )
            .subagent
        );
        assert!(creation_evidence(&meta(r#"{"originator":"codex_exec"}"#)).headless_exec);
        assert!(creation_evidence(&meta(r#"{"source":"exec"}"#)).headless_exec);
        let user = r#"{"type":"event_msg","payload":{"type":"user_message","message":"hi"}}"#;
        assert!(creation_evidence(user).has_user_message);
        let item = |ty: &str, turn: &str| {
            format!(
                r#"{{"type":"event_msg","payload":{{"type":"item_completed","turn_id":"{turn}","item":{{"type":"{ty}","content":[{{"type":"text","text":"hi"}}]}}}}}}"#
            )
        };
        assert!(creation_evidence(&item("UserMessage", "t1")).has_user_message);
        assert!(!creation_evidence(&item("AgentMessage", "t1")).has_user_message);
        assert!(
            !creation_evidence(&item("UserMessage", "external-import-turn-1")).has_user_message,
            "nobody typed it in Codex"
        );
        assert_eq!(
            creation_suppression("s", "", "", false, "/nowhere").map(|s| s.guard),
            Some("codex-promptless-rollout")
        );
        assert_eq!(
            creation_suppression("s", "", "", true, "/nowhere").map(|s| s.guard),
            Some("codex-internal-no-rollout")
        );
        assert_eq!(creation_suppression("s", user, "", false, "/nowhere"), None);
        let tracked = [TrackedSession {
            session_id: SessionId::parse("real").unwrap(),
            pid: Some(Pid(7)),
            provisional: false,
            agent: Some("codex".into()),
            ts: 0.0,
        }];
        assert!(child_session_ghost("new", " \n", Pid(7), &tracked));
        assert!(!child_session_ghost("new", "x", Pid(7), &tracked));
        assert!(!child_session_ghost("real", "", Pid(7), &tracked));
    }

    /// `spec/vectors/ledger-shared-process-match.json`: `codexCompanionBrokerEvidence(pid, ancestorsOf,
    /// commandOf)`. Rust's evidence names the pid and the fingerprint; TypeScript's `command` is checked
    /// as the matched pid's command line.
    #[test]
    fn ledger_shared_process_match_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        for r in rows("ledger-shared-process-match.json") {
            let name = str_at(&r, "/name");
            let i = &r["input"];
            let command_of = |pid: u64| i["commands"][pid.to_string()].as_str();
            let pid = i["pid"].as_u64().unwrap();
            let ancestors: Vec<(Pid, Option<String>)> = i["ancestors"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| {
                    let a = a.as_u64().unwrap();
                    (
                        Pid(u32::try_from(a).unwrap()),
                        command_of(a).map(str::to_owned),
                    )
                })
                .collect();
            let got = companion_broker_evidence(
                Pid(u32::try_from(pid).unwrap()),
                command_of(pid),
                &ancestors,
            )
            .map(|ev| {
                serde_json::json!({
                    "pid": ev.pid.0,
                    "command": command_of(u64::from(ev.pid.0)),
                    "matchedBy": ev.matched_by.as_str(),
                })
            });
            assert_eq!(
                got.as_ref().unwrap_or(&serde_json::Value::Null),
                &r["expected"]["evidence"],
                "{name}"
            );
        }
    }
}
