//! The frame store's tests: the pure rules (plus `spec/vectors/ledger-lan-frames.json`), the store's
//! transitions over real directories (`gather` + `apply`), `read_full`, and the actor's long-poll and
//! watcher behaviour (`lan-listener.test.ts` "frames —", "state —", "read —").

use super::*;
use crate::base::fsx::testdir::TestDir;
use crate::crypto::vectors::{rows, str_at};
use std::sync::Mutex;

const NOW: i64 = 1_800_000_000_000;
const PAIRING: &str = "0123456789abcdef0123456789abcdef";

fn pairing(key: u8) -> Arc<PairingKey> {
    Arc::new(PairingKey {
        id: PairingId::parse(PAIRING).unwrap(),
        key: SymmetricKey::from_slice(&[key; 32]).unwrap(),
    })
}

fn record_json(over: &[(&str, serde_json::Value)]) -> String {
    let mut obj = parse_object(&format!(
        r#"{{"pid":4242,"machine":"mac-mini","label":"api-status","ts":{NOW},"op":"update","prio":0,"blob":"sealed-blob","pairingId":"{PAIRING}"}}"#
    ))
    .unwrap();
    for (k, v) in over {
        if v.is_null() {
            crate::base::json::remove_key(&mut obj, k);
        } else {
            set_key(&mut obj, k, v.clone());
        }
    }
    to_js_json(&obj).unwrap()
}

fn put(dir: &Path, id: &str, over: &[(&str, serde_json::Value)]) {
    std::fs::write(dir.join(format!("{id}.json")), record_json(over)).unwrap();
}

