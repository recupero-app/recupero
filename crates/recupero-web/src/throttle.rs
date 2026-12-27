//! Failed logins, counted per client, so that one client that guesses
//! cannot lock the owner out, and once more for all clients together, so
//! that guessing from many addresses stays slow.
//!
//! - A client may fail [`FREE_FAILURES`] times; then it waits
//!   [`FIRST_LOCKOUT`], twice as long after every further failure, up to
//!   [`MAX_LOCKOUT`]. A login resets it; [`FORGET_AFTER`] without a failure
//!   forgets it.
//! - A client is an IPv4 address or an IPv6 /64 network: one IPv6
//!   connection usually has a whole /64.
//! - All clients together may fail [`GLOBAL_BURST`] times at once and then
//!   once per [`GLOBAL_REFILL`]. Past that, every login waits.
//! - At most [`MAX_CLIENTS`] clients are kept; when the table is full the
//!   forgotten ones go first, then the one that failed longest ago. With
//!   the global limit the table hardly fills: in [`FORGET_AFTER`] all
//!   clients together fail at most `GLOBAL_BURST + FORGET_AFTER /
//!   GLOBAL_REFILL` times.
//!
//! The client address is the peer's. Only when the peer is one of the
//! trusted proxies does `X-Forwarded-For` name the client, and only then
//! does `X-Forwarded-Proto` tell whether the client came over HTTPS.

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::str::FromStr;
use std::time::{Duration, Instant};

/// Failures a client may have before it has to wait.
pub const FREE_FAILURES: u32 = 5;
/// The first wait; it doubles with every further failure.
pub const FIRST_LOCKOUT: Duration = Duration::from_mins(1);
/// The longest wait of one client.
pub const MAX_LOCKOUT: Duration = Duration::from_hours(1);
/// A client without a failure for this long starts again from zero.
pub const FORGET_AFTER: Duration = Duration::from_hours(24);
/// Clients kept at most.
pub const MAX_CLIENTS: usize = 4096;
/// Failures of all clients together that may come at once.
pub const GLOBAL_BURST: u32 = 100;
/// After the burst, all clients together may fail once per this long.
pub const GLOBAL_REFILL: Duration = Duration::from_secs(36);

/// Who tries to log in: an IPv4 address or an IPv6 /64 network.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Client(IpAddr);

impl Client {
    pub fn new(ip: IpAddr) -> Self {
        match canonical(ip) {
            IpAddr::V6(v6) => {
                let bits = u128::from(v6) & !((1u128 << 64) - 1);
                Self(IpAddr::V6(Ipv6Addr::from(bits)))
            }
            v4 @ IpAddr::V4(_) => Self(v4),
        }
    }
}

/// An IPv4-mapped IPv6 address as IPv4; everything else as it is.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 @ IpAddr::V4(_) => v4,
    }
}

struct Entry {
    failures: u32,
    locked_until: Option<Instant>,
    last_failure: Instant,
}

/// Failed logins of all clients; not locked itself, the caller holds it in
/// a mutex across check, verification and record.
pub struct Throttle {
    clients: HashMap<Client, Entry>,
    /// Failures the clients together may still have right now.
    global_left: u32,
    /// When `global_left` last grew (or the throttle started).
    global_since: Instant,
    /// What is locked, for the log.
    what: &'static str,
}

impl Throttle {
    pub fn new(now: Instant) -> Self {
        Self {
            clients: HashMap::new(),
            global_left: GLOBAL_BURST,
            global_since: now,
            what: "login",
        }
    }

