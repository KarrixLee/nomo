//! Live-session discovery and the provisional reconcile (`cc-watchdog.ts:1824-2093`:
//! `discoverLiveSessions`, `buildProvisionalBlob/Envelope/Record`, `provisionalsCoveredByReal`,
//! `reconcileProvisionalsSweep`). Codex fires no hook at session open, so the helper surfaces live TUIs.
//!
//! Codex fires no hook at session OPEN (openai/codex#15269), so the helper asks the discovery-capable
//! adapter for live TUIs the hooks cannot see yet and POSTs a PROVISIONAL row for each — an `op:start`
//! mirroring the blob a real `SessionStart` would send when a turn is in flight, an `op:done` "idle" row
//! otherwise — plus a provisional record so the reap and the reconcile can retire it. Claude implements
//! no discovery, so none of this ever touches a Claude session.

use std::path::Path;
use std::rc::Rc;

use serde::Serialize;
use serde_json::Value;

use crate::agents::codex::live::{self, Discovered};
use crate::base::clock::UnixMillis;
use crate::base::fsx;
use crate::base::json::JsonObject;
use crate::base::paths::{codex_home, process_env};
use crate::crypto::SymmetricKey;
use crate::crypto::blob as sealed;
use crate::session::SessionId;
use crate::session::folder::{resolve_git_dir, session_branch};
use crate::session::record::{Record, record_path};
use crate::wire::blob::{
    DaemonDisposition, DaemonQuery, DebugActor, DebugMarker, PlanPickerDebug,
    append_codex_bridge_marker, fit_object, format_plan_picker_debug,
};

use super::envelope;
use super::nets::ProvisionalEndTrace;
use super::post::{self, PostDetail, PostOutcome};
use super::record_cache::RecordCache;
use super::run::Cycle;
use super::sweep::RECORD_READ_LIMIT;

/// Every record on disk with a usable id (`readAllRecordEntries`): `*.json` files that parse as an object.
/// Corrupt or half-written files are skipped; no sessions dir yet is no records.
/// Served from the helper's [`RecordCache`]: a file unchanged since its last read is not parsed again.
pub fn read_all_entries(records: &mut RecordCache, dir: &Path) -> Vec<(SessionId, Rc<Record>)> {
    records
        .read_all(dir)
        .into_iter()
        .filter_map(|(stem, record)| Some((SessionId::parse(&stem)?, record)))
        .collect()
}

/// Every record on disk (`readAllRecords`), whatever its file name: discovery's known-pid exclusion and the
/// TUI correlation candidates.
pub fn read_all_records(dir: &Path) -> Vec<Record> {
    read_all(dir).map(|(_, record)| record).collect()
}

fn read_all(dir: &Path) -> impl Iterator<Item = (String, Record)> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            let stem = name.strip_suffix(".json")?.to_owned();
            let text = fsx::read_limited(&dir.join(&name), RECORD_READ_LIMIT).ok()?;
            Some((stem, Record::parse(&text)?))
        })
}

/// The Codex `dbg` breadcrumb of a discovery frame (`ev:discover cls:done|work`), the bridge marker applied.
fn discover_dbg(agent: Option<&str>, idle: bool, bridge_down: bool) -> Option<String> {
    (agent == Some("codex"))
        .then(|| {
            format_plan_picker_debug(&PlanPickerDebug {
                event: "discover",
                classifier: if idle { "done" } else { "work" },
                marker: DebugMarker::None,
                daemon: DaemonQuery::NotAsked,
                disposition: DaemonDisposition::NotApplicable,
                ttl: None,
                by: DebugActor::Helper,
                version: None,
            })
        })
        .and_then(|line| append_codex_bridge_marker(Some(&line), bridge_down))
}