fn put_hold(dir: &Path, id: &str, blob: &str, at: i64, pid: u32) {
    std::fs::write(
        dir.join(format!("{id}.hold")),
        format!(r#"{{"blob":"{blob}","at":{at},"pid":{pid}}}"#),
    )
    .unwrap();
}

/// A world the probes answer from: dead pids and per-pid process starts.
#[derive(Clone, Default)]
struct World {
    dead: Arc<Mutex<HashSet<u32>>>,
    starts: Arc<Mutex<HashMap<u32, i64>>>,
    start_reads: Arc<Mutex<u32>>,
}

impl World {
    fn probes(&self) -> Probes {
        let dead = Arc::clone(&self.dead);
        let starts = Arc::clone(&self.starts);
        let reads = Arc::clone(&self.start_reads);
        Probes {
            alive: Arc::new(move |pid| !dead.lock().unwrap().contains(&pid.0)),
            proc_started_at: Arc::new(move |pid| {
                *reads.lock().unwrap() += 1;
                starts.lock().unwrap().get(&pid.0).copied()
            }),
        }
    }
    fn kill(&self, pid: u32) {
        self.dead.lock().unwrap().insert(pid);
    }
}

struct Rig {
    dir: TestDir,
    cc: Option<TestDir>,
    store: Store,
    world: World,
}

impl Rig {
    fn new() -> Self {
        let mut store = Store::new(60_000);
        store.set_pairing(Some(pairing(7)));
        Rig {
            dir: TestDir::new("frames"),
            cc: None,
            store,
            world: World::default(),
        }
    }
    fn with_cc() -> Self {
        let mut rig = Rig::new();
        rig.cc = Some(TestDir::new("frames-cc"));
        rig
    }
    fn path(&self) -> &Path {
        self.dir.path()
    }
    fn pass(&mut self, at: i64) -> (bool, bool) {
        let (pairing_id, cc_latched, proc_cache) = self.store.plan_facts();
        let input = gather(&PassPlan {
            sessions_dir: self.dir.path().to_path_buf(),
            cc_sessions_dir: self.cc.as_ref().map(|c| c.path().to_path_buf()),
            pairing_id,
            at: UnixMillis(at),
            cc_latched,
            proc_cache,
            probes: self.world.probes(),
            gate: None,
        });
        self.store.apply(input)
    }
    fn frames(&self, since: u64) -> FramesSlice {
        self.store.since(since, UnixMillis(NOW))
    }
    fn states(&self, since: u64) -> StateSlice {
        self.store.states(since, UnixMillis(NOW))
    }
    fn state(&self, id: &str) -> LanSessionState {
        self.states(0)
            .sessions
            .into_iter()
            .find(|s| s.session_id == id)
            .unwrap()
    }
}

fn opened(key: u8, sealed: &str) -> JsonObject {
    let key = SymmetricKey::from_slice(&[key; 32]).unwrap();
    parse_object(&String::from_utf8(blob::open(&key, sealed).unwrap()).unwrap()).unwrap()
}

// --- pure rules ---------------------------------------------------------------------------------------

/// spec/vectors/ledger-lan-frames.json: lanFrameContent and lanFrameSessionLive, every row.
#[test]
fn ledger_lan_frames_vectors() {
    for row in rows("ledger-lan-frames.json") {
        let name = str_at(&row, "/name");
        let record = Record::parse(&row["input"]["record"].to_string()).unwrap();
        let now = UnixMillis(row["input"]["now"].as_i64().unwrap());
        let is_alive = row["input"]["alive"].as_bool().unwrap_or(true);
        let mut alive = |_: Pid| is_alive;
        if name.starts_with("lanFrameSessionLive") {
            assert_eq!(
                Some(frame_session_live(&record, now, &mut alive)),
                row["expected"].as_bool(),
                "{name}"
            );
            continue;
        }
        let hold = row["input"]
            .get("hold")
            .filter(|h| h.is_object())
            .map(|h| HoldFacts {
                blob: h.get("blob").and_then(|b| b.as_str()).map(str::to_owned),
                at: h.get("at").and_then(serde_json::Value::as_f64),
                pid: h.get("pid").and_then(serde_json::Value::as_f64),
            });
        let got = frame_content(
            &record,
            row["input"].get("pairingId").and_then(|p| p.as_str()),
            hold.as_ref(),
            now,
            &mut alive,
        );
        let got = got.map(|c| serde_json::to_value(&c).unwrap());
        let want = (!row["expected"].is_null()).then(|| row["expected"].clone());
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn the_frame_and_state_wire_shapes_keep_their_key_order() {
    let frame = LanFrame {
        seq: 3,
        session_id: "s1".into(),
        content: FrameContent {
            op: Op::Done,
            prio: 1,
            ts: 5,
            blob: "B".into(),
            agent: Some("codex".into()),
            attention_kind: Some("userInput"),
        },
    };
    assert_eq!(
        to_js_json(&frame).unwrap(),
        r#"{"seq":3,"sessionId":"s1","op":"done","prio":1,"ts":5,"blob":"B","agent":"codex","attentionKind":"userInput"}"#
    );
    let state = LanSessionState {
        session_id: "s1".into(),
        ts: 5,
        terminal: false,
        blob: "B".into(),
        agent: None,
        started_at: Some(4),
        attention_kind: None,
        why: "work",
    };
    assert_eq!(
        to_js_json(&state).unwrap(),
        r#"{"sessionId":"s1","ts":5,"terminal":false,"blob":"B","startedAt":4,"why":"work"}"#
    );
}

#[test]
fn carried_keys_follow_the_status_rules() {
    let carried = parse_object(
        r#"{"status":"done","controls":1,"outcome":"failed","stopCode":"limit","resetAt":1798370400,"phase":"x","replies":[1],"surface":"s"}"#,
    )
    .unwrap();
    let keys = |status: &str| -> Vec<String> {
        let s = serde_json::json!(status);
        pick_carried_keys(&carried, Some(&s))
            .into_iter()
            .map(|(k, _)| k)
            .collect()
    };
    assert_eq!(
        keys("done"),
        ["controls", "outcome", "stopCode", "resetAt", "replies"]
    );
    assert_eq!(
        keys("working"),
        ["controls", "replies"],
        "status differs: no outcome"
    );
}

#[test]
fn a_mac_authored_state_without_a_key_is_absent() {
    let mut store = Store::new(60_000);
    let plain = ComputedState {
        terminal: false,
        ts: NOW,
        why: Why::DoneCc,
        blob: OwnedBlob::Plain {
            text: r#"{"status":"done"}"#.into(),
            carry: None,
        },
        agent: None,
        started_at: None,
        attention_kind: None,
    };
    assert!(!store.commit_state("s1", plain.clone(), NOW));
    assert_eq!(store.states(0, UnixMillis(NOW)).sessions.len(), 0);
    store.set_pairing(Some(pairing(7)));
    assert!(store.commit_state("s1", plain.clone(), NOW));
    assert!(
        !store.commit_state("s1", plain, NOW),
        "same signature: no reseal"
    );
    // `last` with nothing ever served says nothing.
    assert!(!store.commit_state("s2", ComputedState::gone(UnixMillis(NOW)), NOW));
}

// --- v1 through the store --------------------------------------------------------------------------

#[test]
fn a_hold_marker_serves_the_card_and_clearing_it_hands_the_row_back() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[("prio", 1.into())]);
    rig.pass(NOW);
    assert_eq!(rig.frames(0).frames[0].content.blob, "sealed-blob");
    put_hold(rig.path(), "s1", "sealed-card", NOW - 1_000, 999);
    rig.pass(NOW);
    let card = rig.frames(0).frames[0].clone();
    assert_eq!(
        (card.content.blob.as_str(), card.content.prio),
        ("sealed-card", 1)
    );
    assert_eq!(card.content.ts, NOW + 1, "never repeats a per-session ts");
    std::fs::remove_file(rig.path().join("s1.hold")).unwrap();
    rig.pass(NOW);
    let back = rig.frames(0).frames[0].clone();
    assert_eq!(back.content.blob, "sealed-blob");
    assert_eq!(
        back.content.ts,
        NOW + 2,
        "the released record still out-orders the card"
    );
    assert!(back.seq > card.seq);
}

#[test]
fn a_killed_holder_releases_the_card() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[("prio", 1.into())]);
    put_hold(rig.path(), "s1", "sealed-card", NOW - 1_000, 999);
    rig.pass(NOW);
    assert_eq!(rig.frames(0).frames[0].content.blob, "sealed-card");
    rig.world.kill(999);
    rig.pass(NOW);
    assert_eq!(rig.frames(0).frames[0].content.blob, "sealed-blob");
}

