//! The sealed host hint (`lan-listener.ts` `lanHostAddresses`, `createLanHintPublisher`; TR-88..92):
//! discovery through the worker, never in the clear.
//!
//! The phone cannot find the listener on its own: there is no Bonjour (no multicast entitlement, by
//! design) and the worker is a BLIND relay. So the helper publishes a hint (the LAN addresses, the port
//! and the listener id) SEALED UNDER THE PAIRING e2eKey (not `K_lan`: the phone must be able to open it from
//! the worker echo BEFORE it has ever reached this listener). It rides as the LAST key `lanHint` on the
//! /cc/event POSTs the helper already makes. The one exception (2.5.4): a listener instance the worker has
//! never heard of ([`LanHint::due`]) gets the sweep's existing greet beat to ride on, once per restart or
//! Free→Pro flip.
//!
//! The addresses are never a plaintext field. A LAN IP fingerprints a household: that is network identity,
//! not a build string, and the worker-blindness line says nothing new crosses in the clear.
//!
//! HOW THE HINT LEARNS THE ADDRESS: the listener publishes its bound `(port, lid)` on a
//! `tokio::sync::watch` channel ([`crate::lan::listener::AddressWatch`]); the hint holds the receiving end
//! and reads the latest value synchronously on every call (`None` while unbound or after stop). So the run
//! loop calls [`LanHint::take`] / [`LanHint::settle`] / [`LanHint::due`] synchronously from its POST code,
//! with no await and no lock.

use std::net::IpAddr;

#[cfg(unix)]
use nix::ifaddrs::getifaddrs;
#[cfg(unix)]
use nix::net::if_::InterfaceFlags;
use serde::Serialize;

use crate::base::clock::UnixMillis;
use crate::base::config::Config;
use crate::base::json::to_js_json;
use crate::base::seams::scaled;
use crate::crypto::blob::{seal, sealed_blob_chars};

use super::listener::{AddressWatch, LanAddress, LanTrace};
use super::wire::LAN_ENVELOPE_VERSION;

/// Refresh cadence for an UNCHANGED hint (`LAN_HINT_REFRESH_MS`, scaled by `NOMO_TIME_SCALE`). A change
/// publishes immediately; this only keeps a phone that missed the change (worker record rewritten, app
/// reinstalled) from being stuck with a stale endpoint.
pub const LAN_HINT_REFRESH_MS: f64 = 300_000.0;
/// Sealed-hint ceiling. A many-homed machine (VPN + docker bridges + IPv6) could otherwise produce an
/// unbounded list; past this the host list is trimmed from the END (see the ordering note).
pub const LAN_HINT_MAX_CHARS: usize = 2048;
/// How long an enumeration of the local interfaces is reused: sized at the sweep cadence so the several
/// POSTs one sweep can make cost exactly one enumeration.
const LAN_HOSTS_CACHE_MS: i64 = 5_000;

/// One interface address as the OS lists it (`os.networkInterfaces()` entry).
#[derive(Debug, Clone, Copy)]
pub struct HostEntry<'a> {
    pub address: Option<&'a str>,
    pub v6: bool,
    /// A loopback interface (node's `internal`).
    pub internal: bool,
}

/// The addresses worth advertising, IPv4 FIRST then IPv6 (`lanHostAddresses`).
///
/// The order is load-bearing twice over: the phone probes in order (IPv4 is what actually works on a home
/// LAN), and the 2048-char trim drops from the end (so IPv6 goes before the address most likely to
/// succeed). Excluded: internal/loopback (useless to another host), IPv4 link-local 169.254/16 (an
/// unconfigured interface), and IPv6 link-local `fe80::/10` or unspecified `::` (unusable without the peer's
/// own zone index). De-duplicated, since one address can appear on several interface entries.
pub fn host_addresses<'a>(entries: impl IntoIterator<Item = HostEntry<'a>>) -> Vec<String> {
    let mut v4: Vec<String> = Vec::new();
    let mut v6: Vec<String> = Vec::new();
    for entry in entries {
        let Some(address) = entry.address.filter(|a| !a.is_empty()) else {
            continue;
        };
        if entry.internal {
            continue;
        }
        if entry.v6 {
            let lower = address.to_ascii_lowercase();
            if lower.starts_with("fe80:") || lower.starts_with("::") {
                continue;
            }
            if !v6.iter().any(|a| a == address) {
                v6.push(address.to_owned());
            }
            continue;
        }
        if address.starts_with("169.254.") {
            continue;
        }
        if !v4.iter().any(|a| a == address) {
            v4.push(address.to_owned());
        }
    }
    v4.extend(v6);
    v4
}

