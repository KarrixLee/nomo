//! The usage blob (NOM-309, schema v1 as posted on the issue 2026-12-07): the plaintext, its change hash,
//! the seal under the pairing key and the upload to `/v1/cc/full` (`what:"usage"`), next to the activity
//! summary's (`activity/upload.rs`). The relay stores it blind; `kind:"usage"` inside the seal stops a
//! relay-substituted activity or plan blob from reading as usage on the phone (the pairing key seals every
//! kind with no AAD, RUST-STYLE 6).

use std::time::Duration;

use serde::Serialize;

use super::{Bucket, Group, Provider, ProviderState, ReadState, Why};
use crate::base::config::Config;
use crate::base::json::to_js_json;
use crate::base::version::PluginVersion;
use crate::wire::relay::{Auth, RelayClient, full_text_request};

/// The plaintext's ceiling (the server caps the sealed blob at 32 KB).
pub const PLAIN_MAX: usize = 16 * 1024;
/// The upload's whole-exchange timeout, as the activity summary's.
pub const UPLOAD_TIMEOUT: Duration = Duration::from_secs(15);

/// The account as far as the tool names it: only the plan (no tool here prints an email or an id).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Acct<'a> {
    pub plan: &'a str,
}

/// One provider's entry, keys in the schema's order (`acct` since 2.5.10, only when the tool names a plan). A missing optional key is left out, never `null`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Entry<'a> {
    pub p: &'static str,
    pub state: ReadState,
    pub src: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ver: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acct: Option<Acct<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<&'a [Group]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<Why>,
}

impl<'a> Entry<'a> {
    /// The entry for what `st` last saw, or `None` before its first read and while the tool is not
    /// installed: a computer without the tool has nothing to report, and must not make the phone add a card
    /// for a provider its user never set up. Numbers ride along on `ok`, and on `error` when an earlier read
    /// succeeded (the last good numbers, `at` saying how old); never with `too-old` or `signed-out`.
    pub fn of(provider: Provider, st: &'a ProviderState) -> Option<Self> {
        let state = st.state.filter(|s| *s != ReadState::NotInstalled)?;
        let numbers = match state {
            ReadState::Ok => st.at.is_some(),
            ReadState::Error => st.at.is_some() && !st.groups.is_empty(),
            ReadState::NotInstalled | ReadState::TooOld | ReadState::SignedOut => false,
        };
        Some(Entry {
            p: provider.id(),
            state,
            src: provider.source(),
            ver: st.ver.as_deref(),
            at: st.at.filter(|_| numbers),
            acct: st
                .plan
                .as_deref()
                .filter(|_| numbers)
                .map(|plan| Acct { plan }),
            groups: numbers.then_some(st.groups.as_slice()),
            checked: st.checked,
            why: st.why.filter(|_| state == ReadState::Error),
        })
    }
}

#[derive(Serialize)]
struct Plain<'a> {
    v: u8,
    kind: &'static str,
    #[serde(rename = "gen")]
    generated: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    mid: Option<&'a str>,
    machine: &'a str,
    providers: &'a [Entry<'a>],
}

/// What the change hash sees of a bucket: everything but the reset time of a full one. agy reports an
/// unused window's reset as "7 days from now", so it moves on every read and says nothing (the window
/// starts at first use); hashed, it would upload every read. A used bucket's reset time is hashed: a reset
/// that moves there is news. The plaintext always carries the latest reset time, so the heartbeat, a
/// changed number and the phone's refresh still send it.
#[derive(Serialize)]
struct HashedBucket<'a> {
    id: &'a str,
    window: Option<&'a str>,
    left: Option<f64>,
    resets: Option<&'a str>,
    name: Option<&'a str>,
}

impl<'a> HashedBucket<'a> {
    fn of(b: &'a Bucket) -> Self {
        let full = b.left.is_some_and(|left| left >= 1.0);
        HashedBucket {
            id: &b.id,
            window: b.window.as_deref(),
            left: b.left,
            resets: b.resets.as_deref().filter(|_| !full),
            name: b.name.as_deref(),
        }
    }
}

/// [`HashedBucket`]s by group, in order.
fn hashed_groups(groups: &[Group]) -> Vec<(&str, Vec<HashedBucket<'_>>)> {
    groups
        .iter()
        .map(|g| {
            (
                g.name.as_str(),
                g.buckets.iter().map(HashedBucket::of).collect(),
            )
        })
        .collect()
}

/// The plaintext and the hash of what it says (machine name and id, state, version, plan, numbers and reason;
/// never a timestamp, nor a full bucket's reset time), so an unchanged reading is not uploaded again before
/// the heartbeat, and a renamed computer or a new machine id reaches the phone on the next read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub text: String,
    pub hash: String,
}