#[test]
fn identical_content_neither_bumps_the_counter_nor_inflates_the_stamp() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[]);
    assert_eq!(rig.pass(NOW), (true, true));
    let seq = rig.store.seq();
    let state_seq = rig.store.state_seq();
    assert_eq!(rig.pass(NOW), (false, false));
    assert_eq!((rig.store.seq(), rig.store.state_seq()), (seq, state_seq));
    assert_eq!(rig.frames(0).frames[0].content.ts, NOW);
}

#[test]
fn rapid_updates_coalesce_into_one_frame_and_since_filters() {
    let mut rig = Rig::new();
    put(rig.path(), "a", &[]);
    rig.pass(NOW);
    let cursor = rig.store.seq();
    for (i, blob) in ["b1", "b2", "b3"].iter().enumerate() {
        let ts = NOW + i64::try_from(i).unwrap();
        put(
            rig.path(),
            "b",
            &[("blob", (*blob).into()), ("ts", ts.into())],
        );
    }
    rig.pass(NOW);
    let newer = rig.frames(cursor);
    assert_eq!(newer.frames.len(), 1);
    assert_eq!(newer.frames[0].content.blob, "b3");
    assert_eq!(
        rig.frames(0).frames.len(),
        2,
        "seq ascending, one per session"
    );
    assert_eq!(rig.frames(newer.seq).frames.len(), 0);
    assert_eq!(
        rig.frames(newer.seq + 100).frames.len(),
        2,
        "a stale-high cursor gets the full map"
    );
}

#[test]
fn a_retired_session_gets_one_terminal_frame_then_leaves_after_the_grace() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[]);
    rig.pass(NOW);
    std::fs::remove_file(rig.path().join("s1.json")).unwrap();
    rig.pass(NOW + 1_000);
    let end = rig.frames(0).frames[0].clone();
    assert_eq!(
        (end.content.op, end.content.prio, end.content.ts),
        (Op::End, 0, NOW + 1_000)
    );
    assert_eq!(end.content.blob, "sealed-blob");
    assert!(
        !rig.pass(NOW + 2_000).0,
        "a terminal entry is not restamped"
    );
    assert_eq!(rig.store.size(UnixMillis(NOW + 61_000)), 1);
    rig.pass(NOW + 61_001);
    assert_eq!(rig.store.size(UnixMillis(NOW + 61_001)), 0);
    assert!(
        rig.store.entries.is_empty() && rig.store.state_entries.is_empty(),
        "a missing record is forgotten completely (the bound)"
    );
}

#[test]
fn a_dead_pid_is_terminal_and_a_persistent_dead_record_stays_retired() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[]);
    rig.pass(NOW);
    rig.world.kill(4242);
    rig.pass(NOW + 1_000);
    assert_eq!(rig.frames(0).frames[0].content.op, Op::End);
    assert_eq!(rig.state("s1").why, "reap");
    rig.pass(NOW + 70_000);
    rig.pass(NOW + 80_000);
    assert_eq!(
        rig.store.size(UnixMillis(NOW + 80_000)),
        0,
        "past the grace"
    );
    assert_eq!(
        rig.store.entries.len(),
        1,
        "kept as a hidden tombstone while the file exists"
    );
    assert_eq!(rig.store.since(0, UnixMillis(NOW + 80_000)).frames.len(), 0);
    assert_eq!(
        rig.store.states(0, UnixMillis(NOW + 80_000)).sessions.len(),
        0
    );
}

#[test]
fn records_the_feed_cannot_render_are_skipped() {
    let mut rig = Rig::new();
    put(rig.path(), "noblob", &[("blob", serde_json::Value::Null)]);
    put(
        rig.path(),
        "other",
        &[("pairingId", "ffffffffffffffffffffffffffffffff".into())],
    );
    std::fs::write(rig.path().join("corrupt.json"), "{nope").unwrap();
    rig.pass(NOW);
    assert_eq!(rig.frames(0).frames.len(), 0);
    assert_eq!(rig.states(0).sessions.len(), 0);
}

#[test]
fn a_pairing_rotation_voids_every_cached_frame() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[]);
    rig.pass(NOW);
    let seq = rig.store.seq();
    assert!(
        !rig.store.set_pairing(Some(pairing(7))),
        "same pairing: no rotation"
    );
    assert!(
        rig.store.set_pairing(Some(pairing(8))),
        "same id, new key: a rotation"
    );
    assert_eq!(rig.frames(0).frames.len(), 0);
    rig.pass(NOW);
    assert_eq!(
        rig.frames(0).frames[0].seq,
        seq + 1,
        "the counter keeps climbing"
    );
    assert!(
        rig.store.states(1, UnixMillis(NOW)).complete,
        "a cursor from before the rotation is answered whole"
    );
}

// --- v2 through the store --------------------------------------------------------------------------

