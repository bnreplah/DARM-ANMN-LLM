//! Orchestrated runs executed by the plugin with a fake model.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn reply(text: &str) -> anyhow::Result<HostInferenceResponse> {
    Ok(HostInferenceResponse {
        status_code: 200,
        body: json!({"choices": [{"message": {"content": text}}]}),
        served_by: None,
    })
}

fn llm(id: &str, template: &str, deps: &[&str]) -> Value {
    json!({"id": id, "deps": deps, "kind": {"kind": "llm", "prompt": {"template": template},
        "route": {"model_prefs": ["fake"]}, "max_output_tokens": 64}})
}

fn status(f: &Fabric, run: &darm_orchestrator::RunId) -> Value {
    f.with_ctx(|rt| orch_ops::status_json(rt, run)).unwrap()
}

fn state_of<'a>(status: &'a Value, id: &str) -> &'a str {
    let tasks = status["tasks"].as_array().unwrap();
    let task = tasks.iter().find(|t| t["id"] == id);
    task.map_or("absent", |t| t["state"].as_str().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn independent_tasks_run_at_the_same_time() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    let t = put_in(f, "orch.fixed", "Say hello.");
    let run = run_plan(
        f,
        json!({"name": "fan", "namespace": "orch.fixed", "tasks":
            [llm("a", &t, &[]), llm("b", &t, &[]), llm("c", &t, &[]), llm("join", &t, &["a", "b", "c"])]}),
    );
    let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let (now, most) = (&now, &most);
    let infer = |_req| async move {
        most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(50)).await;
        now.fetch_sub(1, Ordering::SeqCst);
        reply("hello")
    };
    orch_ops::drive(f, &infer).await;
    assert_eq!(status(f, &run)["state"], "succeeded");
    assert_eq!(most.load(Ordering::SeqCst), 3);
}

fn supervised(f: &Fabric) -> darm_orchestrator::RunId {
    let t = put_in(f, "orch.fixed", "Plan the work.");
    run_plan(
        f,
        json!({"name": "sup", "namespace": "orch.fixed", "tasks": [
            {"id": "sup", "kind": {"kind": "plan", "prompt": {"template": t},
                "route": {"model_prefs": ["planner"]}, "max_new_tasks": 2}},
            llm("after", &t, &["sup"])]}),
    )
}

async fn plan_with(f: &Fabric, run: &darm_orchestrator::RunId, answer: String) -> Value {
    let answer = &answer;
    let infer = |req: HostInferenceRequest| async move {
        reply(if req.model_id == "planner" {
            answer
        } else {
            "done"
        })
    };
    orch_ops::drive(f, &infer).await;
    status(f, run)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_written_sub_plan_is_run_before_what_depends_on_it() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    let run = supervised(f);
    let t = put_in(f, "orch.fixed", "Do the work.");
    let plan = json!({"tasks": [llm("w1", &t, &[]), llm("w2", &t, &["w1"])]});
    let done = plan_with(f, &run, format!("```json\n{plan}\n```")).await;
    for id in ["sup", "w1", "w2", "after"] {
        assert_eq!(state_of(&done, id), "succeeded", "{id}: {done}");
    }
    assert_eq!(done["usage"]["llm_calls"], 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sub_plan_that_is_no_plan_or_reaches_too_far_fails_the_task() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    let t = put_in(f, "orch.fixed", "Do the work.");
    let mut greedy = llm("w1", &t, &[]);
    greedy["grants"] = json!([{"cap": "read_ns", "ns": "secret"}]);
    let greedy = json!({"tasks": [greedy]}).to_string();
    for answer in ["Hello there.".to_string(), greedy] {
        let run = supervised(f);
        let done = plan_with(f, &run, answer).await;
        assert!(
            state_of(&done, "sup").contains("sub-plan rejected"),
            "{done}"
        );
        assert_eq!(state_of(&done, "w1"), "absent");
        assert_ne!(state_of(&done, "after"), "succeeded");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_call_that_fails_is_still_charged() {
    let r = rig(&[], &[], &[], None);
    let f = &r.fabric;
    let t = put_in(f, "orch.fixed", "Say hello.");
    let mut ask = llm("ask", &t, &[]);
    ask["retry"] = json!({"max_attempts": 4, "base_ms": 1, "cap_ms": 1});
    let budget = darm_orchestrator::Budget {
        max_llm_calls: 1,
        ..Default::default()
    };
    let run = run_plan(
        f,
        json!({"name": "once", "namespace": "orch.fixed", "tasks": [ask],
            "budget": budget}),
    );
    let calls = AtomicUsize::new(0);
    let calls = &calls;
    let infer = |_req| async move {
        calls.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("connection reset")
    };
    for _ in 0..4 {
        orch_ops::drive(f, &infer).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let done = status(f, &run);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "{done}");
    assert_eq!(done["usage"]["llm_calls"], 1);
    assert!(done["state"].as_str().unwrap().starts_with("failed"));
}

#[tokio::test]
async fn a_restarted_plugin_waits_for_the_old_one_to_let_go() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::DarmConfig {
        data_dir: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let old = crate::open_state(&config).await.unwrap();
    assert!(old.1.is_some());
    let (new, ()) = tokio::join!(crate::open_state(&config), async {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        drop(old);
    });
    assert!(new.unwrap().1.is_some());
}
