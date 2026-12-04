// SPDX-License-Identifier: GPL-3.0-or-later

//! Wrong-PIN lockout for the web remote (FR-17): after [`MAX_WRONG`] wrong
//! PINs from one IP address, that address is refused for a while, even
//! with the right PIN, so guessing cannot go on during the lockout.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// Wrong PINs allowed before a lockout.
pub const MAX_WRONG: u32 = 5;

/// Most addresses tracked at once (oldest entries are dropped first).
const MAX_TRACKED: usize = 1024;

#[derive(Debug, Clone, Copy)]
struct Entry {
    wrong: u32,
    locked_until: Option<Instant>,
    last: Instant,
}

/// Per-address count of wrong PINs.
#[derive(Debug)]
pub struct Lockout {
    duration: Duration,
    entries: HashMap<IpAddr, Entry>,
}

impl Lockout {
    /// A lockout that lasts `duration` after [`MAX_WRONG`] wrong PINs.
    pub fn new(duration: Duration) -> Self {
        Lockout {
            duration,
            entries: HashMap::new(),
        }
    }

    /// If `ip` is locked out at `now`, how much longer.
    pub fn locked(&mut self, ip: IpAddr, now: Instant) -> Option<Duration> {
        let e = self.entries.get_mut(&ip)?;
        match e.locked_until {
            Some(until) if until > now => Some(until - now),
            Some(_) => {
                // The lockout is over: start counting again.
                self.entries.remove(&ip);
                None
            }
            None => None,
        }
    }

    /// Records a wrong PIN. Returns the lockout if this one started it.
    pub fn wrong(&mut self, ip: IpAddr, now: Instant) -> Option<Duration> {
        if self.entries.len() >= MAX_TRACKED && !self.entries.contains_key(&ip) {
            if let Some(oldest) = self.entries.iter().min_by_key(|(_, e)| e.last) {
                let oldest = *oldest.0;
                self.entries.remove(&oldest);
            }
        }
        let e = self.entries.entry(ip).or_insert(Entry {
            wrong: 0,
            locked_until: None,
            last: now,
        });
        e.wrong += 1;
        e.last = now;
        if e.wrong >= MAX_WRONG {
            e.locked_until = Some(now + self.duration);
            Some(self.duration)
        } else {
            None
        }
    }

    /// Records a right PIN: the count for `ip` starts again.
    pub fn right(&mut self, ip: IpAddr) {
        self.entries.remove(&ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    const A: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20));
    const B: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 21));

    #[test]
    fn five_wrong_lock_that_address_for_the_duration() {
        let mut l = Lockout::new(Duration::from_secs(60));
        let t0 = Instant::now();
        for i in 1..MAX_WRONG {
            assert_eq!(l.wrong(A, t0), None, "wrong PIN {i}");
            assert_eq!(l.locked(A, t0), None);
        }
        assert_eq!(l.wrong(A, t0), Some(Duration::from_secs(60)));
        assert_eq!(
            l.locked(A, t0 + Duration::from_secs(10)),
            Some(Duration::from_secs(50))
        );
        // Another address is not affected.
        assert_eq!(l.locked(B, t0), None);
        // Over after the duration, and counting starts again.
        assert_eq!(l.locked(A, t0 + Duration::from_secs(60)), None);
        assert_eq!(l.wrong(A, t0 + Duration::from_secs(61)), None);
    }

    #[test]
    fn a_right_pin_resets_the_count() {
        let mut l = Lockout::new(Duration::from_secs(60));
        let t0 = Instant::now();
        for _ in 1..MAX_WRONG {
            l.wrong(A, t0);
        }
        l.right(A);
        for _ in 1..MAX_WRONG {
            assert_eq!(l.wrong(A, t0), None);
        }
    }

    #[test]
    fn the_table_stays_bounded() {
        let mut l = Lockout::new(Duration::from_secs(60));
        let t0 = Instant::now();
        for i in 0..(MAX_TRACKED as u32 + 10) {
            let ip = IpAddr::V4(Ipv4Addr::from(0x0A00_0000 + i));
            l.wrong(ip, t0 + Duration::from_millis(i.into()));
        }
        assert!(l.entries.len() <= MAX_TRACKED);
    }
}