/// `buildProvisionalBlob(d, machine, blobAgentFields, key, at)`: byte-shaped like the hook's `SessionStart`
/// blob — `status, title, machine, label, agent?, at?, folderKey?, branch?, sid, dbg?` — with no detail, no
/// turnStartedAt and no `model` (unknown at a process scan; the first real hook's blob corrects it).
/// `status` mirrors the TUI's REAL turn state: an idle TUI advertised as working stuck "Running" on the
/// phone forever (the v0.8.4 idle-TUI fix). `at` (epoch SECONDS) is the observed discovery time. The
/// branch is read live from the discovered cwd, so the row shows it from its first frame and the hook that
/// reconciles it away carries the same value. `None` only if sealing fails.
pub fn provisional_blob(
    d: &Discovered,
    machine: &str,
    agent: Option<&str>,
    key: &SymmetricKey,
    at: Option<i64>,
    bridge_down: bool,
) -> Option<String> {
    let mut obj = JsonObject::new();
    obj.insert(
        "status".to_owned(),
        if d.idle { "done" } else { "working" }.into(),
    );
    obj.insert("title".to_owned(), d.title.as_deref().unwrap_or("").into());
    obj.insert("machine".to_owned(), machine.into());
    obj.insert("label".to_owned(), d.label.as_str().into());
    if let Some(agent) = agent {
        obj.insert("agent".to_owned(), agent.into());
    }
    if let Some(at) = at {
        obj.insert("at".to_owned(), at.into());
    }
    // Derived alongside the label from the SAME path, in the slot every producer uses: the provisional
    // lands on the right folder card at once, and never jumps cards on reconcile.
    if let Some(folder) = d.folder_key.as_deref().filter(|f| !f.is_empty()) {
        obj.insert("folderKey".to_owned(), folder.into());
    }
    if let Some(branch) = session_branch(d.cwd.as_deref(), None) {
        obj.insert("branch".to_owned(), branch.into());
    }
    if !d.session_id.as_str().is_empty() {
        obj.insert("sid".to_owned(), d.session_id.as_str().into());
    }
    let dbg = discover_dbg(agent, d.idle, bridge_down);
    let plaintext = fit_object(obj, None, dbg.as_deref()).ok()?;
    sealed::seal(key, plaintext.text.as_bytes()).ok()
}

/// `buildProvisionalEnvelope`: an in-flight TUI mirrors a real `SessionStart` (`op:start`); an IDLE one is an
/// already-finished row (`op:done`, the op/prio a real Stop posts, so the worker's done-is-terminal rule
/// applies and the row never re-arms the island).
pub fn provisional_envelope(id: &SessionId, blob: &str, now: UnixMillis, idle: bool) -> JsonObject {
    let mut obj = JsonObject::new();
    obj.insert("v".to_owned(), 2.into());
    obj.insert("sessionId".to_owned(), id.as_str().into());
    obj.insert("op".to_owned(), if idle { "done" } else { "start" }.into());
    obj.insert("prio".to_owned(), 0.into());
    obj.insert("ts".to_owned(), now.0.into());
    obj.insert("blob".to_owned(), blob.into());
    obj
}

