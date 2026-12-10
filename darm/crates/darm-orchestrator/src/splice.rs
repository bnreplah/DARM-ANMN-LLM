//! Sub-plan splicing: a supervisor task (`TaskKind::Plan`) returns more
//! tasks. Everything the model writes is re-validated; authority can only
//! narrow (a new task's grants must be covered by the supervisor's), spawn
//! depth and counts are capped, and one violation rejects the whole sub-plan.

use crate::budget::{Cost, Reservation};
use crate::engine::{MAX_SUBPLAN_BYTES, Orchestrator, SubPlan, TaskState};
use crate::error::{OrchError, Result};
use crate::jsonguard::parse_bounded;
use crate::plan::{TaskId, TaskKind, TaskSpec, topo_order, validate_task};
use crate::policy::{Action, Decision, Subject};
use crate::run::{RunBase, TaskRt, truncate_chars};
use std::collections::BTreeSet;

impl Orchestrator {
    /// Parse and validate a supervisor's sub-plan without changing state.
    /// Returns the tasks to splice.
    pub(crate) fn plan_splice(&self, ri: usize, ti: usize, json: &[u8]) -> Result<Vec<TaskSpec>> {
        let run = &self.runs[ri];
        let sup = &run.tasks[ti];
        let TaskKind::Plan { max_new_tasks, .. } = &sup.spec.kind else {
            return Err(OrchError::BadState("not a supervisor task"));
        };
        let sub: SubPlan = parse_bounded(json, MAX_SUBPLAN_BYTES)?;
        let new_tasks = sub.tasks;
        let count = new_tasks.len();
        if count == 0 {
            return Err(OrchError::InvalidPlan("sub-plan has no tasks".into()));
        }
        let cap = usize::from(*max_new_tasks).min(self.limits.max_spawn_tasks);
        if count > cap {
            return Err(OrchError::LimitExceeded("sub-plan tasks"));
        }
        if run.tasks.len().saturating_add(count) > self.limits.max_tasks
            || run.tasks.len().saturating_add(count) > run.ledger.budget().max_tasks as usize
        {
            return Err(OrchError::LimitExceeded("tasks per run"));
        }
        let depth = sup.spawn_depth;
        if depth >= self.limits.max_spawn_depth {
            return Err(OrchError::LimitExceeded("spawn depth"));
        }
        let subject = Subject {
            run: run.id,
            task: sup.spec.id.clone(),
            grants: sup.grants.clone(),
        };
        let spawn = u16::try_from(count).map_err(|_| OrchError::LimitExceeded("sub-plan tasks"))?;
        if self.policy.check(&subject, &Action::Spawn(spawn)) != Decision::Allow {
            return Err(OrchError::Denied("spawn not granted".into()));
        }
        self.check_new_tasks(ri, ti, &new_tasks)?;
        Ok(new_tasks)
    }

    fn check_new_tasks(&self, ri: usize, ti: usize, new_tasks: &[TaskSpec]) -> Result<()> {
        let run = &self.runs[ri];
        let sup = &run.tasks[ti];
        let new_ids: BTreeSet<&TaskId> = new_tasks.iter().map(|t| &t.id).collect();
        if new_ids.len() != new_tasks.len() {
            return Err(OrchError::InvalidPlan("duplicate task id".into()));
        }
        let mut known: BTreeSet<&TaskId> = run.tasks.iter().map(|t| &t.spec.id).collect();
        for id in &new_ids {
            if !known.insert(id) {
                return Err(OrchError::InvalidPlan("task id already used".into()));
            }
        }
        let mut internal_only = Vec::with_capacity(new_tasks.len());
        for task in new_tasks {
            for dep in &task.deps {
                let ok = new_ids.contains(dep)
                    || dep == &sup.spec.id
                    || run
                        .task_index(dep)
                        .and_then(|i| run.tasks.get(i))
                        .is_some_and(|t| t.state == TaskState::Succeeded);
                if !ok {
                    return Err(OrchError::InvalidPlan(
                        "sub-plan task depends on a task that is not finished".into(),
                    ));
                }
            }
            validate_task(task, &known, &self.limits)?;
            if matches!(task.kind, TaskKind::Plan { .. })
                && sup.spawn_depth.saturating_add(1) >= self.limits.max_spawn_depth
            {
                return Err(OrchError::LimitExceeded("spawn depth"));
            }
            if let Some(requested) = &task.grants {
                sup.grants.attenuate(requested)?;
            }
            let mut copy = task.clone();
            copy.deps.retain(|d| new_ids.contains(d));
            internal_only.push(copy);
        }
        topo_order(&internal_only).map(|_| ())
    }

    /// Apply a validated splice (also used by journal replay; tolerant).
    pub(crate) fn on_spliced(
        &mut self,
        run: &str,
        task: &str,
        attempt: u8,
        at_ms: u64,
        cost: &Cost,
        new_tasks: &[TaskSpec],
    ) -> Result<()> {
        let (ri, ti) = self.event_task(run, task)?;
        let r = &mut self.runs[ri];
        if r.base != RunBase::Running || r.tasks[ti].state != (TaskState::InFlight { attempt }) {
            return Ok(());
        }
        match r.tasks[ti].reservation.take() {
            Some(res) => r.ledger.settle(res, cost),
            None => r.ledger.settle(Reservation(Cost::default()), cost),
        }
        let sup_id = r.tasks[ti].spec.id.clone();
        let sup_grants = r.tasks[ti].grants.clone();
        let depth = r.tasks[ti].spawn_depth.saturating_add(1);
        r.tasks[ti].state = TaskState::Succeeded;
        r.tasks[ti].summary = Some(truncate_chars(
            &format!("spliced {} tasks", new_tasks.len()),
            512,
        ));
        let leaves = leaf_ids(new_tasks);
        for existing in &mut r.tasks {
            if existing.spec.deps.contains(&sup_id) {
                for leaf in &leaves {
                    if !existing.spec.deps.contains(leaf) {
                        existing.spec.deps.push(leaf.clone());
                    }
                }
            }
        }
        for spec in new_tasks {
            let grants = match &spec.grants {
                Some(requested) => sup_grants.attenuate(requested).unwrap_or_default(),
                None => sup_grants.clone(),
            };
            r.tasks.push(TaskRt {
                spec: spec.clone(),
                grants,
                state: TaskState::Pending,
                attempts: 0,
                output: None,
                summary: None,
                reservation: None,
                approved: false,
                approval_deadline: None,
                spawn_depth: depth,
            });
        }
        self.refresh(ri, at_ms);
        Ok(())
    }
}

/// Tasks no other new task depends on.
fn leaf_ids(new_tasks: &[TaskSpec]) -> Vec<TaskId> {
    let depended: BTreeSet<&TaskId> = new_tasks.iter().flat_map(|t| t.deps.iter()).collect();
    new_tasks
        .iter()
        .filter(|t| !depended.contains(&t.id))
        .map(|t| t.id.clone())
        .collect()
}
