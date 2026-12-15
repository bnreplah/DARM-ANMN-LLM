use darm_orchestrator::{
    Budget, DefaultPolicy, Grants, MemoryJournal, OrchError, OrchLimits, Orchestrator, TaskId,
};

#[test]
fn skeleton_compiles_and_fails_closed() {
    assert!(TaskId::parse("ok_1").is_ok());
    assert!(TaskId::parse("Bad Id").is_err());
    let orch = Orchestrator::new(
        OrchLimits::default(),
        Box::new(DefaultPolicy::conservative()),
        Grants::default(),
        Budget::default(),
        Box::new(MemoryJournal::default()),
    );
    assert_eq!(orch.limits().max_runs_active, 2);
    assert!(orch.list(10).is_empty());
    assert_eq!(OrchError::Cycle.to_string(), "cycle in task graph");
}
