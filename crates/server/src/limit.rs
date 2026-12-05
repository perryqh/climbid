//! Token-bucket rate limits, and the client address they are keyed on.

use axum::http::HeaderMap;
use std::collections::HashMap;
use std::hash::Hash;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::Instant;

/// Buckets kept before full ones are dropped, so a flood of new keys (for example
/// many IPv6 addresses) can't grow the map without bound.
const MAX_TRACKED: usize = 10_000;

/// A token bucket per key: `burst` requests at once, refilled at `per_hour`.
pub struct Limiter<K> {
    per_s: f64,
    burst: f64,
    buckets: Mutex<HashMap<K, Bucket>>,
}

struct Bucket {
    tokens: f64,
    at: Instant,
}

impl<K: Hash + Eq> Limiter<K> {
    pub fn new(per_hour: u32, burst: u32) -> Self {
        Self::per_seconds(per_hour, 3600, burst)
    }

    /// `per_day` requests a day after the burst.
    pub fn per_day(per_day: u32, burst: u32) -> Self {
        Self::per_seconds(per_day, 24 * 3600, burst)
    }

    fn per_seconds(n: u32, seconds: u32, burst: u32) -> Self {
        assert!(n > 0 && burst > 0, "a limiter needs a rate and a burst");
        Self {
            per_s: f64::from(n) / f64::from(seconds),
            burst: f64::from(burst),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Takes one request from `key`'s bucket, or says how many seconds until one is free.
    pub fn take(&self, key: K, now: Instant) -> Result<(), u32> {
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        if buckets.len() >= MAX_TRACKED && !buckets.contains_key(&key) {
            // A full bucket says nothing a new one wouldn't, so drop those first.
            buckets.retain(|_, b| self.refilled(b, now) < self.burst);
        }
        let b = buckets.entry(key).or_insert(Bucket {
            tokens: self.burst,
            at: now,
        });
        b.tokens = self.refilled(b, now);
        b.at = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            Ok(())
        } else {
            Err(((1.0 - b.tokens) / self.per_s).ceil().max(1.0) as u32)
        }
    }

    fn refilled(&self, b: &Bucket, now: Instant) -> f64 {
        (b.tokens + now.saturating_duration_since(b.at).as_secs_f64() * self.per_s).min(self.burst)
    }

    #[cfg(test)]
    pub fn tracked(&self) -> usize {
        self.buckets.lock().unwrap().len()
    }
}

/// The address a request came from. Behind the local reverse proxy (a loopback
/// peer) that is the last `X-Forwarded-For` entry, which the proxy itself appends;
/// earlier entries come from the client and can't be trusted. From any other peer
/// the header is ignored. None when the address isn't known (tests, or a proxy
/// that sent no header).
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>) -> Option<IpAddr> {
    let peer = peer?.ip();
    if !peer.is_loopback() {
        return Some(peer);
    }
    let forwarded = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .rfind(|s| !s.is_empty());
    match forwarded {
        Some(s) => s.parse().ok(),
        None => Some(peer),
    }
}

