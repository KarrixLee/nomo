//! The LAN listener's guards against a stranger on the network (Rust-side hardening, security review F1/F5,
//! plan D81/D82): who may connect, how many connections each may hold, how loud rejections may be in the
//! trace, and the time-bounded outer-nonce replay window. No TypeScript twin: `core/lan-listener.ts` has
//! none of these bounds.
//!
//! WHY: the listener answers anyone who can reach its port, before any key is checked. Without these, one
//! client could hold hundreds of keep-alive connections open (descriptors and memory) and grow
//! `session-trace.log` by hundreds of KB a second with rejection lines (disk), no key needed.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::task::AbortHandle;

use crate::lan::wire::{LanOp, freshness};

// ── who may connect ─────────────────────────────────────────────────────────────────────────────────

/// Which connection budget a peer draws from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerClass {
    /// This computer: the approval holds' `answer-poll`. Its own budget, so a LAN flood can never starve a
    /// hold's fast path, and a busy hold can never starve the phone.
    Loopback,
    /// The phone, on the local network.
    Network,
}

/// The class of a connecting peer, or `None` when it is not on a local network and is dropped unread.
///
/// Accepted (plan D81): loopback; the private ranges home routers and phone hotspots hand out (RFC 1918,
/// including the iPhone hotspot's 172.20.10/28); link-local (169.254/16, a cable or ad-hoc link with no
/// DHCP); the shared/CGNAT range 100.64/10 (some carrier hotspots, and Tailscale-style overlays whose
/// addresses the host hint also advertises); IPv6 unique-local and link-local; and ANY address on a subnet
/// this computer is attached to (a campus or office network that hands out public addresses on the LAN).
/// Refused: everything else, i.e. a peer that can only be reaching the port across the internet.
/// `attached` lists this computer's IPv4 interface `(address, netmask)` pairs.
pub fn classify_peer(
    ip: IpAddr,
    attached: impl FnOnce() -> Vec<(Ipv4Addr, Ipv4Addr)>,
) -> Option<PeerClass> {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 @ IpAddr::V4(_) => v4,
    };
    if ip.is_loopback() {
        return Some(PeerClass::Loopback);
    }
    let local = match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_link_local()
                || is_shared_cgnat(v4)
                || on_attached_subnet(v4, &attached())
        }
        IpAddr::V6(v6) => v6.is_unique_local() || v6.is_unicast_link_local(),
    };
    local.then_some(PeerClass::Network)
}

/// 100.64.0.0/10 (RFC 6598). `Ipv4Addr::is_shared` is not stable.
fn is_shared_cgnat(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 100 && (64..128).contains(&b)
}

/// Is `ip` inside one of the attached subnets? A zero netmask (a default route, never an interface's own
/// subnet) matches nothing.
fn on_attached_subnet(ip: Ipv4Addr, attached: &[(Ipv4Addr, Ipv4Addr)]) -> bool {
    let ip = u32::from(ip);
    attached.iter().any(|&(addr, mask)| {
        let mask = u32::from(mask);
        mask != 0 && ip & mask == u32::from(addr) & mask
    })
}

/// This computer's IPv4 interfaces as `(address, netmask)`. Called only for a peer outside every fixed
/// local range, so the common case never lists interfaces.
#[cfg(windows)]
pub fn attached_subnets() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    // The adapters the host hint lists (lan/hint.rs), each IPv4 address with its prefix as a netmask.
    // Shared with the hint and listed at most once per 5 s, since this runs for every connection from a
    // non-private peer, on the helper's one runtime thread.
    crate::lan::hint::with_interface_networks(|networks| {
        networks
            .iter()
            .filter_map(|&(ip, prefix)| match ip {
                IpAddr::V4(v4) => Some((v4, netmask(prefix))),
                IpAddr::V6(_) => None,
            })
            .collect()
    })
}

/// An IPv4 prefix length as a netmask (`24` → 255.255.255.0); past 32 reads as 32.
#[cfg(any(windows, test))]
fn netmask(prefix: u8) -> Ipv4Addr {
    Ipv4Addr::from(
        u32::MAX
            .checked_shl(32 - u32::from(prefix.min(32)))
            .unwrap_or(0),
    )
}