#[test]
fn state_serves_one_whole_computed_state_per_session() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[("sessionStartedAt", (NOW - 5).into())]);
    rig.pass(NOW);
    let s = rig.states(0);
    assert!(s.complete);
    assert_eq!(s.seq, 1);
    assert_eq!(
        to_js_json(&s.sessions[0]).unwrap(),
        format!(
            r#"{{"sessionId":"s1","ts":{NOW},"terminal":false,"blob":"sealed-blob","startedAt":{},"why":"work"}}"#,
            NOW - 5
        )
    );
    // A state whose ts did not advance still lands: `seq` is a cursor, never a comparison.
    put(
        rig.path(),
        "s1",
        &[
            ("blob", "sealed-2".into()),
            ("sessionStartedAt", (NOW - 5).into()),
        ],
    );
    rig.pass(NOW);
    let next = rig.store.states(1, UnixMillis(NOW));
    assert!(!next.complete);
    assert_eq!(next.sessions[0].blob, "sealed-2");
}

#[test]
fn complete_for_cursor_zero_and_stale_high_cursors() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[]);
    put(rig.path(), "s2", &[]);
    rig.pass(NOW);
    assert!(rig.states(0).complete);
    assert!(rig.states(99).complete);
    assert_eq!(rig.states(99).sessions.len(), 2);
    let partial = rig.states(rig.store.state_seq());
    assert!(!partial.complete && partial.sessions.is_empty());
}

#[test]
fn a_codex_retired_marker_is_invisible_and_retires_the_served_row() {
    let mut rig = Rig::new();
    put(rig.path(), "c1", &[("agent", "codex".into())]);
    rig.pass(NOW);
    assert_eq!(rig.state("c1").agent.as_deref(), Some("codex"));
    put(
        rig.path(),
        "c1",
        &[("agent", "codex".into()), ("retiredAt", NOW.into())],
    );
    rig.pass(NOW + 1_000);
    assert!(rig.state("c1").terminal);
    assert_eq!(rig.state("c1").why, "reap");
    assert_eq!(rig.frames(0).frames[0].content.op, Op::End);
    // A fresh store never learns the marker exists.
    let mut fresh = Rig::new();
    put(
        fresh.path(),
        "c1",
        &[("agent", "codex".into()), ("retiredAt", NOW.into())],
    );
    fresh.pass(NOW);
    assert!(fresh.states(0).sessions.is_empty() && fresh.frames(0).frames.is_empty());
}

#[test]
fn stale_records_end_with_why_stale_and_codex_reaps_from_its_tui() {
    let mut rig = Rig::new();
    put(rig.path(), "old", &[("ts", (NOW - 86_400_001).into())]);
    put(
        rig.path(),
        "cx",
        &[("agent", "codex".into()), ("tuiPid", 5555.into())],
    );
    rig.pass(NOW);
    assert_eq!(rig.state("old").why, "stale");
    assert_eq!(rig.state("cx").why, "work/cx");
    rig.world.kill(5555);
    rig.pass(NOW);
    assert_eq!(
        rig.state("cx").why,
        "reap",
        "the TUI died; the app-server pid lives on"
    );
}

#[test]
fn a_newer_hook_emission_revives_a_retired_entry() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[("op", "end".into())]);
    rig.pass(NOW);
    assert!(rig.state("s1").terminal);
    put(rig.path(), "s1", &[("ts", (NOW + 5).into())]);
    rig.pass(NOW + 10);
    assert!(!rig.state("s1").terminal);
}

#[test]
fn a_live_hold_outranks_a_prio0_write_on_the_state_feed() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[("ts", (NOW - 10_000).into())]);
    rig.pass(NOW);
    put_hold(rig.path(), "s1", "sealed-card", NOW - 6_000, 4242);
    rig.pass(NOW);
    let s = rig.state("s1");
    assert_eq!(
        (s.blob.as_str(), s.why, s.terminal),
        ("sealed-card", "hold", false)
    );
    put(rig.path(), "s1", &[]);
    rig.pass(NOW);
    assert_eq!(
        rig.state("s1").blob,
        "sealed-card",
        "the holding hook is alive: the card stands"
    );
    std::fs::remove_file(rig.path().join("s1.hold")).unwrap();
    rig.pass(NOW);
    let s = rig.state("s1");
    assert_eq!((s.blob.as_str(), s.why), ("sealed-blob", "work"));
}

fn cc_file(rig: &Rig, body: &str) {
    std::fs::write(rig.cc.as_ref().unwrap().path().join("4242.json"), body).unwrap();
}

fn cc_status(rig: &Rig, status: &str) {
    cc_file(
        rig,
        &format!(
            r#"{{"pid":4242,"sessionId":"s1","startedAt":{},"status":"{status}","statusUpdatedAt":{}}}"#,
            NOW - 3_600_000,
            NOW - 1_000
        ),
    );
}

#[test]
fn cc_drives_the_state_and_the_authored_blob_is_sealed_and_cached() {
    let mut rig = Rig::with_cc();
    rig.world
        .starts
        .lock()
        .unwrap()
        .insert(4242, NOW - 3_600_000);
    cc_status(&rig, "busy");
    put(
        rig.path(),
        "s1",
        &[
            ("op", "done".into()),
            ("ts", (NOW - 30_000).into()),
            ("blob", "sealed-done".into()),
        ],
    );
    rig.pass(NOW);
    let held = rig.state("s1");
    assert_eq!(held.why, "work+cc");
    assert_ne!(held.blob, "sealed-done");
    let plain = opened(7, &held.blob);
    assert_eq!(
        (plain["status"].as_str(), plain["label"].as_str()),
        (Some("working"), Some("api-status"))
    );
    // Unchanged: not re-sealed (same ciphertext, no counter bump).
    let seq = rig.store.state_seq();
    rig.pass(NOW);
    assert_eq!(rig.store.state_seq(), seq);
    assert_eq!(rig.state("s1").blob, held.blob);
    assert_eq!(
        *rig.world.start_reads.lock().unwrap(),
        1,
        "one process-start probe per pid"
    );

    cc_status(&rig, "idle");
    put(
        rig.path(),
        "s1",
        &[
            ("ts", (NOW - 30_000).into()),
            ("blob", "sealed-working".into()),
        ],
    );
    rig.pass(NOW);
    let done = rig.state("s1");
    assert_eq!(done.why, "done+cc");
    assert_eq!(opened(7, &done.blob)["status"], "done");
}

