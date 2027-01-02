//! Claude Code transcripts: where they live and what one line counts (`parseClaudeLine`, `claudeRoots`,
//! `agentModeRoots`, `readClaude` in `core/activity.ts`).

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::js::{JsObj, JsPrim, num};
use super::scan::{Cursor, Scan, list_files, scan_file};
use super::{Agent, Event, Kind, Timing, Tokens};
use crate::agents::title::parse_iso_ms;
use crate::base::json::{LenientNumber, LenientStr, from_object_text};
use crate::base::jsstr::js_trim;
use crate::base::paths::EnvLookup;

/// User lines CC writes that are NOT a prompt the person typed (tool and notification echoes).
const NON_PROMPT: [&str; 6] = [
    "<task-notification>",
    "<bash-stdout>",
    "<bash-stderr>",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<local-command-caveat>",
];

/// How far below `local-agent-mode-sessions` a transcript dir can sit: `<uuid>/<uuid>/local_*` holds the
/// `.claude/projects`. Nothing deeper is listed.
const AGENT_MODE_DEPTH: usize = 3;

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(borrow, default, rename = "type")]
    ty: LenientStr<'a>,
    #[serde(borrow, default)]
    timestamp: JsPrim<'a>,
    #[serde(borrow, default, rename = "sessionId")]
    session_id: LenientStr<'a>,
    #[serde(borrow, default, rename = "requestId")]
    request_id: JsPrim<'a>,
    #[serde(borrow, default, rename = "userType")]
    user_type: LenientStr<'a>,
    #[serde(borrow, default, rename = "isMeta")]
    is_meta: JsPrim<'a>,
    #[serde(borrow, default, rename = "isSidechain")]
    is_sidechain: JsPrim<'a>,
    #[serde(borrow, default, rename = "isCompactSummary")]
    is_compact_summary: JsPrim<'a>,
    #[serde(borrow, default)]
    uuid: JsPrim<'a>,
    #[serde(borrow, default)]
    message: JsObj<Message<'a>>,
}

#[derive(Deserialize, Default)]
struct Message<'a> {
    #[serde(default)]
    usage: JsObj<Usage>,
    #[serde(borrow, default)]
    model: JsPrim<'a>,
    #[serde(borrow, default)]
    id: JsPrim<'a>,
    #[serde(borrow, default)]
    content: Content<'a>,
}

#[derive(Deserialize, Default)]
struct Usage {
    #[serde(default)]
    input_tokens: LenientNumber,
    #[serde(default)]
    output_tokens: LenientNumber,
    #[serde(default)]
    cache_creation_input_tokens: LenientNumber,
    #[serde(default)]
    cache_read_input_tokens: LenientNumber,
    #[serde(default)]
    output_tokens_details: JsObj<Details>,
}

#[derive(Deserialize, Default)]
struct Details {
    #[serde(default)]
    thinking_tokens: LenientNumber,
}

/// `message.content` as the turn test reads it: a string is the text; an array with no `tool_result`
/// part has the `text` of its first `text` part (which must itself be a string).
#[derive(Default)]
enum Content<'a> {
    #[default]
    None,
    Text(Cow<'a, str>),
}

#[derive(Deserialize, Default)]
struct Part<'a> {
    #[serde(borrow, default, rename = "type")]
    ty: LenientStr<'a>,
    #[serde(borrow, default)]
    text: LenientStr<'a>,
}

impl<'de: 'a, 'a> Deserialize<'de> for Content<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = Content<'a>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(Content::Text(Cow::Borrowed(v)))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Content::Text(Cow::Owned(v.to_owned())))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut tool_result = false;
                let mut first_text: Option<Option<Cow<'a, str>>> = None;
                while let Some(part) = seq.next_element::<JsObj<Part<'a>>>()? {
                    let Some(part) = part.obj else { continue };
                    match part.ty.get() {
                        Some("tool_result") => tool_result = true,
                        Some("text") if first_text.is_none() => first_text = Some(part.text.0),
                        _ => {}
                    }
                }
                Ok(match first_text {
                    Some(Some(text)) if !tool_result => Content::Text(text),
                    _ => Content::None,
                })
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Content::None)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Content::None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Content::None)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Content::None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Content::None)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Content::None)
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

