//! Codex's own reviewer and its managed `prompt-user` rules: when the phone must NOT be asked
//! (`permission.ts` `codexTurnPolicyFromRollout`, `codexRolloutSessionId`, `loadCodexTurnPolicy`,
//! `codexPassThroughReason`, `codexPromptUserRuleMatches`).
//!
//! Codex maps both a manual reviewer and "Approve for me" to hook `permission_mode:"default"`; the
//! effective reviewer lives only in the current rollout's `turn_context`. Returning control to Codex is
//! fail-open for Nomo, never an approval: Codex's native reviewer or dialog stays authoritative. The hold
//! proceeds only when the exact context positively names a manual flow.

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::base::fsx;
use crate::base::json::{LenientStr, from_object_text};
use crate::base::jsstr::{is_js_line_terminator, is_js_whitespace};
use crate::base::paths::node::basename;
use crate::session::record::Approvals;

/// The rollout head that must carry `session_meta` (the hook input must not point at another task's file).
const CODEX_ROLLOUT_HEAD_BYTES: usize = 1024 * 1024;
/// The rollout tail searched for this turn's `turn_context`.
const CODEX_POLICY_TAIL_BYTES: usize = 8 * 1024 * 1024;
/// `requirements.toml` is a small admin-managed file; anything larger is not one and is not parsed (plan
/// 5.6 D21).
const REQUIREMENTS_READ_LIMIT: usize = 1024 * 1024;

/// The turn's `approval_policy`, as far as the gate cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalPolicy {
    Never,
    OnRequest,
    Granular,
    Untrusted,
    /// A structured (object) policy: reviewable, like `on-request`.
    Structured,
    /// Absent, or anything else.
    Other,
}

/// What the gate reads from one `turn_context` (`CodexTurnPolicy`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnPolicy {
    pub approval_policy: ApprovalPolicy,
    pub approvals_reviewer: Option<String>,
}

#[derive(Deserialize)]
struct Row<'a> {
    #[serde(rename = "type", borrow, default)]
    kind: LenientStr<'a>,
    #[serde(default)]
    payload: Option<Value>,
}

/// One rollout line as an object row, or `None` (not JSON, not an object).
fn row(line: &str) -> Option<Row<'_>> {
    let mut scratch = None;
    let parsed: Row<'_> = from_object_text(line, &mut scratch)?;
    // A repaired copy cannot outlive this call; the borrowed fields here are only `type`.
    Some(Row {
        kind: LenientStr(
            parsed
                .kind
                .0
                .map(|k| std::borrow::Cow::Owned(k.into_owned())),
        ),
        payload: parsed.payload,
    })
}

/// `codexTurnPolicyFromRollout`: the LAST `turn_context` for exactly this turn (a newer context from
/// another turn must not leak across; a duplicate for this turn, after compaction, wins).
pub fn turn_policy_from_rollout(text: &str, turn_id: &str) -> Option<TurnPolicy> {
    if turn_id.is_empty() {
        return None;
    }
    for line in text.split('\n').rev() {
        if !line.contains("turn_context") || !line.contains(turn_id) {
            continue;
        }
        let Some(r) = row(line) else { continue };
        if r.kind.get() != Some("turn_context") {
            continue;
        }
        let Some(Value::Object(ctx)) = r.payload else {
            continue;
        };
        if ctx.get("turn_id").and_then(Value::as_str) != Some(turn_id) {
            continue;
        }
        let approval_policy = match ctx.get("approval_policy") {
            Some(Value::String(s)) => match s.as_str() {
                "never" => ApprovalPolicy::Never,
                "on-request" => ApprovalPolicy::OnRequest,
                "granular" => ApprovalPolicy::Granular,
                "untrusted" => ApprovalPolicy::Untrusted,
                _ => ApprovalPolicy::Other,
            },
            Some(Value::Object(_)) => ApprovalPolicy::Structured,
            _ => ApprovalPolicy::Other,
        };
        return Some(TurnPolicy {
            approval_policy,
            approvals_reviewer: ctx
                .get("approvals_reviewer")
                .and_then(Value::as_str)
                .map(str::to_owned),
        });
    }
    None
}

