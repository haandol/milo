//! The judgement of work whose allowance ends beside the reads of tickets, and that no conductor follows.

use base::Error;
use control::TERMINATION_GRACE_MS;
use control_testkit::{assert_holds, number_at, on_paused_clock};
use cstore::Run;
use jsjson::Object;
use rules::budget;
use store::Kind;

use crate::scene::{LATENCY_MS, RunningWork};
use crate::trackers::Answers;

impl RunningWork {
    /// Ends the execution of the work's conductor without a notice, and lets the state machine refuse new ones.
    pub async fn lose_conductor(&self) {
        self.conductors.end(&self.conductor_of(&self.run_id).await);
        self.conductors.lose_starts(true);
    }

    /// Fails unless the end of the work could not be confirmed.
    pub async fn assert_unconfirmed(&self) {
        let unconfirmed = [("status", "unknown".into()), ("stage", "termination_unknown".into())];
        assert_holds(&self.run().await, &unconfirmed);
    }

    /// Sets the active time the work may take so that it is used up at the instant.
    async fn end_allowance_at(&self, at: i64) {
        let now = self.clock.now();
        let run = self.scene.run(&self.run_id).await;
        let runs: Vec<Run> = self.of_project(Kind::Runs, &self.project).await.into_iter().map(typed).collect();
        let used = budget::used(&runs, &run, now as f64).expect("what the runs used");
        let mut allowance = budget::run_budget(&run);
        allowance.limits.active_ms = (at - now) as f64 + used.active_ms;
        let allowance = jsjson::to_value(&allowance).expect("the allowance");
        self.edit(Kind::Runs, &self.run_id, |run| {
            run.set("budget", allowance);
        })
        .await;
    }
}

fn typed(run: Object) -> Run {
    jsjson::from_value(run.into()).expect("a run")
}

/// The work whose allowance ends `offset` ms into the minute after the first pass, just before a scheduled pass comes, and
/// that no conductor can follow. It runs beside a project whose tracker answers its reads so.
async fn work_out_of_time(test: &str, answers: Answers, offset: i64) -> Option<(RunningWork, i64)> {
    let work = RunningWork::beside(test, 1, answers).await?;
    let ends_at = work.minute(1) + offset;
    work.end_allowance_at(ends_at).await;
    work.lose_conductor().await;
    Some((work, ends_at))
}

const OTHER_TRACKERS: [(bool, Answers); 2] = [(false, Answers::AtOnce), (true, Answers::Never)];

#[test]
fn a_scheduled_pass_judges_before_it_reads_a_tracker_so_a_grace_ends_in_time() {
    on_paused_clock(async || {
        for (never_answers, answers) in OTHER_TRACKERS {
            let test = format!(
                "comes before any tracker read of the pass, so work no conductor can follow is marked unconfirmed within \
                 30 s of its allowance end (another tracker never answers: {never_answers})"
            );
            let Some((work, ends_at)) = work_out_of_time(&test, answers, 36_000).await else { return };
            let scheduled = work.passes_after(2, Vec::new()).await;
            scheduled.assert_handed_over();
            work.assert_unconfirmed().await;
            let marked_after = number_at(&work.run().await, "updatedAt") - ends_at;
            assert!(marked_after <= TERMINATION_GRACE_MS + LATENCY_MS, "marked {marked_after} ms after it");
            let (judged_at, reads) = (work.runs.judgements(), work.trackers.reads());
            for pass in scheduled.ran {
                let earlier = judged_at.iter().filter(|at| **at < pass.begun).count();
                assert!(judged_at.len() > earlier, "no judgement in {pass:?}");
                let first = reads.iter().find(|read| read.sent >= pass.begun);
                assert!(
                    first.is_none_or(|read| read.judgements > earlier),
                    "{first:?} before a judgement of {pass:?}"
                );
            }
        }
    });
}

#[test]
fn work_whose_conductor_may_still_run_is_marked_as_its_grace_ends_while_the_executions_cannot_be_read() {
    on_paused_clock(async || {
        for (never_answers, answers) in OTHER_TRACKERS {
            let test = format!(
                "marks work whose conductor may still run unconfirmed at the end of its grace while the running \
                 executions cannot be read (another tracker never answers: {never_answers})"
            );
            let Some((work, ends_at)) = work_out_of_time(&test, answers, 32_000).await else { return };
            work.conductors.answer_live(|_| Err(Error::msg("the executions cannot be read")));
            work.passes_after(2, Vec::new()).await.assert_handed_over();
            work.assert_unconfirmed().await;
            let marked_after = number_at(&work.run().await, "updatedAt") - ends_at;
            let in_time = TERMINATION_GRACE_MS..=TERMINATION_GRACE_MS + LATENCY_MS;
            assert!(in_time.contains(&marked_after), "marked {marked_after} ms after the allowance ended");
        }
    });
}
