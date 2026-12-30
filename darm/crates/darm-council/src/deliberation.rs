//! The protocol: propose, review level by level, and escalate or synthesize
//! only when there is no clear answer.
//!
//! 1. Every base member answers independently.
//! 2. Each chamber ranks its own answers, anonymized; nobody ranks their own.
//! 3. Chamber winners move up and are ranked again until one chamber is left.
//! 4. The upper council reviews the finalists when the base did not agree,
//!    when the gate says this kind of question needs it, or on an audit.
//! 5. If there is still no clear winner, the chair synthesizes one answer.
//!    Without a member fit to chair, the most trusted answer is returned.
//!
//! Answers from nested groups first compete inside their group, then level by
//! level toward the top.
//!
//! A council that agrees early stops early: the common case costs only the
//! base proposals and one round of ballots.

use crate::ballot;
use crate::learning::{Learned, Trace};
use crate::roster::{self, Member, Plan, Rank};
use crate::ternary::Trits;
use std::collections::BTreeMap;

/// Hard ceiling on model calls in one deliberation.
pub const MAX_CALLS: usize = 48;

/// What to send to a member.
#[derive(Debug, Clone, PartialEq)]
pub enum Prompt {
    /// The caller's own request.
    Original,
    /// Rank anonymized answers; self-contained.
    Review {
        system: String,
        user: String,
        /// Generation limit: an abandoned ballot must not run on.
        max_tokens: u32,
    },
    /// Write one answer from the candidates. The caller should add this to
    /// the original conversation so the chair keeps its context.
    Synthesis { system: String, user: String },
}

#[derive(Debug, Clone)]
pub struct Call {
    pub member: Member,
    pub prompt: Prompt,
}

#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// A winner holding at least this share of the possible points is clear.
    pub consensus_milli: u32,
    /// Share of clear decisions sent up anyway, to catch confident mistakes.
    pub audit_milli: u32,
    pub max_calls: usize,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            consensus_milli: 750,
            audit_milli: 100,
            max_calls: 24,
        }
    }
}

/// Where the returned answer came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The proposal of this base-level call, verbatim.
    Proposal(usize),
    /// The chair's synthesis.
    Synthesis(usize),
}

#[derive(Debug, Clone)]
pub struct Verdict {
    /// Index of the call (in emission order) whose reply is the answer.
    pub source: Source,
    pub member: Member,
    pub text: String,
    pub levels: usize,
    pub escalated: bool,
    pub audited: bool,
    /// Winner's share of the possible points at the last vote; 0 if none.
    pub share_milli: u32,
    pub calls: usize,
    pub trace: Trace,
}

#[derive(Debug, Clone)]
struct Proposal {
    call: usize,
    member: Member,
    text: String,
    /// Where in the child tree this answer currently competes.
    path: Vec<String>,
}

#[derive(Debug)]
struct Chamber {
    voters: Vec<Member>,
    proposals: Vec<Proposal>,
}

#[derive(Debug, Clone, Copy)]
struct Tally {
    winner: usize,
    loser: usize,
    /// 0 without a quorum: too few usable ballots to call it agreement.
    share_milli: u32,
    /// More than half of the ballots asked for were usable.
    quorum: bool,
}

fn wrote_none(member: &Member, finalists: &[Proposal]) -> bool {
    finalists.iter().all(|p| !p.member.same_model(member))
}

/// Which proposals one ballot call was shown, in the order shown.
#[derive(Debug)]
struct Ballot {
    chamber: usize,
    voter: String,
    shown: Vec<usize>,
}

enum Phase {
    Propose,
    Review(Vec<Chamber>, Vec<Ballot>),
    Upper(Vec<Proposal>, Option<Proposal>, Vec<Ballot>),
    /// Waiting for the chair; holds the answer to use if it fails.
    Synthesize(Box<Verdict>),
    Done,
}

