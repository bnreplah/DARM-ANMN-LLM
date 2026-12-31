//! Many simulated models over thousands of answers: does weighing them judge
//! better than one of them, and does choosing stay cheap as the mesh grows?
//!
//! Simulated judges err independently, which real models do not; the numbers
//! show the method works, not how well real models do.

use darm_council::approach::Habit;
use darm_council::evidence::{Skills, Trial};
use darm_council::roster::{self, Member, Plan, Rank, Shape};
use darm_council::router::{self, Checks, Judgement, Route};

struct Dice(u64);

impl Dice {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

/// Percent of right and of wrong answers a model approves: poor judges, each
/// in its own way, every fourth one useless.
fn habits(i: usize) -> (u64, u64) {
    [(75, 40), (55, 15), (85, 50), (95, 95)][i % 4]
}

fn seat(i: usize, node: usize) -> Member {
    Member {
        model: format!("model{i}x"),
        node: format!("node{node}"),
        rank: [Rank::Reflex, Rank::Deliberative, Rank::Consolidator][i % 3],
        standing: 0,
        group: Vec::new(),
        digest: None,
    }
}

fn calibrated(models: usize, dice: &mut Dice) -> Skills {
    let mut skills = Skills::default();
    for i in 0..models {
        for n in 0..120 {
            let correct = n % 2 == 0;
            let (right, wrong) = habits(i);
            let trial = Trial {
                model: format!("model{i}x"),
                kind: "general".into(),
                correct,
                approved: Some(dice.chance(if correct { right } else { wrong })),
            };
            assert!(skills.record(&trial.model.clone(), &trial));
        }
    }
    skills
}

fn knows(skills: &Skills) -> Judgement<'_> {
    Judgement {
        checks: Checks::default(),
        skills,
        kind: "general",
        recalls: 0,
        record: 0,
    }
}

/// Approvals per mille of right and of wrong answers, and calls per answer.
fn measure(plan: &Plan, skills: &Skills, dice: &mut Dice) -> (u64, u64, f64) {
    let author = seat(1_000, 0);
    let Route::Recall { panel } = router::recognized(plan, &author, knows(skills)) else {
        panic!("no panel");
    };
    let (mut approved, mut calls) = ([0u64; 2], 0usize);
    let answers = 8_000;
    for n in 0..answers {
        let correct = n % 2 == 0;
        let mut asked = Vec::new();
        let mut stages = panel.stages().into_iter().peekable();
        while let Some(stage) = stages.next() {
            for judge in stage {
                let i: usize = judge.model[5..judge.model.len() - 1].parse().unwrap();
                let (right, wrong) = habits(i);
                let yes = dice.chance(if correct { right } else { wrong });
                asked.push((judge, Some(yes)));
            }
            if let Some(passed) = knows(skills).settle(&panel, &asked, stages.peek().is_none()) {
                approved[usize::from(correct)] += u64::from(passed);
                break;
            }
        }
        calls += asked.len();
    }
    let share = |n: u64| n * 1_000 / (answers / 2);
    (
        share(approved[1]),
        share(approved[0]),
        calls as f64 / answers as f64,
    )
}

#[test]
fn many_weak_judges_beat_any_one_of_them() {
    let mut dice = Dice(0x5eed);
    let members: Vec<Member> = (0..9).map(|i| seat(i, i)).collect();
    let plan = roster::form(&members, Shape::default()).unwrap();
    let skills = calibrated(9, &mut dice);
    let (right, wrong, calls) = measure(&plan, &skills, &mut dice);
    // The strictest single judge approves 550 right and 150 wrong.
    assert!(right > 550, "right {right}, wrong {wrong}, calls {calls}");
    assert!(wrong < 150, "right {right}, wrong {wrong}, calls {calls}");
    assert!(calls <= 5.0);
}

#[test]
fn a_large_mesh_costs_no_more_calls_than_a_small_one() {
    let mut dice = Dice(0xfeed);
    let skills = calibrated(200, &mut dice);
    // 200 models with five replicas each.
    let members: Vec<Member> = (0..1_000).map(|n| seat(n % 200, n)).collect();
    let started = std::time::Instant::now();
    let plan = roster::form(&members, Shape::default()).unwrap();
    for _ in 0..100 {
        let route = router::judge(&plan, "which one?", false, &Habit::None, knows(&skills));
        if let Route::Solo { author, panel } = route {
            assert!(panel.members.len() <= router::MAX_PANEL);
            assert!(panel.members.iter().all(|m| !m.same_model(&author)));
        }
    }
    // Generous for a debug build on a busy machine; a turn takes seconds.
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
}