/// `buildProvisionalRecord`: the 0600 record that lets the reap retire the row on pid death and the hook
/// (or the reconcile below) reconcile it away. An in-flight TUI mirrors a fresh start; an IDLE one mirrors
/// a posted done (`op:"done"` + `sentDone`), exactly what was advertised. The discovery title is cached so
/// a later corrective done never regresses to `title:""` (the v0.8.3 rule). The git dir is resolved ONCE
/// and pinned like the folder key, so later correctives re-read HEAD instead of walking the tree; `cwd`
/// is the folder identity, deliberately separate from `tuiCwd` (TUI-correlation evidence with its own
/// lifecycle). The sealing pairing is stamped for the heartbeat's key-rotation guard.
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per input of TypeScript's builder; a struct would only rename them"
)]
pub fn provisional_record(
    d: &Discovered,
    machine: &str,
    blob: &str,
    agent: Option<&str>,
    now: UnixMillis,
    pairing_id: Option<&str>,
    idle: bool,
    bridge_down: bool,
) -> Record {
    let cwd = d.cwd.as_deref().filter(|c| !c.is_empty());
    let git_dir = d.cwd.as_deref().and_then(resolve_git_dir);
    let mut obj = JsonObject::new();
    let mut put = |k: &str, v: Value| {
        obj.insert(k.to_owned(), v);
    };
    put("pid", d.pid.0.into());
    put("machine", machine.into());
    put("label", d.label.as_str().into());
    if let Some(folder) = d.folder_key.as_deref().filter(|f| !f.is_empty()) {
        put("folderKey", folder.into());
    }
    if let Some(cwd) = cwd {
        put("cwd", cwd.into());
    }
    if let Some(git_dir) = git_dir {
        put("gitDir", git_dir.into());
    }
    put("ts", now.0.into());
    put(
        "lastEvent",
        if idle { "done" } else { "sessionStart" }.into(),
    );
    put("op", if idle { "done" } else { "start" }.into());
    if idle {
        put("sentDone", true.into());
    }
    put("prio", 0.into());
    put("blob", blob.into());
    put("provisional", true.into());
    if let Some(cwd) = cwd {
        put("tuiCwd", cwd.into());
    }
    if let Some(started) = d.started_at {
        put("tuiStartedAt", started.into());
    }
    if let Some(title) = d.title.as_deref().filter(|t| !t.is_empty()) {
        put("title", title.into());
    }
    if let Some(agent) = agent {
        put("agent", agent.into());
    }
    if let Some(dbg) = discover_dbg(agent, idle, bridge_down) {
        put("dbg", dbg.into());
    }
    if let Some(pairing) = pairing_id.filter(|p| !p.is_empty()) {
        put("pairingId", pairing.into());
    }
    Record::from_object(obj)
}

/// `{event:"provisional-create", sessionId, op, outcome, status?, error?, ms?}`.
#[derive(Debug, Serialize)]
struct ProvisionalCreateTrace<'a> {
    event: &'static str,
    #[serde(rename = "sessionId")]
    session_id: &'a str,
    op: &'static str,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ms: Option<i64>,
}

/// `discoverLiveSessions`: surface each live TUI the hooks cannot see yet as a PROVISIONAL session, posted
/// per its turn state, the record persisted on every outcome but `revoked`. Best-effort throughout.
pub async fn discover_live_sessions(cx: &mut Cycle<'_>) {
    let dir = cx.env.paths.sessions_dir();
    let machine = crate::hook::machine(&cx.env.seams, cx.config.machine_name.as_deref());
    let home = codex_home(&process_env);
    let discovered = live::discover_live(
        || {
            cx.state
                .records
                .read_all(&dir)
                .into_iter()
                .map(|(_, record)| record)
                .collect()
        },
        cx.env.seams.proc_tag.as_deref(),
        &home,
        cx.env.now(),
    );
    let agent = Some(live::AGENT);
    for d in discovered {
        let ts = cx.env.now();
        let idle = d.idle;
        let bridge_down = cx.state.codex_bridge_down;
        let Some(blob) = provisional_blob(
            &d,
            &machine,
            agent,
            &cx.config.e2e_key,
            Some(ts.to_seconds().0),
            bridge_down,
        ) else {
            continue;
        };
        let envelope = provisional_envelope(&d.session_id, &blob, ts, idle);
        let (outcome, detail): (PostOutcome, PostDetail) =
            post::post_event(cx, envelope, post::POST_TIMEOUT).await;
        cx.env.trace(&ProvisionalCreateTrace {
            event: "provisional-create",
            session_id: d.session_id.as_str(),
            op: if idle { "done" } else { "start" },
            outcome: outcome.as_str(),
            status: detail.status,
            error: detail.error.map(post::PostError::as_str),
            ms: detail.ms,
        });
        // NOM-173: a non-2xx is NOT proof the start missed the worker. On a slow link the POST is
        // abandoned at the 2 s budget after the worker already stored the "working" row (measured from
        // mainland China: 5 of 6 discovery starts timed out yet landed). This record is the ONLY handle
        // the hook reconcile, the sweep backstop and the pid-death reap use to send that row its end.
        // Skip it and the real hook makes the pid "known", discovery never retries, and the row stays up
        // until the worker's 1 h sweep. So persist on every outcome but `revoked` (pairing gone). If the
        // start truly never landed, the later end is a harmless 200 no-op, and a working record's
        // heartbeat restates the start.
        // ponytail: assumes an abandoned start is stored before its end (sent ≥ one POST later) reaches
        // the worker; a worker-side tombstone would close that gap if a trace ever shows it.
        if outcome == PostOutcome::Revoked {
            continue;
        }
        let record = provisional_record(
            &d,
            &machine,
            &blob,
            agent,
            ts,
            Some(cx.config.pairing_id.as_str()),
            idle,
            bridge_down,
        );
        // A failed write leaves the TUI undiscovered-but-unknown: the next sweep finds it again.
        let _ = record.write(&dir, &d.session_id);
    }
}