/// One turn's deliberation. Drive it with [`Deliberation::calls`] and
/// [`Deliberation::replies`] until [`Deliberation::verdict`] is some.
pub struct Deliberation {
    plan: Plan,
    params: Params,
    question: String,
    seed: [u8; 32],
    input: Trits,
    phase: Phase,
    pending: Vec<Call>,
    emitted: usize,
    levels: usize,
    escalated: bool,
    audited: bool,
    verdict: Option<Verdict>,
}

impl Deliberation {
    /// `question` is what reviewers see (it may include earlier turns);
    /// `topic` is what the gate learns on (the latest message).
    ///
    /// `seed` must be unpredictable to the models and callers (a node secret
    /// hashed with the turn): it picks audits, fence markers and the order
    /// reviewers see answers in.
    pub fn new(plan: Plan, question: String, topic: &str, seed: [u8; 32], params: Params) -> Self {
        let pending: Vec<Call> = plan
            .chambers
            .iter()
            .flatten()
            .take(params.max_calls.min(MAX_CALLS))
            .map(|member| Call {
                member: member.clone(),
                prompt: Prompt::Original,
            })
            .collect();
        let input = Trits::from_text(topic);
        Self {
            plan,
            params,
            question,
            seed,
            input,
            phase: Phase::Propose,
            emitted: pending.len(),
            pending,
            levels: 1,
            escalated: false,
            audited: false,
            verdict: None,
        }
    }

    /// The calls to make now; they may run in parallel.
    pub fn calls(&self) -> &[Call] {
        &self.pending
    }

    pub fn verdict(&self) -> Option<&Verdict> {
        self.verdict.as_ref()
    }