    /// Names what this throttle locks in its log lines.
    #[must_use]
    pub fn named(mut self, what: &'static str) -> Self {
        self.what = what;
        self
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.global_since);
        let earned = elapsed.as_secs() / GLOBAL_REFILL.as_secs();
        if earned == 0 {
            return;
        }
        if self.global_left == 0 {
            eprintln!("{}: the lock for all clients ended", self.what);
        }
        let left = u64::from(self.global_left) + earned;
        if left >= u64::from(GLOBAL_BURST) {
            self.global_left = GLOBAL_BURST;
            self.global_since = now;
        } else {
            // Below the burst, so it fits.
            self.global_left = u32::try_from(left).unwrap_or(GLOBAL_BURST);
            self.global_since += GLOBAL_REFILL * u32::try_from(earned).unwrap_or(u32::MAX);
        }
    }

    /// Whether `client` may try a login now; if not, how long to wait.
    pub fn check(&mut self, client: Client, now: Instant) -> Result<(), Duration> {
        if let Some(entry) = self.clients.get_mut(&client)
            && let Some(until) = entry.locked_until
        {
            if now < until {
                return Err(until - now);
            }
            entry.locked_until = None;
            eprintln!("{}: the lock of a client ended", self.what);
        }
        self.refill(now);
        if self.global_left == 0 {
            let next = self.global_since + GLOBAL_REFILL;
            return Err(next
                .saturating_duration_since(now)
                .max(Duration::from_secs(1)));
        }
        Ok(())
    }

    /// Records a failed login of `client`.
    pub fn failure(&mut self, client: Client, now: Instant) {
        self.refill(now);
        if self.global_left == 1 {
            eprintln!("warning: {}: locked for all clients", self.what);
        }
        self.global_left = self.global_left.saturating_sub(1);
        if !self.clients.contains_key(&client) {
            self.make_room(now);
        }
        let entry = self.clients.entry(client).or_insert(Entry {
            failures: 0,
            locked_until: None,
            last_failure: now,
        });
        if now.saturating_duration_since(entry.last_failure) >= FORGET_AFTER {
            entry.failures = 0;
        }
        entry.failures = entry.failures.saturating_add(1);
        entry.last_failure = now;
        if entry.failures >= FREE_FAILURES {
            let wait = lockout(entry.failures);
            entry.locked_until = Some(now + wait);
            eprintln!(
                "warning: {}: a client is locked for {} s",
                self.what,
                wait.as_secs()
            );
        }
    }

    /// Records a login of `client`: it starts again from zero.
    pub fn success(&mut self, client: Client) {
        self.clients.remove(&client);
    }

    /// Frees a place in the table if it is full.
    fn make_room(&mut self, now: Instant) {
        if self.clients.len() < MAX_CLIENTS {
            return;
        }
        self.clients.retain(|_, e| {
            now.saturating_duration_since(e.last_failure) < FORGET_AFTER
                || e.locked_until.is_some_and(|until| now < until)
        });
        if self.clients.len() >= MAX_CLIENTS
            && let Some(oldest) = self
                .clients
                .iter()
                .min_by_key(|(_, e)| e.last_failure)
                .map(|(c, _)| *c)
        {
            self.clients.remove(&oldest);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.clients.len()
    }
}

/// The wait after the `failures`th failure in a row.
fn lockout(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(FREE_FAILURES).min(16);
    FIRST_LOCKOUT
        .saturating_mul(1 << doublings)
        .min(MAX_LOCKOUT)
}

/// An address or a network, such as `10.0.0.0/8` or `fd00::1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, canonical(ip)) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

impl FromStr for Cidr {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let (addr, prefix) = s.split_once('/').map_or((s, None), |(a, p)| (a, Some(p)));
        let addr = canonical(
            addr.parse::<IpAddr>()
                .map_err(|_| format!("not an IP address or network: {s}"))?,
        );
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            None => max,
            Some(p) => p
                .parse::<u8>()
                .ok()
                .filter(|p| *p <= max)
                .ok_or_else(|| format!("not a prefix length: {s}"))?,
        };
        Ok(Self { addr, prefix })
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

/// The address of the client behind a request that came from `peer`.
///
/// Only when `peer` is one of `trusted` does `X-Forwarded-For` count: read
/// from the right, its first address that is not a trusted proxy is the
/// client. An entry that is no address ends the walk at the proxy that
/// passed it on.
pub fn client_addr<'a>(
    peer: IpAddr,
    forwarded_for: impl IntoIterator<Item = &'a str>,
    trusted: &[Cidr],
) -> IpAddr {
    let is_trusted = |ip: IpAddr| is_trusted_proxy(ip, trusted);
    let mut client = canonical(peer);
    if !is_trusted(client) {
        return client;
    }
    let hops: Vec<&str> = forwarded_for
        .into_iter()
        .flat_map(|v| v.split(','))
        .collect();
    for hop in hops.iter().rev() {
        let hop = hop.trim();
        let Some(ip) = hop
            .parse::<IpAddr>()
            .ok()
            .or_else(|| hop.parse::<SocketAddr>().ok().map(|s| s.ip()))
        else {
            break;
        };
        client = canonical(ip);
        if !is_trusted(client) {
            break;
        }
    }
    client
}

/// Whether `peer` is one of the `trusted` proxies.
pub fn is_trusted_proxy(peer: IpAddr, trusted: &[Cidr]) -> bool {
    trusted.iter().any(|c| c.contains(peer))
}