#[test]
fn the_cc_file_is_ignored_without_a_process_start_probe() {
    let mut rig = Rig::with_cc();
    cc_status(&rig, "busy");
    put(
        rig.path(),
        "s1",
        &[("op", "done".into()), ("ts", (NOW - 30_000).into())],
    );
    rig.pass(NOW);
    assert_eq!(rig.state("s1").why, "done");
}

#[test]
fn the_cc_capability_latch_trips_and_re_arms_on_a_new_pid() {
    let mut rig = Rig::with_cc();
    rig.world
        .starts
        .lock()
        .unwrap()
        .insert(4242, NOW - 3_600_000);
    cc_file(
        &rig,
        &format!(
            r#"{{"pid":4242,"sessionId":"s1","startedAt":{},"entrypoint":"sdk-cli"}}"#,
            NOW - 3_600_000
        ),
    );
    put(
        rig.path(),
        "s1",
        &[("op", "done".into()), ("ts", (NOW - 30_000).into())],
    );
    for _ in 0..CC_CAPABILITY_LATCH_SWEEPS + 2 {
        rig.pass(NOW);
    }
    assert_eq!(rig.state("s1").why, "done");
    assert!(rig.store.cc_latched_off);
    cc_status(&rig, "busy");
    rig.pass(NOW);
    assert_eq!(
        rig.state("s1").why,
        "done",
        "latched: the file is not even opened"
    );
    put(
        rig.path(),
        "s2",
        &[
            ("pid", 7777.into()),
            ("op", "done".into()),
            ("ts", (NOW - 30_000).into()),
        ],
    );
    rig.pass(NOW);
    rig.pass(NOW);
    assert_eq!(rig.state("s1").why, "work+cc", "a new pid re-armed it");
}

#[test]
fn the_per_pid_caches_are_pruned_to_the_pids_on_disk() {
    let mut rig = Rig::with_cc();
    rig.world.starts.lock().unwrap().insert(4242, NOW);
    cc_status(&rig, "busy");
    put(rig.path(), "s1", &[]);
    rig.pass(NOW);
    assert!(rig.store.proc_start_cache.contains_key(&4242));
    std::fs::remove_file(rig.path().join("s1.json")).unwrap();
    rig.pass(NOW);
    assert!(rig.store.proc_start_cache.is_empty() && rig.store.cc_seen_pids.is_empty());
}

#[test]
fn the_per_response_ceiling_keeps_the_20_most_recent() {
    let mut rig = Rig::new();
    for i in 0..25 {
        put(
            rig.path(),
            &format!("s{i:02}"),
            &[("ts", (NOW - 100 + i).into())],
        );
    }
    rig.pass(NOW);
    let s = rig.states(0);
    assert_eq!(s.sessions.len(), LAN_STATE_SESSIONS_MAX);
    assert!(
        s.sessions.iter().all(|x| x.ts >= NOW - 95),
        "the 5 oldest dropped"
    );
    let seqs: Vec<u64> = s
        .sessions
        .iter()
        .map(|x| rig.store.state_entries[&x.session_id].seq)
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "seq ascending");
}

#[test]
fn attention_kind_rides_both_wires_only_while_answerable() {
    let mut rig = Rig::new();
    put(
        rig.path(),
        "q",
        &[
            ("prio", 1.into()),
            ("agent", "codex".into()),
            ("attentionKind", "userInput".into()),
        ],
    );
    put(
        rig.path(),
        "d",
        &[("op", "done".into()), ("attentionKind", "userInput".into())],
    );
    rig.pass(NOW);
    assert_eq!(rig.state("q").attention_kind, Some("userInput"));
    assert_eq!(rig.state("d").attention_kind, None);
    let q = rig
        .frames(0)
        .frames
        .into_iter()
        .find(|f| f.session_id == "q")
        .unwrap();
    assert_eq!(q.content.attention_kind, Some("userInput"));
}

#[test]
fn a_v2_only_change_does_not_move_the_v1_counter() {
    let mut rig = Rig::new();
    put(rig.path(), "s1", &[]);
    rig.pass(NOW);
    let v1 = rig.store.seq();
    // A hold older than a prio:0 record: v1 lets the record speak (the worker's rule), v2 serves the card.
    put_hold(rig.path(), "s1", "card", NOW - 5_000, 999);
    let (changed, state_changed) = rig.pass(NOW);
    assert!(!changed && state_changed);
    assert_eq!(rig.store.seq(), v1);
}