/// `codexRolloutSessionId`: the id in the FIRST `session_meta` row.
pub fn rollout_session_id(text: &str) -> Option<String> {
    for line in text.split('\n') {
        if !line.contains("session_meta") {
            continue;
        }
        let Some(r) = row(line) else { continue };
        if r.kind.get() != Some("session_meta") {
            continue;
        }
        return r
            .payload
            .as_ref()
            .and_then(|p| p.as_object()?.get("id")?.as_str())
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
    }
    None
}

/// `/^rollout-.*\.jsonl$/` on the basename (JavaScript's `.` stops at a line terminator).
fn is_rollout_name(name: &str) -> bool {
    name.strip_prefix("rollout-")
        .and_then(|rest| rest.strip_suffix(".jsonl"))
        .is_some_and(|middle| !middle.chars().any(is_js_line_terminator))
}

/// `loadCodexTurnPolicy`: only a real rollout beneath `$CODEX_HOME/sessions` (both sides resolved
/// through links), whose head names this session. Any error reads as unknown (`None`).
pub fn load_turn_policy(
    transcript_path: &str,
    turn_id: &str,
    session_id: &str,
    codex_home: &str,
) -> Option<TurnPolicy> {
    if transcript_path.is_empty()
        || turn_id.is_empty()
        || session_id.is_empty()
        || !is_rollout_name(basename(transcript_path))
    {
        return None;
    }
    let root = std::fs::canonicalize(Path::new(codex_home).join("sessions")).ok()?;
    let rollout = std::fs::canonicalize(transcript_path).ok()?;
    let rel = rollout.strip_prefix(&root).ok()?;
    // `path.relative` gives "" for the root itself and a `..`-led path outside it; TypeScript's
    // `startsWith("..")` also refuses a first component that merely begins with two dots.
    let rel_text = rel.to_string_lossy();
    if rel_text.is_empty() || rel_text.starts_with("..") {
        return None;
    }
    let head = fsx::read_prefix(&rollout, CODEX_ROLLOUT_HEAD_BYTES).ok()?;
    if rollout_session_id(&head).as_deref() != Some(session_id) {
        return None;
    }
    turn_policy_from_rollout(
        &fsx::read_suffix(&rollout, CODEX_POLICY_TAIL_BYTES).ok()?,
        turn_id,
    )
}

/// How much of the rollout's end the display hint below searches. `turn_context` is written when the turn
/// starts, so at its first tool call it is close to the end; every hook reads this, so it stays small.
const REVIEWER_TAIL_BYTES: usize = 256 * 1024;

/// Who reviews this turn's approvals, for the phone's "Codex reviews by itself" line. `None` = not known
/// (yet): no context for this turn in reach, or a file that is not this session's.
///
/// A DISPLAY HINT, never a decision: whether a prompt is held is [`load_turn_policy`]'s, which also proves
/// where the file lives. `head` is the rollout's start as the hook already read it.
pub fn turn_reviewer(
    transcript_path: &str,
    turn_id: &str,
    session_id: &str,
    head: &str,
) -> Option<Approvals> {
    if turn_id.is_empty()
        || !is_rollout_name(basename(transcript_path))
        || rollout_session_id(head).as_deref() != Some(session_id)
    {
        return None;
    }
    let tail = fsx::read_suffix(Path::new(transcript_path), REVIEWER_TAIL_BYTES).ok()?;
    let policy = turn_policy_from_rollout(&tail, turn_id)?;
    Some(match pass_through(Some(&policy)) {
        Some(PassThrough::AutoReview) => Approvals::Auto,
        Some(PassThrough::FullAccess | PassThrough::ContextUnknown) | None => Approvals::Other,
    })
}

/// Why a Codex prompt passes straight back to Codex (the `exit` reason), or `None` to hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassThrough {
    /// `approval_policy: never`.
    FullAccess,
    /// An automatic reviewer with a reviewable policy.
    AutoReview,
    /// No context, or anything not positively manual.
    ContextUnknown,
}