/// What `os.networkInterfaces()` lists, then [`host_addresses`] over it. libuv's filter
/// (`uv__ifaddr_exclude` in src/unix/linux.c and bsd-ifaddrs.c; Bun's node:os does the same): an entry is
/// listed only when its interface is UP and RUNNING, and `internal` is the interface's `IFF_LOOPBACK` flag,
/// not its address (a `lo0` alias like 10.200.10.1 is internal). Entries without an IP address (Linux
/// `AF_PACKET`, macOS `AF_LINK`) never reach here. D90: an address on a down interface (a CI runner's
/// docker0) was advertised while TypeScript left it out.
#[cfg(unix)]
fn advertisable(entries: impl IntoIterator<Item = (InterfaceFlags, IpAddr)>) -> Vec<String> {
    let listed: Vec<(String, bool, bool)> = entries
        .into_iter()
        .filter(|(flags, _)| flags.contains(InterfaceFlags::IFF_UP | InterfaceFlags::IFF_RUNNING))
        .map(|(flags, ip)| {
            (
                ip.to_string(),
                ip.is_ipv6(),
                flags.contains(InterfaceFlags::IFF_LOOPBACK),
            )
        })
        .collect();
    host_addresses(listed.iter().map(|(a, v6, internal)| HostEntry {
        address: Some(a),
        v6: *v6,
        internal: *internal,
    }))
}

/// This machine's advertisable addresses (`getifaddrs(3)` via nix). An enumeration failure reads as
/// "nothing reachable to advertise", as `lanHostAddresses`' catch did.
#[cfg(unix)]
pub fn system_host_addresses() -> Vec<String> {
    let Ok(entries) = getifaddrs() else {
        return Vec::new();
    };
    advertisable(entries.filter_map(|e| {
        let address = e.address?;
        let ip = match (address.as_sockaddr_in(), address.as_sockaddr_in6()) {
            (Some(v4), _) => IpAddr::V4(v4.ip()),
            (None, Some(v6)) => IpAddr::V6(v6.ip()),
            (None, None) => return None,
        };
        Some((e.flags, ip))
    }))
}

/// Windows: every address of every adapter that is Up, as `(address, prefix length)`, sorted (sysinfo lists
/// adapters in a `HashMap`, so an unsorted list would read as a changed hint on every enumeration). sysinfo
/// (`GetIfTable2` + `GetAdaptersAddresses`) already leaves out what the Mac's `IFF_RUNNING` test would: adapters
/// whose media is disconnected or that have no link speed, plus every adapter without a MAC address, which is
/// the loopback pseudo-interface and layer-3 tunnels (wintun: a fake-IP proxy's 198.18.x, most VPNs).
/// Hyper-V and WSL `vEthernet` adapters stay, as the Mac keeps `bridge100`: an External switch carries the real
/// LAN address, and the phone probes the hint's hosts in parallel. A failed enumeration lists nothing.
#[cfg(windows)]
fn list_interface_networks() -> Vec<(IpAddr, u8)> {
    let Ok(networks) = sysinfo::Networks::new_with_refreshed_list() else {
        return Vec::new();
    };
    let mut listed: Vec<(IpAddr, u8)> = networks
        .values()
        .filter(|n| n.operational_state() == sysinfo::InterfaceOperationalState::Up)
        .flat_map(|n| n.ip_networks().iter().map(|net| (net.addr, net.prefix)))
        .collect();
    listed.sort_unstable();
    listed.dedup();
    listed
}

