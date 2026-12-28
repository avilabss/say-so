//! Which network a message came from, only to limit it and to notice when one network makes up much of a day.
//! Lives in memory, as a number under a random key that ends with the program. No address is ever stored or logged.
use governor::{DefaultKeyedRateLimiter, Quota, RateLimiter};
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::net::{IpAddr, Ipv6Addr};
use std::num::NonZeroU32;

// A mobile operator can have a whole city behind one network, so these only stop floods. Starting values, not measured
const COUNTS_A_SECOND: u32 = 10;
const COUNTS_AT_ONCE: u32 = 600;
const REPORTS_A_MINUTE: u32 = 10;
const REPORTS_AT_ONCE: u32 = 60;
/// About 16 MB. Networks beyond it are counted, but can't be the largest any more
const MOST_NETWORKS: usize = 500_000;

type Network = u64;

pub struct Networks {
    key: RandomState,
    counts: DefaultKeyedRateLimiter<Network>,
    reports: DefaultKeyedRateLimiter<Network>,
}

/// One day of one app
#[derive(Default)]
pub struct Shares {
    by_network: HashMap<Network, u32>,
    pub largest: u32,
    pub total: u32,
}

impl Shares {
    pub fn add(&mut self, network: Network) {
        self.total += 1;
        if self.by_network.len() < MOST_NETWORKS || self.by_network.contains_key(&network) {
            let n = self.by_network.entry(network).or_default();
            *n += 1;
            self.largest = self.largest.max(*n);
        }
    }
}

impl Networks {
    pub fn new() -> Networks {
        let number = |n| NonZeroU32::new(n).expect("not zero");
        Networks {
            key: RandomState::new(),
            counts: RateLimiter::keyed(Quota::per_second(number(COUNTS_A_SECOND)).allow_burst(number(COUNTS_AT_ONCE))),
            reports: RateLimiter::keyed(Quota::per_minute(number(REPORTS_A_MINUTE)).allow_burst(number(REPORTS_AT_ONCE))),
        }
    }

    /// The part of an address that one household, company or operator shares: 24 bits of IPv4, 48 of IPv6.
    pub fn of(&self, address: IpAddr) -> Network {
        let shared = match address.to_canonical() {
            IpAddr::V4(v4) => v4.to_ipv6_mapped().to_bits() & !0xff,
            IpAddr::V6(v6) => v6.to_bits() & !(u128::MAX >> 48),
        };
        self.key.hash_one(Ipv6Addr::from_bits(shared))
    }

    pub fn may_count(&self, network: Network) -> bool {
        self.counts.check_key(&network).is_ok()
    }

    pub fn may_report(&self, network: Network) -> bool {
        self.reports.check_key(&network).is_ok()
    }

    /// Forgets networks that have been quiet, or the memory would only grow.
    pub fn tidy(&self) {
        for limiter in [&self.counts, &self.reports] {
            limiter.retain_recent();
            limiter.shrink_to_fit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours_share_a_network() {
        let networks = Networks::new();
        let of = |text: &str| networks.of(text.parse().unwrap());
        assert_eq!(of("203.0.113.9"), of("203.0.113.200"));
        assert_eq!(of("203.0.113.9"), of("::ffff:203.0.113.9"));
        assert_ne!(of("203.0.113.9"), of("203.0.114.9"));
        assert_eq!(of("2001:db8:1:2::3"), of("2001:db8:1:ffff::1"));
        assert_ne!(of("2001:db8:1::"), of("2001:db8:2::"));
    }

    #[test]
    fn a_flood_from_one_network_stops_and_others_go_on() {
        let networks = Networks::new();
        let (one, other) = (networks.of("203.0.113.9".parse().unwrap()), networks.of("198.51.100.1".parse().unwrap()));
        assert_eq!((0..1000).filter(|_| networks.may_report(one)).count(), REPORTS_AT_ONCE as usize);
        assert!(networks.may_report(other));
    }
}