impl PassThrough {
    pub const fn reason(self) -> &'static str {
        match self {
            PassThrough::FullAccess => "codex-full-access",
            PassThrough::AutoReview => "codex-auto-review",
            PassThrough::ContextUnknown => "codex-context-unknown",
        }
    }
}

/// `codexPassThroughReason`.
pub fn pass_through(policy: Option<&TurnPolicy>) -> Option<PassThrough> {
    let Some(policy) = policy else {
        return Some(PassThrough::ContextUnknown);
    };
    if policy.approval_policy == ApprovalPolicy::Never {
        return Some(PassThrough::FullAccess);
    }
    let reviewer = policy.approvals_reviewer.as_deref();
    let guardian = matches!(reviewer, Some("auto_review" | "guardian_subagent"));
    let reviewable = matches!(
        policy.approval_policy,
        ApprovalPolicy::OnRequest | ApprovalPolicy::Granular | ApprovalPolicy::Structured
    );
    if guardian && reviewable {
        return Some(PassThrough::AutoReview);
    }
    // `untrusted` does not use Codex's automatic reviewer even if the configured reviewer says auto.
    if policy.approval_policy == ApprovalPolicy::Untrusted || reviewer == Some("user") {
        return None;
    }
    Some(PassThrough::ContextUnknown)
}

// ---- NOM-165: managed `prompt-user` rules ----------------------------------------------------------
//
// Codex IGNORES a hook Allow for a command a managed `prompt-user` rule covers and re-asks at the
// terminal, so a phone card would offer an Allow that does nothing. A minimal read of
// `RequirementsExecPolicyPrefixRuleToml`: `[[rules.prefix_rules]]` tables with `decision = "prompt-user"`
// and `pattern = [ { token = "x" } | { any_of = ["x", "y"] }, … ]`. Matching is deliberately LOOSE (any
// start token, a basename too): over-matching costs only the phone card, under-matching is the bug.
// ponytail: no shell parsing / canonical_matching; tighten if real rules over-match. The scan below is
// TypeScript's regular expressions written out by hand (JavaScript `\s` everywhere, `^` at line starts).

fn skip_ws(text: &str, from: usize) -> usize {
    text.get(from..)
        .and_then(|rest| {
            rest.char_indices()
                .find(|(_, c)| !is_js_whitespace(*c))
                .map(|(i, _)| from + i)
        })
        .unwrap_or(text.len())
}

/// Every position where JavaScript's `/m` `^` matches: the start, and after each line terminator.
fn line_starts(text: &str) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0).chain(
        text.char_indices()
            .filter(|(_, c)| is_js_line_terminator(*c))
            .map(|(i, c)| i + c.len_utf8()),
    )
}

/// `text.split(/^\s*\[/m)`.
fn split_tables(text: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut piece_start = 0;
    let mut search_from = 0;
    for start in line_starts(text) {
        if start < search_from {
            continue;
        }
        let at = skip_ws(text, start);
        if text.get(at..).is_some_and(|r| r.starts_with('[')) {
            pieces.push(text.get(piece_start..start).unwrap_or(""));
            piece_start = at + 1;
            search_from = at + 1;
        }
    }
    pieces.push(text.get(piece_start..).unwrap_or(""));
    pieces
}

/// After `at`: `\s*` then `literal`; the index past it.
fn expect_after(text: &str, at: usize, literal: &str) -> Option<usize> {
    let at = skip_ws(text, at);
    text.get(at..)?
        .starts_with(literal)
        .then_some(at + literal.len())
}

/// `/^\s*key\s*=\s*X/m` where X is what `value` accepts: the line start of the FIRST match.
fn find_assignment(table: &str, key: &str, value: impl Fn(&str) -> bool) -> Option<usize> {
    line_starts(table).find(|&start| {
        expect_after(table, start, key)
            .and_then(|after_key| expect_after(table, after_key, "="))
            .and_then(|after_eq| table.get(skip_ws(table, after_eq)..))
            .is_some_and(&value)
    })
}

fn is_quote(c: char) -> bool {
    c == '"' || c == '\''
}