/// This computer's IPv4 interfaces as `(address, netmask)`. Called only for a peer outside every fixed
/// local range, so the common case never lists interfaces.
#[cfg(unix)]
pub fn attached_subnets() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    // `getifaddrs(3)` through nix, as the host hint lists interfaces (lan/hint.rs, D90).
    let Ok(entries) = nix::ifaddrs::getifaddrs() else {
        return Vec::new();
    };
    entries
        .filter_map(|e| {
            let ip = e.address?.as_sockaddr_in()?.ip();
            let mask = e.netmask?.as_sockaddr_in()?.ip();
            Some((ip, mask))
        })
        .collect()
}

// ── how many connections ────────────────────────────────────────────────────────────────────────────

/// Connection ceilings. A phone's `URLSession` opens at most 6 connections to one host (two of them held by
/// the `frames`/`state` long-polls); each running approval hold keeps one loopback connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Every loopback connection together.
    pub loopback: usize,
    /// Every network connection together.
    pub network: usize,
    /// One network peer address.
    pub per_peer: usize,
}

impl Limits {
    pub const PRODUCTION: Limits = Limits {
        loopback: 64,
        network: 64,
        per_peer: 8,
    };
}

/// The open connections, oldest first. Owned by the accept loop; a connection's [`Slot`] gives its place
/// back when the connection task ends (however it ends: done, reset, evicted, or aborted at teardown).
///
/// A FULL BUDGET EVICTS BEFORE IT REFUSES (NOM-264). The caps alone let a stranger keep the phone out: one
/// device with 8 addresses holds all 64 network places (8 each), and any local process all 64 loopback
/// ones, by reconnecting as the 5 s header timeout closes each idle connection. So a newcomer to a full
/// budget takes the place of the OLDEST connection there that has never carried an authenticated request
/// (one whose seal opened, was fresh and not a replay). The phone's long-polls and a hold's `answer-poll`
/// authenticate on their first request and are never evicted; a stranger, who cannot authenticate, can
/// only push out other unauthenticated connections. Over the per-address cap a connection is still
/// refused, never evicting.
/// ponytail: a flood that opens a whole budget of new connections inside the few milliseconds between the
/// phone's connect and its first request opening can still evict that one fresh connection (the phone's
/// next request reconnects, and the relay leg never stops); reserving places for an address that recently
/// authenticated would close it.
#[derive(Debug)]
pub struct Admission {
    limits: Limits,
    /// At most `limits.loopback + limits.network` entries, in admission order. Linear scans over that.
    open: Vec<Open>,
    next_id: u64,
}

/// One open connection.
#[derive(Debug)]
struct Open {
    id: u64,
    ip: IpAddr,
    class: PeerClass,
    authenticated: bool,
    /// Its connection task, once spawned: what an eviction aborts. A connection without one is never evicted.
    task: Option<AbortHandle>,
}

/// The accept loop's admission table, shared with each connection's [`Slot`]. Contended by nothing: the
/// helper runtime is one thread and the lock is held for a table update, never across an `.await`; it is
/// a `Mutex` only because connection tasks are spawned (`Send`).
pub type SharedAdmission = Arc<Mutex<Admission>>;

/// Why a connection was not admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Its address holds `per_peer` connections already.
    PerPeer,
    /// Its class's budget is full of authenticated connections.
    Full,
}

impl Admission {
    pub fn new(limits: Limits) -> Self {
        Admission {
            limits,
            open: Vec::new(),
            next_id: 0,
        }
    }

