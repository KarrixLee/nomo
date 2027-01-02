//! The clear v2 envelopes and the rebuilt blobs the helper builds itself (`cc-watchdog.ts`
//! `buildEndEnvelope`, `buildHeartbeatEnvelope`, `buildDoneEnvelope`, `buildNeedsAttentionEnvelope`,
//! `buildWorkingEnvelope`, `buildTitleRepairEnvelope`, `startedAtField`, `attentionKindField`; `shared.ts`
//! `sidField`, `recordVersionField`, `pickCarriedKeys`, `carriedSessionKeys`). Each is an insertion-ordered
//! object: the key order is the byte contract (facts part 6, "Envelope schema" and the blob orders).

use serde_json::Value;

use crate::agents::antigravity::hook::Surface;
use crate::base::clock::UnixMillis;
use crate::base::config::PairingId;
use crate::base::json::{JsonObject, js_number_text, parse_object, to_js_json};
use crate::crypto::SymmetricKey;
use crate::crypto::blob as sealed;
use crate::session::SessionId;
use crate::session::folder::session_branch;
use crate::session::record::Record;
use crate::wire::blob::{
    DaemonDisposition, DaemonQuery, DebugActor, DebugMarker, PlanPickerDebug, Status,
    append_codex_bridge_marker, fit_object, format_plan_picker_debug,
};

fn head(id: &SessionId, op: Value, prio: Value, ts: UnixMillis) -> JsonObject {
    let mut obj = JsonObject::new();
    obj.insert("v".to_owned(), 2.into());
    obj.insert("sessionId".to_owned(), id.as_str().into());
    obj.insert("op".to_owned(), op);
    obj.insert("prio".to_owned(), prio);
    obj.insert("ts".to_owned(), ts.0.into());
    obj
}

/// `startedAtField`: the cached true start (`sessionStartedAt`, a finite number), verbatim.
pub fn started_at(record: &Record) -> Option<Value> {
    record
        .field("sessionStartedAt")
        .filter(|v| v.as_f64().is_some_and(f64::is_finite))
        .cloned()
}

/// `attentionKindField(record, held)`: only on a live `update`/prio:1 frame whose record carries the
/// `userInput` mark, and never while a remote-approval hold is live.
pub fn attention_kind(record: &Record, held: bool) -> Option<&'static str> {
    let op_update =
        record.field("op").is_none_or(Value::is_null) || record.text_field("op") == Some("update");
    (!held
        && op_update
        && record.number_field("prio") == Some(1.0)
        && record.text_field("attentionKind") == Some("userInput"))
    .then_some("userInput")
}

/// `buildEndEnvelope(id, now, record?, at?)`: a blob-less `op:end` (the relay's hard delete), with the
/// record's cached start when known and, for the idle-done retire, the frozen real-last-event `at`
/// (epoch SECONDS).
pub fn end(
    id: &SessionId,
    now: UnixMillis,
    record: Option<&Record>,
    at: Option<f64>,
) -> JsonObject {
    let mut obj = head(id, "end".into(), 0.into(), now);
    if let Some(started) = record.and_then(started_at) {
        obj.insert("startedAt".to_owned(), started);
    }
    if let Some(at) = at.filter(|a| a.is_finite()) {
        obj.insert("at".to_owned(), js_number(at));
    }
    obj
}

/// `buildHeartbeatEnvelope(id, record, now, currentPairingId, held)`: the record's stored blob VERBATIM
/// under its last op/prio (`op ?? "update"`, `prio ?? 0`). `None` without a blob, or when the record's
/// `pairingId` is not the current pairing's (KEY-ROTATION GUARD: an old-key blob the phone can never open).
pub fn heartbeat(
    id: &SessionId,
    record: &Record,
    now: UnixMillis,
    current_pairing: Option<&PairingId>,
    held: bool,
) -> Option<JsonObject> {
    let blob = record.blob().filter(|b| !b.is_empty())?;
    if let Some(pairing) = current_pairing
        && record.pairing_id() != Some(pairing.as_str())
    {
        return None;
    }
    let op = nullish_or(record.field("op"), "update".into());
    let prio = nullish_or(record.field("prio"), 0.into());
    let mut obj = head(id, op, prio, now);
    obj.insert("blob".to_owned(), blob.into());
    if let Some(started) = started_at(record) {
        obj.insert("startedAt".to_owned(), started);
    }
    if let Some(kind) = attention_kind(record, held) {
        obj.insert("attentionKind".to_owned(), kind.into());
    }
    Some(obj)
}

