//! Orchestrator contract tests (architecture F.3 as amended by PLAN.md).

mod common;

use common::*;
use darm_orchestrator::*;
use serde_json::json;

fn start(o: &mut Orchestrator, p: Plan) -> RunId {
    o.submit(operator(), p, 1, 0).unwrap()
}

// ---- plan validation -------------------------------------------------

#[test]
fn validation_rejects_cycles_unknown_deps_duplicates_and_limits() {
    let limits = OrchLimits::default();
    let cyc = plan(vec![llm("a", &["b"]), llm("b", &["a"])]);
    assert_eq!(cyc.validate(&limits), Err(OrchError::Cycle));
    let self_dep = plan(vec![llm("a", &["a"])]);
    assert!(self_dep.validate(&limits).is_err());
    let unknown = plan(vec![llm("a", &["zzz"])]);
    assert!(matches!(
        unknown.validate(&limits),
        Err(OrchError::InvalidPlan(_))
    ));
    let dup = plan(vec![llm("a", &[]), llm("a", &[])]);
    assert!(dup.validate(&limits).is_err());
    assert!(plan(vec![]).validate(&limits).is_err());

    let many: Vec<TaskSpec> = (0..65).map(|i| llm(&format!("t{i}"), &[])).collect();
    assert_eq!(
        plan(many).validate(&limits),
        Err(OrchError::LimitExceeded("tasks per plan"))
    );

    // Depth: a chain of 17 exceeds the default 16.
    let chain: Vec<TaskSpec> = (0..17)
        .map(|i| {
            let deps = if i == 0 {
                vec![]
            } else {
                vec![format!("t{}", i - 1)]
            };
            let deps: Vec<&str> = deps.iter().map(String::as_str).collect();
            llm(&format!("t{i}"), &deps)
        })
        .collect();
    assert_eq!(
        plan(chain).validate(&limits),
        Err(OrchError::LimitExceeded("dependency depth"))
    );

    // Fan-in above max_deps.
    let mut fan: Vec<TaskSpec> = (0..17).map(|i| llm(&format!("d{i}"), &[])).collect();
    let deps: Vec<String> = (0..17).map(|i| format!("d{i}")).collect();
    let deps: Vec<&str> = deps.iter().map(String::as_str).collect();
    fan.push(llm("sink", &deps));
    assert_eq!(
        plan(fan).validate(&limits),
        Err(OrchError::LimitExceeded("dependencies per task"))
    );
}

#[test]
fn validation_checks_per_kind_bounds() {
    let limits = OrchLimits::default();
    let mut bad_tool = tool("a", "rm -rf /", &[]);
    assert!(plan(vec![bad_tool.clone()]).validate(&limits).is_err());
    bad_tool.kind = TaskKind::Tool {
        name: "darm_context_put".into(),
        args: json!({"x": "a".repeat(20_000)}),
        idempotent: false,
    };
    assert_eq!(
        plan(vec![bad_tool]).validate(&limits),
        Err(OrchError::LimitExceeded("tool args bytes"))
    );
    let mut zero = llm("a", &[]);
    zero.retry = Some(RetryPolicy {
        max_attempts: 6,
        base_ms: 1,
        cap_ms: 10,
    });
    assert!(plan(vec![zero]).validate(&limits).is_err());
    let recall = TaskSpec {
        kind: TaskKind::Recall {
            question: "q".into(),
            namespace: "notes".into(),
            max_iterations: 33,
            route: RouteHint::default(),
        },
        ..llm("r", &[])
    };
    assert!(plan(vec![recall]).validate(&limits).is_err());
    let mut named = plan(vec![llm("a", &[])]);
    named.namespace = Some("_ctx".into());
    assert!(named.validate(&limits).is_err());
}

#[test]
fn plan_id_is_stable_across_json_key_order() {
    let a = r#"{"name":"p","tasks":[{"id":"a","kind":{"kind":"tool","name":"darm_context_resolve","args":{"x":1,"y":{"b":2,"a":3}}}}],"grants":[{"cap":"tool","name":"darm_context_resolve"}]}"#;
    let b = r#"{"grants":[{"name":"darm_context_resolve","cap":"tool"}],"tasks":[{"kind":{"args":{"y":{"a":3,"b":2},"x":1},"name":"darm_context_resolve","kind":"tool"},"id":"a"}],"name":"p"}"#;
    let pa: Plan = serde_json::from_str(a).unwrap();
    let pb: Plan = serde_json::from_str(b).unwrap();
    assert_eq!(pa.id(), pb.id());
    let mut changed = pa.clone();
    changed.name = "q".into();
    assert_ne!(pa.id(), changed.id());
}

#[test]
fn topo_order_is_dependency_respecting_and_deterministic() {
    let p = plan(vec![llm("c", &["a", "b"]), llm("b", &["a"]), llm("a", &[])]);
    let order: Vec<String> = p
        .topo_order()
        .unwrap()
        .iter()
        .map(|t| t.as_str().to_string())
        .collect();
    assert_eq!(order, ["a", "b", "c"]);
}

// ---- execution order, retries ---------------------------------------