/// `[...s.matchAll(/["']([^"']*)["']/g)].map((m) => m[1])`.
fn quoted(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(open) = rest.find(is_quote) {
        let after = rest.get(open + 1..).unwrap_or("");
        let Some(close) = after.find(is_quote) else {
            break;
        };
        out.push(after.get(..close).unwrap_or(""));
        rest = after.get(close + 1..).unwrap_or("");
    }
    out
}

/// One pattern element's alternatives: `any_of = [ … ]`, else `token = "…"`.
fn element_alternatives(element: &str) -> Vec<&str> {
    let mut from = 0;
    while let Some(i) = element
        .get(from..)
        .and_then(|r| r.find("any_of"))
        .map(|i| from + i)
    {
        let list = expect_after(element, i + "any_of".len(), "=")
            .and_then(|eq| expect_after(element, eq, "["))
            .and_then(|open| {
                let inner = element.get(open..)?;
                inner.get(..inner.find(']')?)
            });
        if let Some(list) = list {
            return quoted(list);
        }
        from = i + 1;
    }
    let mut from = 0;
    while let Some(i) = element
        .get(from..)
        .and_then(|r| r.find("token"))
        .map(|i| from + i)
    {
        let value = expect_after(element, i + "token".len(), "=").and_then(|eq| {
            let at = skip_ws(element, eq);
            let rest = element.get(at..)?;
            let mut chars = rest.char_indices();
            let (_, open) = chars.next()?;
            if !is_quote(open) {
                return None;
            }
            let close = chars.find(|(_, c)| is_quote(*c))?.0;
            rest.get(..=close)
        });
        if let Some(value) = value {
            return quoted(value);
        }
        from = i + 1;
    }
    Vec::new()
}

/// The pattern's `{…}` elements (`/\{[^}]*\}/g`).
fn braces(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest.get(open..).and_then(|r| r.find('}')).map(|c| open + c) else {
            break;
        };
        out.push(rest.get(open..=close).unwrap_or(""));
        rest = rest.get(close + 1..).unwrap_or("");
    }
    out
}

/// The tokens of one `[[rules.prefix_rules]]` table with `decision = "prompt-user"`, or `None`.
fn prompt_user_tokens(table: &str) -> Option<Vec<Vec<&str>>> {
    let header = table.strip_prefix('[')?;
    let after = expect_after(header, 0, "rules.prefix_rules")?;
    expect_after(header, after, "]]")?;
    let prompt_user = |rest: &str| {
        let mut chars = rest.chars();
        chars.next().is_some_and(is_quote)
            && chars
                .as_str()
                .strip_prefix("prompt-user")
                .is_some_and(|after| after.starts_with(is_quote))
    };
    find_assignment(table, "decision", prompt_user)?;
    let at = find_assignment(table, "pattern", |rest| rest.starts_with('['))?;
    // `table.indexOf("[", table.indexOf("=", at))`, then the bracket-balanced end.
    let eq = at + table.get(at..)?.find('=')?;
    let open = eq + table.get(eq..)?.find('[')?;
    let mut depth = 0_i32;
    let mut end = None;
    for (i, c) in table.get(open..)?.char_indices() {
        if c == '[' {
            depth += 1;
        } else if c == ']' {
            depth -= 1;
            if depth == 0 {
                end = Some(open + i);
                break;
            }
        }
    }
    let inner = table.get(open + 1..end?)?;
    let tokens: Vec<Vec<&str>> = braces(inner)
        .into_iter()
        .map(element_alternatives)
        .collect();
    (!tokens.is_empty() && tokens.iter().all(|alts| !alts.is_empty())).then_some(tokens)
}