/// `value ?? fallback`: `null` and absence take the fallback; anything else is kept verbatim.
fn nullish_or(value: Option<&Value>, fallback: Value) -> Value {
    value.filter(|v| !v.is_null()).cloned().unwrap_or(fallback)
}

/// A JavaScript number as JSON: integers without `.0`.
fn js_number(n: f64) -> Value {
    serde_json::from_str(&js_number_text(n)).unwrap_or(Value::Null)
}

/// `agentKindOf(record.agent)`: the record's literal, or `"claude"` when missing, empty or not a string.
pub fn record_agent(record: &Record) -> &str {
    record
        .agent_literal()
        .filter(|a| !a.is_empty())
        .unwrap_or("claude")
}

/// `pickCarriedKeys(carried, status)`: OpenCode 2.x's and Muse Code's append-last keys a rebuilt frame must keep.
/// `controls` and `replies` always; the per-state keys only when the record's own blob describes the same
/// status.
pub fn pick_carried_keys(carried: &JsonObject, status: &str) -> JsonObject {
    let same = carried.get("status").and_then(Value::as_str) == Some(status);
    let mut out = JsonObject::new();
    let mut keep = |key: &str, when: bool| {
        if when && let Some(v) = carried.get(key) {
            out.insert(key.to_owned(), v.clone());
        }
    };
    keep("controls", true);
    let working = same && status == "working";
    keep("phase", working);
    keep("retryAt", working);
    keep("retryReason", working);
    let done = same && status == "done";
    keep("outcome", done);
    keep("outcomeReason", done);
    keep("stopCode", done);
    keep("resetAt", done);
    keep("bgAgents", done);
    keep("replies", true);
    out
}

/// `carriedSessionKeys(record, key, status)`: [`pick_carried_keys`] from an OpenCode or Muse Code record's own sealed
/// blob; empty for every other agent or an unreadable blob.
pub fn carried_session_keys(record: &Record, key: &SymmetricKey, status: &str) -> JsonObject {
    if !matches!(record.agent_literal(), Some("opencode" | "muse")) {
        return JsonObject::new();
    }
    record
        .blob()
        .filter(|b| !b.is_empty())
        .and_then(|b| sealed::open(key, b).ok())
        .and_then(|bytes| parse_object(&String::from_utf8_lossy(&bytes)))
        .map_or_else(JsonObject::new, |carried| {
            pick_carried_keys(&carried, status)
        })
}

/// What differs between the helper's rebuilt blobs.
#[derive(Debug, Clone, Copy)]
pub struct Rebuild<'a> {
    pub status: &'a str,
    /// The agent literal whose blob identity is sealed (`adapterFor(agent).blobAgentFields`): callers pass
    /// [`record_agent`] of the record.
    pub agent: &'a str,
    /// `None` = the record's cached title (`""` when it has none); title repair passes the new one.
    pub title: Option<&'a str>,
    /// The question preview (needsAttention only), right after `label`.
    pub detail: Option<&'a str>,
    /// `at`, epoch SECONDS, verbatim (callers floor it).
    pub at: Option<f64>,
    /// Antigravity's append-last `surface` (done, needsAttention, working; not title repair).
    pub surface: bool,
    pub plan: Option<&'a str>,
    /// The final `dbg` line (bridge marker already applied).
    pub dbg: Option<&'a str>,
}