#[test]
fn a_task_never_starts_before_its_dependencies_succeed() {
    let mut o = orch();
    let run = start(
        &mut o,
        plan(vec![
            llm("a", &[]),
            llm("b", &["a"]),
            llm("c", &["a"]),
            llm("d", &["b", "c"]),
        ]),
    );
    let first = o.poll(0);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].task().as_str(), "a");
    assert!(o.poll(1).is_empty());
    let next = o.complete(run, &tid("a"), 1, ok_output("a"), 2).unwrap();
    let names: Vec<&str> = next.iter().map(|e| e.task().as_str()).collect();
    assert_eq!(names, ["b", "c"]);
    assert_eq!(task_state(&o, run, "d"), TaskState::Pending);
    o.complete(run, &tid("b"), 1, ok_output("b"), 3).unwrap();
    assert_eq!(task_state(&o, run, "d"), TaskState::Pending);
    let last = o.complete(run, &tid("c"), 1, ok_output("c"), 4).unwrap();
    assert_eq!(last.len(), 1);
    o.complete(run, &tid("d"), 1, ok_output("d"), 5).unwrap();
    assert_eq!(o.status(&run).unwrap().state, RunState::Succeeded);
}

#[test]
fn retry_delays_follow_backoff_and_stop_at_max_attempts() {
    let mut o = orch();
    let mut t = llm("a", &[]);
    t.retry = Some(RetryPolicy {
        max_attempts: 3,
        base_ms: 100,
        cap_ms: 10_000,
    });
    let run = start(&mut o, plan(vec![t]));
    let mut now = 0u64;
    let mut delays = Vec::new();
    for attempt in 1..=3u8 {
        let effects = o.poll(now);
        assert_eq!(effects.len(), 1, "attempt {attempt}");
        assert_eq!(attempt_of(&effects[0]), attempt);
        o.complete(run, &tid("a"), attempt, fail(FailKind::Transport), now)
            .unwrap();
        match task_state(&o, run, "a") {
            TaskState::RetryAt(due) => {
                assert!(o.poll(due - 1).is_empty(), "not due yet");
                delays.push(due - now);
                now = due;
            }
            TaskState::Failed(_) => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(delays.len(), 2, "two retries then final failure");
    // base 100: attempt 1 -> 100 + jitter(<100); attempt 2 -> 200 + jitter(<100).
    assert!((100..200).contains(&delays[0]), "{delays:?}");
    assert!((200..300).contains(&delays[1]), "{delays:?}");
    assert!(matches!(task_state(&o, run, "a"), TaskState::Failed(_)));
    assert!(matches!(o.status(&run).unwrap().state, RunState::Failed(_)));
}

#[test]
fn jitter_is_deterministic_from_the_hash() {
    let run = RunId(darm_core::Hash32::digest("t", b"r"));
    let policy = RetryPolicy {
        max_attempts: 5,
        base_ms: 1000,
        cap_ms: 60_000,
    };
    let a = backoff(&run, "x", 2, &policy);
    assert_eq!(a, backoff(&run, "x", 2, &policy));
    assert!((2000..3000).contains(&a));
    let capped = RetryPolicy {
        max_attempts: 5,
        base_ms: 1000,
        cap_ms: 1500,
    };
    assert_eq!(backoff(&run, "x", 5, &capped), 1500);
}

fn backoff(run: &RunId, task: &str, attempt: u8, policy: &RetryPolicy) -> u64 {
    darm_orchestrator::backoff_ms(run, &tid(task), attempt, policy)
}

#[test]
fn policy_denied_invalid_and_cancelled_are_never_retried() {
    for kind in [
        FailKind::PolicyDenied,
        FailKind::Invalid,
        FailKind::Cancelled,
    ] {
        let mut o = orch();
        let mut t = llm("a", &[]);
        t.retry = Some(RetryPolicy {
            max_attempts: 5,
            base_ms: 10,
            cap_ms: 100,
        });
        let run = start(&mut o, plan(vec![t]));
        o.poll(0);
        o.complete(run, &tid("a"), 1, fail(kind), 1).unwrap();
        assert!(
            matches!(task_state(&o, run, "a"), TaskState::Failed(_)),
            "{kind:?}"
        );
    }
}

#[test]
fn side_effecting_tools_are_retried_only_when_busy() {
    for (kind, retried) in [
        (FailKind::Busy, true),
        (FailKind::Timeout, false),
        (FailKind::Transport, false),
    ] {
        let mut o = orch();
        let mut t = tool("a", "darm_context_resolve", &[]);
        t.retry = Some(RetryPolicy {
            max_attempts: 3,
            base_ms: 10,
            cap_ms: 100,
        });
        let mut p = plan(vec![t]);
        p.tasks[0].kind = TaskKind::Tool {
            name: "darm_context_resolve".into(),
            args: json!({}),
            idempotent: false,
        };
        let run = start(&mut o, p);
        o.poll(0);
        o.complete(run, &tid("a"), 1, fail(kind), 1).unwrap();
        let is_retry = matches!(task_state(&o, run, "a"), TaskState::RetryAt(_));
        assert_eq!(is_retry, retried, "{kind:?}");
    }
}

#[test]
fn on_fail_modes() {
    // SkipDependents: dependents skipped, run still succeeds.
    let mut a = llm("a", &[]);
    a.on_fail = Some(OnFail::SkipDependents);
    let mut o = orch();
    let run = start(&mut o, plan(vec![a, llm("b", &["a"]), llm("c", &[])]));
    let effects = o.poll(0);
    assert_eq!(effects.len(), 2);
    o.complete(run, &tid("a"), 1, fail(FailKind::Invalid), 1)
        .unwrap();
    o.complete(run, &tid("c"), 1, ok_output("c"), 2).unwrap();
    assert_eq!(task_state(&o, run, "b"), TaskState::Skipped);
    assert_eq!(o.status(&run).unwrap().state, RunState::Succeeded);

    // Continue: dependents still run.
    let mut a = llm("a", &[]);
    a.on_fail = Some(OnFail::Continue);
    let mut o = orch();
    let run = start(&mut o, plan(vec![a, llm("b", &["a"])]));
    o.poll(0);
    let next = o
        .complete(run, &tid("a"), 1, fail(FailKind::Invalid), 1)
        .unwrap();
    assert_eq!(next.len(), 1);

    // FailRun (default): everything else is cancelled.
    let mut o = orch();
    let run = start(&mut o, plan(vec![llm("a", &[]), llm("b", &[])]));
    o.poll(0);
    o.complete(run, &tid("a"), 1, fail(FailKind::Invalid), 1)
        .unwrap();
    assert_eq!(task_state(&o, run, "b"), TaskState::Cancelled);
    assert!(matches!(o.status(&run).unwrap().state, RunState::Failed(_)));
    assert!(
        o.complete(run, &tid("b"), 1, ok_output("b"), 2)
            .unwrap()
            .is_empty()
    );
}

// ---- budgets ----------------------------------------------------------

#[test]
fn budget_is_reserved_before_the_effect_and_exhaustion_fails_closed() {
    let mut p = plan(vec![llm("a", &[]), llm("b", &[])]);
    p.budget = Some(Budget {
        max_llm_calls: 1,
        ..Budget::default()
    });
    let mut o = orch();
    let run = start(&mut o, p);
    let effects = o.poll(0);
    // Only one effect fits the reservation; the other fails closed BEFORE emission.
    assert_eq!(effects.len(), 1, "{effects:?}");
    let status = o.status(&run).unwrap();
    assert!(matches!(status.state, RunState::Failed(ref why) if why.contains("failed")));
    let failed = status
        .tasks
        .iter()
        .filter(|t| matches!(t.state, TaskState::Failed(_)))
        .count();
    assert_eq!(failed, 1);
    assert_eq!(
        status.usage.llm_calls, 0,
        "nothing was spent yet, only reserved"
    );
}

#[test]
fn budget_exceeded_is_not_retried_and_wall_clock_fails_the_run() {
    let mut t = llm("a", &[]);
    t.retry = Some(RetryPolicy {
        max_attempts: 5,
        base_ms: 10,
        cap_ms: 100,
    });
    let mut p = plan(vec![t]);
    p.budget = Some(Budget {
        max_prompt_tokens: 100,
        ..Budget::default()
    });
    let mut o = orch();
    let run = start(&mut o, p);
    assert!(
        o.poll(0).is_empty(),
        "worst-case prompt reserve exceeds 100 tokens"
    );
    assert!(matches!(task_state(&o, run, "a"), TaskState::Failed(_)));

    let mut p = plan(vec![llm("a", &[])]);
    p.budget = Some(Budget {
        max_wall_ms: 1_000,
        ..Budget::default()
    });
    let mut o = orch();
    let run = start(&mut o, p);
    let first = o.poll(0);
    assert_eq!(first.len(), 1);
    assert!(o.poll(1_001).is_empty());
    match o.status(&run).unwrap().state {
        RunState::Failed(why) => assert!(why.contains("wall"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn plan_budget_cannot_exceed_the_operator_ceiling() {
    let ceiling = Budget {
        max_llm_calls: 1,
        ..Budget::default()
    };
    let mut o = Orchestrator::new(
        OrchLimits::default(),
        Box::new(DefaultPolicy::conservative()),
        operator_grants(),
        ceiling,
        Box::new(MemoryJournal::new()),
    );
    let mut p = plan(vec![llm("a", &[]), llm("b", &[])]);
    p.budget = Some(Budget {
        max_llm_calls: 200,
        ..Budget::default()
    });
    o.submit(operator(), p, 1, 0).unwrap();
    assert_eq!(o.poll(0).len(), 1, "clamped to the ceiling of 1 call");
}

#[test]
fn settled_cost_counts_and_overrun_blocks_the_next_reservation() {
    let mut p = plan(vec![llm("a", &[]), llm("b", &["a"])]);
    p.budget = Some(Budget {
        max_completion_tokens: 300,
        ..Budget::default()
    });
    let mut o = orch();
    let run = start(&mut o, p);
    o.poll(0);
    let big = EffectResult::Output {
        output: cref("a"),
        summary: "s".into(),
        cost: Cost {
            llm_calls: 1,
            completion_tokens: 290,
            ..Cost::default()
        },
    };
    let next = o.complete(run, &tid("a"), 1, big, 1).unwrap();
    assert!(next.is_empty(), "290 used + 256 reserved > 300");
    assert!(matches!(task_state(&o, run, "b"), TaskState::Failed(_)));
    assert_eq!(o.status(&run).unwrap().usage.completion_tokens, 290);
}

// ---- policy, grants, approvals ---------------------------------------

#[test]
fn submit_denies_grants_the_operator_does_not_hold() {
    let mut o = orch();
    let mut p = plan(vec![llm("a", &[])]);
    p.grants.push(Capability::Tool {
        name: "darm_memory_store".into(),
    });
    assert!(matches!(
        o.submit(operator(), p, 1, 0),
        Err(OrchError::Denied(_))
    ));
    let mut p = plan(vec![llm("a", &[])]);
    p.grants.push(Capability::WriteNs { ns: "notes".into() });
    assert!(matches!(
        o.submit(operator(), p, 1, 0),
        Err(OrchError::Denied(_))
    ));
    // A task cannot ask for more than its run.
    let mut t = llm("a", &[]);
    t.grants = Some(vec![Capability::ReadNs { ns: "notes".into() }]);
    let mut p = plan(vec![t]);
    p.grants = plan_grants();
    assert!(matches!(
        o.submit(operator(), p, 1, 0),
        Err(OrchError::Denied(_))
    ));
}

#[test]
fn only_operator_or_api_may_submit() {
    let mut o = orch();
    let agent = darm_context::Principal::Agent {
        run: darm_core::Hash32::ZERO,
        task: "t".into(),
        read: vec![],
        write: vec![],
    };
    assert!(matches!(
        o.submit(agent, plan(vec![llm("a", &[])]), 1, 0),
        Err(OrchError::Denied(_))
    ));
    let api = darm_context::Principal::Api { allowed: vec![] };
    assert!(o.submit(api, plan(vec![llm("a", &[])]), 1, 0).is_ok());
}

#[test]
fn an_empty_plan_grant_set_means_no_authority() {
    let mut o = orch();
    let mut p = plan(vec![llm("a", &[])]);
    p.grants.clear();
    let run = start(&mut o, p);
    assert!(o.poll(0).is_empty(), "no WriteNs / Model grant");
    assert!(matches!(task_state(&o, run, "a"), TaskState::Failed(_)));
}

#[test]
fn unknown_and_ungranted_tools_are_denied_and_never_retried() {
    for name in ["darm_shell_exec", "darm_memory_search", "darm_orch_run"] {
        let mut o = orch();
        let mut t = tool("a", name, &[]);
        t.retry = Some(RetryPolicy {
            max_attempts: 3,
            base_ms: 10,
            cap_ms: 100,
        });
        let run = start(&mut o, plan(vec![t]));
        assert!(o.poll(0).is_empty(), "{name}");
        match task_state(&o, run, "a") {
            TaskState::Failed(why) => assert!(why.contains("tool"), "{why}"),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn effects_carry_only_the_tasks_own_grants() {
    let mut t = llm("a", &[]);
    t.grants = Some(vec![
        Capability::WriteNs {
            ns: "orch.only".into(),
        },
        Capability::Model {
            prefix: "qwen".into(),
        },
    ]);
    let mut p = plan(vec![t]);
    p.namespace = Some("orch.only".into());
    let mut o = orch();
    start(&mut o, p);
    match &o.poll(0)[0] {
        Effect::Infer { subject, .. } => {
            let caps: Vec<_> = subject.grants.capabilities().collect();
            assert_eq!(caps.len(), 2);
            assert!(!subject.grants.allows(&Action::ReadNs("orch.other")));
        }
        other => panic!("{other:?}"),
    }
}

fn effect_tool_plan() -> Plan {
    let mut p = plan(vec![tool("a", "darm_context_put", &[]), llm("b", &["a"])]);
    p.tasks[0].kind = TaskKind::Tool {
        name: "darm_context_put".into(),
        args: json!({"namespace": "orch.x", "content": "hi"}),
        idempotent: false,
    };
    p
}

#[test]
fn side_effect_tools_park_for_approval_and_run_once_approved() {
    let mut o = orch();
    let run = start(&mut o, effect_tool_plan());
    let effects = o.poll(0);
    assert!(matches!(effects.as_slice(), [Effect::AwaitApproval { .. }]));
    assert_eq!(task_state(&o, run, "a"), TaskState::AwaitingApproval);
    assert_eq!(o.status(&run).unwrap().state, RunState::AwaitingApproval);
    // Polling again does not re-emit or run it.
    assert!(o.poll(10).is_empty());
    let released = o.approve(run, &tid("a"), true, 20).unwrap();
    assert!(matches!(released.as_slice(), [Effect::CallTool { .. }]));
    // Approving twice is a bad-state error.
    assert!(o.approve(run, &tid("a"), true, 21).is_err());
}

#[test]
fn approval_can_be_denied_and_expires() {
    let mut o = orch();
    let run = start(&mut o, effect_tool_plan());
    o.poll(0);
    o.approve(run, &tid("a"), false, 5).unwrap();
    assert!(matches!(task_state(&o, run, "a"), TaskState::Failed(_)));

    let limits = OrchLimits {
        approval_ttl_ms: 1_000,
        ..OrchLimits::default()
    };
    let mut o = orch_with(limits, Box::new(MemoryJournal::new()));
    let run = start(&mut o, effect_tool_plan());
    o.poll(0);
    assert!(o.poll(999).is_empty());
    assert!(o.poll(1_000).is_empty());
    match task_state(&o, run, "a") {
        TaskState::Failed(why) => assert!(why.contains("expired"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(o.approve(run, &tid("a"), true, 1_001).is_err());
}

#[test]
fn approval_tasks_gate_and_complete_on_approve() {
    let gate = TaskSpec {
        kind: TaskKind::Approval {
            message: "ok to proceed?".into(),
        },
        ..llm("gate", &[])
    };
    let mut o = orch();
    let run = start(&mut o, plan(vec![gate, llm("b", &["gate"])]));
    match &o.poll(0)[..] {
        [Effect::AwaitApproval { message, .. }] => assert_eq!(message, "ok to proceed?"),
        other => panic!("{other:?}"),
    }
    let next = o.approve(run, &tid("gate"), true, 1).unwrap();
    assert!(matches!(next.as_slice(), [Effect::Infer { .. }]));
}

// ---- cancel, queue, retention ----------------------------------------

#[test]
fn cancel_makes_later_completes_no_ops() {
    let mut o = orch();
    let run = start(&mut o, plan(vec![llm("a", &[]), llm("b", &["a"])]));
    o.poll(0);
    o.cancel(run, 1).unwrap();
    assert_eq!(o.status(&run).unwrap().state, RunState::Cancelled);
    let after = o.complete(run, &tid("a"), 1, ok_output("a"), 2).unwrap();
    assert!(after.is_empty());
    assert_eq!(task_state(&o, run, "a"), TaskState::Cancelled);
    assert!(o.poll(3).is_empty());
    o.cancel(run, 4).unwrap();
    assert!(matches!(
        o.cancel(RunId(darm_core::Hash32::ZERO), 5),
        Err(OrchError::UnknownRun)
    ));
}

#[test]
fn stale_and_mismatched_completions_are_ignored() {
    let mut o = orch();
    let run = start(&mut o, plan(vec![llm("a", &[])]));
    o.poll(0);
    assert!(
        o.complete(run, &tid("a"), 7, ok_output("a"), 1)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        task_state(&o, run, "a"),
        TaskState::InFlight { attempt: 1 }
    ));
    assert!(matches!(
        o.complete(run, &tid("nope"), 1, ok_output("a"), 1),
        Err(OrchError::UnknownTask)
    ));
}

#[test]
fn concurrency_queue_and_busy_limits() {
    let limits = OrchLimits {
        max_runs_active: 1,
        max_pending: 1,
        ..OrchLimits::default()
    };
    let mut o = orch_with(limits, Box::new(MemoryJournal::new()));
    let r1 = o
        .submit(operator(), plan(vec![llm("a", &[])]), 1, 0)
        .unwrap();
    let r2 = o
        .submit(operator(), plan(vec![llm("a", &[])]), 2, 0)
        .unwrap();
    assert_eq!(o.status(&r2).unwrap().state, RunState::Queued);
    assert!(matches!(
        o.submit(operator(), plan(vec![llm("a", &[])]), 3, 0),
        Err(OrchError::Busy)
    ));
    assert!(matches!(
        o.submit(operator(), plan(vec![llm("a", &[])]), 1, 0),
        Err(OrchError::BadState(_))
    ));
    let effects = o.poll(0);
    assert_eq!(effects.len(), 1);
    o.complete(r1, &tid("a"), 1, ok_output("a"), 1).unwrap();
    assert_eq!(o.status(&r2).unwrap().state, RunState::Running);
    assert_eq!(o.poll(2).len(), 1);
}

#[test]
fn inflight_per_run_is_bounded_and_finished_runs_are_evicted() {
    let limits = OrchLimits {
        max_inflight_per_run: 2,
        retain_runs: 2,
        ..OrchLimits::default()
    };
    let mut o = orch_with(limits, Box::new(MemoryJournal::new()));
    let tasks: Vec<TaskSpec> = (0..5).map(|i| llm(&format!("t{i}"), &[])).collect();
    let run = start(&mut o, plan(tasks));
    assert_eq!(o.poll(0).len(), 2);
    o.cancel(run, 1).unwrap();
    for n in 2..6u64 {
        let r = o
            .submit(operator(), plan(vec![llm("a", &[])]), n, 0)
            .unwrap();
        o.cancel(r, 1).unwrap();
    }
    assert!(o.list(100).len() <= 3);
    assert!(o.status(&run).is_none(), "oldest finished run evicted");
}

// ---- journal replay ---------------------------------------------------

#[test]
fn replay_reproduces_state_and_requeues_idempotent_attempts() {
    let journal = SharedJournal::default();
    let mut idem = tool("idem", "darm_context_resolve", &[]);
    idem.kind = TaskKind::Tool {
        name: "darm_context_resolve".into(),
        args: json!({}),
        idempotent: true,
    };
    let mut plain = tool("plain", "darm_context_resolve", &[]);
    plain.on_fail = Some(OnFail::Continue);
    let p = plan(vec![
        llm("a", &[]),
        idem,
        plain,
        llm("z", &["a", "idem", "plain"]),
    ]);

    let mut o = orch_with(OrchLimits::default(), Box::new(journal.clone()));
    let run = start(&mut o, p);
    let effects = o.poll(0);
    assert_eq!(effects.len(), 3);
    o.complete(run, &tid("a"), 1, ok_output("a"), 1).unwrap();
    // "idem" and "plain" are in flight when the process dies.
    drop(o);

    let mut again = orch_with(OrchLimits::default(), Box::new(journal.clone()));
    let interrupted = again.recover(100).unwrap();
    assert_eq!(interrupted, 2);
    assert_eq!(task_state(&again, run, "a"), TaskState::Succeeded);
    assert_eq!(again.status(&run).unwrap().usage.llm_calls, 1);
    // The idempotent tool is re-queued, the plain side-effecting tool failed.
    assert!(matches!(
        task_state(&again, run, "idem"),
        TaskState::RetryAt(_) | TaskState::Ready
    ));
    assert!(matches!(
        task_state(&again, run, "plain"),
        TaskState::Failed(_)
    ));
    assert_eq!(again.status(&run).unwrap().state, RunState::Running);
    // The re-queued attempt is attempt 2 and comes out on the next poll.
    let effects = again.poll(100);
    assert_eq!(effects.len(), 1);
    assert_eq!(attempt_of(&effects[0]), 2);
}

#[test]
fn replay_requeues_when_the_failing_task_continues() {
    let journal = SharedJournal::default();
    let mut idem = tool("idem", "darm_context_resolve", &[]);
    idem.kind = TaskKind::Tool {
        name: "darm_context_resolve".into(),
        args: json!({}),
        idempotent: true,
    };
    let mut o = orch_with(OrchLimits::default(), Box::new(journal.clone()));
    let run = start(&mut o, plan(vec![idem, llm("b", &[])]));
    o.poll(0);
    drop(o);
    let mut again = orch_with(OrchLimits::default(), Box::new(journal.clone()));
    assert_eq!(again.recover(50).unwrap(), 2);
    // Both are idempotent: both come back as attempt 2.
    let effects = again.poll(50);
    assert_eq!(effects.len(), 2);
    assert!(effects.iter().all(|e| attempt_of(e) == 2));
    // A second crash and recovery keeps counting attempts, then gives up.
    drop(again);
    let mut third = orch_with(OrchLimits::default(), Box::new(journal.clone()));
    assert_eq!(third.recover(60).unwrap(), 2);
    assert_eq!(third.poll(60).len(), 2);
    assert!(
        third
            .status(&run)
            .unwrap()
            .tasks
            .iter()
            .all(|t| t.attempts == 3)
    );
}

#[test]
fn replay_restores_cancel_approval_and_outputs() {
    let journal = SharedJournal::default();
    let mut o = orch_with(OrchLimits::default(), Box::new(journal.clone()));
    let run = start(&mut o, effect_tool_plan());
    o.poll(0);
    o.approve(run, &tid("a"), true, 1).unwrap();
    let r2 = o
        .submit(operator(), plan(vec![llm("a", &[])]), 9, 0)
        .unwrap();
    o.poll(2);
    o.complete(r2, &tid("a"), 1, ok_output("a"), 3).unwrap();
    let r3 = o
        .submit(operator(), plan(vec![llm("a", &[])]), 10, 0)
        .unwrap();
    o.cancel(r3, 4).unwrap();
    drop(o);
    let mut again = orch_with(OrchLimits::default(), Box::new(journal));
    again.recover(10).unwrap();
    assert_eq!(again.status(&r2).unwrap().state, RunState::Succeeded);
    assert_eq!(again.status(&r3).unwrap().state, RunState::Cancelled);
    let status = again.status(&r2).unwrap();
    assert_eq!(status.tasks[0].output, Some(cref("a")));
    assert_eq!(status.tasks[0].summary.as_deref(), Some("done a"));
    // The approved tool call was in flight: not idempotent, so it failed.
    assert!(matches!(task_state(&again, run, "a"), TaskState::Failed(_)));
    // Recovering twice into a non-empty orchestrator is refused.
    assert!(matches!(again.recover(11), Err(OrchError::BadState(_))));
}

#[test]
fn a_corrupt_journal_fails_closed() {
    let journal = SharedJournal::default();
    {
        let mut j = journal.clone();
        j.append(&JournalEvent::Cancelled {
            run: "zz".into(),
            at_ms: 0,
        })
        .unwrap();
    }
    let mut o = orch_with(OrchLimits::default(), Box::new(journal));
    assert!(matches!(o.recover(0), Err(OrchError::Journal(_))));
    assert!(o.list(10).is_empty());
}

#[test]
fn file_journal_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("orch-journal.log");
    let mut o = orch_with(
        OrchLimits::default(),
        Box::new(FileJournal::open(path.clone()).unwrap()),
    );
    let run = start(&mut o, plan(vec![llm("a", &[]), llm("b", &["a"])]));
    o.poll(0);
    o.complete(run, &tid("a"), 1, ok_output("a"), 1).unwrap();
    drop(o);
    let mut again = orch_with(
        OrchLimits::default(),
        Box::new(FileJournal::open(path).unwrap()),
    );
    assert_eq!(again.recover(5).unwrap(), 1, "b was in flight");
    assert_eq!(task_state(&again, run, "a"), TaskState::Succeeded);
    assert_eq!(again.poll(5).len(), 1);
}

// ---- supervisor sub-plans ---------------------------------------------

fn supervisor_plan() -> Plan {
    let sup = TaskSpec {
        kind: TaskKind::Plan {
            prompt: PromptSpec {
                template: cref("t"),
                inputs: vec![],
            },
            route: RouteHint::default(),
            max_new_tasks: 4,
        },
        ..llm("sup", &[])
    };
    plan(vec![sup, llm("after", &["sup"])])
}

fn sub_plan_json(tasks: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"tasks": tasks})).unwrap()
}

fn llm_json(id: &str, deps: &[&str]) -> serde_json::Value {
    serde_json::to_value(llm(id, deps)).unwrap()
}

#[test]
fn a_valid_sub_plan_is_spliced_and_gates_the_dependents() {
    let mut o = orch();
    let run = start(&mut o, supervisor_plan());
    o.poll(0);
    let json = sub_plan_json(json!([llm_json("w1", &[]), llm_json("w2", &["w1"])]));
    let next = o
        .complete_plan(run, &tid("sup"), 1, &json, Cost::default(), 1)
        .unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].task().as_str(), "w1");
    assert_eq!(task_state(&o, run, "sup"), TaskState::Succeeded);
    assert_eq!(task_state(&o, run, "after"), TaskState::Pending);
    o.complete(run, &tid("w1"), 1, ok_output("w1"), 2).unwrap();
    assert_eq!(
        task_state(&o, run, "after"),
        TaskState::Pending,
        "w2 still open"
    );
    let last = o.complete(run, &tid("w2"), 1, ok_output("w2"), 3).unwrap();
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].task().as_str(), "after");
}

#[test]
fn a_sub_plan_cannot_widen_authority_and_is_rejected_whole() {
    let mut o = orch();
    let run = start(&mut o, supervisor_plan());
    o.poll(0);
    let mut greedy = llm("w2", &[]);
    greedy.grants = Some(vec![Capability::ReadNs { ns: "notes".into() }]);
    let json = sub_plan_json(json!([
        llm_json("w1", &[]),
        serde_json::to_value(greedy).unwrap()
    ]));
    let err = o.complete_plan(run, &tid("sup"), 1, &json, Cost::default(), 1);
    assert!(matches!(err, Err(OrchError::Denied(_))), "{err:?}");
    let status = o.status(&run).unwrap();
    assert_eq!(status.tasks.len(), 2, "nothing was added");
    assert!(matches!(task_state(&o, run, "sup"), TaskState::Failed(_)));
}

#[test]
fn sub_plans_are_strict_and_bounded() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("unknown field", br#"{"tasks":[],"extra":1}"#.to_vec()),
        ("empty", sub_plan_json(json!([]))),
        ("not json", b"nonsense".to_vec()),
        (
            "too many",
            sub_plan_json(json!(
                (0..5)
                    .map(|i| llm_json(&format!("w{i}"), &[]))
                    .collect::<Vec<_>>()
            )),
        ),
        ("id clash", sub_plan_json(json!([llm_json("after", &[])]))),
        (
            "unfinished dep",
            sub_plan_json(json!([llm_json("w", &["after"])])),
        ),
        (
            "cycle",
            sub_plan_json(json!([llm_json("x", &["y"]), llm_json("y", &["x"])])),
        ),
        (
            "too deep",
            format!("{}{}", "[".repeat(100), "]".repeat(100)).into_bytes(),
        ),
        ("too big", vec![b' '; MAX_SUBPLAN_BYTES + 1]),
    ];
    for (name, json) in cases {
        let mut o = orch();
        let run = start(&mut o, supervisor_plan());
        o.poll(0);
        assert!(
            o.complete_plan(run, &tid("sup"), 1, &json, Cost::default(), 1)
                .is_err(),
            "{name}"
        );
        assert!(
            matches!(task_state(&o, run, "sup"), TaskState::Failed(_)),
            "{name}"
        );
    }
}

#[test]
fn nested_supervisors_are_bounded_by_spawn_depth() {
    let nested = TaskSpec {
        kind: TaskKind::Plan {
            prompt: PromptSpec {
                template: cref("t"),
                inputs: vec![],
            },
            route: RouteHint::default(),
            max_new_tasks: 2,
        },
        ..llm("sup2", &[])
    };
    let limits = OrchLimits {
        max_spawn_depth: 1,
        ..OrchLimits::default()
    };
    let mut o = orch_with(limits, Box::new(MemoryJournal::new()));
    let run = start(&mut o, supervisor_plan());
    o.poll(0);
    let json = sub_plan_json(json!([serde_json::to_value(nested.clone()).unwrap()]));
    assert!(
        o.complete_plan(run, &tid("sup"), 1, &json, Cost::default(), 1)
            .is_err()
    );
    // With depth 2 a first-level supervisor may spawn one more level, the next may not.
    let mut o = orch();
    let run = start(&mut o, supervisor_plan());
    o.poll(0);
    let again = o
        .complete_plan(run, &tid("sup"), 1, &json, Cost::default(), 1)
        .unwrap();
    assert_eq!(again.len(), 1);
    let json2 = sub_plan_json(json!([serde_json::to_value(TaskSpec {
        id: tid("sup3"),
        ..nested
    })
    .unwrap()]));
    assert!(
        o.complete_plan(run, &tid("sup2"), 1, &json2, Cost::default(), 3)
            .is_err()
    );
}

// ---- hostile input ----------------------------------------------------

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn random_json(rng: &mut Rng, depth: u32) -> String {
    let pick = rng.next() % if depth > 3 { 5 } else { 8 };
    match pick {
        0 => "null".into(),
        1 => "true".into(),
        2 => format!("{}", rng.next() as i64),
        3 => "\"darm_context_put\"".into(),
        4 => "\"orch.*\"".into(),
        5 | 6 => {
            let n = rng.next() % 5;
            let keys = [
                "id", "kind", "tasks", "deps", "name", "args", "cap", "ns", "grants", "tool", "k",
                "ns", "weights",
            ];
            let fields: Vec<String> = (0..n)
                .map(|_| {
                    let key = keys[(rng.next() % keys.len() as u64) as usize];
                    format!("\"{key}\":{}", random_json(rng, depth + 1))
                })
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        _ => {
            let n = rng.next() % 4;
            let items: Vec<String> = (0..n).map(|_| random_json(rng, depth + 1)).collect();
            format!("[{}]", items.join(","))
        }
    }
}

#[test]
fn random_json_into_plan_profile_and_verdict_parsing_never_panics() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let limits = OrchLimits::default();
    for _ in 0..3_000 {
        let text = random_json(&mut rng, 0);
        if let Ok(plan) = serde_json::from_str::<Plan>(&text) {
            let _ = plan.validate(&limits);
            let _ = plan.id();
        }
        let _ = parse_bounded::<Plan>(text.as_bytes(), 1 << 16);
        let _ = parse_bounded::<Verdict>(text.as_bytes(), 1 << 16);
        let mut l = RecallLoop::new("q".into(), 3);
        l.start().unwrap();
        let _ = l.feed(RecallInput::Profile(text.into_bytes()));
    }
    // Mutated bytes of a valid plan.
    let valid = serde_json::to_vec(&plan(vec![
        llm("a", &[]),
        tool("b", "darm_context_resolve", &["a"]),
    ]))
    .unwrap();
    for i in 0..valid.len() {
        let mut bytes = valid.clone();
        bytes[i] = (rng.next() & 0xff) as u8;
        if let Ok(plan) = serde_json::from_slice::<Plan>(&bytes) {
            let _ = plan.validate(&limits);
        }
    }
    // Pure garbage and truncations.
    for len in 0..64 {
        let bytes: Vec<u8> = (0..len).map(|_| (rng.next() & 0xff) as u8).collect();
        let _ = parse_bounded::<Plan>(&bytes, 1 << 16);
    }
}

#[test]
fn error_text_does_not_echo_untrusted_input() {
    let secret = "SuperSecretValue123";
    let err = parse_bounded::<Plan>(format!("{{\"name\":\"{secret}\", broken").as_bytes(), 4096)
        .unwrap_err();
    assert!(!err.to_string().contains(secret));
    let bad = plan(vec![tool("a", &format!("darm_{secret}"), &[])]);
    let err = bad.validate(&OrchLimits::default()).unwrap_err();
    assert!(!err.to_string().contains(secret));
}

/// The operator may narrow the grants between restarts: old runs stay
/// readable, and unfinished ones lose what was withdrawn.
#[test]
fn withdrawn_grants_are_lost_on_replay_but_do_not_break_the_journal() {
    let journal = SharedJournal::default();
    let mut own = tool("own", "darm_context_resolve", &["a"]);
    own.grants = Some(plan_grants());
    own.on_fail = Some(OnFail::Continue);
    let mut o = orch_with(OrchLimits::default(), Box::new(journal.clone()));
    let run = start(&mut o, plan(vec![llm("a", &[]), own]));
    o.poll(0);
    drop(o);

    let left: Vec<Capability> = plan_grants()
        .into_iter()
        .filter(|cap| !matches!(cap, Capability::Tool { .. }))
        .collect();
    let mut again = Orchestrator::new(
        OrchLimits::default(),
        Box::new(DefaultPolicy::conservative()),
        Grants::new(left),
        Budget::default(),
        Box::new(journal.clone()),
    );
    assert_eq!(again.recover(10).unwrap(), 1);
    assert_eq!(again.poll(10).len(), 1, "the model call is still allowed");
    let next = again
        .complete(run, &tid("a"), 2, ok_output("a"), 11)
        .unwrap();
    assert!(next.is_empty());
    assert!(matches!(
        task_state(&again, run, "own"),
        TaskState::Failed(_)
    ));
}

#[test]
fn a_last_task_that_overruns_the_budget_fails_the_run() {
    let mut p = plan(vec![llm("a", &[])]);
    p.budget = Some(Budget {
        max_ctx_bytes_written: 2_000,
        ..Budget::default()
    });
    let mut o = orch();
    let run = start(&mut o, p);
    assert_eq!(o.poll(0).len(), 1);
    let big = EffectResult::Output {
        output: cref("a"),
        summary: "s".into(),
        cost: Cost {
            llm_calls: 1,
            ctx_bytes: 9_046,
            ..Cost::default()
        },
    };
    o.complete(run, &tid("a"), 1, big, 1).unwrap();
    let state = o.status(&run).unwrap().state;
    assert!(matches!(state, RunState::Failed(ref why) if why.contains("budget")));
}