#[test]
fn an_antigravity_done_row_carries_the_record_blobs_receipts() {
    let mut rig = Rig::new();
    let key = SymmetricKey::from_slice(&[7; 32]).unwrap();
    let record_blob = blob::seal(
        &key,
        br#"{"status":"working","surface":"ide","replies":{"m1":"q"},"controls":["x"]}"#,
    )
    .unwrap();
    put(
        rig.path(),
        "a1",
        &[
            ("agent", "antigravity".into()),
            ("op", "done".into()),
            ("blob", record_blob.into()),
        ],
    );
    rig.pass(NOW);
    let plain = opened(7, &rig.state("a1").blob);
    assert_eq!(plain["status"], "done");
    assert_eq!(plain["surface"], "ide");
    assert_eq!(plain["replies"]["m1"], "q");
    assert_eq!(plain["controls"][0], "x");
}

// --- read --------------------------------------------------------------------------------------------

#[test]
fn read_full_serves_the_unabridged_copy_bound_to_its_hold() {
    let dir = TestDir::new("read");
    let now = UnixMillis(NOW);
    let marker = crate::wire::blob::RECORD_FULL_TEXT_TRUNCATION_MARKER;
    put(
        dir.path(),
        "s1",
        &[
            ("planFull", "the whole plan".into()),
            ("permissionDetailFull", "detail".into()),
            ("permissionQuestionsFull", "[{\"q\":1}]".into()),
            ("permissionFullRequestId", "req-1".into()),
        ],
    );
    put(
        dir.path(),
        "clipped",
        &[("planFull", format!("long{marker}").into())],
    );
    put(
        dir.path(),
        "old-tee",
        &[("permissionDetailFull", "detail".into())],
    );
    put(
        dir.path(),
        "expired",
        &[("planFull", "x".into()), ("ts", (NOW - 86_400_001).into())],
    );
    put(
        dir.path(),
        "other",
        &[
            ("planFull", "x".into()),
            ("pairingId", "ffffffffffffffffffffffffffffffff".into()),
        ],
    );
    let full = |id: &str, what| read_full(dir.path(), Some(PAIRING), id, what, now);
    assert_eq!(
        full("s1", ReadWhat::Plan),
        Some(FullRead {
            content: "the whole plan".into(),
            complete: true,
            request_id: None
        })
    );
    assert_eq!(
        full("s1", ReadWhat::PermissionDetail).and_then(|r| r.request_id),
        Some("req-1".into())
    );
    assert_eq!(
        full("s1", ReadWhat::PermissionQuestions).map(|r| r.content),
        Some("[{\"q\":1}]".into())
    );
    assert_eq!(
        full("clipped", ReadWhat::Plan).map(|r| r.complete),
        Some(false)
    );
    for (id, what) in [
        ("old-tee", ReadWhat::PermissionDetail),
        ("expired", ReadWhat::Plan),
        ("other", ReadWhat::Plan),
        ("absent", ReadWhat::Plan),
        ("clipped", ReadWhat::PermissionDetail),
        ("../s1", ReadWhat::Plan),
        ("s1.json", ReadWhat::Plan),
    ] {
        assert_eq!(full(id, what), None, "{id}");
    }
    assert_eq!(
        read_full(dir.path(), None, "s1", ReadWhat::Plan, now),
        None,
        "unpaired"
    );
}

#[test]
fn a_planted_symlink_record_is_never_followed() {
    let dir = TestDir::new("read-link");
    let outside = TestDir::new("read-outside");
    put(outside.path(), "secret", &[("planFull", "secret".into())]);
    std::os::unix::fs::symlink(
        outside.path().join("secret.json"),
        dir.path().join("s1.json"),
    )
    .unwrap();
    assert_eq!(
        read_full(
            dir.path(),
            Some(PAIRING),
            "s1",
            ReadWhat::Plan,
            UnixMillis(NOW)
        ),
        None
    );
    let mut rig = Rig::new();
    std::os::unix::fs::symlink(
        outside.path().join("secret.json"),
        rig.path().join("s2.json"),
    )
    .unwrap();
    rig.pass(NOW);
    assert_eq!(rig.frames(0).frames.len(), 0);
}

// --- the actor ---------------------------------------------------------------------------------------

fn options(dir: &Path, world: &World, watch: bool) -> FrameStoreOptions {
    FrameStoreOptions {
        sessions_dir: Some(dir.to_path_buf()),
        cc_sessions_dir: None,
        retire_grace_ms: 60_000,
        debounce: LAN_FRAMES_WATCH_DEBOUNCE,
        max_waiters: LAN_FRAMES_WAITERS_MAX,
        watch,
        probes: world.probes(),
        clock: Clock::real(),
        gate: None,
    }
}

fn live_record(dir: &Path, id: &str, blob: &str) {
    let now = Clock::real().now().0;
    put(dir, id, &[("ts", now.into()), ("blob", blob.into())]);
}

fn resync(store: &mut FrameStore) -> PairingGen {
    let p = pairing(7);
    store.sync(Some((&p.id, &p.key)))
}