/// The blob plaintext of a rebuilt frame, sealed under `key`, or `None` if sealing fails. Order:
/// `status, title, machine, label, detail?, agent?, turnStartedAt?, model?, at?, folderKey?, branch?,
/// sid?, pluginVersion?, <carried>, surface?, plan?, dbg?`.
pub fn rebuilt_blob(
    id: &SessionId,
    record: &Record,
    key: &SymmetricKey,
    r: &Rebuild<'_>,
) -> Option<String> {
    let text_or_empty = |k: &str| Value::from(record.text_field(k).unwrap_or(""));
    let mut obj = JsonObject::new();
    obj.insert("status".to_owned(), r.status.into());
    obj.insert(
        "title".to_owned(),
        r.title.map_or_else(|| text_or_empty("title"), Value::from),
    );
    obj.insert("machine".to_owned(), text_or_empty("machine"));
    obj.insert("label".to_owned(), text_or_empty("label"));
    if let Some(detail) = r.detail.filter(|d| !d.is_empty()) {
        obj.insert("detail".to_owned(), detail.into());
    }
    if r.agent != "claude" && !r.agent.is_empty() {
        obj.insert("agent".to_owned(), r.agent.into());
    }
    if let Some(t) = record
        .field("turnStartedAt")
        .filter(|v| v.as_f64().is_some_and(f64::is_finite))
    {
        obj.insert("turnStartedAt".to_owned(), t.clone());
    }
    if let Some(model) = record.text_field("model").filter(|m| !m.is_empty()) {
        obj.insert("model".to_owned(), model.into());
    }
    if let Some(at) = r.at.filter(|a| a.is_finite()) {
        obj.insert("at".to_owned(), js_number(at));
    }
    if let Some(folder) = record.text_field("folderKey").filter(|f| !f.is_empty()) {
        obj.insert("folderKey".to_owned(), folder.into());
    }
    // The folder's LIVE branch, re-read (HEAD is current state; the paths are pinned).
    if let Some(branch) = session_branch(record.text_field("cwd"), record.text_field("gitDir")) {
        obj.insert("branch".to_owned(), branch.into());
    }
    if !id.as_str().is_empty() {
        obj.insert("sid".to_owned(), id.as_str().into());
    }
    if let Some(version) = record.plugin_version().filter(|v| !v.is_empty()) {
        obj.insert("pluginVersion".to_owned(), version.into());
    }
    for (k, v) in record.turn_keys(r.status == "done") {
        crate::base::json::set_key(&mut obj, &k, v);
    }
    for (k, v) in carried_session_keys(record, key, r.status) {
        crate::base::json::set_key(&mut obj, &k, v);
    }
    if r.surface
        && let Some(surface) = Surface::of(record.transcript())
    {
        crate::base::json::set_key(&mut obj, "surface", surface.as_str().into());
    }
    let plaintext = fit_object(obj, r.plan, r.dbg).ok()?;
    sealed::seal(key, plaintext.text.as_bytes()).ok()
}

/// A Codex `dbg` line: the caller's, else the default breadcrumb for this frame, then the bridge marker.
/// `None` for every other agent (nothing is ever added to a Claude session).
pub fn codex_dbg(
    agent: &str,
    given: Option<&str>,
    event: &str,
    classifier: &str,
    bridge_down: bool,
) -> Option<String> {
    if agent != "codex" {
        return None;
    }
    let line = given.map_or_else(
        || {
            format_plan_picker_debug(&PlanPickerDebug {
                event,
                classifier,
                marker: DebugMarker::None,
                daemon: DaemonQuery::NotAsked,
                disposition: DaemonDisposition::NotApplicable,
                ttl: None,
                by: DebugActor::Helper,
                version: None,
            })
        },
        str::to_owned,
    );
    append_codex_bridge_marker(Some(&line), bridge_down)
}

/// The ambient plan a rebuilt blob restates (`ambientPlan`): OpenCode's parked `planFull` only.
fn ambient_plan<'r>(agent: &str, record: &'r Record) -> Option<&'r str> {
    (agent == "opencode")
        .then(|| record.text_field("planFull"))
        .flatten()
}