    /// Feed one reply per pending call, in order; `None` for a failure.
    /// Returns false when the deliberation is over, with or without a verdict.
    pub fn replies(&mut self, replies: Vec<Option<String>>, learned: &mut Learned) -> bool {
        let base = self.emitted - self.pending.len();
        let calls = std::mem::take(&mut self.pending);
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::Propose => self.on_proposals(base, calls, replies, learned),
            Phase::Review(chambers, ballots) => {
                self.on_ballots(chambers, ballots, replies, learned)
            }
            Phase::Upper(finalists, base_pick, ballots) => {
                self.on_upper(finalists, base_pick, ballots, replies, learned)
            }
            Phase::Synthesize(fallback) => self.on_synthesis(base, calls, replies, *fallback),
            Phase::Done => {}
        }
        !self.pending.is_empty()
    }

    fn on_proposals(
        &mut self,
        base: usize,
        calls: Vec<Call>,
        replies: Vec<Option<String>>,
        learned: &mut Learned,
    ) {
        let proposals: Vec<Proposal> = calls
            .into_iter()
            .zip(replies)
            .enumerate()
            .filter_map(|(i, (call, reply))| {
                let text = reply.filter(|t| !t.trim().is_empty())?;
                Some(Proposal {
                    call: base + i,
                    path: call.member.group.clone(),
                    member: call.member,
                    text,
                })
            })
            .collect();
        let chambers: Vec<Chamber> = self
            .plan
            .chambers
            .iter()
            .map(|seats| {
                let mine: Vec<Proposal> = proposals
                    .iter()
                    .filter(|p| seats.iter().any(|m| m.key() == p.member.key()))
                    .cloned()
                    .collect();
                Chamber {
                    voters: mine.iter().map(|p| p.member.clone()).collect(),
                    proposals: mine,
                }
            })
            .filter(|c| !c.proposals.is_empty())
            .collect();
        self.review(chambers, learned);
    }

    /// A stable pseudo-random value for this turn and `tag`.
    fn draw(&self, tag: &str) -> [u8; 32] {
        *blake3::keyed_hash(&self.seed, tag.as_bytes()).as_bytes()
    }

    fn nonce(&self) -> String {
        let hash = self.draw(&format!("fence {}", self.levels));
        hash[..6].iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The order `voter` sees `candidates` in, so position does not bias.
    fn shuffled(&self, voter: &str, candidates: Vec<usize>) -> Vec<usize> {
        let mut keyed: Vec<([u8; 32], usize)> = candidates
            .into_iter()
            .map(|i| (self.draw(&format!("order {} {voter} {i}", self.levels)), i))
            .collect();
        keyed.sort_unstable();
        keyed.into_iter().map(|(_, i)| i).collect()
    }

    fn ballot_call(&self, voter: &Member, proposals: &[Proposal], shown: &[usize]) -> Call {
        let texts: Vec<&str> = shown.iter().map(|i| proposals[*i].text.as_str()).collect();
        let (question, nonce) = (&self.question, self.nonce());
        let (user, max_tokens) = if voter.rank == Rank::Reflex {
            let brief = ballot::brief_prompt(question, &nonce, &texts);
            (brief, ballot::brief_tokens(texts.len()))
        } else {
            let review = ballot::review_prompt(question, &nonce, &texts);
            (review, ballot::REVIEW_TOKENS)
        };
        Call {
            member: voter.clone(),
            prompt: Prompt::Review {
                system: ballot::REVIEW_SYSTEM.to_string(),
                user,
                max_tokens,
            },
        }
    }

    fn room_for(&self, calls: usize) -> bool {
        self.emitted + calls <= self.params.max_calls.min(MAX_CALLS)
    }

    fn emit(&mut self, calls: Vec<Call>) {
        self.emitted += calls.len();
        self.pending = calls;
    }

    /// Ask every voter with at least two answers other than its own.
    fn ballots(&self, chambers: &[Chamber]) -> (Vec<Call>, Vec<Ballot>) {
        let mut calls = Vec::new();
        let mut ballots = Vec::new();
        for (c, chamber) in chambers.iter().enumerate() {
            for voter in &chamber.voters {
                let key = voter.key();
                let others: Vec<usize> = (0..chamber.proposals.len())
                    .filter(|i| !chamber.proposals[*i].member.same_model(voter))
                    .collect();
                if others.len() < 2 {
                    continue;
                }
                let shown = self.shuffled(&key, others);
                calls.push(self.ballot_call(voter, &chamber.proposals, &shown));
                ballots.push(Ballot {
                    chamber: c,
                    voter: key,
                    shown,
                });
            }
        }
        (calls, ballots)
    }

    /// Two finalists cannot judge each other, so when they are all that is
    /// left every other base member votes.
    fn seat_jury(&self, chambers: &mut [Chamber]) {
        if let [only] = chambers
            && only.proposals.len() == 2
            && only.proposals.iter().all(|p| p.path.is_empty())
        {
            only.voters = self.plan.chambers.concat();
        }
    }

    /// Put these chambers to the vote. Where nobody can vote, nested answers
    /// still move up the tree until someone can.
    fn review(&mut self, mut chambers: Vec<Chamber>, learned: &mut Learned) {
        loop {
            self.seat_jury(&mut chambers);
            let (calls, ballots) = self.ballots(&chambers);
            let affordable = self.room_for(calls.len());
            if !calls.is_empty() && affordable {
                self.phase = Phase::Review(chambers, ballots);
                self.emit(calls);
                return;
            }
            let mut proposals: Vec<Proposal> =
                chambers.into_iter().flat_map(|c| c.proposals).collect();
            let nested = proposals.iter().any(|p| !p.path.is_empty());
            if !affordable || !nested {
                by_trust(&mut proposals);
                self.conclude(proposals, None, learned);
                return;
            }
            chambers = lift(proposals, self.plan.chamber_size);
            self.levels += 1;
        }
    }

    fn on_ballots(
        &mut self,
        chambers: Vec<Chamber>,
        ballots: Vec<Ballot>,
        replies: Vec<Option<String>>,
        learned: &mut Learned,
    ) {
        let mut winners = Vec::new();
        let mut shares = Vec::new();
        for (c, chamber) in chambers.iter().enumerate() {
            let cast = ballots.iter().zip(&replies).filter(|(b, _)| b.chamber == c);
            let Some(tally) = tally(chamber.proposals.len(), cast, learned) else {
                winners.extend(chamber.proposals.iter().cloned());
                shares.push(0);
                continue;
            };
            let winner = &chamber.proposals[tally.winner];
            if tally.quorum {
                learned.peer_verdict(
                    &winner.member.key(),
                    Some(&chamber.proposals[tally.loser].member.key()),
                );
            }
            winners.push(winner.clone());
            shares.push(tally.share_milli);
        }
        let narrowed = winners.len() < chambers.iter().map(|c| c.proposals.len()).sum();
        let agreed = shares.iter().all(|s| *s >= self.params.consensus_milli);
        if let [only] = chambers.as_slice() {
            // The last round. Everything it compared stays in view for the
            // upper council, the winner first, or else the most trusted.
            let mut finalists = only.proposals.clone();
            let clear = winners.first().filter(|_| winners.len() == 1).cloned();
            if let Some(winner) = &clear {
                finalists.sort_by_key(|p| p.call != winner.call);
            }
            if shares.iter().all(|s| *s == 0) {
                // No quorum: a stray ballot only decides between equals.
                by_trust(&mut finalists);
            }
            let clear = clear.filter(|_| agreed).map(|pick| (pick, shares[0]));
            self.conclude(finalists, clear, learned);
        } else if winners.iter().any(|p| !p.path.is_empty()) {
            // Each group's winners compete one level up the tree.
            self.levels += 1;
            self.review(lift(winners, self.plan.chamber_size), learned);
        } else if narrowed && winners.len() > self.plan.chamber_size {
            // Too many finalists for one chamber: another level of chambers,
            // each delegate voting among its peers.
            self.levels += 1;
            let size = self.plan.chamber_size;
            let next = winners
                .chunks(size)
                .map(|group| Chamber {
                    voters: group.iter().map(|p| p.member.clone()).collect(),
                    proposals: group.to_vec(),
                })
                .collect();
            self.review(next, learned);
        } else if narrowed {
            // One final chamber of delegates.
            self.levels += 1;
            let next = Chamber {
                voters: winners.iter().map(|p| p.member.clone()).collect(),
                proposals: winners,
            };
            self.review(vec![next], learned);
        } else {
            self.conclude(winners, None, learned);
        }
    }

    fn audit_due(&self) -> bool {
        let draw = self.draw("audit");
        u32::from(u16::from_le_bytes([draw[0], draw[1]])) % 1_000 < self.params.audit_milli
    }

    /// The base has spoken: accept, escalate or synthesize.
    fn conclude(
        &mut self,
        finalists: Vec<Proposal>,
        clear: Option<(Proposal, u32)>,
        learned: &mut Learned,
    ) {
        if finalists.is_empty() {
            return;
        }
        let audit = clear.is_some() && self.audit_due();
        let doubt = clear.is_none() || audit || learned.wants_escalation(&self.input);
        let upper: Vec<Member> = self.plan.upper.clone();
        if doubt && !upper.is_empty() && self.escalate(&upper, &finalists, &clear, audit) {
            return;
        }
        match clear {
            Some((pick, share)) => self.accept(pick, share),
            None => self.synthesize(finalists),
        }
    }

    /// Put the finalists before the upper council. False if unaffordable.
    fn escalate(
        &mut self,
        upper: &[Member],
        finalists: &[Proposal],
        clear: &Option<(Proposal, u32)>,
        audit: bool,
    ) -> bool {
        let mut calls = Vec::new();
        let mut ballots = Vec::new();
        for voter in upper {
            let key = voter.key();
            let others: Vec<usize> = (0..finalists.len())
                .filter(|i| !finalists[*i].member.same_model(voter))
                .collect();
            if others.len() < 2 {
                continue;
            }
            let shown = self.shuffled(&key, others);
            calls.push(self.ballot_call(voter, finalists, &shown));
            ballots.push(Ballot {
                chamber: 0,
                voter: key,
                shown,
            });
        }
        // With one finalist there is nothing to rank: the chair checks it by
        // writing its own answer from it.
        if calls.is_empty() {
            let another = upper.iter().any(|m| wrote_none(m, finalists));
            if !another || !self.room_for(1) {
                return false;
            }
            self.escalated = true;
            self.audited = audit;
            self.synthesize(finalists.to_vec());
            return true;
        }
        if !self.room_for(calls.len()) {
            return false;
        }
        self.escalated = true;
        self.audited = audit;
        self.levels += 1;
        let base_pick = clear.as_ref().map(|(p, _)| p.clone());
        self.phase = Phase::Upper(finalists.to_vec(), base_pick, ballots);
        self.emit(calls);
        true
    }

    fn on_upper(
        &mut self,
        finalists: Vec<Proposal>,
        base_pick: Option<Proposal>,
        ballots: Vec<Ballot>,
        replies: Vec<Option<String>>,
        learned: &mut Learned,
    ) {
        let cast = ballots.iter().zip(&replies);
        let tally = tally(finalists.len(), cast, learned);
        match tally {
            Some(t) if t.share_milli >= self.params.consensus_milli => {
                let pick = finalists[t.winner].clone();
                if let Some(base) = &base_pick {
                    learned.escalation_taught(&self.input, base.call != pick.call);
                }
                self.accept(pick, t.share_milli);
            }
            Some(_) => self.synthesize(finalists),
            // The upper council did not answer usably: keep the base's view.
            None => match base_pick {
                Some(pick) => self.accept(pick, 0),
                None => self.synthesize(finalists),
            },
        }
    }

    fn accept(&mut self, pick: Proposal, share_milli: u32) {
        let author = Some(pick.member.key());
        self.finish(
            Source::Proposal(pick.call),
            pick.member,
            pick.text,
            share_milli,
            author,
        );
    }

    /// Who writes one answer out of several. Never a reflex model: weighing
    /// and rewriting is what they do worst, and they echo the instructions.
    fn chair(&self, finalists: &[Proposal]) -> Option<Member> {
        let best = finalists.iter().map(|p| &p.member);
        let best = best.rev().max_by_key(|m| m.rank);
        // Preferably one that wrote none of what it is judging.
        let upper = &self.plan.upper;
        let independent = upper.iter().find(|m| wrote_none(m, finalists));
        let chair = independent.or(upper.first()).or(best);
        chair.filter(|m| m.rank > Rank::Reflex).cloned()
    }

    /// Ask the chair for one answer. `finalists[0]` is the answer if that is
    /// not possible: the round's winner where there was one.
    fn synthesize(&mut self, mut finalists: Vec<Proposal>) {
        let alone = finalists.len() < 2 && !self.escalated;
        let chair = self.chair(&finalists);
        let Some(chair) = chair.filter(|_| !alone && self.room_for(1)) else {
            let pick = finalists.swap_remove(0);
            self.accept(pick, 0);
            return;
        };
        let texts: Vec<&str> = finalists.iter().map(|p| p.text.as_str()).collect();
        let user = format!(
            "Question:\n{}\n\nCandidate answers from a council, which did not settle on one:\n\n{}\
             Write the best single answer to the question. Check the candidates rather than \
             trusting them, and do not mention them or the council.",
            self.question,
            ballot::fenced(&self.nonce(), &texts)
        );
        let call = Call {
            member: chair,
            prompt: Prompt::Synthesis {
                system: ballot::REVIEW_SYSTEM.to_string(),
                user,
            },
        };
        self.levels += 1;
        // Kept so a failed chair falls back to the best finalist.
        let best = finalists.swap_remove(0);
        let author = Some(best.member.key());
        let fallback = self.draft(
            Source::Proposal(best.call),
            best.member,
            best.text,
            0,
            author,
        );
        self.phase = Phase::Synthesize(Box::new(fallback));
        self.emit(vec![call]);
    }

    fn on_synthesis(
        &mut self,
        base: usize,
        calls: Vec<Call>,
        replies: Vec<Option<String>>,
        mut fallback: Verdict,
    ) {
        let reply = replies
            .into_iter()
            .next()
            .flatten()
            .filter(|t| !t.trim().is_empty());
        if let (Some(text), Some(call)) = (reply, calls.into_iter().next()) {
            self.finish(Source::Synthesis(base), call.member, text, 0, None);
        } else {
            fallback.calls = self.emitted;
            self.verdict = Some(fallback);
        }
    }

    fn draft(
        &self,
        source: Source,
        member: Member,
        text: String,
        share_milli: u32,
        author: Option<String>,
    ) -> Verdict {
        Verdict {
            source,
            member,
            text,
            levels: self.levels,
            escalated: self.escalated,
            audited: self.audited,
            share_milli,
            calls: self.emitted,
            trace: Trace {
                input: self.input.clone(),
                author,
                escalated: self.escalated,
            },
        }
    }

    fn finish(
        &mut self,
        source: Source,
        member: Member,
        text: String,
        share_milli: u32,
        author: Option<String>,
    ) {
        self.verdict = Some(self.draft(source, member, text, share_milli, author));
        self.phase = Phase::Done;
    }
}

