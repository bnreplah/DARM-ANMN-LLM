// Test code: long scenario tests are intentional.
#![allow(
    clippy::cognitive_complexity,
    clippy::type_complexity,
    clippy::cloned_ref_to_slice_refs,
    clippy::needless_borrow
)]
mod common;
use common::*;
use darm_context::*;

/// Seeded xorshift generator (no wall clock, no OS randomness).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

#[test]
fn random_bytes_never_panic_policy_profile_wire_refs() {
    let mut r = Rng(0x9e3779b97f4a7c15);
    let seeds: [&[u8]; 3] = [
        br#"{"namespaces":{"a":{"owners":[],"readers":"Owners"}}}"#,
        br#"{"ns":"mem","intent":"thematic","weights":{"time_milli":1},"order":"score_desc","k":3}"#,
        b"darm://ctx/00#bytes=1-2",
    ];
    for i in 0..10_000 {
        let len = (r.next() % 300) as usize;
        let mut b = r.bytes(len);
        if i % 2 == 0 {
            // mutate a valid-ish seed instead of pure noise
            let seed = seeds[(r.next() % 3) as usize];
            b = seed.to_vec();
            for _ in 0..3 {
                let at = (r.next() as usize) % b.len();
                b[at] = r.next() as u8;
            }
        }
        let _ = ContextPolicy::from_json(&b, node(1));
        let _ = QueryProfile::from_json(&b);
        if let Ok(s) = std::str::from_utf8(&b) {
            let _ = s.parse::<ContextRef>();
            let _ = find_refs(s, 16);
            let _ = parse_anchor(s);
            let _ = util::b64_decode(s, 1000);
        }
    }
}

#[test]
fn random_bytes_in_store_logs_never_panic() {
    let me = node(1);
    let mut r = Rng(42);
    for case in 0..60 {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = open_dir(dir.path(), 1, matrix_policy(&me)).unwrap();
            s.scribe_ingest(
                &Principal::Operator,
                &ns("shared"),
                draft("log seed", 1),
                me,
                1,
            )
            .unwrap();
        }
        for f in ["catalog.log", "audit.log"] {
            let p = dir.path().join(f);
            let mut raw = std::fs::read(&p).unwrap();
            match case % 3 {
                0 => raw = r.bytes(200),
                1 => {
                    let at = (r.next() as usize) % raw.len();
                    raw[at] ^= 1 << (r.next() % 8);
                }
                _ => raw.truncate((r.next() as usize) % raw.len()),
            }
            std::fs::write(&p, raw).unwrap();
        }
        let _ = open_dir(dir.path(), 1, matrix_policy(&me));
    }
}