/// Whether the client behind a request that came from `peer` used HTTPS,
/// as `X-Forwarded-Proto` says.
///
/// The header counts only when `peer` is one of `trusted`. Of a list (from
/// proxies that add to it rather than replace it), the first entry counts:
/// the scheme the client used towards the first proxy.
pub fn forwarded_https<'a>(
    peer: IpAddr,
    forwarded_proto: impl IntoIterator<Item = &'a str>,
    trusted: &[Cidr],
) -> bool {
    is_trusted_proxy(peer, trusted)
        && forwarded_proto
            .into_iter()
            .flat_map(|v| v.split(','))
            .next()
            .is_some_and(|proto| proto.trim().eq_ignore_ascii_case("https"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn client(s: &str) -> Client {
        Client::new(ip(s))
    }

    /// Fails `client` until it is locked; returns the wait.
    fn fail_until_locked(t: &mut Throttle, c: Client, now: Instant) -> Duration {
        for _ in 0..FREE_FAILURES {
            assert!(t.check(c, now).is_ok());
            t.failure(c, now);
        }
        t.check(c, now).unwrap_err()
    }

    #[test]
    fn one_client_cannot_lock_out_another() {
        let now = Instant::now();
        let mut t = Throttle::new(now);
        let wait = fail_until_locked(&mut t, client("203.0.113.7"), now);
        assert_eq!(wait, FIRST_LOCKOUT);
        assert!(t.check(client("198.51.100.1"), now).is_ok());
        // The same client on another port or as a mapped IPv6 address.
        assert!(t.check(client("::ffff:203.0.113.7"), now).is_err());
    }

    #[test]
    fn the_wait_doubles_up_to_the_cap_and_a_login_resets_it() {
        let mut now = Instant::now();
        let mut t = Throttle::new(now);
        let c = client("203.0.113.7");
        let mut wait = fail_until_locked(&mut t, c, now);
        let mut waits = vec![wait];
        for _ in 0..10 {
            now += wait;
            assert!(t.check(c, now).is_ok());
            t.failure(c, now);
            wait = t.check(c, now).unwrap_err();
            waits.push(wait);
        }
        let minutes: Vec<u64> = waits.iter().map(|w| w.as_secs() / 60).collect();
        assert_eq!(minutes, [1, 2, 4, 8, 16, 32, 60, 60, 60, 60, 60]);

        now += wait;
        t.success(c);
        assert_eq!(fail_until_locked(&mut t, c, now), FIRST_LOCKOUT);
    }

    #[test]
    fn failures_are_forgotten_after_a_day() {
        let mut now = Instant::now();
        let mut t = Throttle::new(now);
        let c = client("203.0.113.7");
        for _ in 0..FREE_FAILURES - 1 {
            t.failure(c, now);
        }
        now += FORGET_AFTER;
        t.failure(c, now);
        assert!(t.check(c, now).is_ok(), "the old failures no longer count");
    }

    #[test]
    fn an_ipv6_client_is_its_64() {
        assert_eq!(client("2001:db8:1:2::1"), client("2001:db8:1:2:ffff::9"));
        assert_ne!(client("2001:db8:1:2::1"), client("2001:db8:1:3::1"));
    }

    #[test]
    fn the_global_limit_slows_many_clients_down() {
        let mut now = Instant::now();
        let mut t = Throttle::new(now);
        for i in 0..GLOBAL_BURST {
            let c = Client::new(IpAddr::from((0x0a00_0000 + i).to_be_bytes()));
            assert!(t.check(c, now).is_ok());
            t.failure(c, now);
        }
        let fresh = client("192.0.2.1");
        assert_eq!(t.check(fresh, now), Err(GLOBAL_REFILL));
        now += GLOBAL_REFILL;
        assert!(t.check(fresh, now).is_ok());
        t.failure(fresh, now);
        assert!(t.check(client("192.0.2.2"), now).is_err());
        // Refilled to the burst after a long pause, not beyond.
        now += GLOBAL_REFILL * (GLOBAL_BURST * 3);
        assert!(t.check(fresh, now).is_ok());
        assert_eq!(t.global_left, GLOBAL_BURST);
    }

    #[test]
    fn the_table_stays_bounded() {
        let mut now = Instant::now();
        let mut t = Throttle::new(now);
        let first = client("10.255.255.255");
        t.failure(first, now);
        for i in 0..u32::try_from(MAX_CLIENTS).unwrap() + 10 {
            now += Duration::from_secs(1);
            t.failure(Client::new(IpAddr::from(i.to_be_bytes())), now);
        }
        assert_eq!(t.len(), MAX_CLIENTS);
        // The client that failed longest ago went first.
        assert!(!t.clients.contains_key(&first));
    }

    #[test]
    fn lockout_never_overflows() {
        assert_eq!(lockout(u32::MAX), MAX_LOCKOUT);
        assert_eq!(lockout(FREE_FAILURES), FIRST_LOCKOUT);
    }

    #[test]
    fn parses_networks() {
        let net: Cidr = "10.0.0.0/8".parse().unwrap();
        assert!(net.contains(ip("10.1.2.3")));
        assert!(net.contains(ip("::ffff:10.1.2.3")));
        assert!(!net.contains(ip("192.0.2.1")));
        // The first address past the prefix: catches a mask one bit too short.
        let half: Cidr = "192.168.0.0/17".parse().unwrap();
        assert!(half.contains(ip("192.168.127.1")) && !half.contains(ip("192.168.128.1")));
        let one: Cidr = "fd00::1".parse().unwrap();
        assert!(one.contains(ip("fd00::1")) && !one.contains(ip("fd00::2")));
        let all: Cidr = "0.0.0.0/0".parse().unwrap();
        assert!(all.contains(ip("192.0.2.1")) && !all.contains(ip("::1")));
        assert!("::/0".parse::<Cidr>().unwrap().contains(ip("2001:db8::1")));
        for bad in ["10.0.0.0/33", "fd00::/129", "example", "10.0.0.0/x", ""] {
            assert!(bad.parse::<Cidr>().is_err(), "{bad}");
        }
        assert_eq!(net.to_string(), "10.0.0.0/8");
    }

    #[test]
    fn forwarded_for_counts_only_from_a_trusted_proxy() {
        let proxies: Vec<Cidr> = vec!["172.16.0.0/12".parse().unwrap()];
        let header = ["198.51.100.9, 203.0.113.7"];
        // Without trusted proxies, or from an untrusted peer: the peer.
        assert_eq!(client_addr(ip("172.17.0.1"), header, &[]), ip("172.17.0.1"));
        assert_eq!(
            client_addr(ip("192.0.2.1"), header, &proxies),
            ip("192.0.2.1")
        );
        // From the proxy: the rightmost address it did not add itself; what
        // the client put in front does not count.
        assert_eq!(
            client_addr(ip("172.17.0.1"), header, &proxies),
            ip("203.0.113.7")
        );
        // Several trusted hops, several header lines, ports.
        assert_eq!(
            client_addr(
                ip("172.17.0.1"),
                ["203.0.113.7:4711", "172.18.0.5"],
                &proxies
            ),
            ip("203.0.113.7")
        );
        assert_eq!(
            client_addr(ip("172.17.0.1"), ["[2001:db8::5]:443"], &proxies),
            ip("2001:db8::5")
        );
        // Garbage or nothing: the last trusted hop.
        assert_eq!(
            client_addr(ip("172.17.0.1"), ["unknown, 172.18.0.5"], &proxies),
            ip("172.18.0.5")
        );
        assert_eq!(
            client_addr(ip("172.17.0.1"), [], &proxies),
            ip("172.17.0.1")
        );
    }

    #[test]
    fn forwarded_proto_counts_only_from_a_trusted_proxy() {
        let proxies: Vec<Cidr> = vec!["172.16.0.0/12".parse().unwrap()];
        // From the proxy: its word, in any case.
        assert!(forwarded_https(ip("172.17.0.1"), ["https"], &proxies));
        assert!(forwarded_https(
            ip("::ffff:172.17.0.1"),
            ["HTTPS"],
            &proxies
        ));
        assert!(!forwarded_https(ip("172.17.0.1"), ["http"], &proxies));
        assert!(!forwarded_https(ip("172.17.0.1"), [], &proxies));
        // Of a list, the first entry: the client's own scheme.
        assert!(forwarded_https(ip("172.17.0.1"), ["https, http"], &proxies));
        assert!(forwarded_https(
            ip("172.17.0.1"),
            ["https", "http"],
            &proxies
        ));
        assert!(!forwarded_https(
            ip("172.17.0.1"),
            ["http, https"],
            &proxies
        ));
        // From an untrusted peer, or without trusted proxies: nothing.
        assert!(!forwarded_https(ip("192.0.2.1"), ["https"], &proxies));
        assert!(!forwarded_https(ip("172.17.0.1"), ["https"], &[]));
    }
}
