//! Finding out what each model is good for.
//!
//! Every model answers each question, and every *other* model judges each
//! answer. The expected answer says which answers were right, so the router
//! learns whose yes and whose no mean something, on what kind of question,
//! and whose own answers to trust. Wrong answers are the ones models really
//! gave, not made-up ones.
//!
//! With enough questions, every fourth is held out of what the router learns
//! and used to see whether the combined panel judges better than any one
//! model.

use crate::node_api::Node;
use crate::training::{Example, is_held_out, is_right};
use darm_council::evidence::{Skills, Trial, kind};
use darm_council::roster::{self, Member, Rank, Shape, family};
use darm_council::router::{self, Checks, Judgement, Route};
use serde::Serialize;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::task::JoinSet;

pub const MAX_MODELS: usize = 8;
pub const MAX_EXAMPLES: usize = 400;
/// Room to work a problem out. An answer that needs more is left out: it says
/// how much room the model had, not whether the model was right.
const ANSWER_TOKENS: u32 = 400;
/// Right and wrong answers judged alike before a judge is left out.
const ENOUGH: usize = 10;

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Tally {
    pub right: usize,
    pub of: usize,
}

impl Tally {
    fn add(&mut self, yes: bool) {
        self.of += 1;
        self.right += usize::from(yes);
    }
}

/// One model, over the whole run.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Model {
    pub model: String,
    /// Its own finished answers that were right.
    pub solved: Tally,
    /// Its own answers that ran out of room; not scored and not judged.
    pub cut_off: usize,
    /// Right answers by others that it approved.
    pub approved_right: Tally,
    /// Wrong answers by others that it approved; lower is better.
    pub approved_wrong: Tally,
}

/// How a judge, or all of them together, did on the held-out questions.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Held {
    pub judge: String,
    pub approved_right: Tally,
    pub approved_wrong: Tally,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Idle,
    Running,
    Finished,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Progress {
    pub state: State,
    pub done: usize,
    pub total: usize,
    pub models: Vec<Model>,
    /// The weighed panel, a plain majority, then each model alone.
    pub held_out: Vec<Held>,
    pub message: String,
}

pub type Shared = Arc<Mutex<Progress>>;

fn with<T>(progress: &Shared, change: impl FnOnce(&mut Progress) -> T) -> T {
    change(&mut progress.lock().expect("calibration progress lock"))
}

pub fn finish(progress: &Shared, state: State, message: &str) {
    with(progress, |p| {
        p.state = state;
        p.message = message.to_string();
    });
}

/// An answer and what the other models said of it.
struct Judged {
    author: usize,
    correct: bool,
    kind: &'static str,
    held_out: bool,
    verdicts: Vec<(usize, Option<bool>)>,
}

/// Run one job per model, a tier's worth at the same time; results in the
/// models' order. The top tier (`last`) waits for the others, as it does in a
/// council, so that it does not fight them for the processor.
/// Dropping the future stops the jobs.
async fn each<T, Fut>(
    models: &[String],
    last: &[String],
    job: impl Fn(String) -> Fut,
) -> Vec<Option<T>>
where
    T: Send + 'static,
    Fut: Future<Output = T> + Send + 'static,
{
    let mut results: Vec<Option<T>> = models.iter().map(|_| None).collect();
    for top in [false, true] {
        let mut jobs = JoinSet::new();
        let tier = models.iter().enumerate();
        for (index, model) in tier.filter(|(_, m)| last.contains(m) == top) {
            let job = job(model.clone());
            jobs.spawn(async move { (index, job.await) });
        }
        while let Some(done) = jobs.join_next().await {
            if let Ok((index, result)) = done {
                results[index] = Some(result);
            }
        }
    }
    results
}

/// What one question showed.
struct Examined {
    judged: Vec<Judged>,
    /// Models whose answer ran out of room.
    cut_off: Vec<usize>,
}