/// `provisionalsCoveredByReal`: the ids of PROVISIONAL records whose pid a REAL record of a
/// discovery-capable agent now also holds — the real hook fired but its own reconcile did not run
/// (unpaired at hook time, or a race). Equality on pid: a real record and its provisional name the same
/// TUI process. "Discovery-capable" comes from the adapter side ([`live::is_discovery_agent`]), so a
/// future discovery-capable agent reconciles for free. Pure.
pub fn provisionals_covered_by_real(entries: &[(SessionId, Rc<Record>)]) -> Vec<&SessionId> {
    let real_pids: Vec<f64> = entries
        .iter()
        .filter(|(_, r)| !r.provisional() && live::is_discovery_agent(envelope::record_agent(r)))
        .filter_map(|(_, r)| r.number_field("pid"))
        .collect();
    entries
        .iter()
        .filter(|(_, r)| r.provisional())
        .filter(|(_, r)| {
            r.number_field("pid")
                .is_some_and(|pid| real_pids.iter().any(|p| p.total_cmp(&pid).is_eq()))
        })
        .map(|(id, _)| id)
        .collect()
}

/// `reconcileProvisionalsSweep`: the BACKSTOP for the hook's own reconcile. Each provisional whose TUI now
/// has a real record gets a blob-less `op:end` (the worker reuses the last blob), and is deleted only when
/// that POST is delivered; a failed one is left for the next sweep.
pub async fn reconcile_provisionals(cx: &mut Cycle<'_>) {
    let dir = cx.env.paths.sessions_dir();
    let entries = read_all_entries(&mut cx.state.records, &dir);
    for id in provisionals_covered_by_real(&entries) {
        let end = envelope::end(id, cx.env.now(), None, None);
        let (outcome, detail) = post::post_event(cx, end, post::POST_TIMEOUT).await;
        cx.env
            .trace(&ProvisionalEndTrace::new(id, "sweep", outcome, &detail));
        if outcome == PostOutcome::Delivered {
            // Already gone (a hook reconciled it meanwhile) is fine.
            let _ = std::fs::remove_file(record_path(&dir, id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::json::to_js_json;
    use crate::base::procs::Pid;
    use crate::crypto::vectors::{bytes_at, rows, str_at};

    fn discovered(v: &Value) -> Discovered {
        Discovered {
            pid: Pid(u32::try_from(v["pid"].as_u64().unwrap()).unwrap()),
            session_id: SessionId::parse(v["sessionId"].as_str().unwrap()).unwrap(),
            title: v["title"].as_str().map(str::to_owned),
            label: v["label"].as_str().unwrap().to_owned(),
            folder_key: None,
            cwd: None,
            started_at: None,
            idle: v["idle"].as_bool().unwrap_or(false),
        }
    }

    fn version(text: &str) -> String {
        text.replace("<PLUGIN_VERSION>", crate::base::version::PLUGIN_VERSION)
    }

    /// The `buildProvisionalBlob` rows of `ledger-watchdog-envelopes.json` (skipped by envelope.rs).
    #[test]
    fn provisional_blob_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-envelopes.json") {
            let name = str_at(&row, "/name");
            if !name.starts_with("buildProvisionalBlob") {
                continue;
            }
            let input = &row["input"];
            let key = SymmetricKey::from_slice(&bytes_at(&row, "/input/keyHex")).unwrap();
            let d = discovered(&input["discovered"]);
            let agent = input["blobAgentFields"]["agent"].as_str();
            let down = name.contains("while the Codex bridge is down");
            let blob = provisional_blob(
                &d,
                str_at(&row, "/input/machine"),
                agent,
                &key,
                input["at"].as_i64(),
                down,
            )
            .unwrap();
            let plain = String::from_utf8(sealed::open(&key, &blob).unwrap()).unwrap();
            assert_eq!(
                plain,
                version(&to_js_json(&row["expected"]["blob"]).unwrap()),
                "{name}"
            );
            checked += 1;
        }
        assert_eq!(checked, 5);
    }

    /// The `buildProvisionalRecord` rows of `ledger-watchdog-records.json`, and the provisional record half
    /// of `ledger-watchdog-gates.json` (whose dbg is pinned to the dev version string).
    #[test]
    fn provisional_record_vectors() {
        let mut checked = 0;
        let check =
            |input: &Value, expected: &Value, name: &str, version_text: &dyn Fn(&str) -> String| {
                let d = discovered(&input["discovered"]);
                let record = provisional_record(
                    &d,
                    input["machine"].as_str().unwrap(),
                    input["blob"].as_str().unwrap(),
                    input["blobAgentFields"]["agent"].as_str(),
                    UnixMillis(input["now"].as_i64().unwrap()),
                    input["pairingId"].as_str(),
                    input["idle"].as_bool().unwrap(),
                    false,
                );
                let got = record.to_json().unwrap();
                assert_eq!(got, version_text(&to_js_json(expected).unwrap()), "{name}");
            };
        for row in rows("ledger-watchdog-records.json") {
            let name = str_at(&row, "/name");
            if name.starts_with("buildProvisionalRecord") {
                check(&row["input"], &row["expected"], name, &version);
                checked += 1;
            }
        }
        for row in rows("ledger-watchdog-gates.json") {
            let name = str_at(&row, "/name");
            if name.starts_with("provisional ") && name.ends_with("discovery row gates") {
                let dev = |t: &str| t.replace("0.0.0-dev", crate::base::version::PLUGIN_VERSION);
                check(&row["input"], &row["expected"]["record"], name, &dev);
                checked += 1;
            }
        }
        assert_eq!(checked, 7);
    }

    /// The `provisionalsCoveredByReal` rows of `ledger-watchdog-gates.json`.
    #[test]
    fn covered_by_real_vectors() {
        let mut checked = 0;
        for row in rows("ledger-watchdog-gates.json") {
            let name = str_at(&row, "/name");
            if !name.starts_with("provisionalsCoveredByReal") {
                continue;
            }
            let entries: Vec<(SessionId, Rc<Record>)> = row["input"]["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| {
                    (
                        SessionId::parse(e["sessionId"].as_str().unwrap()).unwrap(),
                        Rc::new(Record::parse(&e["rec"].to_string()).unwrap()),
                    )
                })
                .collect();
            let got: Vec<&str> = provisionals_covered_by_real(&entries)
                .into_iter()
                .map(SessionId::as_str)
                .collect();
            let expected: Vec<&str> = row["expected"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert_eq!(got, expected, "{name}");
            checked += 1;
        }
        assert_eq!(checked, 3);
    }

    #[test]
    fn the_envelope_key_order() {
        let id = SessionId::parse("codex-pid-5").unwrap();
        assert_eq!(
            to_js_json(&provisional_envelope(&id, "B", UnixMillis(9), true)).unwrap(),
            r#"{"v":2,"sessionId":"codex-pid-5","op":"done","prio":0,"ts":9,"blob":"B"}"#
        );
        assert_eq!(
            provisional_envelope(&id, "B", UnixMillis(9), false)["op"],
            "start"
        );
    }
}