    /// Take a place for `ip`: its id, and the task of the connection it evicted to make room (the caller
    /// aborts it), or why not (the connection is dropped unread).
    fn admit(
        &mut self,
        ip: IpAddr,
        class: PeerClass,
    ) -> Result<(u64, Option<AbortHandle>), Refusal> {
        if class == PeerClass::Network
            && self.count(|o| o.class == class && o.ip == ip) >= self.limits.per_peer
        {
            return Err(Refusal::PerPeer);
        }
        let budget = match class {
            PeerClass::Loopback => self.limits.loopback,
            PeerClass::Network => self.limits.network,
        };
        let mut evicted = None;
        if self.count(|o| o.class == class) >= budget {
            let oldest = self
                .open
                .iter()
                .position(|o| o.class == class && !o.authenticated && o.task.is_some())
                .ok_or(Refusal::Full)?;
            evicted = self.open.remove(oldest).task;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.open.push(Open {
            id,
            ip,
            class,
            authenticated: false,
            task: None,
        });
        Ok((id, evicted))
    }

    fn count(&self, matches: impl Fn(&Open) -> bool) -> usize {
        self.open.iter().filter(|o| matches(o)).count()
    }

    fn entry(&mut self, id: u64) -> Option<&mut Open> {
        self.open.iter_mut().find(|o| o.id == id)
    }

    fn release(&mut self, id: u64) {
        self.open.retain(|o| o.id != id);
    }

    /// Open connections, loopback plus network (tests and diagnostics).
    pub fn open(&self) -> usize {
        self.open.len()
    }
}

/// One admitted connection's place; dropping it (the connection task ending) gives the place back.
#[derive(Debug)]
pub struct Slot {
    admission: SharedAdmission,
    id: u64,
}

impl Slot {
    /// A place for `ip` in `admission` and the task it evicted (abort it), or why there is none.
    ///
    /// # Errors
    ///
    /// [`Refusal`] when the address or the class is full.
    pub fn take(
        admission: &SharedAdmission,
        ip: IpAddr,
        class: PeerClass,
    ) -> Result<(Slot, Option<AbortHandle>), Refusal> {
        let (id, evicted) = admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .admit(ip, class)?;
        let slot = Slot {
            admission: Arc::clone(admission),
            id,
        };
        Ok((slot, evicted))
    }

    /// The task serving this connection, so an eviction can end it.
    pub fn serve_with(&self, task: AbortHandle) {
        if let Some(open) = self.lock().entry(self.id) {
            open.task = Some(task);
        }
    }

    /// The connection carried an authenticated request: never evicted from here on.
    pub fn authenticated(&self) {
        if let Some(open) = self.lock().entry(self.id) {
            open.authenticated = true;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Admission> {
        self.admission
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.lock().release(self.id);
    }
}

// ── how loud rejections may be ──────────────────────────────────────────────────────────────────────

/// Individually traced rejections and drops per window; past it they are only counted.
pub const TRACE_BUDGET: u32 = 20;
/// The trace window.
pub const TRACE_WINDOW_MS: i64 = 60_000;

/// What the listener may write for one rejection or dropped connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Loudness {
    /// Write this event's own line.
    pub line: bool,
    /// First write the previous window's summary: how many lines it suppressed.
    pub summary: Option<Suppressed>,
}

/// One window's silenced events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Suppressed {
    /// Rejected requests (each would have been a `reject` line).
    pub rejected: u64,
    /// Connections dropped unread (refused peer, or a full budget).
    pub dropped: u64,
}

impl Suppressed {
    fn any(self) -> bool {
        self.rejected > 0 || self.dropped > 0
    }
}

/// What a rejection or a drop counts as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Noise {
    Rejected,
    Dropped,
}

/// The trace budget: at most [`TRACE_BUDGET`] lines per [`TRACE_WINDOW_MS`], then one summary line for the
/// rest. So no stream of junk can grow the trace faster than a few KB a minute, while a handful of real
/// rejections (a phone with a stale clock, a re-pair) still trace each reason.
#[derive(Debug, Default)]
pub struct RejectLog {
    window_start: Option<i64>,
    written: u32,
    suppressed: Suppressed,
}

impl RejectLog {
    /// Account for one event at `now`.
    pub fn note(&mut self, noise: Noise, now: i64) -> Loudness {
        let summary = self.roll(now);
        let line = self.written < TRACE_BUDGET;
        if line {
            self.written += 1;
        } else {
            match noise {
                Noise::Rejected => self.suppressed.rejected += 1,
                Noise::Dropped => self.suppressed.dropped += 1,
            }
        }
        Loudness { line, summary }
    }

    /// The summary due at `now`, if a window with suppressed events has ended (the listener's minute tick, so
    /// the last window of a flood is reported even when nothing follows it).
    pub fn flush(&mut self, now: i64) -> Option<Suppressed> {
        self.roll(now)
    }