/// Every model answers; every model of another family judges.
/// Word-for-word equal answers are judged once and the verdict reused; judges
/// in `silent` are not asked.
async fn examine(
    node: &Node,
    (models, last): (&[String], &[String]),
    silent: &[String],
    question: &str,
    accept: &[String],
) -> Examined {
    let replies = each(models, last, |model| {
        let (node, question) = (node.clone(), question.to_string());
        async move { node.chat(&model, None, &question, ANSWER_TOKENS).await }
    })
    .await;
    let mut cut_off = Vec::new();
    let mut answers: Vec<Option<String>> = Vec::new();
    for (author, reply) in replies.into_iter().enumerate() {
        let reply = reply.flatten();
        if reply.as_ref().is_some_and(|r| r.cut_off) {
            cut_off.push(author);
        }
        answers.push(reply.filter(|r| !r.cut_off).map(|r| r.text));
    }
    // One prompt per answer, the same for every judge.
    let prompts: Vec<Option<String>> = answers
        .iter()
        .map(|answer| {
            let mut nonce = [0u8; 6];
            getrandom::fill(&mut nonce).ok()?;
            let answer = answer.as_ref()?;
            Some(router::verify_prompt(question, &hex::encode(nonce), answer))
        })
        .collect();
    let families: Arc<Vec<String>> = Arc::new(models.iter().map(|m| family(m)).collect());
    let sheets: Arc<Vec<(usize, usize, String)>> = Arc::new(
        answers
            .iter()
            .enumerate()
            .filter_map(|(author, answer)| {
                let answer = answer.as_ref()?;
                let same = |a: &Option<String>| a.as_deref().map(str::trim) == Some(answer.trim());
                let first = answers.iter().position(same)?;
                Some((author, first, prompts[first].clone()?))
            })
            .collect(),
    );
    let verdicts = each(models, last, |judge| {
        let (node, sheets) = (node.clone(), Arc::clone(&sheets));
        let families = Arc::clone(&families);
        let asked = !silent.contains(&judge);
        async move {
            let mut said = Vec::new();
            let mut known: HashMap<usize, Option<bool>> = HashMap::new();
            for (author, first, user) in sheets.iter().filter(|_| asked) {
                if family(&judge) == families[*author] {
                    continue;
                }
                let verdict = match known.get(first) {
                    Some(verdict) => *verdict,
                    None => {
                        let system = Some(router::VERIFY_SYSTEM);
                        let reply = node
                            .chat(&judge, system, user, router::VERDICT_TOKENS)
                            .await;
                        reply.and_then(|r| router::verdict(&r.text))
                    }
                };
                known.insert(*first, verdict);
                said.push((*author, verdict));
            }
            said
        }
    })
    .await;
    let judged = sheets
        .iter()
        .filter_map(|(author, _, _)| {
            let answer = answers[*author].as_ref()?;
            let of = |said: &Vec<(usize, Option<bool>)>| {
                said.iter().find(|(a, _)| a == author).map(|(_, v)| *v)
            };
            Some(Judged {
                author: *author,
                correct: is_right(answer, accept),
                kind: kind(question),
                held_out: false,
                verdicts: verdicts
                    .iter()
                    .enumerate()
                    .filter_map(|(judge, said)| Some((judge, of(said.as_ref()?)?)))
                    .collect(),
            })
        })
        .collect();
    Examined { judged, cut_off }
}

/// Judges that have said the same thing about everything so far, right and
/// wrong: asking them more teaches nothing.
fn silent(models: &[String], judged: &[Judged]) -> Vec<String> {
    let monotone = |judge: usize| {
        let said = |correct: bool| {
            let answers = judged.iter().filter(move |j| j.correct == correct);
            answers
                .filter_map(|j| j.verdicts.iter().find(|(m, _)| *m == judge))
                .map(|(_, verdict)| *verdict == Some(true))
                .collect::<Vec<bool>>()
        };
        let (right, wrong) = (said(true), said(false));
        right.len() >= ENOUGH
            && wrong.len() >= ENOUGH
            && right.iter().chain(&wrong).all(|yes| *yes == right[0])
    };
    let quiet = (0..models.len()).filter(|judge| monotone(*judge));
    quiet.map(|judge| models[judge].clone()).collect()
}

/// What the router learns: everything not held out.
fn trials(models: &[String], judged: &[Judged]) -> Vec<Trial> {
    let trial = |model: usize, j: &Judged, approved| Trial {
        model: models[model].clone(),
        kind: j.kind.to_string(),
        correct: j.correct,
        approved,
    };
    let mut trials = Vec::new();
    for j in judged.iter().filter(|j| !j.held_out) {
        trials.push(trial(j.author, j, None));
        for (judge, verdict) in &j.verdicts {
            // An unreadable verdict approved nothing.
            trials.push(trial(*judge, j, Some(*verdict == Some(true))));
        }
    }
    trials
}

fn member(model: &str, ranks: &dyn Fn(&str) -> Rank) -> Member {
    Member {
        model: model.to_string(),
        node: String::new(),
        rank: ranks(model),
        standing: 0,
        group: Vec::new(),
        digest: None,
    }
}