/// A value taken again at most once per `ttl`, reused in between.
#[cfg(any(windows, test))]
#[derive(Debug)]
pub(crate) struct Snapshot<T> {
    taken: Option<(std::time::Instant, T)>,
}

#[cfg(any(windows, test))]
impl<T> Snapshot<T> {
    pub(crate) const fn new() -> Self {
        Snapshot { taken: None }
    }

    /// The value taken less than `ttl` before `now`, or a fresh one from `take`.
    pub(crate) fn get(
        &mut self,
        now: std::time::Instant,
        ttl: std::time::Duration,
        take: impl FnOnce() -> T,
    ) -> &T {
        if self
            .taken
            .as_ref()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= ttl)
        {
            self.taken = None;
        }
        &self.taken.get_or_insert_with(|| (now, take())).1
    }
}

/// The adapters' addresses ([`list_interface_networks`]), listed at most once per 5 s for the whole helper
/// (`LAN_HOSTS_CACHE_MS`): the host hint and the LAN guard's attached subnets share it, so a flood of
/// connections from non-private peers costs no more enumerations than one sweep does.
#[cfg(windows)]
static INTERFACE_NETWORKS: std::sync::Mutex<Snapshot<Vec<(IpAddr, u8)>>> =
    std::sync::Mutex::new(Snapshot::new());

/// `f` over this computer's adapter addresses ([`INTERFACE_NETWORKS`]).
#[cfg(windows)]
pub(crate) fn with_interface_networks<R>(f: impl FnOnce(&[(IpAddr, u8)]) -> R) -> R {
    // Uncontended: the hint (the sweep) and the guard (the accept loop) both run on the helper's one runtime
    // thread; a static needs the lock all the same. Poisoning cannot leave a half-written snapshot.
    let mut snapshot = INTERFACE_NETWORKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(snapshot.get(
        std::time::Instant::now(),
        std::time::Duration::from_millis(LAN_HOSTS_CACHE_MS.unsigned_abs()),
        list_interface_networks,
    ))
}

/// This machine's advertisable addresses on Windows ([`with_interface_networks`], then [`host_addresses`]).
#[cfg(windows)]
pub fn system_host_addresses() -> Vec<String> {
    let listed: Vec<(String, bool, bool)> = with_interface_networks(|networks| {
        networks
            .iter()
            .map(|(ip, _)| (ip.to_string(), ip.is_ipv6(), ip.is_loopback()))
            .collect()
    });
    host_addresses(listed.iter().map(|(a, v6, internal)| HostEntry {
        address: Some(a),
        v6: *v6,
        internal: *internal,
    }))
}

#[derive(Serialize)]
struct HintPlaintext<'a> {
    v: u8,
    hosts: &'a [String],
    port: u16,
    lid: &'a str,
    ts: i64,
}

/// Seal the hint, trimming the host list from the end until it fits the ceiling (`sealHint`). The sealed
/// length is a pure function of the plaintext's byte length ([`sealed_blob_chars`]), so the trim is
/// measured on the plaintext and only the fitting one is sealed (TypeScript resealed per step; the bytes
/// that come out are the same shape). `None` when even a single-host hint does not fit (impossible in
/// practice: a hint is ~150 bytes) or the seal fails.
fn seal_hint(
    config: &Config,
    hosts: &[String],
    addr: &LanAddress,
    ts: UnixMillis,
) -> Option<String> {
    let mut n = hosts.len();
    loop {
        let plain = to_js_json(&HintPlaintext {
            v: LAN_ENVELOPE_VERSION,
            hosts: hosts.get(..n)?,
            port: addr.port,
            lid: &addr.lid,
            ts: ts.0,
        })
        .ok()?;
        if sealed_blob_chars(plain.len()) <= LAN_HINT_MAX_CHARS {
            return seal(&config.e2e_key, plain.as_bytes()).ok();
        }
        if n <= 1 {
            return None;
        }
        n -= 1;
    }
}