#[tokio::test(flavor = "current_thread")]
async fn a_long_poll_resolves_on_the_next_change_and_answers_empty_on_timeout() {
    let dir = TestDir::new("actor-poll");
    let world = World::default();
    let mut store = FrameStore::spawn(options(dir.path(), &world, false));
    let g = resync(&mut store);
    let client = store.client();
    assert_eq!(client.frames(g, 0, 50).await.frames.len(), 0);
    let waiting = tokio::spawn({
        let client = client.clone();
        async move { client.frames(g, 0, 5_000).await }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    let started = std::time::Instant::now();
    live_record(dir.path(), "s1", "b1");
    resync(&mut store);
    let slice = waiting.await.unwrap();
    assert_eq!(slice.frames.len(), 1);
    assert!(started.elapsed() < Duration::from_millis(1_000));
    // waitMs 0 never holds, and a cursor that is behind answers at once.
    assert_eq!(client.frames(g, slice.seq, 0).await.frames.len(), 0);
    assert_eq!(client.frames(g, 0, 5_000).await.frames.len(), 1);
    store.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn the_waiter_list_is_capped_and_stop_releases_held_polls() {
    let dir = TestDir::new("actor-cap");
    let world = World::default();
    let mut store = FrameStore::spawn(options(dir.path(), &world, false));
    let g = resync(&mut store);
    let client = store.client();
    let mut held = Vec::new();
    for _ in 0..=LAN_FRAMES_WAITERS_MAX {
        let c = client.clone();
        held.push(tokio::spawn(async move { c.frames(g, 0, 10_000).await }));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let started = std::time::Instant::now();
    let oldest = held.remove(0).await.unwrap();
    assert!(
        oldest.frames.is_empty(),
        "the oldest hold is answered at once"
    );
    assert!(started.elapsed() < Duration::from_millis(1_000));
    let state_poll = {
        let c = client.clone();
        tokio::spawn(async move { c.states(g, 0, 10_000).await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    store.stop();
    store.stop(); // idempotent
    for h in held {
        assert_eq!(h.await.unwrap().frames.len(), 0);
    }
    assert_eq!(state_poll.await.unwrap().sessions.len(), 0);
    assert!(started.elapsed() < Duration::from_millis(2_000));
}

#[tokio::test(flavor = "current_thread")]
async fn a_complete_state_answer_is_never_held_once_the_map_had_content() {
    let dir = TestDir::new("actor-complete");
    let world = World::default();
    live_record(dir.path(), "s1", "b1");
    let mut store = FrameStore::spawn(options(dir.path(), &world, false));
    let g = resync(&mut store);
    let client = store.client();
    let first = client.states(g, 0, 2_000).await;
    assert_eq!(first.sessions.len(), 1);
    world.kill(4242);
    resync(&mut store);
    let ended = client.states(g, first.seq, 2_000).await;
    assert!(ended.sessions[0].terminal);
    let started = std::time::Instant::now();
    let whole = client.states(g, 0, 5_000).await;
    assert!(whole.complete && started.elapsed() < Duration::from_millis(500));
    store.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn the_watch_feed_picks_up_a_hook_write_with_no_reconcile_call() {
    let dir = TestDir::new("actor-watch");
    let world = World::default();
    let mut store = FrameStore::spawn(options(dir.path(), &world, true));
    let g = resync(&mut store);
    let client = store.client();
    tokio::time::sleep(Duration::from_millis(300)).await; // the bootstrap pass, and FSEvents arming
    let waiting = tokio::spawn({
        let c = client.clone();
        async move { c.frames(g, 0, 8_000).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = std::time::Instant::now();
    live_record(dir.path(), "s1", "from-a-hook");
    let slice = waiting.await.unwrap();
    assert_eq!(
        slice.frames.first().map(|f| f.content.blob.as_str()),
        Some("from-a-hook")
    );
    assert!(
        started.elapsed() < Duration::from_millis(5_000),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(client.size().await, 1);
    store.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn a_store_with_no_session_dir_is_inert() {
    let world = World::default();
    let mut opts = options(Path::new("/nonexistent"), &world, false);
    opts.sessions_dir = None;
    let mut store = FrameStore::spawn(opts);
    let g = resync(&mut store);
    let client = store.client();
    assert_eq!(client.frames(g, 0, 20).await.frames.len(), 0);
    let p = pairing(7);
    assert_eq!(
        client.read_full(&p.id, "s1".into(), ReadWhat::Plan).await,
        None
    );
    store.stop();
}

// --- a re-pair (TR-74, TR-101, NOM-235): nothing crosses the pairing boundary -----------------------

/// Another pairing: a different id AND key (what `pair` mints on a re-pair).
fn other_pairing() -> Arc<PairingKey> {
    Arc::new(PairingKey {
        id: PairingId::parse("fedcba9876543210fedcba9876543210").unwrap(),
        key: SymmetricKey::from_slice(&[9; 32]).unwrap(),
    })
}

fn sync_to(store: &mut FrameStore, p: &PairingKey) -> PairingGen {
    store.sync(Some((&p.id, &p.key)))
}

#[tokio::test(flavor = "current_thread")]
async fn after_a_re_point_only_the_new_generation_is_served_and_old_queries_get_nothing() {
    let dir = TestDir::new("actor-repoint");
    let world = World::default();
    live_record(dir.path(), "s1", "old-pairing-blob");
    let mut store = FrameStore::spawn(options(dir.path(), &world, false));
    let old = resync(&mut store);
    let client = store.client();
    let before = client.states(old, 0, 2_000).await;
    assert_eq!(before.sessions.len(), 1);
    // Re-pointed, and asked under the new generation with NO yield in between: the store must catch up
    // with the re-point before answering, so the answer is the new pairing's (empty, complete) map.
    let new = sync_to(&mut store, &other_pairing());
    assert_ne!(new, old);
    let after = client.states(new, before.seq, 0).await;
    assert!(after.sessions.is_empty(), "{after:?}");
    assert!(after.complete);
    assert_eq!(client.frames(new, 0, 0).await.frames, Vec::new());
    // A query still carrying the old generation (authenticated under the old key) gets nothing at all.
    let stale = client.states(old, 0, 0).await;
    assert!(stale.sessions.is_empty() && stale.seq == 0);
    store.stop();
}

/// TR-2655 (NOM-265): a re-point to a pairing with no sessions answered EVERY poll at its own cursor at
/// once (`complete`, empty), and the phone, re-polling on each answer, spun about twice a second. The
/// complete answer is given once; the cursor it hands out is past the rotation, so the next poll is held.
#[tokio::test(flavor = "current_thread")]
async fn after_a_re_point_to_no_sessions_the_whole_map_is_answered_once_then_the_poll_is_held() {
    let dir = TestDir::new("actor-repoint-empty");
    let world = World::default();
    live_record(dir.path(), "s1", "old-pairing-blob");
    let mut store = FrameStore::spawn(options(dir.path(), &world, false));
    let old = resync(&mut store);
    let client = store.client();
    let before = client.states(old, 0, 2_000).await;
    assert_eq!(before.sessions.len(), 1);
    let new = sync_to(&mut store, &other_pairing());
    let handoff = client.states(new, before.seq, 2_000).await;
    assert!(
        handoff.complete && handoff.sessions.is_empty(),
        "{handoff:?}"
    );
    let started = std::time::Instant::now();
    let next = client.states(new, handoff.seq, 1_500).await;
    assert!(
        started.elapsed() >= Duration::from_millis(1_500),
        "answered at once: {:?}",
        started.elapsed()
    );
    assert!(!next.complete && next.sessions.is_empty(), "{next:?}");
    // A cursor from before the rotation is still answered whole, at once.
    let stale = client.states(new, before.seq, 2_000).await;
    assert!(stale.complete && stale.sessions.is_empty(), "{stale:?}");
    store.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn a_held_poll_from_before_a_re_point_is_answered_empty_never_with_the_new_map() {
    let dir = TestDir::new("actor-repoint-held");
    let world = World::default();
    let mut store = FrameStore::spawn(options(dir.path(), &world, false));
    let old = resync(&mut store);
    let client = store.client();
    let seq = client.states(old, 0, 0).await.seq;
    let held = {
        let c = client.clone();
        tokio::spawn(async move { c.states(old, seq, 10_000).await })
    };
    tokio::time::sleep(Duration::from_millis(30)).await;
    let next = other_pairing();
    let mut fields = vec![("pairingId", serde_json::Value::from(next.id.as_str()))];
    fields.push(("ts", Clock::real().now().0.into()));
    put(dir.path(), "s9", &fields);
    let started = std::time::Instant::now();
    sync_to(&mut store, &next);
    let slice = held.await.unwrap();
    assert!(slice.sessions.is_empty(), "{slice:?}");
    assert!(started.elapsed() < Duration::from_millis(1_000));
    store.stop();
}

#[tokio::test(flavor = "current_thread")]
async fn a_pass_in_flight_across_a_re_point_never_folds_the_old_pairing_back_in() {
    // BS-TR-35's failure: a reconcile planned under the OLD pairing finished after the re-point and put
    // s1's old-pairing blob back into the store answering the new key. NOMO_TEST_LAN_GATES holds that pass.
    let dir = TestDir::new("actor-repoint-pass");
    let gates = TestDir::new("actor-repoint-gates");
    let world = World::default();
    live_record(dir.path(), "s1", "old-pairing-blob");
    let mut opts = options(dir.path(), &world, false);
    opts.gate = Some(gates.path().to_path_buf());
    std::fs::write(gates.path().join("pass"), "").unwrap();
    let mut store = FrameStore::spawn(opts);
    let old = resync(&mut store); // the first pass starts, under the old pairing, and parks at the gate
    let waiting = gates.path().join("pass.waiting");
    for _ in 0..200 {
        if waiting.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(waiting.exists(), "the old pairing's pass is in flight");
    let new = sync_to(&mut store, &other_pairing());
    assert_ne!(new, old);
    let client = store.client();
    assert_eq!(client.states(new, 0, 0).await.sessions, Vec::new());
    // Release the gate: the old pass lands, is dropped, and the new pairing's pass finds nothing of its own.
    std::fs::remove_file(gates.path().join("pass")).unwrap();
    for _ in 0..200 {
        if !waiting.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let after = client.states(new, 0, 0).await;
    assert!(after.sessions.is_empty(), "{after:?}");
    assert_eq!(client.frames(new, 0, 0).await.frames, Vec::new());
    store.stop();
}