/// What the router itself would conclude: its choice of panel, asked a tier at
/// a time.
fn router_approves(
    models: &[String],
    author: usize,
    verdicts: &[(Member, Option<bool>)],
    ranks: &dyn Fn(&str) -> Rank,
    knows: Judgement<'_>,
) -> bool {
    let members: Vec<Member> = models.iter().map(|m| member(m, ranks)).collect();
    let Some(plan) = roster::form(&members, Shape::default()) else {
        return false;
    };
    let author = member(&models[author], ranks);
    let Route::Recall { panel } = router::recognized(&plan, &author, knows) else {
        return false;
    };
    let mut asked = Vec::new();
    let mut stages = panel.stages().into_iter().peekable();
    while let Some(stage) = stages.next() {
        for seat in stage {
            let said = verdicts.iter().find(|(m, _)| m.same_model(&seat));
            asked.push((seat, said.and_then(|(_, v)| *v)));
        }
        if let Some(passed) = knows.settle(&panel, &asked, stages.peek().is_none()) {
            return passed;
        }
    }
    false
}

/// The combined panel and each judge alone, on the held-out answers.
fn held_out(
    models: &[String],
    judged: &[Judged],
    ranks: &dyn Fn(&str) -> Rank,
    checks: Checks,
) -> Vec<Held> {
    if !judged.iter().any(|j| j.held_out) {
        return Vec::new();
    }
    let mut skills = Skills::default();
    for trial in trials(models, judged) {
        skills.record(&family(&trial.model), &trial);
    }
    let named = |judge: &str| Held {
        judge: judge.to_string(),
        ..Held::default()
    };
    let mut together = named("All together, weighed");
    let mut majority = named("Simple majority, unweighed");
    let mut alone: Vec<Held> = models.iter().map(|m| named(m)).collect();
    for j in judged.iter().filter(|j| j.held_out) {
        let pick = |held: &mut Held, yes: bool| {
            let tally = if j.correct {
                &mut held.approved_right
            } else {
                &mut held.approved_wrong
            };
            tally.add(yes);
        };
        let asked: Vec<(Member, Option<bool>)> = j
            .verdicts
            .iter()
            .map(|(judge, v)| (member(&models[*judge], ranks), *v))
            .collect();
        let knows = Judgement {
            checks,
            skills: &skills,
            kind: j.kind,
            recalls: 0,
            record: 0,
        };
        let yes = asked.iter().filter(|(_, v)| *v == Some(true)).count();
        pick(&mut majority, yes * 2 > asked.len());
        pick(
            &mut together,
            router_approves(models, j.author, &asked, ranks, knows),
        );
        for (judge, verdict) in &j.verdicts {
            pick(&mut alone[*judge], *verdict == Some(true));
        }
    }
    let mut all = vec![together, majority];
    all.extend(alone);
    all
}

fn summarise(models: &[String], judged: &[Judged], cut_off: &[usize]) -> Vec<Model> {
    let mut all: Vec<Model> = models
        .iter()
        .map(|m| Model {
            model: m.clone(),
            ..Model::default()
        })
        .collect();
    for author in cut_off {
        all[*author].cut_off += 1;
    }
    for j in judged {
        all[j.author].solved.add(j.correct);
        for (judge, verdict) in &j.verdicts {
            let model = &mut all[*judge];
            let tally = if j.correct {
                &mut model.approved_right
            } else {
                &mut model.approved_wrong
            };
            tally.add(*verdict == Some(true));
        }
    }
    all
}

