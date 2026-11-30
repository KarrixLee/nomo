//! The sealed blob's plaintext: frozen key order, every optional key OMITTED when unknown, fitted to the
//! worker's ceiling; plus the `dbg` grammar (`hook.ts` `buildBlob`; `shared.ts` `sealedBlobChars`,
//! `appendFittedPlan`, `appendFittedPlanAndDebug`, `fullTextForRecord`, `formatPlanPickerDebug`,
//! `formatDecisionHoldDebug`, `appendCodexBridgeMarker`).
//!
//! The key order is a contract even though the phone ignores it (plan 5.3): the fit arithmetic measures
//! the exact bytes, tests and the repeat-frame throttle compare bytes, and every producer of one frame
//! (hook, helper correctives, LAN state) must seal the same text. Order:
//! `status, title, machine, label, detail?, agent?, turnStartedAt?, model?, at?, folderKey?, branch?, sid?,
//! pluginVersion?, <extra…>, plan?, dbg?`.
//!
//! The blob is built as an ordered JSON object inside this module only: the `extra` keys are an open set
//! owned by the OpenCode and Antigravity producers, and spreading them must behave exactly like JS object
//! spread (an existing key keeps its slot). What leaves the module is the finished text.

use crate::agents::Agent;
use crate::base::clock::UnixSeconds;
use crate::base::json::{JsonError, JsonObject, remove_key, set_key, to_js_json};
use crate::base::jsstr::{code_point_len, code_point_prefix, utf16_prefix};
use crate::base::version::PLUGIN_VERSION;
use crate::crypto::blob::sealed_blob_chars;

/// The worker's hard limit is 3,072 base64 characters; producers keep a 64-character margin
/// (`BLOB_FIT_CHARS`).
pub const BLOB_FIT_CHARS: usize = 3008;
/// The phone's plan-preview cap in code points, including the truncation marker.
pub const PLAN_BLOB_TEXT_MAX_CHARS: usize = 1800;
pub const PLAN_BLOB_TRUNCATION_MARKER: &str = "\n…";
/// `dbg` is plain text of at most this many code points.
pub const DBG_BLOB_TEXT_MAX_CHARS: usize = 200;
/// The cap on an unabridged copy kept on the session record for the LAN `read` op (code points).
pub const RECORD_FULL_TEXT_MAX_CHARS: usize = 262_144;
/// Appended when that cap clipped the text, so a reader can say `complete:false` out loud.
pub const RECORD_FULL_TEXT_TRUNCATION_MARKER: &str = "\n…[truncated]";

/// The semantic status sealed in the blob (the worker never sees it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Working,
    NeedsAttention,
    Done,
}

impl Status {
    pub const fn as_str(self) -> &'static str {
        match self {
            Status::Working => "working",
            Status::NeedsAttention => "needsAttention",
            Status::Done => "done",
        }
    }
}

/// Everything a session blob can carry. Optional fields are omitted from the text when `None` (and the
/// string ones also when empty, as TypeScript's truthiness checks do).
#[derive(Debug, Clone, Copy)]
pub struct BlobFields<'a> {
    pub status: Status,
    /// Always present; `""` when no title is known.
    pub title: &'a str,
    pub machine: &'a str,
    pub label: &'a str,
    /// The working sub-status or question preview; historic slot right after `label`.
    pub detail: Option<&'a str>,
    /// Omitted for Claude (absent means Claude to every reader).
    pub agent: Agent,
    /// An agent literal this build does not know (`unknownAgentAdapter`): sealed verbatim in the `agent`
    /// slot in place of `agent`'s own key, so a rebuilt blob carries a newer integration's name back out.
    pub unknown_agent: Option<&'a str>,
    pub turn_started_at: Option<UnixSeconds>,
    pub model: Option<&'a str>,
    /// The real event time in epoch SECONDS; the phone's honest age key, re-sent verbatim by heartbeats.
    pub at: Option<UnixSeconds>,
    pub folder_key: Option<&'a str>,
    pub branch: Option<&'a str>,
    /// The session id sealed inside (NOM-125): the phone rejects a blob whose `sid` differs from the clear
    /// `sessionId` it is filed under.
    pub sid: Option<&'a str>,
    /// The sealing integration's version: the hook's own [`PLUGIN_VERSION`]; a rebuilt blob states the
    /// RECORD's version and omits the key when the record has none.
    pub plugin_version: Option<&'a str>,
    /// Append-last keys sealed after every base key and before the plan (Antigravity `surface`/`replies`,
    /// OpenCode 2.x keys), spread like `{...base, ...extra}`.
    pub extra: Option<&'a JsonObject>,
    /// The proposed plan, fitted into what is left under the ceiling (the first and only base sacrifice).
    pub plan: Option<&'a str>,
    /// The Codex breadcrumb, dropped whole when it would overflow (always the FIRST sacrifice).
    pub dbg: Option<&'a str>,
}