/// `parseClaudeLine`: an assistant reply with its tokens, a real prompt as a turn, or nothing. The raw
/// pre-filters are the NO-SPACE substrings Claude Code writes; every other line is never parsed.
pub fn parse_claude_line(line: &str) -> Option<Event<'_>> {
    let is_assistant = line.contains("\"type\":\"assistant\"");
    if !(is_assistant
        || (line.contains("\"type\":\"user\"") && line.contains("\"userType\":\"external\"")))
    {
        return None;
    }
    let mut scratch = None;
    let o = from_object_text::<Line<'_>>(line, &mut scratch)?;
    // D52: only a string timestamp in the ECMAScript format is a time.
    let stamp = o.timestamp.as_str()?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch milliseconds are far inside f64's exact range"
    )]
    let ts = parse_iso_ms(stamp)? as f64;
    let sid = o.session_id.get().unwrap_or("");
    let session = || Cow::Owned(sid.to_owned());
    if o.ty.get() == Some("assistant") {
        let message = o.message.get()?;
        let usage = message.usage.get()?;
        if message.model.as_str() == Some("<synthetic>") {
            return None;
        }
        let r = usage
            .output_tokens_details
            .get()
            .map_or(0.0, |d| num(d.thinking_tokens));
        let id = if message.id.truthy() && o.request_id.truthy() {
            format!("cc:{}:{}", message.id.template(), o.request_id.template())
        } else {
            format!("cc:{sid}:{stamp}")
        };
        return Some(Event {
            ts,
            timing: Timing::Own,
            agent: Agent::Claude,
            session_id: session(),
            kind: Kind::Assistant,
            id,
            model: message.model.as_str().map(|m| Cow::Owned(m.to_owned())),
            tokens: Some(Tokens {
                i: num(usage.input_tokens),
                o: (num(usage.output_tokens) - r).max(0.0),
                cw: num(usage.cache_creation_input_tokens),
                cr: num(usage.cache_read_input_tokens),
                r,
            }),
        });
    }
    if o.ty.get() != Some("user")
        || o.user_type.get() != Some("external")
        || o.is_meta.truthy()
        || o.is_sidechain.truthy()
        || o.is_compact_summary.truthy()
    {
        return None;
    }
    let Content::Text(text) = &o.message.get()?.content else {
        return None;
    };
    if NON_PROMPT.iter().any(|p| text.starts_with(p)) {
        return None;
    }
    let id = if o.uuid.is_nullish() {
        format!("cc:u:{sid}:{stamp}")
    } else {
        format!("cc:u:{}", o.uuid.template())
    };
    Some(Event {
        ts,
        timing: Timing::Own,
        agent: Agent::Claude,
        session_id: session(),
        kind: Kind::Turn,
        id,
        model: None,
        tokens: None,
    })
}

/// `claudeRoots`: `~/.claude`, `~/.config/claude`, each `CLAUDE_CONFIG_DIR` entry (comma-separated, a
/// second account), all `<dir>/projects`, plus Claude Desktop's agent-mode transcripts. Only dirs that
/// exist; each once.
pub fn claude_roots(env: &impl EnvLookup) -> Vec<String> {
    let home = crate::base::paths::home_text(env);
    let configured = env("CLAUDE_CONFIG_DIR").unwrap_or_default();
    let mut dirs: Vec<String> = [format!("{home}/.claude"), format!("{home}/.config/claude")]
        .into_iter()
        .chain(
            configured
                .split(',')
                .map(js_trim)
                .filter(|d| !d.is_empty())
                .map(str::to_owned),
        )
        .map(|d| format!("{}/projects", d.trim_end_matches('/')))
        .collect();
    // Claude Desktop's Mac folder. Windows: its folder there is unverified (NOM-330), so not guessed.
    if cfg!(unix) {
        dirs.extend(agent_mode_roots(&format!(
            "{home}/Library/Application Support/Claude/local-agent-mode-sessions"
        )));
    }
    let mut unique = HashSet::new();
    dirs.retain(|d| unique.insert(d.clone()) && std::fs::metadata(d).is_ok());
    dirs
}

