//! Acceptance test 2: deterministic concurrency, plus the throughput print.

mod common;
use common::*;
use darm_core::{Hash32, NodeId};
use darm_cortex::{AbuseLimits, Cortex, LearnParams};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const ORIGINS: u8 = 3;

fn script_for(thread: usize) -> Vec<(u8, darm_cortex::EdgeKey, darm_cortex::Cause)> {
    let mut s = Script::new(&format!("thread-{thread}"));
    (0..400)
        .map(|i| {
            let (e, c) = s.event(12);
            (((thread + i) % usize::from(ORIGINS)) as u8, e, c)
        })
        .collect()
}

fn ids() -> Vec<NodeId> {
    (0..ORIGINS).map(|i| identity(i).node_id()).collect()
}

fn fresh() -> Arc<Cortex> {
    let c = Arc::new(cortex(identity(99).node_id()));
    c.advance_epoch(0).expect("advance");
    c
}

fn run_sequential(threads: usize) -> (Hash32, Vec<u8>) {
    let c = fresh();
    let ids = ids();
    let rep = Rep::all(1000);
    for t in 0..threads {
        for (o, e, cause) in script_for(t) {
            let _ = c.observe(&obs(ids[usize::from(o)], e, cause), &rep);
        }
    }
    let (s, _) = c.advance_epoch(0).expect("advance");
    (s.root(), s.canonical_bytes())
}

fn run_threaded(threads: usize) -> (Hash32, Vec<u8>) {
    let c = fresh();
    let ids = Arc::new(ids());
    let pinned = c.snapshot().expect("snapshot");
    let before = pinned.canonical_bytes();
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let (pinned, before, stop) = (Arc::clone(&pinned), before.clone(), Arc::clone(&stop));
        let c = Arc::clone(&c);
        std::thread::spawn(move || {
            let mut checks = 0u32;
            while !stop.load(Ordering::Acquire) {
                assert_eq!(pinned.canonical_bytes(), before, "pinned snapshot changed");
                let latest = c.snapshot().expect("latest");
                assert_eq!(latest.epoch(), pinned.epoch());
                checks += 1;
            }
            checks
        })
    };
    let handles: Vec<_> = (0..threads)
        .map(|t| {
            let (c, ids) = (Arc::clone(&c), Arc::clone(&ids));
            std::thread::spawn(move || {
                let rep = Rep::all(1000);
                for (o, e, cause) in script_for(t) {
                    let _ = c.observe(&obs(ids[usize::from(o)], e, cause), &rep);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("writer");
    }
    stop.store(true, Ordering::Release);
    let checks = reader.join().expect("reader");
    assert!(checks > 0);
    assert_eq!(pinned.canonical_bytes(), before);
    let (s, _) = c.advance_epoch(0).expect("advance");
    (s.root(), s.canonical_bytes())
}

#[test]
fn threaded_equals_sequential_4_and_8_threads_20_reps() {
    for threads in [4usize, 8] {
        let (root, bytes) = run_sequential(threads);
        for rep in 0..20 {
            let (r, b) = run_threaded(threads);
            assert_eq!(r, root, "{threads} threads, repetition {rep}");
            assert_eq!(b, bytes);
        }
        println!("determinism: {threads} threads x 20 repetitions == sequential root");
    }
    // Make sure the script is not trivially empty.
    let c = fresh();
    let rep = Rep::all(1000);
    for (o, e, cause) in script_for(0) {
        let _ = c.observe(&obs(ids()[usize::from(o)], e, cause), &rep);
    }
    assert!(c.advance_epoch(0).expect("advance").0.edge_count() > 0);
}

#[test]
fn observe_throughput_print() {
    let ids = Arc::new(ids());
    let n_each = 20_000usize;
    for threads in [1usize, 8] {
        let abuse = AbuseLimits {
            per_origin_edges_per_epoch: 4096,
            ..AbuseLimits::default()
        };
        let c = Arc::new(
            Cortex::try_new(identity(99).node_id(), LearnParams::default(), abuse).expect("params"),
        );
        let start = std::time::Instant::now();
        let hs: Vec<_> = (0..threads)
            .map(|t| {
                let (c, ids) = (Arc::clone(&c), Arc::clone(&ids));
                std::thread::spawn(move || {
                    let rep = Rep::all(1000);
                    let mut s = Script::new(&format!("tp-{t}"));
                    for _ in 0..n_each {
                        let (e, cause) = s.event(200);
                        let _ = c.observe(&obs(ids[t % ids.len()], e, cause), &rep);
                    }
                })
            })
            .collect();
        for h in hs {
            h.join().expect("join");
        }
        let secs = start.elapsed().as_secs_f64();
        let total = threads * n_each;
        println!(
            "observe throughput (debug build, synthetic, not a benchmark): {threads} thread(s): {total} calls in {secs:.3}s = {:.0} calls/s",
            total as f64 / secs
        );
    }
}