/// The `hint` trace line, written on DELIVERY only (`{event:"lan",result:"hint",why,port,lid,hosts}`).
#[derive(Debug, Clone, Serialize)]
struct HintTrace {
    event: &'static str,
    result: &'static str,
    why: &'static str,
    port: u16,
    lid: String,
    hosts: usize,
}

/// Everything an in-flight hint would commit, applied only once the POST carrying it lands. All three
/// commit TOGETHER or not at all: committing the state early (at seal time) while the clock waited for
/// settle reintroduced the very bug `settle` exists to prevent, one step further in (observed 2026-08-23).
#[derive(Debug)]
struct Pending {
    at: UnixMillis,
    state: String,
    sealed: String,
    trace: HintTrace,
}

/// The publish-when-changed / refresh-every-5-min gate (`createLanHintPublisher`). `H` enumerates the
/// interfaces (the real one is [`system_host_addresses`]; tests pass a closure).
pub struct LanHint<H = fn() -> Vec<String>> {
    address: AddressWatch,
    hosts_of: H,
    refresh_ms: i64,
    trace: LanTrace,
    last_state: Option<String>,
    last_sent_at: i64,
    /// The CIPHERTEXT last published for `last_state`. Re-sent verbatim on a refresh instead of resealing:
    /// a seal draws a fresh IV, and the worker's "is this hint unchanged?" test is a string compare on
    /// exactly this ciphertext, so caching it keeps a steady-state refresh from costing a KV write.
    last_sealed: Option<String>,
    cached_hosts: Vec<String>,
    cached_at: Option<i64>,
    pending: Option<Pending>,
    /// A state `take` could not seal; without it `due` would ask for a beat every sweep that never
    /// carries a hint.
    unsealable: Option<String>,
}

impl<H> std::fmt::Debug for LanHint<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LanHint")
            .field("last_state", &self.last_state.is_some())
            .field("pending", &self.pending.is_some())
            .finish_non_exhaustive()
    }
}

impl LanHint {
    /// The production hint: real interface enumeration, refresh scaled by `NOMO_TIME_SCALE`.
    pub fn new(address: AddressWatch, time_scale: f64, trace: LanTrace) -> Self {
        LanHint::with_hosts(address, time_scale, trace, system_host_addresses)
    }
}