impl BlobFields<'_> {
    /// The fields a hook seals for an event, with no optional key set yet and this build's version.
    pub fn new<'a>(
        status: Status,
        title: &'a str,
        machine: &'a str,
        label: &'a str,
        agent: Agent,
    ) -> BlobFields<'a> {
        BlobFields {
            status,
            title,
            machine,
            label,
            detail: None,
            agent,
            unknown_agent: None,
            turn_started_at: None,
            model: None,
            at: None,
            folder_key: None,
            branch: None,
            sid: None,
            plugin_version: Some(PLUGIN_VERSION),
            extra: None,
            plan: None,
            dbg: None,
        }
    }
}

/// A finished blob plaintext: the exact JSON text to seal, and the plan as it was fitted (for the
/// record's unabridged-copy decision, [`full_text_for_record`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobPlaintext {
    pub text: String,
    pub fitted_plan: Option<String>,
}

fn non_empty(s: Option<&str>) -> Option<&str> {
    s.filter(|v| !v.is_empty())
}

/// Build the plaintext in the frozen order, then fit `plan` and `dbg` (`buildBlob` +
/// `appendFittedPlanAndDebug`).
///
/// # Errors
///
/// Only if the object cannot be serialised (string and integer values always can).
pub fn build_blob(f: &BlobFields<'_>) -> Result<BlobPlaintext, JsonError> {
    let mut obj = JsonObject::new();
    let mut put = |key: &str, value: serde_json::Value| {
        obj.insert(key.to_owned(), value);
    };
    put("status", f.status.as_str().into());
    put("title", f.title.into());
    put("machine", f.machine.into());
    put("label", f.label.into());
    if let Some(detail) = non_empty(f.detail) {
        put("detail", detail.into());
    }
    if let Some(agent) = non_empty(f.unknown_agent).or(f.agent.wire_key()) {
        put("agent", agent.into());
    }
    if let Some(t) = f.turn_started_at {
        put("turnStartedAt", t.0.into());
    }
    if let Some(model) = non_empty(f.model) {
        put("model", model.into());
    }
    if let Some(at) = f.at {
        put("at", at.0.into());
    }
    if let Some(key) = non_empty(f.folder_key) {
        put("folderKey", key.into());
    }
    if let Some(branch) = non_empty(f.branch) {
        put("branch", branch.into());
    }
    if let Some(sid) = non_empty(f.sid) {
        put("sid", sid.into());
    }
    if let Some(version) = non_empty(f.plugin_version) {
        put("pluginVersion", version.into());
    }
    if let Some(extra) = f.extra {
        for (key, value) in extra {
            // The blob owns its copy: `extra` is borrowed from the producer, which keeps using it.
            set_key(&mut obj, key, value.clone());
        }
    }
    fit_plan_and_dbg(obj, f.plan, f.dbg)
}

/// `appendFittedPlanAndDebug` on a base object a caller built itself, in its own key order (the helper's
/// blobs rebuilt from a session record: their `agent` may be a literal this build does not know).
///
/// # Errors
///
/// Only if the object cannot be serialised.
pub fn fit_object(
    obj: JsonObject,
    plan: Option<&str>,
    dbg: Option<&str>,
) -> Result<BlobPlaintext, JsonError> {
    fit_plan_and_dbg(obj, plan, dbg)
}

/// The sealed-blob character count of `obj` as JSON text.
fn sealed_chars(obj: &JsonObject) -> Result<usize, JsonError> {
    Ok(sealed_blob_chars(to_js_json(obj)?.len()))
}

/// Does `obj` with `key` set to `value` fit the ceiling? Measures in place (no copy of the object) and
/// leaves `key` set to `value`.
fn fits_with(obj: &mut JsonObject, key: &str, value: &str) -> Result<bool, JsonError> {
    set_key(obj, key, value.into());
    Ok(sealed_chars(obj)? <= BLOB_FIT_CHARS)
}

/// Put `key` back the way the base had it (absent, or an `extra` value that happened to share the name).
fn restore(obj: &mut JsonObject, key: &str, original: Option<serde_json::Value>) {
    match original {
        Some(v) => set_key(obj, key, v),
        None => {
            remove_key(obj, key);
        }
    }
}