/// Where there is no vote to go by, the most trusted author comes first.
/// Equals keep their order.
fn by_trust(proposals: &mut [Proposal]) {
    proposals.sort_by_key(|p| std::cmp::Reverse((p.member.rank, p.member.standing)));
}

fn chamber_of(proposals: Vec<Proposal>) -> Chamber {
    Chamber {
        voters: proposals.iter().map(|p| p.member.clone()).collect(),
        proposals,
    }
}

/// Move the deepest answers one level up and seat answers that now share a
/// path together.
fn lift(mut proposals: Vec<Proposal>, size: usize) -> Vec<Chamber> {
    let deepest = proposals.iter().map(|p| p.path.len()).max().unwrap_or(0);
    let mut groups: BTreeMap<Vec<String>, Vec<Proposal>> = BTreeMap::new();
    for mut proposal in proposals.drain(..) {
        if proposal.path.len() == deepest {
            proposal.path.pop();
        }
        groups
            .entry(proposal.path.clone())
            .or_default()
            .push(proposal);
    }
    groups
        .into_values()
        .flat_map(|group| roster::chambers(group, size))
        .map(chamber_of)
        .collect()
}

/// Reputation-weighted Borda count. `share_milli` is the winner's points over
/// what it would have scored had every ballot that saw it ranked it first.
/// Without a quorum the winner is only the best guess available.
fn tally<'a>(
    count: usize,
    cast: impl Iterator<Item = (&'a Ballot, &'a Option<String>)>,
    learned: &Learned,
) -> Option<Tally> {
    let mut points = vec![0u64; count];
    let mut possible = vec![0u64; count];
    let (mut asked, mut usable) = (0, 0);
    for (ballot, reply) in cast {
        asked += 1;
        let Some(order) = reply
            .as_deref()
            .and_then(|text| ballot::parse(text, ballot.shown.len()))
        else {
            continue;
        };
        usable += 1;
        let weight = u64::from(learned.record(&ballot.voter).weight_milli());
        let top = ballot.shown.len() as u64 - 1;
        for (place, label) in order.into_iter().enumerate() {
            let candidate = ballot.shown[label];
            points[candidate] += weight * (top - place as u64);
            possible[candidate] += weight * top;
        }
    }
    // Candidates are compared by share, since authors are shown to one ballot
    // fewer than the rest.
    let share = |i: usize| (points[i] * 1_000).checked_div(possible[i]);
    let ranked = || (0..count).filter_map(|i| share(i).map(|s| (s, points[i], i)));
    let winner = ranked().max_by_key(|(s, p, i)| (*s, *p, std::cmp::Reverse(*i)))?;
    let loser = ranked().min_by_key(|(s, p, i)| (*s, *p, std::cmp::Reverse(*i)))?;
    let quorum = usable * 2 > asked;
    Some(Tally {
        winner: winner.2,
        loser: loser.2,
        share_milli: u32::try_from(winner.0).unwrap_or(0) * u32::from(quorum),
        quorum,
    })
}