fn with_started_at(mut obj: JsonObject, record: &Record) -> JsonObject {
    if let Some(started) = started_at(record) {
        obj.insert("startedAt".to_owned(), started);
    }
    obj
}

/// `buildDoneEnvelope(id, record, now, key, agent, at, dbg)`: `{v,sessionId,op:"done",prio:0,ts,blob,
/// startedAt?}` with a freshly sealed done blob.
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per input of TypeScript's builder; a struct would only rename them"
)]
pub fn done(
    id: &SessionId,
    record: &Record,
    agent: &str,
    now: UnixMillis,
    key: &SymmetricKey,
    at: Option<f64>,
    dbg: Option<&str>,
    bridge_down: bool,
) -> Option<JsonObject> {
    let dbg = codex_dbg(agent, dbg, "done", "done", bridge_down);
    let blob = rebuilt_blob(
        id,
        record,
        key,
        &Rebuild {
            status: Status::Done.as_str(),
            agent,
            title: None,
            detail: None,
            at,
            surface: true,
            plan: ambient_plan(agent, record),
            dbg: dbg.as_deref(),
        },
    )?;
    let mut obj = head(id, "done".into(), 0.into(), now);
    obj.insert("blob".to_owned(), blob.into());
    Some(with_started_at(obj, record))
}

/// `buildNeedsAttentionEnvelope(id, record, now, key, agent, at, detail, attentionKind, proposedPlan,
/// dbg)`: `{v,sessionId,op:"update",prio:1,ts,attentionKind?,blob,startedAt?}`; the clear
/// `attentionKind:"userInput"` only for a recovered Codex `request_user_input`.
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per optional piece of TypeScript's builder; a struct would only rename them"
)]
pub fn needs_attention(
    id: &SessionId,
    record: &Record,
    agent: &str,
    now: UnixMillis,
    key: &SymmetricKey,
    at: Option<f64>,
    detail: Option<&str>,
    user_input: bool,
    proposed_plan: Option<&str>,
    dbg: Option<&str>,
    bridge_down: bool,
) -> Option<JsonObject> {
    let dbg = codex_dbg(agent, dbg, "attention", "pending", bridge_down);
    let blob = rebuilt_blob(
        id,
        record,
        key,
        &Rebuild {
            status: Status::NeedsAttention.as_str(),
            agent,
            title: None,
            detail,
            at,
            surface: true,
            plan: proposed_plan,
            dbg: dbg.as_deref(),
        },
    )?;
    let mut obj = head(id, "update".into(), 1.into(), now);
    if user_input && agent == "codex" {
        obj.insert("attentionKind".to_owned(), "userInput".into());
    }
    obj.insert("blob".to_owned(), blob.into());
    Some(with_started_at(obj, record))
}

/// `buildWorkingEnvelope(id, record, now, key, agent, dbg)`: a fresh working update (`at` = now in
/// seconds), `{v,sessionId,op:"update",prio:0,ts,blob,startedAt?}`.
pub fn working(
    id: &SessionId,
    record: &Record,
    agent: &str,
    now: UnixMillis,
    key: &SymmetricKey,
    dbg: Option<&str>,
    bridge_down: bool,
) -> Option<JsonObject> {
    let dbg = codex_dbg(agent, dbg, "working", "resolved", bridge_down);
    #[expect(
        clippy::cast_precision_loss,
        reason = "epoch seconds are far inside f64's exact integer range"
    )]
    let at = now.to_seconds().0 as f64;
    let blob = rebuilt_blob(
        id,
        record,
        key,
        &Rebuild {
            status: Status::Working.as_str(),
            agent,
            title: None,
            detail: None,
            at: Some(at),
            surface: true,
            plan: ambient_plan(agent, record),
            dbg: dbg.as_deref(),
        },
    )?;
    let mut obj = head(id, "update".into(), 0.into(), now);
    obj.insert("blob".to_owned(), blob.into());
    Some(with_started_at(obj, record))
}

/// `statusFromRecord`: the status a rebuilt blob restates (`needsAttention`, `done`, else `working`).
pub fn status_from_record(record: &Record) -> &'static str {
    match record.last_event() {
        Some("needsAttention") => "needsAttention",
        Some("done") => "done",
        _ => "working",
    }
}