    /// Start a new window when the current one is over (or the clock went backwards), handing back the
    /// finished window's suppressed counts.
    fn roll(&mut self, now: i64) -> Option<Suppressed> {
        let over = self
            .window_start
            .is_none_or(|start| now < start || now - start >= TRACE_WINDOW_MS);
        if !over {
            return None;
        }
        self.window_start = Some(now);
        self.written = 0;
        let done = std::mem::take(&mut self.suppressed);
        done.any().then_some(done)
    }
}

// ── replay ──────────────────────────────────────────────────────────────────────────────────────────

/// Why a nonce was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayError {
    /// Seen inside its freshness window: a replay.
    Seen,
    /// The window is full of nonces still inside their freshness window: refused rather than forget one.
    Full,
}

/// Outer nonces, each kept until its envelope can no longer pass the freshness check (`ts` plus its op's
/// TTL, plus the op's future skew as margin; [`SeenNonces::remember`] works that out), so no replay that is
/// still fresh can ever be forgotten. Bounded: at most `max` live nonces (each at most 64 UTF-16 units); when
/// every place holds a live nonce, a NEW nonce is refused instead of evicting one (plan D82). Only an
/// authenticated, fresh envelope reaches it.
#[derive(Debug)]
pub struct NonceWindow {
    expiry: HashMap<String, i64>,
    max: usize,
}

impl NonceWindow {
    pub fn new(max: usize) -> Self {
        NonceWindow {
            expiry: HashMap::new(),
            max,
        }
    }

    pub fn contains(&self, nonce: &str) -> bool {
        self.expiry.contains_key(nonce)
    }

    /// Remember `nonce` until `until` (epoch ms), at `now`.
    ///
    /// # Errors
    ///
    /// [`ReplayError::Seen`] for a nonce already held, [`ReplayError::Full`] when no place is free even
    /// after dropping every expired nonce.
    pub fn remember(&mut self, nonce: &str, until: i64, now: i64) -> Result<(), ReplayError> {
        if self.contains(nonce) {
            return Err(ReplayError::Seen);
        }
        if self.expiry.len() >= self.max {
            self.expiry.retain(|_, until| *until >= now);
            if self.expiry.len() >= self.max {
                return Err(ReplayError::Full);
            }
        }
        self.expiry.insert(nonce.to_owned(), until);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.expiry.len()
    }

    pub fn is_empty(&self) -> bool {
        self.expiry.is_empty()
    }
}

/// The two outer-nonce windows of one key epoch: the phone's, and the loopback holds' (an `answer-poll`
/// every ~300 ms per hold, which must never crowd out a phone nonce). A nonce is checked against BOTH, so
/// one can never be replayed through the other class.
///
/// An `answer-poll` stays fresh for only 12 s ([`crate::lan::wire::LAN_ANSWER_POLL_TTL_MS`] plus its skew),
/// so its nonce is kept that long: the most holds the listener admits (one loopback connection each,
/// [`Limits::PRODUCTION`]) keep at most 64 × 40 = 2,560 live nonces, inside [`LOOPBACK_NONCES_MAX`]. With the
/// phone's 150 s, nine holds filled it in ~137 s and every poll after was refused (NOM-253).
#[derive(Debug)]
pub struct SeenNonces {
    network: NonceWindow,
    loopback: NonceWindow,
}

/// Live phone nonces per epoch. A phone sends a few requests a second at most (the long-polls are held up
/// to 25 s), far under 4096 in a 150 s window.
pub const NETWORK_NONCES_MAX: usize = 4096;
/// Live loopback nonces per epoch: about 40 per running hold (one `answer-poll` every 300 ms, each kept
/// 12 s), so the 64 holds the loopback budget admits fill at most 2,560.
pub const LOOPBACK_NONCES_MAX: usize = 4096;

impl SeenNonces {
    pub fn new() -> Self {
        SeenNonces {
            network: NonceWindow::new(NETWORK_NONCES_MAX),
            loopback: NonceWindow::new(LOOPBACK_NONCES_MAX),
        }
    }

    /// Two windows of `max` each (tests: a window small enough to fill).
    #[cfg(test)]
    fn with_max(max: usize) -> Self {
        SeenNonces {
            network: NonceWindow::new(max),
            loopback: NonceWindow::new(max),
        }
    }