/// `codexPromptUserRuleMatches` over the file's text: does a managed `prompt-user` prefix rule cover
/// `command`? The pattern may start at any word, and a word may match by its basename.
pub fn prompt_user_rule_matches_text(command: &str, text: &str) -> bool {
    let words: Vec<&str> = command
        .split(|c: char| is_js_whitespace(c) || "'\"`;&|()".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    let hit = |word: &str, alts: &[&str]| alts.contains(&word) || alts.contains(&basename(word));
    split_tables(text)
        .into_iter()
        .filter_map(prompt_user_tokens)
        .any(|tokens| {
            words.len() >= tokens.len()
                && (0..=words.len() - tokens.len()).any(|i| {
                    tokens
                        .iter()
                        .enumerate()
                        .all(|(j, alts)| words.get(i + j).is_some_and(|w| hit(w, alts)))
                })
        })
}

/// `codexPromptUserRuleMatches`: an absent, unreadable or oversized file reads as "no rule" (today's
/// behaviour). The path follows links (`/etc` itself is one on macOS).
pub fn prompt_user_rule_matches(command: &str, requirements_path: &str) -> bool {
    fsx::read_limited_following(Path::new(requirements_path), REQUIREMENTS_READ_LIMIT)
        .is_ok_and(|text| prompt_user_rule_matches_text(command, &text))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: &str = "[[rules.prefix_rules]]\npattern = [{ token = \"git\" }, { any_of = [\"push\", \"pull\"] }]\ndecision = \"prompt-user\"\njustification = \"A person must approve this command.\"";

    #[test]
    fn prompt_user_rules() {
        assert!(prompt_user_rule_matches_text("git push origin", RULES));
        assert!(prompt_user_rule_matches_text(
            "cd x && /usr/bin/git pull",
            RULES
        ));
        assert!(!prompt_user_rule_matches_text("git status", RULES));
        assert!(!prompt_user_rule_matches_text("git", RULES));
        let allow = RULES.replace("prompt-user", "allow");
        assert!(!prompt_user_rule_matches_text("git push", &allow));
        let multi = "[server]\nx = 1\n\n  [[ rules.prefix_rules ]]\ndecision = 'prompt-user'\npattern = [\n  { token = 'rm' },\n  { any_of = ['-rf', '-fr'] },\n]\n";
        assert!(prompt_user_rule_matches_text("sudo rm -rf /", multi));
        assert!(!prompt_user_rule_matches_text("rm -r /", multi));
        let empty_alt = "[[rules.prefix_rules]]\ndecision = \"prompt-user\"\npattern = [{ token = \"git\" }, { other = 1 }]";
        assert!(!prompt_user_rule_matches_text("git push", empty_alt));
        assert!(!prompt_user_rule_matches_text(
            "git push",
            "garbage ]]] [[["
        ));
    }

    #[test]
    fn rollout_policy() {
        let text = [
            r#"{"type":"session_meta","payload":{"id":"c1"}}"#,
            r#"{"type":"turn_context","payload":{"turn_id":"t1","approval_policy":"never"}}"#,
            r#"{"type":"turn_context","payload":{"turn_id":"t1","approval_policy":"on-request","approvals_reviewer":"auto_review"}}"#,
            r#"{"type":"turn_context","payload":{"turn_id":"t2","approval_policy":"untrusted"}}"#,
        ]
        .join("\n");
        assert_eq!(rollout_session_id(&text).as_deref(), Some("c1"));
        let p = turn_policy_from_rollout(&text, "t1").unwrap();
        assert_eq!(pass_through(Some(&p)), Some(PassThrough::AutoReview));
        let p2 = turn_policy_from_rollout(&text, "t2").unwrap();
        assert_eq!(pass_through(Some(&p2)), None);
        assert_eq!(pass_through(None), Some(PassThrough::ContextUnknown));
        assert!(turn_policy_from_rollout(&text, "").is_none());
        assert!(is_rollout_name("rollout-2026-x.jsonl"));
        assert!(!is_rollout_name("rollout-a\nb.jsonl"));
        assert!(!is_rollout_name("x-rollout.jsonl"));
    }

    #[test]
    fn the_reviewer_hint_is_only_for_codex_reviewing_by_itself() {
        let dir = crate::base::fsx::testdir::TestDir::new("turn-reviewer");
        let head = r#"{"type":"session_meta","payload":{"id":"c1"}}"#;
        let contexts = [
            ("auto", r#""on-request","approvals_reviewer":"auto_review""#),
            ("manual", r#""on-request","approvals_reviewer":"user""#),
            ("full", r#""never","approvals_reviewer":"auto_review""#),
            ("unclear", r#""on-request""#),
        ]
        .map(|(turn, policy)| {
            format!(
                r#"{{"type":"turn_context","payload":{{"turn_id":"{turn}","approval_policy":{policy}}}}}"#
            )
        });
        let path = dir.path().join("rollout-x.jsonl");
        std::fs::write(&path, [head, &contexts.join("\n")].join("\n")).unwrap();
        let path = path.to_str().unwrap();
        let of = |turn: &str| turn_reviewer(path, turn, "c1", head);
        assert_eq!(of("auto"), Some(Approvals::Auto));
        for turn in ["manual", "full", "unclear"] {
            assert_eq!(of(turn), Some(Approvals::Other), "{turn}");
        }
        for turn in ["not-written-yet", ""] {
            assert_eq!(of(turn), None, "{turn}");
        }
        assert_eq!(turn_reviewer(path, "auto", "c2", head), None);
        assert_eq!(
            turn_reviewer("/none/rollout-y.jsonl", "auto", "c1", head),
            None
        );
    }

    /// `approval_policy` as the gate reads it (string, object, or anything else).
    fn policy_of(v: &Value) -> ApprovalPolicy {
        match v {
            Value::String(s) => match s.as_str() {
                "never" => ApprovalPolicy::Never,
                "on-request" => ApprovalPolicy::OnRequest,
                "granular" => ApprovalPolicy::Granular,
                "untrusted" => ApprovalPolicy::Untrusted,
                _ => ApprovalPolicy::Other,
            },
            Value::Object(_) => ApprovalPolicy::Structured,
            _ => ApprovalPolicy::Other,
        }
    }

    /// `spec/vectors/ledger-codex-policy.json`: `codexTurnPolicyFromRollout`, `codexRolloutSessionId`,
    /// `codexPassThroughReason` and `codexPromptUserRuleMatches` (each TOML staged in a temp file).
    ///
    /// TypeScript's policy also carries `sandboxType` / `permissionProfileType`, which nothing in the
    /// TypeScript engine reads (only their declaration and assignment exist in `permission.ts`); the Rust
    /// `TurnPolicy` keeps only what the gate decides on, so those two fields are not asserted.
    #[test]
    fn ledger_codex_policy_vectors() {
        use crate::crypto::vectors::{rows, str_at};
        let dir = crate::base::fsx::testdir::TestDir::new("ledger-codex-policy");
        for (n, r) in rows("ledger-codex-policy.json").iter().enumerate() {
            let name = str_at(r, "/name");
            let (i, e) = (&r["input"], &r["expected"]);
            if name.starts_with("codexTurnPolicyFromRollout ") {
                let got = turn_policy_from_rollout(
                    str_at(r, "/input/rollout"),
                    str_at(r, "/input/turnId"),
                );
                match got {
                    None => assert!(e.is_null(), "{name}"),
                    Some(got) => {
                        assert_eq!(
                            got.approval_policy,
                            policy_of(&e["approvalPolicy"]),
                            "{name}"
                        );
                        assert_eq!(
                            got.approvals_reviewer.as_deref(),
                            e["approvalsReviewer"].as_str(),
                            "{name}"
                        );
                    }
                }
            } else if name.starts_with("codexRolloutSessionId ") {
                assert_eq!(
                    rollout_session_id(str_at(r, "/input/rollout")).as_deref(),
                    e.as_str(),
                    "{name}"
                );
            } else if name.starts_with("codexPassThroughReason ") {
                let policy = i["policy"].as_object().map(|p| TurnPolicy {
                    approval_policy: policy_of(p.get("approvalPolicy").unwrap_or(&Value::Null)),
                    approvals_reviewer: p
                        .get("approvalsReviewer")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                });
                assert_eq!(
                    pass_through(policy.as_ref()).map(PassThrough::reason),
                    e.as_str(),
                    "{name}"
                );
            } else {
                let path = dir.path().join(format!("{n}.toml"));
                if let Some(toml) = i["requirementsToml"].as_str() {
                    std::fs::write(&path, toml).unwrap();
                }
                assert_eq!(
                    Value::Bool(prompt_user_rule_matches(
                        str_at(r, "/input/command"),
                        path.to_str().unwrap()
                    )),
                    *e,
                    "{name}"
                );
            }
        }
    }
}