/// `buildTitleRepairEnvelope(id, record, title, now, key, agent, at, held)`: the session's CURRENT state
/// re-sent with a fresh title (`op ?? "update"`, `prio ?? 0`), `{…,blob,startedAt?,attentionKind?}`. Also
/// the re-pair reseal's builder.
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per input of TypeScript's builder; a struct would only rename them"
)]
pub fn title_repair(
    id: &SessionId,
    record: &Record,
    agent: &str,
    title: &str,
    now: UnixMillis,
    key: &SymmetricKey,
    at: Option<f64>,
    held: bool,
    bridge_down: bool,
) -> Option<JsonObject> {
    let status = status_from_record(record);
    let dbg = if agent == "codex" {
        let line = record.text_field("dbg").map_or_else(
            || {
                let marker = if record.pending_plan_picker() {
                    DebugMarker::Pending
                } else if record.plan_picker_verification_pending() {
                    DebugMarker::Verification
                } else if record.plan_picker_settled() {
                    DebugMarker::Settled
                } else {
                    DebugMarker::None
                };
                format_plan_picker_debug(&PlanPickerDebug {
                    event: "title",
                    classifier: status,
                    marker,
                    daemon: DaemonQuery::NotAsked,
                    disposition: DaemonDisposition::NotApplicable,
                    ttl: None,
                    by: DebugActor::Helper,
                    version: None,
                })
            },
            str::to_owned,
        );
        append_codex_bridge_marker(Some(&line), bridge_down)
    } else {
        None
    };
    let blob = rebuilt_blob(
        id,
        record,
        key,
        &Rebuild {
            status,
            agent,
            title: Some(title),
            detail: None,
            at,
            surface: false,
            plan: None,
            dbg: dbg.as_deref(),
        },
    )?;
    let op = nullish_or(record.field("op"), "update".into());
    let prio = nullish_or(record.field("prio"), 0.into());
    let mut obj = head(id, op, prio, now);
    obj.insert("blob".to_owned(), blob.into());
    let mut obj = with_started_at(obj, record);
    if let Some(kind) = attention_kind(record, held) {
        obj.insert("attentionKind".to_owned(), kind.into());
    }
    Some(obj)
}