    /// Check `nonce` against both windows, then remember it in `class`'s until no copy of its `op`
    /// envelope, sealed at `ts`, can pass the freshness check any more (its TTL, plus its skew as margin).
    ///
    /// # Errors
    ///
    /// As [`NonceWindow::remember`].
    pub fn remember(
        &mut self,
        class: PeerClass,
        op: LanOp,
        nonce: &str,
        ts: f64,
        now: i64,
    ) -> Result<(), ReplayError> {
        if self.network.contains(nonce) || self.loopback.contains(nonce) {
            return Err(ReplayError::Seen);
        }
        let (ttl, skew) = freshness(op);
        // A fresh envelope's `ts` is within (now - TTL, now + skew], so this is exact; the saturating cast
        // only matters to a caller that skipped the freshness check.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a fresh ts is an epoch-ms value far inside i64; `as` saturates otherwise"
        )]
        let until = (ts.ceil() as i64).saturating_add(ttl + skew);
        match class {
            PeerClass::Network => self.network.remember(nonce, until, now),
            PeerClass::Loopback => self.loopback.remember(nonce, until, now),
        }
    }
}

impl Default for SeenNonces {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan::wire::{
        LAN_ANSWER_POLL_FUTURE_SKEW_MS, LAN_ANSWER_POLL_TTL_MS, LAN_FUTURE_SKEW_MS, LAN_TTL_MS,
    };
    use std::net::Ipv6Addr;

    fn v4(s: &str) -> IpAddr {
        IpAddr::V4(s.parse().unwrap())
    }

    #[test]
    fn local_peers_are_classed_and_internet_peers_refused() {
        let none = Vec::new;
        for (ip, want) in [
            ("127.0.0.1", Some(PeerClass::Loopback)),
            ("127.9.9.9", Some(PeerClass::Loopback)),
            ("192.168.1.20", Some(PeerClass::Network)),
            ("10.0.0.5", Some(PeerClass::Network)),
            ("172.20.10.2", Some(PeerClass::Network)), // iPhone Personal Hotspot
            ("172.31.255.1", Some(PeerClass::Network)),
            ("169.254.3.4", Some(PeerClass::Network)),
            ("100.64.0.1", Some(PeerClass::Network)),
            ("100.127.255.254", Some(PeerClass::Network)),
            ("100.128.0.1", None),
            ("100.63.255.255", None),
            ("172.32.0.1", None),
            ("8.8.8.8", None),
            ("0.0.0.0", None),
        ] {
            assert_eq!(classify_peer(v4(ip), none), want, "{ip}");
        }
        let mapped = Ipv4Addr::new(192, 168, 1, 2).to_ipv6_mapped();
        assert_eq!(
            classify_peer(IpAddr::V6(mapped), none),
            Some(PeerClass::Network)
        );
        let mapped_public = Ipv4Addr::new(8, 8, 8, 8).to_ipv6_mapped();
        assert_eq!(classify_peer(IpAddr::V6(mapped_public), none), None);
        for (ip, want) in [
            ("::1", Some(PeerClass::Loopback)),
            ("fe80::1", Some(PeerClass::Network)),
            ("fd12:3456::1", Some(PeerClass::Network)),
            ("2001:db8::1", None),
        ] {
            let ip: Ipv6Addr = ip.parse().unwrap();
            assert_eq!(classify_peer(IpAddr::V6(ip), none), want, "{ip}");
        }
    }

    #[test]
    fn a_public_address_on_an_attached_subnet_is_local() {
        let campus = || {
            vec![
                (
                    "18.20.1.7".parse().unwrap(),
                    "255.255.252.0".parse().unwrap(),
                ),
                ("0.0.0.0".parse().unwrap(), "0.0.0.0".parse().unwrap()),
            ]
        };
        assert_eq!(
            classify_peer(v4("18.20.2.9"), campus),
            Some(PeerClass::Network)
        );
        assert_eq!(classify_peer(v4("18.20.4.1"), campus), None, "next subnet");
        assert_eq!(
            classify_peer(v4("1.1.1.1"), campus),
            None,
            "a zero mask matches nothing"
        );
        // The interface list is read only for a peer outside the fixed ranges.
        let mut asked = false;
        classify_peer(v4("192.168.0.2"), || {
            asked = true;
            Vec::new()
        });
        assert!(!asked);
    }