/// The rate-limit key for a client address. One IPv6 customer usually gets a
/// whole /64 (18 quintillion addresses), so keying on the full address would let
/// one phone or server get a fresh bucket per request: IPv6 addresses key on
/// their /64. An IPv4 address sent as IPv6 (`::ffff:a.b.c.d`) keys as itself.
pub fn rate_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(std::net::Ipv6Addr::from(
                u128::from(v6) & !((1u128 << 64) - 1),
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::time::Duration;

    #[test]
    fn a_bucket_allows_the_burst_then_refills_at_the_rate() {
        let l = Limiter::new(60, 3); // one a minute
        let t0 = Instant::now();
        for _ in 0..3 {
            assert_eq!(l.take("a", t0), Ok(()));
        }
        assert_eq!(l.take("a", t0), Err(60));
        assert_eq!(l.take("b", t0), Ok(()), "keys don't share a bucket");
        assert_eq!(l.take("a", t0 + Duration::from_secs(30)), Err(30));
        assert_eq!(l.take("a", t0 + Duration::from_secs(60)), Ok(()));
    }

    #[test]
    fn full_buckets_are_dropped_when_too_many_are_tracked() {
        let l = Limiter::new(3600, 1); // refills in a second
        let t0 = Instant::now();
        for k in 0..MAX_TRACKED {
            l.take(k, t0).unwrap();
        }
        assert_eq!(l.tracked(), MAX_TRACKED);
        // All still empty: a new key adds one, nobody's limit is forgotten.
        l.take(MAX_TRACKED, t0).unwrap();
        assert_eq!(l.tracked(), MAX_TRACKED + 1);
        assert!(l.take(0, t0).is_err());
        // Later every bucket has refilled, so they go when the next new key comes.
        let t1 = t0 + Duration::from_secs(2);
        l.take(MAX_TRACKED + 1, t1).unwrap();
        assert_eq!(l.tracked(), 1);
    }

    #[test]
    fn a_daily_bucket_refills_over_the_day() {
        let l = Limiter::per_day(24, 2); // one an hour
        let t0 = Instant::now();
        assert_eq!(l.take("a", t0), Ok(()));
        assert_eq!(l.take("a", t0), Ok(()));
        assert_eq!(l.take("a", t0), Err(3600));
        assert_eq!(l.take("a", t0 + Duration::from_secs(3600)), Ok(()));
    }

    #[test]
    fn ipv6_addresses_key_on_their_64_and_ipv4_on_the_address() {
        let k = |s: &str| rate_key(s.parse().unwrap());
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(k("2001:db8:1:2:aaaa:bbbb:cccc:dddd"), ip("2001:db8:1:2::"));
        assert_eq!(k("2001:db8:1:2::1"), k("2001:db8:1:2:ffff:ffff:ffff:ffff"));
        assert_ne!(k("2001:db8:1:2::1"), k("2001:db8:1:3::1"), "another /64");
        assert_eq!(k("198.51.100.7"), ip("198.51.100.7"));
        assert_ne!(k("198.51.100.7"), k("198.51.100.8"), "IPv4 isn't grouped");
        assert_eq!(k("::ffff:198.51.100.7"), ip("198.51.100.7"));
        assert_eq!(k("::1"), ip("::"), "loopback is a /64 like any other");
    }

    #[test]
    fn one_64_shares_a_bucket() {
        let l = Limiter::new(60, 2);
        let t0 = Instant::now();
        for a in ["2001:db8::1", "2001:db8::2"] {
            assert_eq!(l.take(rate_key(a.parse().unwrap()), t0), Ok(()));
        }
        let third: IpAddr = "2001:db8::ffff:1".parse().unwrap();
        assert!(l.take(rate_key(third), t0).is_err());
        let other: IpAddr = "2001:db8:0:1::1".parse().unwrap();
        assert_eq!(l.take(rate_key(other), t0), Ok(()));
    }

    fn headers(xff: &[&str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in xff {
            h.append("x-forwarded-for", HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn client_ip_trusts_forwarded_for_only_from_the_local_proxy() {
        let local: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let remote: SocketAddr = "203.0.113.9:50000".parse().unwrap();
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());

        assert_eq!(
            client_ip(&headers(&["198.51.100.7"]), Some(local)),
            ip("198.51.100.7")
        );
        // A client-sent entry comes first; the proxy's own is last.
        assert_eq!(
            client_ip(&headers(&["10.0.0.1, 198.51.100.7"]), Some(local)),
            ip("198.51.100.7")
        );
        assert_eq!(
            client_ip(&headers(&["10.0.0.1", "2001:db8::1"]), Some(local)),
            ip("2001:db8::1")
        );
        // Not through the proxy: the header is the client's to forge, so ignore it.
        assert_eq!(
            client_ip(&headers(&["198.51.100.7"]), Some(remote)),
            ip("203.0.113.9")
        );
        assert_eq!(client_ip(&headers(&[]), Some(local)), ip("127.0.0.1"));
        assert_eq!(client_ip(&headers(&["not an ip"]), Some(local)), None);
        assert_eq!(client_ip(&headers(&["198.51.100.7"]), None), None);
    }
}