/// Claude Desktop's agent-mode transcript dirs (`.claude/projects`) under `root`: through real
/// directories only (a link is never followed) and at most [`AGENT_MODE_DEPTH`] levels down, so a planted
/// link loop or a deep tree can neither stall the helper nor walk forever.
fn agent_mode_roots(root: &str) -> Vec<String> {
    fn is_real_dir(path: &str) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
    }
    fn walk(dir: &str, depth: usize, found: &mut Vec<String>) {
        if depth > 0
            && is_real_dir(&format!("{dir}/.claude/projects"))
            && is_real_dir(&format!("{dir}/.claude"))
        {
            found.push(format!("{dir}/.claude/projects"));
            return;
        }
        if depth == AGENT_MODE_DEPTH {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let Some(name) = e.file_name().to_str().map(str::to_owned) else {
                continue; // a name that is not UTF-8 cannot be reopened by its JavaScript string either
            };
            if name != ".claude" && e.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&format!("{dir}/{name}"), depth + 1, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, 0, &mut found);
    found
}

/// `readClaude`: every `*.jsonl` under every root, a file reached twice (a link, a repeated root) read
/// once under the first path met (which is its cursor key).
#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "TypeScript's `.endsWith(\".jsonl\")` was case-sensitive"
)]
pub fn read_claude(roots: &[String], cursor: &mut Cursor, scan: &mut Scan<'_>) {
    let mut real = HashSet::new();
    for root in roots {
        for f in list_files(root, |n| n.ends_with(".jsonl")) {
            if scan.stopping() {
                return;
            }
            let Ok(rp) = std::fs::canonicalize(&f) else {
                continue;
            };
            if !real.insert(rp) {
                continue;
            }
            let state = &mut *scan.state;
            let scanned = scan_file(&f, cursor, &mut scan.bufs, &mut |line, _| {
                if let Some(ev) = parse_claude_line(line) {
                    state.add_event(&ev);
                }
            });
            if let Ok(n) = scanned {
                scan.progress(n, cursor);
            }
            scan.saw(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_lines_split_reasoning_and_drop_synthetic() {
        let line = r#"{"type":"assistant","sessionId":"s","requestId":"r1","timestamp":"2026-11-03T01:00:00.000Z","message":{"id":"m1","model":"claude-x","usage":{"input_tokens":3,"output_tokens":25,"cache_creation_input_tokens":7,"cache_read_input_tokens":11,"output_tokens_details":{"thinking_tokens":5}}}}"#;
        let ev = parse_claude_line(line).unwrap();
        assert_eq!(ev.id, "cc:m1:r1");
        assert_eq!(
            ev.tokens,
            Some(Tokens {
                i: 3.0,
                o: 20.0,
                cw: 7.0,
                cr: 11.0,
                r: 5.0
            })
        );
        assert!(parse_claude_line(&line.replace("claude-x", "<synthetic>")).is_none());
        assert!(
            parse_claude_line(&line.replace("\"type\":\"assistant\"", "\"type\": \"assistant\""))
                .is_none(),
            "spaced form is never parsed"
        );
        let no_req = line.replace("\"requestId\":\"r1\",", "");
        assert_eq!(
            parse_claude_line(&no_req).unwrap().id,
            "cc:s:2026-11-03T01:00:00.000Z"
        );
    }

    #[test]
    fn only_real_prompts_are_turns() {
        let p = |content: &str| {
            format!(
                r#"{{"type":"user","userType":"external","sessionId":"s","uuid":"u1","timestamp":"2026-11-03T01:00:00Z","message":{{"content":{content}}}}}"#
            )
        };
        assert_eq!(parse_claude_line(&p("\"hi\"")).unwrap().id, "cc:u:u1");
        assert!(parse_claude_line(&p("\"<bash-stdout>x\"")).is_none());
        assert!(parse_claude_line(&p(r#"[{"type":"text","text":"hi"}]"#)).is_some());
        assert!(
            parse_claude_line(&p(
                r#"[{"type":"tool_result"},{"type":"text","text":"hi"}]"#
            ))
            .is_none()
        );
        assert!(
            parse_claude_line(&p(
                r#"[{"type":"text","text":5},{"type":"text","text":"hi"}]"#
            ))
            .is_none()
        );
        assert!(
            parse_claude_line(&p("\"hi\"").replace("\"uuid\"", "\"isMeta\":true,\"uuid\""))
                .is_none()
        );
    }
}