/// Examine every question, teach the router, and measure on what was held out.
pub async fn run(
    node: Node,
    models: Vec<String>,
    (ranks, checks): (impl Fn(&str) -> Rank + Send, Checks),
    examples: Vec<Example>,
    progress: Shared,
) {
    let total = examples.len();
    let top = models.iter().map(|m| ranks(m)).max();
    let mut last = models.clone();
    last.retain(|m| Some(ranks(m)) == top);
    let mut judged: Vec<Judged> = Vec::new();
    let mut cut_off: Vec<usize> = Vec::new();
    for (index, example) in examples.iter().enumerate() {
        let mut found = examine(
            &node,
            (&models, &last),
            &silent(&models, &judged),
            &example.prompt,
            &example.accept,
        )
        .await;
        if found.judged.is_empty() && found.cut_off.is_empty() {
            return finish(&progress, State::Failed, "no model answered");
        }
        for j in &mut found.judged {
            j.held_out = is_held_out(index, total);
        }
        judged.extend(found.judged);
        cut_off.extend(found.cut_off);
        with(&progress, |p| {
            p.done = index + 1;
            p.models = summarise(&models, &judged, &cut_off);
        });
    }
    if !node.calibrate(&trials(&models, &judged)).await {
        return finish(&progress, State::Failed, "the node did not take the scores");
    }
    with(&progress, |p| {
        p.held_out = held_out(&models, &judged, &ranks, checks);
    });
    finish(&progress, State::Finished, "");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_judge_that_never_varies_is_no_longer_asked() {
        let models: Vec<String> = ["author", "yes-man", "good"].map(String::from).to_vec();
        let judged = |n: usize| -> Vec<Judged> {
            (0..n)
                .map(|i| Judged {
                    author: 0,
                    correct: i % 2 == 0,
                    kind: "general",
                    held_out: false,
                    verdicts: vec![(1, Some(true)), (2, Some(i % 2 == 0))],
                })
                .collect()
        };
        assert!(silent(&models, &judged(2 * ENOUGH - 2)).is_empty());
        assert_eq!(silent(&models, &judged(2 * ENOUGH)), ["yes-man"]);
    }

    #[test]
    fn held_out_answers_teach_nothing_and_measure_the_combination() {
        let models: Vec<String> = ["author", "yes-man", "good-a", "good-b"]
            .map(String::from)
            .to_vec();
        let judged: Vec<Judged> = (0..24)
            .map(|i| {
                let correct = i % 2 == 0;
                Judged {
                    author: 0,
                    correct,
                    kind: "general",
                    held_out: i >= 20,
                    verdicts: vec![(1, Some(true)), (2, Some(correct)), (3, Some(correct))],
                }
            })
            .collect();
        let learned = trials(&models, &judged);
        assert_eq!(learned.len(), 20 * 4);
        let held = held_out(&models, &judged, &|_| Rank::Reflex, Checks::default());
        let by = |name: &str| held.iter().find(|h| h.judge == name).unwrap();
        let all = &held[0];
        assert_eq!((all.approved_right.right, all.approved_wrong.right), (2, 0));
        assert_eq!(by("yes-man").approved_wrong.right, 2);
        assert_eq!(by("good-a").approved_wrong.right, 0);
    }

    /// A node where `long` never finishes an answer, and every judge says yes.
    async fn fake_node() -> Node {
        use axum::{Json, Router, routing::post};
        use serde_json::{Value, json};
        let chat = |Json(body): Json<Value>| async move {
            let (text, why) = if body["max_tokens"] == json!(router::VERDICT_TOKENS) {
                ("YES", "stop")
            } else if body["model"] == json!("long") {
                // Holds the right answer, but was not done.
                ("51, or is it", "length")
            } else {
                ("51", "stop")
            };
            Json(json!({"choices": [
                {"message": {"content": text}, "finish_reason": why}
            ]}))
        };
        let app = Router::new()
            .route("/v1/chat/completions", post(chat))
            .route(
                "/api/plugins/darm/tools/{name}",
                post(|| async { Json(json!({})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Node::new(&url, &url).unwrap()
    }

    async fn calibrated(models: &[&str]) -> Progress {
        let progress = Shared::default();
        let example = Example {
            prompt: "What is 15% of 340?".into(),
            accept: vec!["51".into()],
        };
        run(
            fake_node().await,
            models.iter().map(|m| m.to_string()).collect(),
            (|_: &str| Rank::Reflex, Checks::default()),
            vec![example],
            Arc::clone(&progress),
        )
        .await;
        let progress = progress.lock().unwrap();
        progress.clone()
    }

    #[tokio::test]
    async fn a_cut_off_answer_is_neither_right_nor_wrong() {
        let done = calibrated(&["long", "short", "other"]).await;
        assert_eq!(done.state, State::Finished, "{}", done.message);
        let [long, short, other] = &done.models[..] else {
            panic!("three models");
        };
        assert_eq!((long.cut_off, long.solved.of), (1, 0));
        assert_eq!((short.cut_off, short.solved.right), (0, 1));
        // The cut-off answer was not judged, but its author still judges.
        assert_eq!((other.approved_right.of, other.approved_wrong.of), (1, 0));
        assert_eq!(long.approved_right.of, 2);
    }

    #[tokio::test]
    async fn a_question_nobody_finished_does_not_end_the_run() {
        let done = calibrated(&["long"]).await;
        assert_eq!(done.state, State::Finished, "{}", done.message);
        assert_eq!(done.models[0].cut_off, 1);
    }
}