/// `appendFittedPlan`, then the `dbg` step of `appendFittedPlanAndDebug`, on an owned base.
fn fit_plan_and_dbg(
    mut obj: JsonObject,
    plan: Option<&str>,
    dbg: Option<&str>,
) -> Result<BlobPlaintext, JsonError> {
    let fitted_plan = append_fitted_plan(&mut obj, plan)?;
    if let Some(dbg) = non_empty(dbg) {
        // A base key named `dbg` can only come from `extra`; it is kept for the restore (rare, and the
        // value is small, so the copy is fine).
        let original = obj.get("dbg").cloned();
        if !fits_with(
            &mut obj,
            "dbg",
            code_point_prefix(dbg, DBG_BLOB_TEXT_MAX_CHARS),
        )? {
            restore(&mut obj, "dbg", original);
        }
    }
    Ok(BlobPlaintext {
        text: to_js_json(&obj)?,
        fitted_plan,
    })
}

/// The plan step: whole when it is within the preview cap and fits; else the longest code-point prefix
/// (binary search, at most cap − marker) followed by `"\n…"`; omitted when even the bare marker cannot
/// fit. Returns the value that was sealed.
fn append_fitted_plan(
    obj: &mut JsonObject,
    plan: Option<&str>,
) -> Result<Option<String>, JsonError> {
    let Some(plan) = non_empty(plan) else {
        return Ok(None);
    };
    let original = obj.get("plan").cloned();
    let total = code_point_len(plan);
    if total <= PLAN_BLOB_TEXT_MAX_CHARS && fits_with(obj, "plan", plan)? {
        return Ok(Some(plan.to_owned()));
    }
    if !fits_with(obj, "plan", PLAN_BLOB_TRUNCATION_MARKER)? {
        restore(obj, "plan", original);
        return Ok(None);
    }
    let marker_chars = code_point_len(PLAN_BLOB_TRUNCATION_MARKER);
    let (mut lo, mut hi) = (0, total.min(PLAN_BLOB_TEXT_MAX_CHARS - marker_chars));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits_with(
            obj,
            "plan",
            &format!(
                "{}{PLAN_BLOB_TRUNCATION_MARKER}",
                code_point_prefix(plan, mid)
            ),
        )? {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let value = format!(
        "{}{PLAN_BLOB_TRUNCATION_MARKER}",
        code_point_prefix(plan, lo)
    );
    set_key(obj, "plan", value.as_str().into());
    Ok(Some(value))
}

/// The unabridged copy to keep on the session record for a fitted field (`fullTextForRecord`): `None`
/// when there was no text or the fit changed nothing; else the whole text, clipped at
/// [`RECORD_FULL_TEXT_MAX_CHARS`] code points with the marker appended when that cap bit.
pub fn full_text_for_record(full: Option<&str>, fitted: Option<&str>) -> Option<String> {
    let full = non_empty(full)?;
    if Some(full) == fitted {
        return None;
    }
    if code_point_len(full) <= RECORD_FULL_TEXT_MAX_CHARS {
        return Some(full.to_owned());
    }
    let keep = RECORD_FULL_TEXT_MAX_CHARS - code_point_len(RECORD_FULL_TEXT_TRUNCATION_MARKER);
    Some(format!(
        "{}{RECORD_FULL_TEXT_TRUNCATION_MARKER}",
        code_point_prefix(full, keep)
    ))
}

/// Did a stored full copy survive the cap whole? (A suffix test: the stored string is all a reader has.)
pub fn record_full_text_is_complete(value: &str) -> bool {
    !value.ends_with(RECORD_FULL_TEXT_TRUNCATION_MARKER)
}

/// One `dbg` token: lowercased, every run outside `[a-z0-9._-]` becomes `-`, outer `-` trimmed, empty →
/// `na`; a lone `-` stays `-` (`debugToken`).
fn debug_token(value: &str) -> String {
    if value == "-" {
        return "-".to_owned();
    }
    let mut out = String::with_capacity(value.len());
    let mut in_run = false;
    for c in value.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('-');
            in_run = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "na".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Who wrote a Plan-picker breadcrumb: hook, notify backstop or helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugActor {
    Hook,
    Notify,
    Helper,
}

/// The Plan-picker marker state: none, verification, pending, settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugMarker {
    None,
    Verification,
    Pending,
    Settled,
}

/// Whether the Codex daemon was asked, and what it said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonQuery {
    NotAsked,
    Waiting,
    Idle,
}

/// What was done with the daemon's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonDisposition {
    NotApplicable,
    Keep,
    Ignore,
}

