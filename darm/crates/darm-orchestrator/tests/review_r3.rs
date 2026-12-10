//! Regression tests from security review R3.

mod common;

use common::*;
use darm_orchestrator::*;
use serde_json::json;

/// A run that ends by a task failure while the retention cap forces an
/// eviction must not leave a stale run index behind (it used to panic with
/// an out-of-bounds index in `refresh`).
#[test]
fn eviction_during_failure_does_not_panic() {
    let limits = OrchLimits {
        retain_runs: 1,
        max_runs_active: 4,
        ..OrchLimits::default()
    };
    let mut o = orch_with(limits, Box::new(MemoryJournal::new()));
    let first = o
        .submit(operator(), plan(vec![llm("a", &[])]), 1, 0)
        .unwrap();
    o.cancel(first, 1).unwrap();
    for n in 2..8u64 {
        let run = o
            .submit(operator(), plan(vec![llm("a", &[])]), n, 0)
            .unwrap();
        let effects = o.poll(1);
        assert_eq!(effects.len(), 1);
        o.complete(run, &tid("a"), 1, fail(FailKind::Invalid), 2)
            .unwrap();
        // The failed run is reported (or already evicted), never a panic.
        if let Some(status) = o.status(&run) {
            assert!(matches!(status.state, RunState::Failed(_)));
        }
    }
    assert!(o.list(100).len() <= 3);
}

/// Same hazard through a denied approval and through `poll` over several runs.
#[test]
fn eviction_during_poll_and_denied_approval_does_not_panic() {
    let limits = OrchLimits {
        retain_runs: 1,
        max_runs_active: 8,
        ..OrchLimits::default()
    };
    let mut o = orch_with(limits, Box::new(MemoryJournal::new()));
    for n in 1..6u64 {
        let run = o
            .submit(
                operator(),
                plan(vec![tool("t", "darm_context_put", &[])]),
                n,
                0,
            )
            .unwrap();
        let _ = o.poll(1);
        o.approve(run, &tid("t"), false, 2).unwrap();
    }
    let _ = o.poll(3);
}

/// Plan authors cannot declare a non-idempotent effect tool idempotent.
#[test]
fn a_plan_cannot_mark_memory_store_idempotent() {
    let journal = SharedJournal::default();
    let mut t = tool("m", "darm_memory_store", &[]);
    t.kind = TaskKind::Tool {
        name: "darm_memory_store".into(),
        args: json!({}),
        idempotent: true,
    };
    let mut grants = plan_grants();
    grants.push(Capability::Tool {
        name: "darm_memory_store".into(),
    });
    let mut p = plan(vec![t]);
    p.grants = grants;
    let mut o = Orchestrator::new(
        OrchLimits::default(),
        Box::new(DefaultPolicy::conservative()),
        Grants::new(plan_grants().into_iter().chain([Capability::Tool {
            name: "darm_memory_store".into(),
        }])),
        Budget::default(),
        Box::new(journal.clone()),
    );
    let run = o.submit(operator(), p, 1, 0).unwrap();
    assert!(matches!(o.poll(0)[0], Effect::AwaitApproval { .. }));
    o.approve(run, &tid("m"), true, 1).unwrap();
    // The process dies with the store in flight: it must fail, not re-run.
    drop(o);
    let mut again = Orchestrator::new(
        OrchLimits::default(),
        Box::new(DefaultPolicy::conservative()),
        Grants::new(plan_grants().into_iter().chain([Capability::Tool {
            name: "darm_memory_store".into(),
        }])),
        Budget::default(),
        Box::new(journal),
    );
    again.recover(10).unwrap();
    assert!(matches!(task_state(&again, run, "m"), TaskState::Failed(_)));
}

#[test]
fn grants_cannot_name_the_reserved_namespace_or_match_odd_strings() {
    for bad in [
        "_ctx", "_ctx.*", "_ctx.a.*", "UPPER", "a b", "a/*", "*", ".*", "a..*",
    ] {
        assert!(
            !Capability::ReadNs { ns: bad.into() }.is_valid(),
            "{bad:?} must not be a valid grant"
        );
    }
    let g = Grants::new([
        Capability::ReadNs {
            ns: "orch.*".into(),
        },
        Capability::WriteNs { ns: "notes".into() },
    ]);
    for ns in [
        "_ctx",
        "_ctx.x",
        "orch.X",
        "orch. x",
        "orch.\u{0}",
        "orch./../x",
        "orch.",
        "orch",
        &"orch.".repeat(20),
    ] {
        assert!(!g.allows(&Action::ReadNs(ns)), "{ns:?}");
    }
    assert!(g.allows(&Action::ReadNs("orch.run1")));
    assert!(!g.allows(&Action::WriteNs("notes.sub")));
    assert!(g.allows(&Action::WriteNs("notes")));
}

#[test]
fn a_journal_naming_an_unknown_owner_is_refused() {
    let mut journal = MemoryJournal::new();
    let p = plan(vec![llm("a", &[])]);
    journal
        .append(&JournalEvent::Submitted {
            run: "00".repeat(32),
            owner: "root".into(),
            nonce: 1,
            at_ms: 0,
            plan: Box::new(p),
        })
        .unwrap();
    let mut o = orch_with(OrchLimits::default(), Box::new(journal));
    assert!(matches!(o.recover(1), Err(OrchError::Journal(_))));
    assert!(
        o.list(10).is_empty(),
        "a failed replay leaves nothing behind"
    );
}

#[test]
fn only_known_repeatable_tools_are_believed_idempotent() {
    assert!(tool_may_repeat("darm_context_put"));
    assert!(tool_may_repeat("darm_context_resolve"));
    for name in [
        "darm_memory_store",
        "darm_context_anchor",
        "darm_compute_plan",
        "darm_context_ingest",
        "shell_exec",
    ] {
        assert!(!tool_may_repeat(name), "{name}");
    }
}
