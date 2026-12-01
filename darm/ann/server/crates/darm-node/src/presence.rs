//! Opt-in visitor presence for the node monitor.
//!
//! A visitor who switches "show me as a visitor" on sends an anonymous
//! heartbeat; everyone viewing the monitor sees how many visitors are on
//! right now. This is deliberately the weakest kind of presence:
//!
//! - **Anonymous.** The only thing stored is a random 128-bit id the page
//!   made up for this tab, and when it was last seen. No address, no header,
//!   no name. The id never leaves this module: only the count is served.
//! - **Ephemeral.** In memory only; entries expire after [`TTL_MS`] without a
//!   heartbeat and vanish on restart. Nothing is written to disk or the ledger.
//! - **Bounded.** At most [`MAX_VISITORS`] entries and [`MAX_NEW_PER_MINUTE`]
//!   new ones a minute, so it cannot be used to exhaust memory.
//! - **Unverified.** Anyone can post a heartbeat, so the number is a
//!   convenience, not evidence: it says nothing about network nodes, which
//!   come from the signed ledger. The API says so (`verified: false`).
//! - **Off by default.** The route family answers 404 unless the operator
//!   starts the archive with `--presence`.

use std::collections::HashMap;

/// A heartbeat keeps a visitor listed for this long.
pub const TTL_MS: u64 = 60_000;
pub const MAX_VISITORS: usize = 5_000;
/// Brand-new visitors accepted per rolling minute, whatever their ids.
pub const MAX_NEW_PER_MINUTE: usize = 300;
/// Length of a visitor id in hex characters (128 bits).
pub const ID_HEX_LEN: usize = 32;

#[derive(Debug)]
pub struct Presence {
    seen: HashMap<[u8; 16], u64>,
    /// Times (ms) at which recent new visitors were admitted.
    admitted: Vec<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Heartbeat {
    Counted,
    /// Too many new visitors in the last minute, or the list is full.
    Busy,
}

/// Parse a visitor id: exactly 32 lowercase hex characters.
pub fn parse_id(value: &str) -> Option<[u8; 16]> {
    if value.len() != ID_HEX_LEN
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, chunk) in value.as_bytes().chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    Some(out)
}

impl Presence {
    pub fn new() -> Self {
        Self {
            seen: HashMap::new(),
            admitted: Vec::new(),
        }
    }

    fn expire(&mut self, now_ms: u64) {
        self.seen
            .retain(|_, last| now_ms.saturating_sub(*last) < TTL_MS);
        self.admitted.retain(|t| now_ms.saturating_sub(*t) < 60_000);
    }

    /// Record a heartbeat. A known id is refreshed; a new one is admitted
    /// only while there is room and the arrival rate allows.
    pub fn beat(&mut self, id: [u8; 16], now_ms: u64) -> Heartbeat {
        self.expire(now_ms);
        if let Some(last) = self.seen.get_mut(&id) {
            *last = now_ms;
            return Heartbeat::Counted;
        }
        if self.seen.len() >= MAX_VISITORS || self.admitted.len() >= MAX_NEW_PER_MINUTE {
            return Heartbeat::Busy;
        }
        self.admitted.push(now_ms);
        self.seen.insert(id, now_ms);
        Heartbeat::Counted
    }

    pub fn leave(&mut self, id: &[u8; 16], now_ms: u64) {
        self.seen.remove(id);
        self.expire(now_ms);
    }

    pub fn count(&mut self, now_ms: u64) -> usize {
        self.expire(now_ms);
        self.seen.len()
    }
}

impl Default for Presence {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> [u8; 16] {
        [n; 16]
    }

    #[test]
    fn counts_distinct_visitors_and_refreshes_without_double_counting() {
        let mut p = Presence::new();
        assert_eq!(p.beat(id(1), 0), Heartbeat::Counted);
        assert_eq!(p.beat(id(1), 10), Heartbeat::Counted);
        assert_eq!(p.beat(id(2), 20), Heartbeat::Counted);
        assert_eq!(p.count(30), 2);
    }

    #[test]
    fn visitors_expire_without_a_heartbeat() {
        let mut p = Presence::new();
        p.beat(id(1), 0);
        p.beat(id(2), 30_000);
        assert_eq!(p.count(TTL_MS - 1), 2);
        assert_eq!(p.count(TTL_MS), 1);
        assert_eq!(p.count(TTL_MS + 30_000), 0);
    }

    #[test]
    fn leaving_removes_immediately() {
        let mut p = Presence::new();
        p.beat(id(1), 0);
        p.leave(&id(1), 1);
        assert_eq!(p.count(2), 0);
    }

    #[test]
    fn new_visitors_are_rate_limited_but_known_ones_still_refresh() {
        let mut p = Presence::new();
        for n in 0..MAX_NEW_PER_MINUTE {
            let mut raw = [0u8; 16];
            raw[..8].copy_from_slice(&(n as u64).to_be_bytes());
            assert_eq!(p.beat(raw, 1_000), Heartbeat::Counted);
        }
        assert_eq!(p.beat(id(0xff), 1_001), Heartbeat::Busy);
        assert_eq!(
            p.beat([0u8; 16], 1_002),
            Heartbeat::Counted,
            "a known id is never refused"
        );
        // A minute later the window has rolled.
        assert_eq!(p.beat(id(0xff), 61_001), Heartbeat::Counted);
    }

    #[test]
    fn the_list_is_capped() {
        let mut p = Presence::new();
        // Fill past the cap across several minutes so the rate limit is not the limiter.
        let mut t = 0u64;
        let mut n = 0u64;
        while p.seen.len() < MAX_VISITORS {
            let mut raw = [0u8; 16];
            raw[..8].copy_from_slice(&n.to_be_bytes());
            // Keep every entry alive: refresh by using a fresh clock within TTL is impossible
            // for 5000 entries at 300/min, so insert directly for the cap test.
            p.seen.insert(raw, t + 1);
            n += 1;
        }
        t += 1;
        assert_eq!(p.beat(id(0xaa), t), Heartbeat::Busy);
    }

    #[test]
    fn ids_must_be_32_lowercase_hex() {
        assert!(parse_id(&"a".repeat(32)).is_some());
        assert!(parse_id(&"A".repeat(32)).is_none());
        assert!(parse_id(&"a".repeat(31)).is_none());
        assert!(parse_id(&"g".repeat(32)).is_none());
        assert!(parse_id("").is_none());
    }
}
