//! What improves the factory on its own: the review of patterns that a project's schedule opens a period for, and the
//! replays of a comparison, which wait for the work of requests.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::Arc;

use control::SCHEDULE_MS;
use control_testkit::{Dispatch, Reviews, assert_holds, at, number_at, on_paused_clock, read, text_at};
use cstore::{PatternPeriod, TaskKind};
use domain::Code;
use jsjson::{Object, Value, obj};
use ports::{InfrastructureFailure, STEP_SLICE_MS, StepOutcome};
use store::Kind;
use work_domain::runs::ReviewWork;

use crate::next_passes;

/// The slot of the recorded projects' daily schedule. The passes of a test begin five minutes before it.
const SLOT: &str = "2026-11-25T09:00:00Z";

fn instant(text: &str) -> i64 {
    js::date_parse(text) as i64
}

/// The project of a recorded test whose scheduled passes do what improves the factory.
struct Improving {
    dispatch: Arc<Dispatch>,
    project: String,
    /// When the scheduled pass before the test came.
    earlier: i64,
}

impl Deref for Improving {
    type Target = Dispatch;

    fn deref(&self) -> &Dispatch {
        &self.dispatch
    }
}

/// A comparison under way and the improvement request that waits for it.
struct Comparison {
    id: String,
    request: String,
}

impl Improving {
    async fn new(test: &str) -> Option<Improving> {
        let test = format!("the factory improvement duties of scheduled dispatcher passes > {test}");
        let dispatch = Dispatch::at(&test, "dispatchPass", |all| all).await?;
        // The passes read two pull requests.
        dispatch.answer_source_of(dispatch.case);
        Reviews::of(&dispatch, dispatch.case).gate.open();
        let project = dispatch.one(Kind::Projects, |_| true).await.text("id");
        let earlier = dispatch.clock.now() - SCHEDULE_MS;
        Some(Improving { dispatch, project, earlier })
    }

    /// Runs the scheduled passes of the next minutes.
    async fn passes(&self, passes: usize) {
        self.dispatch.schedule(next_passes(self, self.earlier, passes)).await.assert_handed_over();
    }

    /// Takes the steps of the run's conductor until it ends.
    async fn conduct(&self, run: &str) {
        // Recorded work ends within a few steps.
        for _ in 0..40 {
            let conductor = text_at(&self.record(Kind::Runs, run).await, "conductor.id");
            if conductor.is_empty() {
                return;
            }
            match self.step(run, &conductor, STEP_SLICE_MS).await {
                StepOutcome::Continue => {}
                StepOutcome::Wait { until } => self.clock.until(until).await,
                StepOutcome::End => return,
            }
        }
        panic!("the conductor of {run} did not end");
    }

    /// The queued or running work of requests: no replay, and not the improvement request that waits for its comparison.
    async fn request_work(&self) -> Vec<Object> {
        let is_waiting =
            |run: &Object| !run.truthy("benchmark") && matches!(&*run.text("status"), "queued" | "running");
        self.matching(Kind::Runs, is_waiting).await
    }

    /// Takes the steps of the work of requests that has a conductor until it ends.
    async fn conduct_request_work(&self) {
        for run in self.request_work().await {
            self.conduct(&run.text("id")).await;
        }
    }

    async fn cancel_work(&self, run: &str) {
        self.cancel(run).await;
        self.conduct(run).await;
        assert_eq!(self.record(Kind::Runs, run).await.text("status"), "cancelled");
    }

    /// Runs the scheduled pass that gives the improvement request of the finished pattern review its conductor, and the
    /// steps that build a definition and start its comparison. The request work that the same pass queued still waits.
    async fn compare(&self) -> Comparison {
        let is_queued = |run: &Object| run.truthy("improvement") && run.text("status") == "queued";
        let request = self.one(Kind::Runs, is_queued).await.text("id");
        self.passes(1).await;
        self.conduct(&request).await;
        let id = text_at(&self.record(Kind::Runs, &request).await, "improvement.benchmarkId");
        let comparison = Comparison { id, request };
        self.assert_waits_for(&comparison).await;
        let compared = self.record(Kind::Benchmarks, &comparison.id).await;
        assert_eq!(compared.text("status"), "running");
        assert!(compared.array("cases").is_some_and(|cases| !cases.is_empty()), "{}", compared.to_json());
        assert!(!self.request_work().await.is_empty(), "no request work waits");
        comparison
    }