/// Build the plaintext. An over-large reading goes as `error` / `too-large` without its numbers (the
/// parser's caps make that unreachable in practice).
pub fn build(
    generated: i64,
    mid: Option<&str>,
    machine: &str,
    entries: &[Entry<'_>],
) -> Option<Built> {
    let plain = |providers: &[Entry<'_>]| {
        to_js_json(&Plain {
            v: 1,
            kind: "usage",
            generated,
            mid,
            machine,
            providers,
        })
        .ok()
    };
    let mut text = plain(entries)?;
    let mut hash_of = entries.to_vec();
    if text.len() > PLAIN_MAX {
        for e in &mut hash_of {
            *e = Entry {
                state: ReadState::Error,
                why: Some(Why::TooLarge),
                at: None,
                acct: None,
                groups: None,
                ..*e
            };
        }
        text = plain(&hash_of)?;
    }
    let said: Vec<_> = hash_of
        .iter()
        .map(|e| {
            let groups = e.groups.map(hashed_groups);
            (e.p, e.state, e.ver, e.acct, groups, e.why)
        })
        .collect();
    let hash = crate::crypto::kdf::sha256_hex(&to_js_json(&(mid, machine, said)).ok()?);
    Some(Built { text, hash })
}

/// `{"v":2,"sessionId":"usage","what":"usage","blob":<sealed>}`: the plaintext sealed under the pairing key.
pub fn request_body(config: &Config, plaintext: &str) -> Option<String> {
    #[derive(Serialize)]
    struct Body<'a> {
        v: u8,
        #[serde(rename = "sessionId")]
        session_id: &'a str,
        what: &'a str,
        blob: &'a str,
    }
    let blob = crate::crypto::blob::seal(&config.e2e_key, plaintext.as_bytes()).ok()?;
    to_js_json(&Body {
        v: 2,
        session_id: "usage",
        what: "usage",
        blob: &blob,
    })
    .ok()
}