impl<H: FnMut() -> Vec<String>> LanHint<H> {
    pub fn with_hosts(
        address: AddressWatch,
        time_scale: f64,
        trace: LanTrace,
        hosts_of: H,
    ) -> Self {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a scaled 300000 ms is a small whole number"
        )]
        let refresh_ms = scaled(LAN_HINT_REFRESH_MS, time_scale) as i64;
        LanHint {
            address,
            hosts_of,
            refresh_ms,
            trace,
            last_state: None,
            last_sent_at: 0,
            last_sealed: None,
            cached_hosts: Vec::new(),
            cached_at: None,
            pending: None,
            unsealable: None,
        }
    }

    fn hosts(&mut self, now: UnixMillis) -> &[String] {
        if self
            .cached_at
            .is_none_or(|at| now.0 - at >= LAN_HOSTS_CACHE_MS)
        {
            self.cached_at = Some(now.0);
            self.cached_hosts = (self.hosts_of)();
        }
        &self.cached_hosts
    }

    fn current_address(&self) -> Option<LanAddress> {
        self.address.borrow().clone()
    }

    /// The sealed hint to attach to the NEXT /cc/event POST as its last key `lanHint`, or `None` when
    /// nothing is due: unpaired/free (`config` is the LAN-gated config: `None` while unpaired or under any
    /// free-mode marker), unbound, no routable address, or unchanged and inside the refresh window. The
    /// hint is IN FLIGHT, not published, until [`LanHint::settle`] says otherwise.
    pub fn take(&mut self, config: Option<&Config>, now: UnixMillis) -> Option<String> {
        let config = config?;
        let addr = self.current_address()?;
        let hosts = self.hosts(now).to_vec();
        if hosts.is_empty() {
            return None; // nothing reachable to advertise
        }
        let state = format!(
            "{}|{}|{}|{}",
            config.pairing_id.as_str(),
            addr.port,
            addr.lid,
            hosts.join(",")
        );
        let trace = |why| HintTrace {
            event: "lan",
            result: "hint",
            why,
            port: addr.port,
            lid: addr.lid.clone(),
            hosts: hosts.len(),
        };
        if self.last_state.as_deref() == Some(state.as_str()) {
            if now.0 - self.last_sent_at < self.refresh_ms {
                return None;
            }
            if let Some(sealed) = &self.last_sealed {
                // Byte-identical refresh: see `last_sealed`.
                let sealed = sealed.clone();
                self.pending = Some(Pending {
                    at: now,
                    state,
                    sealed: sealed.clone(),
                    trace: trace("refresh"),
                });
                return Some(sealed);
            }
        }
        let Some(sealed) = seal_hint(config, &hosts, &addr, now) else {
            self.pending = None;
            self.unsealable = Some(state);
            return None;
        };
        // NOTHING is committed here (see `Pending`). A retry after a failed POST reseals under a fresh IV,
        // which is correct: the worker never received the earlier bytes.
        self.pending = Some(Pending {
            at: now,
            state,
            sealed: sealed.clone(),
            trace: trace("changed"),
        });
        Some(sealed)
    }

    /// Report what happened to the POST the last `take` attached a hint to. Only on delivery are the
    /// state, the ciphertext and the clock committed (and the `hint` line traced, so `nomo status`
    /// reports when the address actually went out); a failed POST commits NOTHING, so the very next POST
    /// re-attaches. The moments a POST fails are exactly the moments the address likely just changed.
    pub fn settle(&mut self, delivered: bool) {
        let Some(p) = self.pending.take() else {
            return;
        };
        if !delivered {
            return;
        }
        self.trace.write(&p.trace);
        self.last_state = Some(p.state);
        self.last_sealed = Some(p.sealed);
        self.last_sent_at = p.at.0;
    }

    /// True while THIS listener instance (pairing|port|lid) has never been delivered to the worker (and was
    /// sealable). A helper that makes no POST would otherwise never tell the phone its new lid, and a 2.5.3
    /// phone holding the dead lid resets its LAN cursor on every poll; the sweep then sends one greet beat
    /// for the hint to ride on. A host-set change still republishes on the next POST but never costs one.
    ///
    /// `&mut self` because, as in TypeScript, asking may refresh the 5 s interface cache.
    pub fn due(&mut self, config: Option<&Config>, now: UnixMillis) -> bool {
        let Some(config) = config else {
            return false;
        };
        let Some(addr) = self.current_address() else {
            return false;
        };
        if self.hosts(now).is_empty() {
            return false; // take would attach nothing
        }
        let key = format!("{}|{}|{}|", config.pairing_id.as_str(), addr.port, addr.lid);
        !self
            .last_state
            .as_deref()
            .is_some_and(|s| s.starts_with(&key))
            && !self
                .unsealable
                .as_deref()
                .is_some_and(|s| s.starts_with(&key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::clock::Clock;
    use crate::base::fsx::testdir::TestDir;
    use crate::base::paths::StatePaths;
    use crate::crypto::vectors::{rows, str_at};
    use crate::crypto::{SymmetricKey, blob::open, kdf::derive_lan_key};
    use std::cell::RefCell;
    use std::rc::Rc;
    use tokio::sync::watch;

    fn config(pairing: &str, key: u8) -> Config {
        let text = format!(
            r#"{{"url":"https://worker.example","pairingId":"{pairing}","pcSecret":"secret","e2eKeyB64":"{}"}}"#,
            crate::crypto::b64::encode_url(&[key; 32])
        );
        crate::base::config::parse_config(&text).unwrap()
    }
    const P1: &str = "0123456789abcdef0123456789abcdef";

    #[expect(
        clippy::unnecessary_wraps,
        reason = "the watch channel holds an Option"
    )]
    fn addr(port: u16, lid: &str) -> Option<LanAddress> {
        Some(LanAddress {
            port,
            lid: lid.to_owned(),
        })
    }

    struct Rig {
        tx: watch::Sender<Option<LanAddress>>,
        hosts: Rc<RefCell<Vec<String>>>,
        dir: TestDir,
    }

    fn rig(hosts: &[&str]) -> (Rig, LanHint<impl FnMut() -> Vec<String> + use<>>) {
        let dir = TestDir::new("hint");
        let (tx, rx) = watch::channel(addr(51234, "lid-1"));
        let shared = Rc::new(RefCell::new(
            hosts.iter().map(|h| (*h).to_owned()).collect::<Vec<_>>(),
        ));
        let h = Rc::clone(&shared);
        let trace = LanTrace::new(StatePaths::at(dir.path()).session_trace(), Clock::real());
        let hint = LanHint::with_hosts(rx, 1.0, trace, move || h.borrow().clone());
        (
            Rig {
                tx,
                hosts: shared,
                dir,
            },
            hint,
        )
    }

    fn opened(cfg: &Config, sealed: &str) -> serde_json::Value {
        serde_json::from_slice(&open(&cfg.e2e_key, sealed).unwrap()).unwrap()
    }

    /// spec/vectors/ledger-lan-hint.json: the host filter over `os.networkInterfaces()` shapes.
    #[test]
    fn ledger_lan_hint_vectors() {
        for row in rows("ledger-lan-hint.json") {
            let name = str_at(&row, "/name");
            let mut entries = Vec::new();
            if let Some(ifaces) = row.pointer("/input/interfaces").and_then(|v| v.as_object()) {
                for list in ifaces.values() {
                    for e in list.as_array().into_iter().flatten() {
                        let family = e.get("family");
                        entries.push(HostEntry {
                            address: e.get("address").and_then(|a| a.as_str()),
                            v6: family.and_then(|f| f.as_str()) == Some("IPv6")
                                || family.and_then(serde_json::Value::as_f64) == Some(6.0),
                            internal: e.get("internal") == Some(&serde_json::Value::Bool(true)),
                        });
                    }
                }
            }
            let want: Vec<String> =
                serde_json::from_value(row.get("expected").unwrap().clone()).unwrap();
            assert_eq!(host_addresses(entries), want, "{name}");
        }
    }

    /// D90: libuv's filter. Only UP and RUNNING interfaces are listed; `internal` is `IFF_LOOPBACK`.
    #[cfg(unix)]
    #[test]
    fn only_up_and_running_interfaces_are_advertised() {
        use InterfaceFlags as F;
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let up = F::IFF_UP | F::IFF_BROADCAST | F::IFF_MULTICAST;
        let entries = [
            (F::IFF_BROADCAST | F::IFF_MULTICAST, ip("172.17.0.1")), // down (docker0, no container)
            (up, ip("10.1.0.9")),                                    // up, not running (no carrier)
            (F::IFF_RUNNING | F::IFF_POINTOPOINT, ip("10.8.0.2")), // running, admin-down (macOS utun)
            (up | F::IFF_RUNNING, ip("fd00::7")),                  // up+running
            (up | F::IFF_RUNNING, ip("192.168.1.42")),             // up+running
            (up | F::IFF_RUNNING | F::IFF_LOOPBACK, ip("10.200.10.1")), // a lo0 alias: internal
            (up | F::IFF_RUNNING | F::IFF_LOOPBACK, ip("127.0.0.1")),
            (up | F::IFF_RUNNING, ip("fe80::1")),
        ];
        assert_eq!(advertisable(entries), ["192.168.1.42", "fd00::7"]);
    }

    #[test]
    fn the_real_enumeration_never_lists_loopback() {
        for h in system_host_addresses() {
            assert!(h != "127.0.0.1" && h != "::1", "{h}");
        }
    }

    /// Windows (NOM-347): the hint advertises this PC's IPv4 address, first. A CI runner and a PC both have a
    /// connected adapter; an empty list here would mean the phone is never told where to connect.
    #[cfg(windows)]
    #[test]
    fn windows_advertises_an_ipv4_address_first() {
        let hosts = system_host_addresses();
        assert!(
            hosts
                .first()
                .is_some_and(|h| h.parse::<std::net::Ipv4Addr>().is_ok()),
            "{hosts:?}"
        );
        let listed = list_interface_networks();
        let mut sorted = listed.clone();
        sorted.sort_unstable();
        assert_eq!(
            listed, sorted,
            "a stable order, or every hint reads as changed"
        );
    }

    /// One enumeration per 5 s for the whole helper, however many callers ask (a connection flood included).
    #[test]
    fn a_snapshot_is_reused_until_it_is_ttl_old() {
        use std::time::{Duration, Instant};
        let ttl = Duration::from_millis(5_000);
        let t0 = Instant::now();
        let mut taken = 0;
        let mut snapshot = Snapshot::new();
        for ms in [0, 1, 4_999] {
            let value = *snapshot.get(t0 + Duration::from_millis(ms), ttl, || {
                taken += 1;
                taken
            });
            assert_eq!(value, 1, "at {ms} ms");
        }
        assert_eq!(
            *snapshot.get(t0 + ttl, ttl, || 2),
            2,
            "taken again at the ttl"
        );
        assert_eq!(taken, 1);
    }

    #[test]
    fn publishes_once_stays_quiet_and_refreshes_byte_identically() {
        let cfg = config(P1, 7);
        let (_rig, mut hint) = rig(&["192.168.1.42"]);
        let t = 1_000_000;
        let first = hint.take(Some(&cfg), UnixMillis(t)).unwrap();
        hint.settle(true);
        assert_eq!(hint.take(Some(&cfg), UnixMillis(t)), None);
        assert_eq!(hint.take(Some(&cfg), UnixMillis(t + 299_999)), None);
        assert_eq!(hint.take(Some(&cfg), UnixMillis(t + 300_001)), Some(first));
    }

    #[test]
    fn sealed_under_the_pairing_key_not_k_lan() {
        let cfg = config(P1, 7);
        let (_rig, mut hint) = rig(&["192.168.1.42", "fd00::1"]);
        let sealed = hint
            .take(Some(&cfg), UnixMillis(1_700_000_000_000))
            .unwrap();
        assert_eq!(
            opened(&cfg, &sealed).to_string(),
            r#"{"v":1,"hosts":["192.168.1.42","fd00::1"],"port":51234,"lid":"lid-1","ts":1700000000000}"#
        );
        let lan: SymmetricKey = derive_lan_key(&cfg.e2e_key, P1).unwrap();
        assert!(open(&lan, &sealed).is_err());
    }

    #[test]
    fn a_change_republishes_and_a_failed_post_is_reattached() {
        let cfg = config(P1, 7);
        let (rig, mut hint) = rig(&["192.168.1.42"]);
        let mut t = 1_000_000;
        let send = |hint: &mut LanHint<_>, t: i64| {
            let h = hint.take(Some(&cfg), UnixMillis(t));
            hint.settle(true);
            h
        };
        assert!(send(&mut hint, t).is_some());
        t += 6_000;
        *rig.hosts.borrow_mut() = vec!["192.168.1.99".into()];
        assert!(send(&mut hint, t).is_some());
        t += 6_000;
        rig.tx.send_replace(addr(51234, "lid-2"));
        assert!(send(&mut hint, t).is_some());
        t += 6_000;
        assert!(hint.take(Some(&cfg), UnixMillis(t)).is_none());

        // A failed send after a successful one still retries, with the CURRENT address.
        t += 6_000;
        rig.tx.send_replace(addr(51234, "lid-3"));
        let failed = hint.take(Some(&cfg), UnixMillis(t)).unwrap();
        hint.settle(false);
        t += 1_000;
        let retry = hint.take(Some(&cfg), UnixMillis(t)).unwrap();
        assert_ne!(retry, failed, "a retry reseals");
        assert_eq!(opened(&cfg, &retry)["lid"], "lid-3");
        assert!(opened(&cfg, &retry)["ts"].as_i64() > opened(&cfg, &failed)["ts"].as_i64());
        hint.settle(true);
        assert!(hint.take(Some(&cfg), UnixMillis(t)).is_none());
    }

    #[test]
    fn settle_is_inert_without_a_take_and_never_double_counts() {
        let cfg = config(P1, 7);
        let (_rig, mut hint) = rig(&["192.168.1.42"]);
        hint.settle(true);
        assert!(hint.take(Some(&cfg), UnixMillis(1_000_000)).is_some());
        hint.settle(true);
        hint.settle(false);
        assert!(hint.take(Some(&cfg), UnixMillis(1_001_000)).is_none());
    }

    #[test]
    fn nothing_while_unpaired_unbound_or_unreachable() {
        let cfg = config(P1, 7);
        let (r, mut hint) = rig(&["10.0.0.1"]);
        assert!(hint.take(None, UnixMillis(1)).is_none());
        r.tx.send_replace(None);
        assert!(hint.take(Some(&cfg), UnixMillis(1)).is_none());
        let (_rig2, mut empty) = rig(&[]);
        assert!(empty.take(Some(&cfg), UnixMillis(1)).is_none());
    }

    #[test]
    fn due_until_a_post_delivers_this_instance() {
        let cfg = config(P1, 7);
        let (rig, mut hint) = rig(&["192.168.1.42"]);
        let t = UnixMillis(1_000_000);
        assert!(hint.due(Some(&cfg), t));
        assert!(hint.take(Some(&cfg), t).is_some());
        hint.settle(false);
        assert!(hint.due(Some(&cfg), t));
        hint.take(Some(&cfg), t);
        hint.settle(true);
        assert!(!hint.due(Some(&cfg), t));
        *rig.hosts.borrow_mut() = vec!["10.0.0.7".into()];
        assert!(
            !hint.due(Some(&cfg), UnixMillis(t.0 + 6_000)),
            "a host change never forces a beat"
        );
        rig.tx.send_replace(addr(51234, "lid-2"));
        assert!(hint.due(Some(&cfg), t));
        assert!(!hint.due(None, t));
        rig.tx.send_replace(None);
        assert!(!hint.due(Some(&cfg), t));
    }

    #[test]
    fn many_homed_host_list_is_trimmed_from_the_end() {
        let cfg = config(P1, 7);
        let many: Vec<String> = (0..400)
            .map(|i| format!("2001:db8:{i:x}::dead:beef:cafe:{i}"))
            .collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let (_rig, mut hint) = rig(&refs);
        let sealed = hint.take(Some(&cfg), UnixMillis(1)).unwrap();
        assert!(sealed.len() <= LAN_HINT_MAX_CHARS);
        let hosts = opened(&cfg, &sealed)["hosts"].as_array().unwrap().clone();
        assert!(!hosts.is_empty() && hosts.len() < many.len());
        assert_eq!(hosts[0], many[0]);
        // The trim keeps the LONGEST prefix that fits: one more host would not.
        assert!(hosts.len() > 1);
    }

    #[test]
    fn an_unsealable_hint_never_asks_for_a_beat_every_sweep() {
        // A single host too long to fit the ceiling stands in for TypeScript's refused key.
        let cfg = config(P1, 7);
        let huge = "a".repeat(LAN_HINT_MAX_CHARS);
        let (_rig, mut hint) = rig(&[huge.as_str()]);
        let t = UnixMillis(1);
        assert!(hint.due(Some(&cfg), t));
        assert!(hint.take(Some(&cfg), t).is_none());
        assert!(!hint.due(Some(&cfg), t));
    }

    #[test]
    fn the_hint_trace_is_written_on_delivery_only() {
        let cfg = config(P1, 7);
        let (rig, mut hint) = rig(&["192.168.1.42"]);
        let path = StatePaths::at(rig.dir.path()).session_trace();
        hint.take(Some(&cfg), UnixMillis(1));
        hint.settle(false);
        assert!(std::fs::read_to_string(&path).is_err());
        hint.take(Some(&cfg), UnixMillis(2));
        hint.settle(true);
        let line = std::fs::read_to_string(&path).unwrap();
        assert!(
            line.contains(r#""event":"lan","result":"hint","why":"changed","port":51234,"lid":"lid-1","hosts":1}"#),
            "{line}"
        );
    }
}