    async fn assert_waits_for(&self, comparison: &Comparison) {
        let waits = [("status", "awaiting_external".into()), ("stage", "benchmark".into())];
        assert_holds(&self.record(Kind::Runs, &comparison.request).await, &waits);
    }

    /// The replays of the comparison, in the order they were queued.
    async fn replays(&self, comparison: &Comparison) -> Vec<Object> {
        let is_replay = |run: &Object| text_at(run, "benchmark.id") == comparison.id;
        let mut replays = self.matching(Kind::Runs, is_replay).await;
        replays.sort_by_key(|run| number_at(run, "createdAt"));
        replays
    }

    async fn assert_replays(&self, comparison: &Comparison, statuses: &[&str]) {
        let replays = self.replays(comparison).await;
        assert_eq!(replays.iter().map(|run| run.text("status")).collect::<Vec<_>>(), statuses);
    }

    /// Runs scheduled passes, and the work of requests after each, until the comparison's first replay has a conductor.
    async fn first_running_replay(&self, comparison: &Comparison) -> Object {
        for _ in 0..8 {
            self.conduct_request_work().await;
            self.passes(1).await;
            let replays = self.replays(comparison).await;
            if let Some(first) = replays.into_iter().find(|run| run.truthy("conductor")) {
                assert_eq!(first.text("status"), "running");
                return first;
            }
        }
        panic!("no replay of the comparison started");
    }

    /// Answers the work of the comparison's replay as the recorded replay's was, whose run has another id.
    fn answer_replay(&self) {
        let recorded = self.case.first(Kind::Runs, |run| run.truthy("benchmark"));
        let recorded = recorded.first().expect("the recorded replay").text("id");
        let mut works = HashMap::new();
        for asked in self.case.asked("runner", "perform") {
            let input = asked.args[0].as_object().expect("the input of the work");
            if text_at(input, "run.id") == recorded {
                works.insert(input.text("phase"), asked.answer.clone());
            }
        }
        self.runner.performed.set(move |work| {
            let answer = works.get(&work.phase()).ok_or(InfrastructureFailure::new(Code::ToolUnavailable))?;
            Ok(read(answer.clone()))
        });
    }

    /// The periods of the project's schedule, as its administrator lists them.
    async fn periods(&self) -> Vec<PatternPeriod> {
        let listed = self.services.pattern_periods.list(&self.ctx, "admin", &self.project).await;
        listed.expect("the project's periods").into_iter().map(|period| period.value).collect()
    }

    /// Sets the project's status as its administrator does.
    async fn set_status(&self, status: &str) {
        let project = self.record(Kind::Projects, &self.project).await;
        let change = Value::from(obj! { "revision" => project.member("revision"), "status" => status });
        self.services.projects.change(&self.ctx, "admin", &self.project, &change).await.expect("the change");
    }
}

#[test]
fn the_period_of_a_daily_schedule_opens_at_the_first_tick_after_its_slot() {
    on_paused_clock(async || {
        for (interval, first_tick) in [(30_000, "2026-11-25T09:00:10Z"), (600_000, "2026-11-25T09:05:10Z")] {
            let test = format!(
                "opens the period of a daily schedule at the first tick after its slot when the project is polled every \
                 {interval} ms"
            );
            let Some(improving) = Improving::new(&test).await else { return };
            let definition = improving.one(Kind::FactoryDefinitions, |_| true).await;
            assert_holds(&definition, &[("operations.pollIntervalMs", interval.into())]);
            let mut periods = Vec::new();
            while periods.is_empty() && improving.clock.now() < instant(SLOT) + 20 * SCHEDULE_MS {
                improving.passes(1).await;
                periods = improving.periods().await;
            }
            let [period] = &*periods else { panic!("one period: {periods:?}") };
            assert_eq!((period.to as i64, period.created_at as i64), (instant(SLOT), instant(first_tick)));
        }
    });
}