/// The inputs of one Plan-picker breadcrumb (`formatPlanPickerDebug`).
#[derive(Debug, Clone, Copy)]
pub struct PlanPickerDebug<'a> {
    pub event: &'a str,
    pub classifier: &'a str,
    pub marker: DebugMarker,
    pub daemon: DaemonQuery,
    pub disposition: DaemonDisposition,
    pub ttl: Option<&'a str>,
    pub by: DebugActor,
    /// `None` = this build's version.
    pub version: Option<&'a str>,
}

/// `<version> ev:<event> cls:<verdict> mk:<0|v|p|s> dq:<na|wait|idle>(<na|keep|ign>) ttl:<-|Nm|fire>
/// by:<h|n|wd>`: tokens and order are part of the phone contract; capped at 200 code points.
pub fn format_plan_picker_debug(d: &PlanPickerDebug<'_>) -> String {
    let marker = match d.marker {
        DebugMarker::None => "0",
        DebugMarker::Verification => "v",
        DebugMarker::Pending => "p",
        DebugMarker::Settled => "s",
    };
    let daemon = match d.daemon {
        DaemonQuery::NotAsked => "na",
        DaemonQuery::Waiting => "wait",
        DaemonQuery::Idle => "idle",
    };
    let disposition = match d.disposition {
        DaemonDisposition::NotApplicable => "na",
        DaemonDisposition::Keep => "keep",
        DaemonDisposition::Ignore => "ign",
    };
    let by = match d.by {
        DebugActor::Hook => "h",
        DebugActor::Notify => "n",
        DebugActor::Helper => "wd",
    };
    let value = format!(
        "{} ev:{} cls:{} mk:{marker} dq:{daemon}({disposition}) ttl:{} by:{by}",
        debug_token(d.version.unwrap_or(PLUGIN_VERSION)),
        debug_token(d.event),
        debug_token(d.classifier),
        debug_token(d.ttl.unwrap_or("-")),
    );
    code_point_prefix(&value, DBG_BLOB_TEXT_MAX_CHARS).to_owned()
}

/// The `dbg` line of a LAN decision HOLD: `<version> ev:hold req:<first 8 UTF-16 units of the id> pid:<pid>`.
pub fn format_decision_hold_debug(request_id: &str, pid: u32, version: Option<&str>) -> String {
    let value = format!(
        "{} ev:hold req:{} pid:{pid}",
        debug_token(version.unwrap_or(PLUGIN_VERSION)),
        debug_token(&utf16_prefix(request_id, 8))
    );
    code_point_prefix(&value, DBG_BLOB_TEXT_MAX_CHARS).to_owned()
}

/// The Codex "no app-server bridge right now" breadcrumb.
pub const CODEX_BRIDGE_DOWN_MARKER: &str = "cxbridge:down";