/// POST the sealed blob on the helper's warm client. The answer's status, or `None` when none came (a
/// network error or the timeout). Any non-2xx (an older relay's 400/404, a 429) is simply not sent: the
/// next read tries again.
pub async fn upload(relay: &RelayClient, config: &Config, plaintext: &str) -> Option<u16> {
    let body = request_body(config, plaintext)?;
    let auth = Auth {
        pairing_id: &config.pairing_id,
        pc_secret: &config.pc_secret,
    };
    let mut request = full_text_request(&config.url, auth, &PluginVersion::current(), body);
    request.timeout = UPLOAD_TIMEOUT;
    relay.send(&request).await.ok().map(|r| r.status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::json::parse_object;
    use crate::crypto::vectors::{bytes_at, rows, str_at};
    use crate::usage::{UploadState, upload_due};

    fn weekly(left: f64) -> Vec<Group> {
        vec![Group {
            name: "Gemini Models".to_owned(),
            buckets: vec![Bucket {
                id: "gemini-weekly".to_owned(),
                window: Some("weekly".to_owned()),
                left: Some(left),
                resets: Some("2026-12-13T19:13:39Z".to_owned()),
                name: Some("Weekly Limit Remaining".to_owned()),
            }],
        }]
    }

    fn ok_state() -> ProviderState {
        ProviderState {
            checked: Some(1_765_099_995_000),
            state: Some(ReadState::Ok),
            ver: Some("1.5.22".to_owned()),
            at: Some(1_765_099_995_000),
            groups: weekly(1.0),
            ..ProviderState::default()
        }
    }

    /// The states the shared vectors (`spec/vectors/usage-blob.json`) hold, by row name.
    fn vector_states() -> Vec<(&'static str, Vec<ProviderState>)> {
        let error_kept = ProviderState {
            checked: Some(1_765_100_895_000),
            state: Some(ReadState::Error),
            why: Some(Why::Timeout),
            fails: 1,
            ..ok_state()
        };
        let too_old = ProviderState {
            checked: Some(1_765_099_995_000),
            state: Some(ReadState::TooOld),
            ver: Some("1.5.5".to_owned()),
            ..ProviderState::default()
        };
        vec![
            ("usage ok", vec![ok_state()]),
            ("usage error keeps the last numbers", vec![error_kept]),
            ("usage too-old", vec![too_old]),
            ("usage opted out", vec![]),
        ]
    }

    /// The engine builds exactly the plaintext the shared vectors hold, and every vector's sealed blob opens
    /// to it under the vector key (the app's tests read the same file).
    #[test]
    fn the_shared_vectors_match_the_builder_and_open() {
        let vectors = rows("usage-blob.json");
        for (name, states) in vector_states() {
            let row = vectors
                .iter()
                .find(|r| str_at(r, "/name") == name)
                .unwrap_or_else(|| panic!("no vector {name}"));
            let entries: Vec<Entry<'_>> = states
                .iter()
                .filter_map(|s| Entry::of(Provider::Antigravity, s))
                .collect();
            let built = build(
                1_765_100_000_000,
                Some("0b6f5c6e-2f4c-4d8e-9a51-2a7f0c3d9e10"),
                "MacBook Pro",
                &entries,
            )
            .unwrap();
            assert_eq!(built.text, str_at(row, "/expected/plaintextText"), "{name}");
        }
        for row in &vectors {
            let key =
                crate::crypto::SymmetricKey::from_slice(&bytes_at(row, "/input/keyHex")).unwrap();
            let opened = crate::crypto::blob::open(&key, str_at(row, "/expected/blob")).unwrap();
            assert_eq!(
                String::from_utf8(opened).unwrap(),
                str_at(row, "/expected/plaintextText"),
                "{}",
                str_at(row, "/name")
            );
            let kind = parse_object(str_at(row, "/expected/plaintextText"))
                .and_then(|o| o.get("kind").and_then(|k| k.as_str().map(str::to_owned)));
            assert_eq!(
                kind.as_deref() == Some("usage"),
                row.pointer("/expected/decodesAsUsage") == Some(&serde_json::Value::Bool(true)),
                "{}",
                str_at(row, "/name")
            );
        }
    }

    #[test]
    fn numbers_ride_only_with_ok_or_a_kept_error() {
        let st = ok_state();
        for (state, numbers) in [
            (ReadState::Ok, true),
            (ReadState::Error, true),
            (ReadState::SignedOut, false),
            (ReadState::TooOld, false),
        ] {
            let st = ProviderState {
                state: Some(state),
                why: Some(Why::Exit),
                ..st.clone()
            };
            let e = Entry::of(Provider::Antigravity, &st).unwrap();
            assert_eq!(e.groups.is_some(), numbers, "{state:?}");
            assert_eq!(e.at.is_some(), numbers, "{state:?}");
            assert_eq!(e.why.is_some(), state == ReadState::Error, "{state:?}");
        }
        assert_eq!(
            Entry::of(Provider::Antigravity, &ProviderState::default()),
            None
        );
        let missing = ProviderState {
            state: Some(ReadState::NotInstalled),
            ..st
        };
        assert_eq!(
            Entry::of(Provider::Antigravity, &missing),
            None,
            "nothing to report"
        );
    }

    #[test]
    fn the_hash_ignores_time_but_not_numbers() {
        let a = ok_state();
        let b = ProviderState {
            checked: Some(9),
            at: Some(9),
            ..ok_state()
        };
        let c = ProviderState {
            groups: weekly(0.5),
            ..ok_state()
        };
        let hash = |s: &ProviderState, generated: i64| {
            let e = [Entry::of(Provider::Antigravity, s).unwrap()];
            build(generated, None, "m", &e).unwrap().hash
        };
        assert_eq!(hash(&a, 1), hash(&b, 2), "timestamps and gen do not count");
        assert_ne!(hash(&a, 1), hash(&c, 1));
        let e = [Entry::of(Provider::Antigravity, &a).unwrap()];
        let with = |mid: Option<&str>, machine: &str| build(1, mid, machine, &e).unwrap().hash;
        assert_eq!(with(None, "m"), hash(&a, 1));
        assert_ne!(with(None, "m"), with(None, "renamed"), "a rename counts");
        assert_ne!(
            with(None, "m"),
            with(Some("id"), "m"),
            "a new machine id counts"
        );
    }

    /// Recorded on a Windows PC (agy 1.5.27, 2026-12-11): an unused window's reset is "7 days from now",
    /// 33 s later on the next read. That alone must not upload; a used bucket's moved reset, or a changed
    /// number, must.
    #[test]
    fn a_full_buckets_moving_reset_time_is_not_a_change() {
        let at = |left: f64, resets: &str| {
            let mut groups = weekly(left);
            for b in groups.iter_mut().flat_map(|g| g.buckets.iter_mut()) {
                b.resets = Some(resets.to_owned());
            }
            ProviderState {
                groups,
                ..ok_state()
            }
        };
        let hash = |s: &ProviderState| {
            let e = [Entry::of(Provider::Antigravity, s).unwrap()];
            build(1, None, "m", &e).unwrap()
        };
        let first = hash(&at(1.0, "2026-12-17T22:27:47Z"));
        let next = hash(&at(1.0, "2026-12-17T22:28:20Z"));
        assert_eq!(
            first.hash, next.hash,
            "a full bucket's reset drift is no change"
        );
        assert!(
            next.text.contains("2026-12-17T22:28:20Z"),
            "the plaintext keeps the latest reset"
        );
        let mut u = UploadState {
            at: Some(1),
            hash: Some(first.hash.clone()),
            pairing: Some("p".to_owned()),
            ..UploadState::default()
        };
        assert!(!upload_due(&u, &next.hash, "p", 2, false), "no upload");
        assert!(
            upload_due(&u, &next.hash, "p", 2, true),
            "the phone's refresh still sends it"
        );
        let used = hash(&at(0.9, "2026-12-17T22:27:47Z"));
        assert_ne!(first.hash, used.hash, "a number changed");
        assert!(upload_due(&u, &used.hash, "p", 2, false), "upload");
        u.hash = Some(used.hash);
        let moved = hash(&at(0.9, "2026-12-18T00:00:00Z"));
        assert!(
            upload_due(&u, &moved.hash, "p", 2, false),
            "a used bucket's reset moved"
        );
    }

    #[test]
    fn an_oversized_reading_goes_as_too_large_without_numbers() {
        let big = ProviderState {
            groups: (0..200)
                .map(|i| Group {
                    name: format!("{i:064}"),
                    buckets: weekly(1.0).remove(0).buckets,
                })
                .collect(),
            ..ok_state()
        };
        let e = [Entry::of(Provider::Antigravity, &big).unwrap()];
        let built = build(1, None, "m", &e).unwrap();
        assert!(built.text.len() <= PLAIN_MAX);
        assert!(built.text.contains(r#""state":"error""#));
        assert!(built.text.contains(r#""why":"too-large""#));
        assert!(!built.text.contains("groups"));
    }

    /// Sealed with the pairing key, opened with it, `kind` inside the seal; another key cannot open it.
    #[test]
    fn the_body_seals_the_plaintext_under_the_pairing_key() {
        let key = [7_u8; 32];
        let config = crate::base::config::parse_config(&format!(
            r#"{{"url":"https://relay.test/","pairingId":"0123456789abcdef0123456789abcdef","pcSecret":"s","e2eKeyB64":"{}"}}"#,
            crate::crypto::b64::encode_url(&key)
        ))
        .unwrap();
        let st = ok_state();
        let e = [Entry::of(Provider::Antigravity, &st).unwrap()];
        let built = build(5, Some("m"), "Mac", &e).unwrap();
        let body = request_body(&config, &built.text).unwrap();
        let body = parse_object(&body).unwrap();
        assert_eq!(
            body.get("sessionId").and_then(|v| v.as_str()),
            Some("usage")
        );
        assert_eq!(body.get("what").and_then(|v| v.as_str()), Some("usage"));
        let blob = body.get("blob").and_then(|v| v.as_str()).unwrap();
        assert!(!blob.contains("gemini"), "nothing in the clear");
        let opened = crate::crypto::blob::open(&config.e2e_key, blob).unwrap();
        assert_eq!(String::from_utf8(opened).unwrap(), built.text);
        assert!(
            crate::crypto::blob::open(&crate::crypto::SymmetricKey::from_array([8; 32]), blob)
                .is_err()
        );
    }

    /// Muse Code's entry, byte for byte as the app reads it: the plan in `acct`, only beside numbers, and a
    /// changed plan is a change.
    #[test]
    fn a_muse_entry_carries_the_plan() {
        let answer = br#"{"schemaVersion":1,"allowance":{"tier":"Muse Code Everyday Usage","window":{"usedPercent":130,"resetsAtMs":1798859920000},"weekly":{"usedPercent":20,"resetsAtMs":1799020800000},"asOfMs":1798842007883,"source":"mint"},"reason":null,"hint":null}"#;
        let mut st = ProviderState::default();
        let mut read = crate::usage::muse::parse_usage(answer).unwrap();
        read.ver = Some("1.5.5".to_owned());
        st.apply(read, 1_798_842_008_000);
        let built = |st: &ProviderState| {
            build(1, None, "Mac", &[Entry::of(Provider::Muse, st).unwrap()]).unwrap()
        };
        let ok = built(&st);
        assert_eq!(
            ok.text,
            r#"{"v":1,"kind":"usage","gen":1,"machine":"Mac","providers":[{"p":"muse","state":"ok","src":"muse-usage","ver":"1.5.5","at":1798842007883,"acct":{"plan":"Muse Code Everyday Usage"},"groups":[{"name":"Muse Code","buckets":[{"id":"muse-5h","window":"5h","left":0,"resets":"2027-01-02T03:18:40Z"},{"id":"muse-weekly","window":"weekly","left":0.8,"resets":"2027-01-04T00:00:00Z"}]}],"checked":1798842008000}]}"#
        );
        let other = ProviderState {
            plan: Some("Another plan".to_owned()),
            ..st.clone()
        };
        assert_ne!(ok.hash, built(&other).hash);
        st.apply(
            crate::usage::Read::failed(ReadState::SignedOut, None, None),
            1_798_842_009_000,
        );
        assert!(!built(&st).text.contains("acct"));
    }
}