#[test]
fn a_project_that_is_not_active_opens_no_period_until_it_is_active_again() {
    on_paused_clock(async || {
        for status in ["paused", "disconnected"] {
            let test = format!("for a {status} project > opens no scheduled period");
            let Some(improving) = Improving::new(&test).await else { return };
            let project = improving.record(Kind::Projects, &improving.project).await;
            assert_holds(&project, &[("status", status.into())]);
            // From five minutes before the slot until well after it.
            improving.passes(15).await;
            assert!(improving.clock.now() > instant(SLOT) + 5 * SCHEDULE_MS);
            assert_eq!(improving.periods().await, []);

            improving.set_status("active").await;
            let resumed_at = improving.clock.now();
            improving.passes(1).await;
            let [period] = &*improving.periods().await else { panic!("one period") };
            assert_eq!(period.to as i64, instant(SLOT));
            assert!(period.created_at as i64 >= resumed_at, "opened at {}", period.created_at);
        }
    });
}

#[test]
fn a_comparison_replays_its_first_case_once_the_request_work_it_waited_for_ended() {
    on_paused_clock(async || {
        let test = "queues a started comparison’s first replay at a scheduled pass once the request work it waited for ended";
        let Some(improving) = Improving::new(test).await else { return };
        let comparison = improving.compare().await;
        // Each pass gives a place to some of the request work, which then ends.
        for _ in 0..8 {
            improving.conduct_request_work().await;
            improving.assert_replays(&comparison, &[]).await;
            if improving.request_work().await.is_empty() {
                break;
            }
            improving.passes(1).await;
        }
        improving.passes(1).await;
        let [replay] = &*improving.replays(&comparison).await else { panic!("one replay") };
        assert!(matches!(&*replay.text("status"), "queued" | "running"), "{}", replay.to_json());
        // The improvement request that waits for the comparison holds none of its replays back.
        improving.assert_waits_for(&comparison).await;
    });
}

#[test]
fn a_comparison_replays_the_next_case_once_the_request_work_that_came_meanwhile_ended() {
    on_paused_clock(async || {
        let test = "queues the next replay at a scheduled pass once the request work it waited for ended";
        let Some(improving) = Improving::new(test).await else { return };
        let comparison = improving.compare().await;
        let first = improving.first_running_replay(&comparison).await;

        // The work of another request comes in while the replay runs.
        let (ctx, services, project) = (&improving.ctx, &improving.services, &improving.project);
        let input = Value::from(obj! { "title" => "Later", "body" => "Analyse later." });
        let request = services.requests.create(ctx, "admin", project, &input, None).await.expect("a request").value;
        let (analysis, request) = (TaskKind::Analysis, Some(&*request.id));
        let queued = services.runs.enqueue(ctx, "admin", project, analysis, request, ReviewWork::default()).await;
        let work = queued.expect("the work of the request").value.id;
        improving.answer_replay();
        improving.conduct(&first.text("id")).await;
        improving.assert_replays(&comparison, &["completed"]).await;
        improving.passes(1).await;
        assert_eq!(improving.record(Kind::Runs, &work).await.text("status"), "running");
        improving.assert_replays(&comparison, &["completed"]).await;

        improving.cancel_work(&work).await;
        improving.assert_replays(&comparison, &["completed"]).await;
        improving.passes(1).await;
        let [_, next] = &*improving.replays(&comparison).await else { panic!("two replays") };
        assert!(matches!(&*next.text("status"), "queued" | "running"), "{}", next.to_json());
        let replayed = |run: &Object| (at(run, "benchmark.caseKey").clone(), at(run, "benchmark.arm").clone());
        assert_ne!(replayed(next), replayed(&first));
    });
}

#[test]
fn a_comparison_of_a_project_that_is_not_active_replays_nothing_until_it_is_active_again() {
    on_paused_clock(async || {
        for status in ["paused", "disconnected"] {
            let test = format!("for a {status} project > queues no replay of its comparison");
            let Some(improving) = Improving::new(&test).await else { return };
            let comparison = improving.compare().await;
            improving.set_status(status).await;
            for run in improving.request_work().await {
                improving.cancel_work(&run.text("id")).await;
            }
            improving.passes(5).await;
            improving.assert_replays(&comparison, &[]).await;

            improving.set_status("active").await;
            improving.passes(1).await;
            improving.assert_replays(&comparison, &["queued"]).await;
        }
    });
}