/// The envelope as the exact JSON text a POST carries (for traces and tests).
pub fn json_text(obj: &JsonObject) -> String {
    to_js_json(obj).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::json::to_js_json;

    fn id() -> SessionId {
        SessionId::parse("s1").unwrap()
    }

    /// `ledger-watchdog-envelopes.json`: every sealing builder (blob opened, compared as text so the
    /// key order counts) and the heartbeat. `buildProvisionalBlob` rows belong to `discover.rs`.
    #[test]
    fn watchdog_envelope_vectors() {
        use crate::crypto::vectors::{bytes_at, rows, str_at};
        let mut checked = 0;
        for row in rows("ledger-watchdog-envelopes.json") {
            let name = str_at(&row, "/name").to_owned();
            let input = &row["input"];
            if name.starts_with("buildProvisionalBlob") {
                continue;
            }
            let key = SymmetricKey::from_slice(&bytes_at(&row, "/input/keyHex")).unwrap();
            let id = SessionId::parse(str_at(&row, "/input/sessionId")).unwrap();
            let record = Record::parse(&input["record"].to_string()).unwrap();
            let now = UnixMillis(input["now"].as_i64().unwrap());
            let agent = input["agent"].as_str().unwrap_or("claude");
            let at = input["at"].as_f64();
            let down = name.contains("while the Codex bridge is down");
            let held = input["held"].as_bool().unwrap_or(false);
            let built = if name.starts_with("buildDoneEnvelope") {
                done(&id, &record, agent, now, &key, at, None, down)
            } else if name.starts_with("buildNeedsAttentionEnvelope") {
                needs_attention(
                    &id,
                    &record,
                    agent,
                    now,
                    &key,
                    at,
                    input["detail"].as_str(),
                    input["attentionKind"].as_str() == Some("userInput"),
                    None,
                    None,
                    down,
                )
            } else if name.starts_with("buildWorkingEnvelope") {
                working(&id, &record, agent, now, &key, None, down)
            } else if name.starts_with("buildTitleRepairEnvelope") {
                title_repair(
                    &id,
                    &record,
                    agent,
                    str_at(&row, "/input/title"),
                    now,
                    &key,
                    at,
                    held,
                    down,
                )
            } else if name.starts_with("buildHeartbeatEnvelope") {
                // The vectors' pairing ids are short test strings; compare through the record's own id.
                let current = input["currentPairingId"].as_str();
                let guard_ok = current.is_none_or(|c| record.pairing_id() == Some(c));
                let hb = if guard_ok {
                    heartbeat(&id, &record, now, None, held)
                } else {
                    None
                };
                let expected = &row["expected"];
                let got = hb.map_or(Value::Null, Value::Object);
                assert_eq!(json_text_of(&got), json_text_of(expected), "{name}");
                checked += 1;
                continue;
            } else {
                panic!("unknown builder in {name}");
            };
            let mut env = built.unwrap();
            let blob = env.get("blob").and_then(Value::as_str).unwrap().to_owned();
            env.insert("blob".to_owned(), "<sealed>".into());
            assert_eq!(
                to_js_json(&env).unwrap(),
                json_text_of(&row["expected"]["envelope"]),
                "{name}: envelope"
            );
            let plain = String::from_utf8(sealed::open(&key, &blob).unwrap()).unwrap();
            let expected_blob = json_text_of(&row["expected"]["blob"])
                .replace("<PLUGIN_VERSION>", crate::base::version::PLUGIN_VERSION);
            assert_eq!(plain, expected_blob, "{name}: blob");
            checked += 1;
        }
        assert!(checked >= 40, "{checked}");
    }

    fn json_text_of(v: &Value) -> String {
        crate::base::json::to_js_json(v).unwrap()
    }

    #[test]
    fn end_and_heartbeat_key_order() {
        let rec = Record::parse(
            r#"{"op":"update","prio":1,"blob":"B","pairingId":"p","sessionStartedAt":5,"attentionKind":"userInput"}"#,
        )
        .unwrap();
        assert_eq!(
            to_js_json(&end(&id(), UnixMillis(9), Some(&rec), Some(3.0))).unwrap(),
            r#"{"v":2,"sessionId":"s1","op":"end","prio":0,"ts":9,"startedAt":5,"at":3}"#
        );
        assert_eq!(
            to_js_json(&end(&id(), UnixMillis(9), None, None)).unwrap(),
            r#"{"v":2,"sessionId":"s1","op":"end","prio":0,"ts":9}"#
        );
        let hb = heartbeat(&id(), &rec, UnixMillis(9), None, false).unwrap();
        assert_eq!(
            to_js_json(&hb).unwrap(),
            r#"{"v":2,"sessionId":"s1","op":"update","prio":1,"ts":9,"blob":"B","startedAt":5,"attentionKind":"userInput"}"#
        );
        let held = heartbeat(&id(), &rec, UnixMillis(9), None, true).unwrap();
        assert!(!held.contains_key("attentionKind"));
        let other = PairingId::parse("0123456789abcdef0123456789abcdef").unwrap();
        assert!(heartbeat(&id(), &rec, UnixMillis(9), Some(&other), false).is_none());
    }

    /// A Claude Code turn cut off with Esc stays "interrupted" when the helper re-sends its done or the LAN
    /// listener authors one, with the same text on both legs; a working frame never says it.
    #[test]
    fn a_done_keeps_how_it_ended_when_rebuilt() {
        use crate::session::state::build_state_plaintext;
        use crate::wire::blob::Status;
        let key = SymmetricKey::from_array([3; 32]);
        for outcome in [
            r#""outcome":"interrupted""#,
            r#""outcome":"failed""#,
            r#""outcome":"failed","outcomeReason":"Limit reached","stopCode":"limit","resetAt":1798370400"#,
        ] {
            let record = Record::parse(&format!(
                r#"{{"op":"done","title":"t","machine":"m","label":"l","ts":1000,"lastEvent":"done","pluginVersion":"1.0.0",{outcome}}}"#,
            ))
            .unwrap();
            let now = UnixMillis(1000);
            let text_of = |envelope: JsonObject| {
                let plain = crate::crypto::blob::open(&key, envelope["blob"].as_str().unwrap());
                String::from_utf8(plain.unwrap()).unwrap()
            };
            let sent =
                text_of(done(&id(), &record, "claude", now, &key, Some(1.0), None, false).unwrap());
            assert!(sent.contains(&format!(",{outcome}}}")), "{sent}");
            let lan = build_state_plaintext(&record, Status::Done, now, None, Some("s1")).unwrap();
            assert_eq!(lan, sent);

            let busy = text_of(working(&id(), &record, "claude", now, &key, None, false).unwrap());
            assert!(!busy.contains("outcome"), "{busy}");
            let lan =
                build_state_plaintext(&record, Status::Working, now, None, Some("s1")).unwrap();
            assert!(!lan.contains("outcome"), "{lan}");
        }
    }

    #[test]
    fn rebuilt_frames_say_that_codex_reviews_by_itself() {
        let key = SymmetricKey::from_array([3; 32]);
        let keys_of = |approvals: &str| -> Vec<Option<String>> {
            let record = Record::parse(&format!(
                r#"{{"agent":"codex","op":"done","title":"t","ts":1000,"lastEvent":"done","outcome":"failed","approvals":"{approvals}"}}"#
            ))
            .unwrap();
            let now = UnixMillis(1000);
            [
                done(&id(), &record, "codex", now, &key, None, None, false),
                working(&id(), &record, "codex", now, &key, None, false),
                needs_attention(
                    &id(),
                    &record,
                    "codex",
                    now,
                    &key,
                    None,
                    None,
                    false,
                    None,
                    None,
                    false,
                ),
                title_repair(&id(), &record, "codex", "N", now, &key, None, false, false),
            ]
            .into_iter()
            .map(|envelope| {
                let envelope = envelope.unwrap();
                let sealed = envelope["blob"].as_str().unwrap();
                let plain = crate::crypto::blob::open(&key, sealed).unwrap();
                let blob: Value = serde_json::from_slice(&plain).unwrap();
                blob["approvals"].as_str().map(str::to_owned)
            })
            .collect()
        };
        assert_eq!(keys_of("auto"), vec![Some("auto".to_owned()); 4]);
        assert_eq!(keys_of("other"), vec![None; 4]);
    }

    /// AG-149: every frame the helper REBUILDS for a Cursor row (the corrective done, the working
    /// heartbeat, the title repair) seals `agent:"cursor"` into the blob (`blobAgentFields`).
    #[test]
    fn rebuilt_cursor_blobs_carry_agent_cursor() {
        let key = SymmetricKey::from_array([3; 32]);
        let record = Record::parse(
            r#"{"agent":"cursor","title":"t","machine":"m","label":"l","ts":1000,"lastEvent":"done"}"#,
        )
        .unwrap();
        let agent = record_agent(&record);
        assert_eq!(agent, "cursor");
        let now = UnixMillis(2_000_000);
        let built = [
            done(&id(), &record, agent, now, &key, Some(1.0), None, false),
            working(&id(), &record, agent, now, &key, None, false),
            title_repair(
                &id(),
                &record,
                agent,
                "New",
                now,
                &key,
                Some(1.0),
                false,
                false,
            ),
        ];
        for envelope in built {
            let envelope = envelope.unwrap();
            let sealed = envelope["blob"].as_str().unwrap();
            let plain = crate::crypto::blob::open(&key, sealed).unwrap();
            let blob: Value = serde_json::from_slice(&plain).unwrap();
            assert_eq!(blob["agent"], "cursor", "{blob}");
        }
    }
}