/// Bring a Codex `dbg` line in line with the current socket state: every ` cxbridge:down` stripped, then
/// re-appended once at the very end when down, dropped whole if that would pass 200 code points. An absent
/// or empty line passes through unchanged (nothing is ever added to a Claude session).
pub fn append_codex_bridge_marker(dbg: Option<&str>, down: bool) -> Option<String> {
    let dbg = dbg?;
    if dbg.is_empty() {
        return Some(String::new());
    }
    let bare = dbg.replace(&format!(" {CODEX_BRIDGE_DOWN_MARKER}"), "");
    if !down {
        return Some(bare);
    }
    let next = format!("{bare} {CODEX_BRIDGE_DOWN_MARKER}");
    Some(if code_point_len(&next) <= DBG_BLOB_TEXT_MAX_CHARS {
        next
    } else {
        bare
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::kdf::sha256_hex;
    use crate::crypto::vectors::{rows, str_at};

    /// A plan/dbg spec from the vector: a string, or `{repeat, count, tail?}`.
    fn spec(v: &serde_json::Value) -> Option<String> {
        match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Object(o) => {
                let mut s = o["repeat"]
                    .as_str()
                    .unwrap()
                    .repeat(usize::try_from(o["count"].as_u64().unwrap()).unwrap());
                s.push_str(o.get("tail").and_then(|t| t.as_str()).unwrap_or(""));
                Some(s)
            }
            _ => None,
        }
    }

    fn marker_of(v: Option<&str>) -> DebugMarker {
        match v {
            Some("v") => DebugMarker::Verification,
            Some("p") => DebugMarker::Pending,
            Some("s") => DebugMarker::Settled,
            _ => DebugMarker::None,
        }
    }

    #[test]
    fn fit_vectors() {
        for r in rows("m2-fit.json") {
            let name = str_at(&r, "/name");
            let input = &r["input"];
            if let Some(n) = name.strip_prefix("sealedBlobChars ") {
                assert_eq!(
                    sealed_blob_chars(n.parse().unwrap()) as u64,
                    r["expected"]["chars"].as_u64().unwrap()
                );
            } else if name.starts_with("fit ") {
                let base = input["base"].as_object().unwrap().clone();
                let (plan, dbg) = (spec(&input["plan"]), spec(&input["dbg"]));
                let only_plan = fit_plan_and_dbg(base.clone(), plan.as_deref(), None).unwrap();
                assert_eq!(
                    only_plan.text,
                    str_at(&r, "/expected/appendFittedPlan"),
                    "{name}: plan"
                );
                let both = fit_plan_and_dbg(base, plan.as_deref(), dbg.as_deref()).unwrap();
                assert_eq!(
                    both.text,
                    str_at(&r, "/expected/appendFittedPlanAndDebug"),
                    "{name}: plan+dbg"
                );
            } else if name.starts_with("fullTextForRecord") {
                let (full, fitted) = (spec(&input["full"]), spec(&input["fitted"]));
                match full_text_for_record(full.as_deref(), fitted.as_deref()) {
                    None => assert!(r["expected"]["text"].is_null(), "{name}"),
                    Some(text) => {
                        assert_eq!(sha256_hex(&text), str_at(&r, "/expected/sha256"), "{name}");
                        assert_eq!(
                            code_point_len(&text) as u64,
                            r["expected"]["codePoints"].as_u64().unwrap(),
                            "{name}"
                        );
                        assert_eq!(
                            record_full_text_is_complete(&text),
                            r["expected"]["complete"].as_bool().unwrap(),
                            "{name}"
                        );
                    }
                }
            } else if name.starts_with("formatPlanPickerDebug") {
                let d = PlanPickerDebug {
                    event: input["event"].as_str().unwrap(),
                    classifier: input["classifier"].as_str().unwrap(),
                    marker: marker_of(input["marker"].as_str()),
                    daemon: match input["daemon"].as_str() {
                        Some("wait") => DaemonQuery::Waiting,
                        Some("idle") => DaemonQuery::Idle,
                        _ => DaemonQuery::NotAsked,
                    },
                    disposition: match input["daemonDisposition"].as_str() {
                        Some("keep") => DaemonDisposition::Keep,
                        Some("ign") => DaemonDisposition::Ignore,
                        _ => DaemonDisposition::NotApplicable,
                    },
                    ttl: input["ttl"].as_str(),
                    by: match input["by"].as_str() {
                        Some("n") => DebugActor::Notify,
                        Some("wd") => DebugActor::Helper,
                        _ => DebugActor::Hook,
                    },
                    version: input["version"].as_str(),
                };
                assert_eq!(
                    format_plan_picker_debug(&d),
                    str_at(&r, "/expected/text"),
                    "{name}"
                );
            } else if name.starts_with("formatDecisionHoldDebug") {
                let pid = u32::try_from(input["pid"].as_u64().unwrap()).unwrap();
                assert_eq!(
                    format_decision_hold_debug(
                        input["requestId"].as_str().unwrap(),
                        pid,
                        input["version"].as_str()
                    ),
                    str_at(&r, "/expected/text"),
                    "{name}"
                );
            } else if name.starts_with("appendCodexBridgeMarker") {
                let got = append_codex_bridge_marker(
                    input["dbg"].as_str(),
                    input["down"].as_bool().unwrap(),
                );
                assert_eq!(got.as_deref(), r["expected"]["text"].as_str(), "{name}");
            } else {
                panic!("unhandled fit row {name}");
            }
        }
    }

    #[test]
    fn base_order_omissions_and_extra_spread() {
        let mut extra = JsonObject::new();
        extra.insert("surface".into(), "cli".into());
        extra.insert("title".into(), "spread replaces in place".into());
        let mut f = BlobFields::new(Status::NeedsAttention, "", "Mac", "proj", Agent::Codex);
        f.detail = Some("");
        f.model = Some("");
        f.at = Some(UnixSeconds(5));
        f.sid = Some("s1");
        f.plugin_version = Some("2.5.4");
        f.extra = Some(&extra);
        f.dbg = Some("d");
        let blob = build_blob(&f).unwrap();
        assert_eq!(
            blob.text,
            r#"{"status":"needsAttention","title":"spread replaces in place","machine":"Mac","label":"proj","agent":"codex","at":5,"sid":"s1","pluginVersion":"2.5.4","surface":"cli","dbg":"d"}"#
        );
        let claude = build_blob(&BlobFields {
            plugin_version: None,
            ..BlobFields::new(Status::Done, "T", "M", "L", Agent::Claude)
        })
        .unwrap();
        assert_eq!(
            claude.text,
            r#"{"status":"done","title":"T","machine":"M","label":"L"}"#
        );
    }
}