    #[test]
    fn a_prefix_length_is_a_netmask() {
        for (prefix, mask) in [
            (0, "0.0.0.0"),
            (8, "255.0.0.0"),
            (20, "255.255.240.0"),
            (24, "255.255.255.0"),
            (32, "255.255.255.255"),
            (99, "255.255.255.255"),
        ] {
            assert_eq!(netmask(prefix).to_string(), mask, "/{prefix}");
        }
    }

    /// Windows: the adapters the audited list gives (no loopback pseudo-interface there), each with a real netmask; a CI
    /// runner and a PC both have at least one connected adapter.
    #[cfg(windows)]
    #[test]
    fn the_real_interface_list_has_netmasks() {
        let attached = attached_subnets();
        assert!(!attached.is_empty(), "no IPv4 adapter listed");
        for (ip, mask) in attached {
            assert!(
                !ip.is_loopback() && mask != Ipv4Addr::UNSPECIFIED,
                "{ip}/{mask}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_real_interface_list_has_netmasks() {
        // Every machine has an IPv4 loopback interface with a /8 mask.
        let lo = (Ipv4Addr::LOCALHOST, Ipv4Addr::new(255, 0, 0, 0));
        assert!(attached_subnets().contains(&lo), "{:?}", attached_subnets());
    }

    /// A connection task to admit, evict and count: a task that never ends on its own.
    fn task(rt: &tokio::runtime::Runtime) -> AbortHandle {
        rt.spawn(std::future::pending::<()>()).abort_handle()
    }

    fn shared(limits: Limits) -> SharedAdmission {
        Arc::new(Mutex::new(Admission::new(limits)))
    }

    /// Take a place for `ip` and give it a running task, as the accept loop does.
    fn connect(
        table: &SharedAdmission,
        rt: &tokio::runtime::Runtime,
        ip: IpAddr,
        class: PeerClass,
    ) -> Result<(Slot, Option<AbortHandle>), Refusal> {
        let (slot, evicted) = Slot::take(table, ip, class)?;
        slot.serve_with(task(rt));
        Ok((slot, evicted))
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
    }

    #[test]
    fn admission_caps_per_class_and_peer_and_gives_places_back() {
        let rt = runtime();
        let table = shared(Limits {
            loopback: 2,
            network: 3,
            per_peer: 2,
        });
        let (a, b, c, lo) = (
            v4("192.168.1.2"),
            v4("192.168.1.3"),
            v4("192.168.1.4"),
            v4("127.0.0.1"),
        );
        let take = |ip, class| {
            let (slot, evicted) = connect(&table, &rt, ip, class).unwrap();
            assert!(evicted.is_none());
            slot.authenticated(); // authenticated places are never evicted: the caps alone decide
            slot
        };
        let a1 = take(a, PeerClass::Network);
        let a2 = take(a, PeerClass::Network);
        assert_eq!(
            Slot::take(&table, a, PeerClass::Network).err(),
            Some(Refusal::PerPeer)
        );
        let b1 = take(b, PeerClass::Network);
        assert_eq!(
            Slot::take(&table, c, PeerClass::Network).err(),
            Some(Refusal::Full)
        );
        // The network budget being full never touches the loopback one, and the reverse.
        let l1 = take(lo, PeerClass::Loopback);
        let l2 = take(lo, PeerClass::Loopback);
        assert_eq!(
            Slot::take(&table, lo, PeerClass::Loopback).err(),
            Some(Refusal::Full)
        );
        assert_eq!(table.lock().unwrap().open(), 5);
        drop(a1);
        let c1 = take(c, PeerClass::Network);
        drop((a2, b1, c1, l1, l2));
        let t = table.lock().unwrap();
        assert_eq!(t.open(), 0);
        assert!(t.open.is_empty(), "no entry outlives its connection");
    }

    /// NOM-264: one device with 8 addresses (8 connections each, under the per-address cap) fills the
    /// whole network budget with idle connections that never authenticate; the phone still gets in.
    #[test]
    fn eight_addresses_cannot_hold_every_network_place() {
        let rt = runtime();
        let table = shared(Limits::PRODUCTION);
        let mut flood = Vec::new();
        for host in 0..8 {
            for _ in 0..8 {
                let ip = v4(&format!("192.168.1.{}", 100 + host));
                flood.push(connect(&table, &rt, ip, PeerClass::Network).unwrap());
            }
        }
        let phone = v4("192.168.1.20");
        let (slot, evicted) =
            connect(&table, &rt, phone, PeerClass::Network).expect("the phone is let in");
        assert!(evicted.is_some(), "a stranger's connection gives way");
        {
            let t = table.lock().unwrap();
            assert_eq!(t.open(), 64);
            let oldest = flood[0].0.id;
            assert!(!t.open.iter().any(|o| o.id == oldest), "the oldest one");
        }
        // The phone authenticates; the flood keeps reconnecting and only ever pushes out its own.
        slot.authenticated();
        for round in 0..200 {
            let ip = v4(&format!("192.168.1.{}", 100 + round % 8));
            match connect(&table, &rt, ip, PeerClass::Network) {
                Ok((again, gone)) => {
                    assert!(gone.is_some(), "every place is taken: someone gives way");
                    flood.push((again, gone));
                }
                Err(refused) => assert_eq!(refused, Refusal::PerPeer),
            }
        }
        let t = table.lock().unwrap();
        assert_eq!(t.open(), 64);
        assert!(
            t.open.iter().any(|o| o.ip == phone),
            "the phone's connection stays"
        );
    }

    /// The same on loopback, where every local process shares one address and one budget: a hold's
    /// `answer-poll` connection gets in past 64 idle ones, and once authenticated it stays.
    #[test]
    fn idle_loopback_connections_give_way_to_a_hold() {
        let rt = runtime();
        let table = shared(Limits::PRODUCTION);
        let lo = v4("127.0.0.1");
        let idle: Vec<_> = (0..64)
            .map(|_| connect(&table, &rt, lo, PeerClass::Loopback).unwrap())
            .collect();
        let (hold, evicted) = connect(&table, &rt, lo, PeerClass::Loopback).unwrap();
        assert!(evicted.is_some());
        hold.authenticated();
        // A budget full of authenticated holds refuses a newcomer rather than evict one.
        let holds: Vec<_> = (0..63)
            .map(|_| {
                let (s, _) = connect(&table, &rt, lo, PeerClass::Loopback).unwrap();
                s.authenticated();
                s
            })
            .collect();
        assert_eq!(
            Slot::take(&table, lo, PeerClass::Loopback).err(),
            Some(Refusal::Full)
        );
        drop((idle, holds));
        let t = table.lock().unwrap();
        assert_eq!(t.open(), 1);
        assert!(t.open.iter().all(|o| o.authenticated));
    }

    #[test]
    fn the_trace_budget_writes_a_few_lines_then_one_summary_per_window() {
        let mut log = RejectLog::default();
        let mut lines = 0;
        for i in 0..1000 {
            let noise = if i % 2 == 0 {
                Noise::Rejected
            } else {
                Noise::Dropped
            };
            let l = log.note(noise, 1_000 + i);
            assert_eq!(l.summary, None);
            lines += u32::from(l.line);
        }
        assert_eq!(lines, TRACE_BUDGET);
        assert_eq!(
            log.flush(1_000 + TRACE_WINDOW_MS - 1),
            None,
            "window still open"
        );
        let next = log.note(Noise::Rejected, 1_000 + TRACE_WINDOW_MS);
        assert!(next.line, "a new window traces again");
        assert_eq!(
            next.summary,
            Some(Suppressed {
                rejected: 490,
                dropped: 490
            })
        );
        // The minute tick reports a window that ended quietly; a window with nothing suppressed writes none.
        for i in 0..30 {
            log.note(Noise::Rejected, 1_000 + TRACE_WINDOW_MS + i);
        }
        assert_eq!(
            log.flush(1_000 + 2 * TRACE_WINDOW_MS),
            Some(Suppressed {
                rejected: 11,
                dropped: 0
            })
        );
        assert_eq!(log.flush(1_000 + 3 * TRACE_WINDOW_MS), None);
    }

    #[test]
    fn a_nonce_is_kept_until_its_envelope_is_stale_and_a_full_window_refuses() {
        // A phone op keeps its nonce the worker channel's 120 s + 30 s; a hold's answer-poll 10 s + 2 s.
        for (class, op, ttl, skew) in [
            (
                PeerClass::Network,
                LanOp::Ping,
                LAN_TTL_MS,
                LAN_FUTURE_SKEW_MS,
            ),
            (
                PeerClass::Loopback,
                LanOp::AnswerPoll,
                LAN_ANSWER_POLL_TTL_MS,
                LAN_ANSWER_POLL_FUTURE_SKEW_MS,
            ),
        ] {
            let mut w = SeenNonces::with_max(3);
            let now = 1_000_000;
            #[expect(clippy::cast_precision_loss, reason = "test epoch values")]
            let ts = now as f64;
            w.remember(class, op, "a", ts, now).unwrap();
            assert_eq!(w.remember(class, op, "a", ts, now), Err(ReplayError::Seen));
            w.remember(class, op, "b", ts, now).unwrap();
            w.remember(class, op, "c", ts, now).unwrap();
            // Full of live nonces: a new one is refused, and none of the live ones is forgotten.
            assert_eq!(
                w.remember(class, op, "d", ts, now + 1),
                Err(ReplayError::Full)
            );
            let held = |w: &SeenNonces, n| w.network.contains(n) || w.loopback.contains(n);
            assert!(held(&w, "a") && held(&w, "b") && held(&w, "c"), "{op:?}");
            // Still kept at the last instant its envelope could pass the freshness check...
            let last_fresh = now + ttl;
            assert_eq!(
                w.remember(class, op, "d", ts, last_fresh),
                Err(ReplayError::Full)
            );
            // ...and dropped once no copy of it can be fresh any more.
            let gone = now + ttl + skew + 1;
            w.remember(class, op, "d", ts, gone).unwrap();
            assert_eq!(w.network.len() + w.loopback.len(), 1, "{op:?}");
        }
    }

    /// NOM-253: as many approval holds as the listener admits (one loopback connection each; OpenCode alone
    /// allows 64 holds) polling every 300 ms for twice the phone's 150 s nonce lifetime: no poll is ever
    /// refused. A refusal is an opaque 400 to the hold, five in a row retire its LAN leg, and a phone answer
    /// sent over the LAN is then lost whenever the worker leg also misses it.
    #[test]
    fn the_most_holds_the_listener_admits_never_fill_the_loopback_window() {
        let mut seen = SeenNonces::new();
        let start: i64 = 5_000_000;
        for tick in 0..1000_i64 {
            let now = start + tick * 300;
            #[expect(clippy::cast_precision_loss, reason = "test epoch values")]
            let ts = now as f64;
            for hold in 0..Limits::PRODUCTION.loopback {
                let nonce = format!("{hold}-{tick}");
                if let Err(e) =
                    seen.remember(PeerClass::Loopback, LanOp::AnswerPoll, &nonce, ts, now)
                {
                    panic!("hold {hold} refused {e:?} {} ms in", now - start);
                }
            }
        }
    }

    #[test]
    fn hold_churn_never_evicts_a_phone_nonce_and_classes_share_the_check() {
        let mut seen = SeenNonces::new();
        let now = 5_000_000;
        #[expect(clippy::cast_precision_loss, reason = "test epoch values")]
        let ts = now as f64;
        seen.remember(PeerClass::Network, LanOp::Ping, "phone", ts, now)
            .unwrap();
        // Ten holds polling for the whole window: far more than the old 512-entry FIFO held.
        for i in 0..(LOOPBACK_NONCES_MAX + 100) {
            let _ = seen.remember(
                PeerClass::Loopback,
                LanOp::AnswerPoll,
                &format!("poll-{i}"),
                ts,
                now,
            );
        }
        assert_eq!(
            seen.remember(PeerClass::Network, LanOp::Ping, "phone", ts, now + 100_000),
            Err(ReplayError::Seen)
        );
        assert_eq!(
            seen.remember(PeerClass::Loopback, LanOp::Ping, "phone", ts, now),
            Err(ReplayError::Seen),
            "a phone nonce cannot be replayed from loopback"
        );
        assert_eq!(
            seen.remember(PeerClass::Network, LanOp::Ping, "poll-0", ts, now),
            Err(ReplayError::Seen),
            "nor a loopback nonce from the network"
        );
    }
}
