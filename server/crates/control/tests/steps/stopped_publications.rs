//! A publication whose process stops inside it, and the passes of another process that recover it from the same records.

use std::sync::Arc;

use base::Result;
use control::{StepAnswer, StepLimits};
use control_testkit::{FakeSource, Gate, Repository, assert_holds, on_paused_clock, text_at};
use domain::{Code, code_of, fail};
use futures::FutureExt;
use jsjson::{Object, Value};
use platform::Dependencies;
use ports::STOPPED_ADMISSION_MS;
use store::Kind;
use tokio::task::JoinHandle;

use crate::change::{Change, one_tick, step_event, step_within};

/// How far the write got before its process stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// Nothing was sent.
    Unsent,
    /// Sending began, and the provider made nothing.
    Sent,
    /// The provider made the pull request, and its answer was lost.
    Created,
}

/// A change whose conductor's step stopped as it published the change, and a process that runs the passes since.
struct Stopped {
    change: Change,
    /// The repository both processes write to.
    repository: Arc<Repository>,
    /// What the stopped process wrote through.
    source: Arc<FakeSource>,
    /// The receipt of the publication.
    receipt: String,
    wakes: Gate,
    step: JoinHandle<Result<StepAnswer>>,
}

impl Stopped {
    /// The change of the one recorded test whose name contains `test`; None skips the test.
    async fn at(test: &str, stop: Stop) -> Option<Stopped> {
        let change = Change::queued(&format!("recovered by dispatcher passes only > {test}")).await?;
        let repository = Repository::of(&change);
        let source = Arc::new(FakeSource::new());
        let mut publishing = change.another_with(|all| Dependencies { source: Some(source.clone()), ..all });
        publishing.source = source.clone();
        publishing.answer_source_of(change.case);
        let (stopped, wakes) = (Gate::closed(), Gate::closed());
        let stops = {
            let gates = (stopped.clone(), wakes.clone());
            move || {
                let (stopped, wakes) = gates.clone();
                async move {
                    stopped.open();
                    wakes.passed().await;
                }
            }
        };
        if stop == Stop::Unsent {
            source.writing.wait(move |_| stops().map(Ok));
        } else {
            let repository = repository.clone();
            source.on("publish").wait(move |asked| {
                if stop == Stop::Created {
                    repository.publish(&asked).expect("the pull request");
                }
                stops().map(|()| fail(Code::ProviderUnavailable))
            });
        }
        let conductor = change.claimed().await;
        let event = step_event(&change.run, &conductor, 0);
        let step = tokio::spawn(async move { step_within(&publishing, &event, StepLimits::default()).await });
        stopped.passed().await;
        change.conductors.end(&conductor);
        let receipt = change.one(Kind::Operations, |operation| text_at(operation, "targetId") == change.run).await;
        let is_transmitted = stop != Stop::Unsent;
        assert_holds(
            &receipt,
            &[("kind", "publish".into()), ("state", "sent".into()), ("transmissionStarted", is_transmitted.into())],
        );
        let receipt = text_at(&receipt, "id");
        Some(Stopped { change, repository, source, receipt, wakes, step })
    }

    /// Runs passes that long after now.
    async fn passes_after(&self, after_ms: i64, passes: usize) {
        self.change.clock.pass(after_ms).await;
        for _ in 0..passes {
            self.change.pass(one_tick()).await;
        }
    }

    async fn receipt(&self) -> Object {
        self.change.dispatch.record(Kind::Operations, &self.receipt).await
    }

    /// Publishes the change as a person asks for it, and answers the id of its pull request.
    async fn publish(&self) -> Result<String> {
        let actor = self.change.user("admin").await;
        let project = text_at(&self.change.record().await, "projectId");
        let delivery = &self.change.services.delivery;
        let pull = delivery.publish_run(&self.change.ctx, &actor, &project, &self.change.run).await?;
        Ok(pull.value.id)
    }

    /// Lets the stopped process go on. Fails unless its step lost the run, and records nothing.
    async fn assert_wakes_in_vain(&mut self) {
        let before = (self.change.record().await, self.receipt().await);
        self.wakes.open();
        let woken = (&mut self.step).await.expect("the task of the step");
        assert_eq!(code_of(&woken.expect_err("a step that lost its run")), Code::Conflict);
        assert_eq!((self.change.record().await, self.receipt().await), before);
    }
}

#[test]
fn a_transmitted_publication_without_a_visible_result_awaits_confirmation_and_nothing_is_sent_again() {
    on_paused_clock(async || {
        let test = "shows a transmitted publication without a visible result";
        let Some(mut stopped) = Stopped::at(test, Stop::Sent).await else { return };
        stopped.passes_after(STOPPED_ADMISSION_MS + 1_000, 2).await;
        let waiting = [
            ("status", "awaiting_external".into()),
            ("stage", "publication_waiting".into()),
            ("reason", "outcome_unknown".into()),
            ("resultId", Value::Null),
        ];
        assert_holds(&stopped.change.record().await, &waiting);
        let sent = [("state", "sent".into()), ("transmissionStarted", true.into())];
        assert_holds(&stopped.receipt().await, &sent);
        // While it is unclear, no other write of the change gets through either.
        let refused = stopped.publish().await.expect_err("a publication while another is unclear");
        assert_eq!(code_of(&refused), Code::OutcomeUnknown);
        assert_eq!(stopped.repository.publications(), 0);
        assert!(stopped.change.list(Kind::Pulls).await.is_empty());
        stopped.assert_wakes_in_vain().await;
    });
}

#[test]
fn an_admitted_publication_that_sent_nothing_is_released_once_its_step_surely_ended_and_published_once() {
    on_paused_clock(async || {
        let test = "releases an admitted publication that sent nothing";
        let Some(mut stopped) = Stopped::at(test, Stop::Unsent).await else { return };
        // The step that admitted it may still run, so a pass leaves it alone.
        stopped.passes_after(60_000, 1).await;
        let admitted = [("state", "sent".into()), ("transmissionStarted", false.into())];
        assert_holds(&stopped.receipt().await, &admitted);
        assert_holds(&stopped.change.record().await, &[("stage", "checks_passed".into())]);
        // Past the longest invocation that could have admitted it, nothing can send it any more.
        stopped.passes_after(STOPPED_ADMISSION_MS, 2).await;
        let released = [("state", "failed".into()), ("transmissionStarted", false.into())];
        assert_holds(&stopped.receipt().await, &released);
        let waiting = [
            ("status", "awaiting_external".into()),
            ("stage", "publication_waiting".into()),
            ("resultId", Value::Null),
        ];
        assert_holds(&stopped.change.record().await, &waiting);
        assert_eq!(stopped.repository.publications(), 0);

        let pull = stopped.publish().await.expect("the pull request");
        let published = [("status", "completed".into()), ("resultId", (&*pull).into())];
        assert_holds(&stopped.change.record().await, &published);
        assert_holds(&stopped.receipt().await, &[("state", "confirmed".into())]);
        assert_eq!(stopped.repository.publications(), 1);

        // The admission of the stopped step authorizes nothing any more.
        stopped.assert_wakes_in_vain().await;
        assert!(!stopped.source.operations().contains(&"publish"), "the woken step was let write");
        assert_eq!(stopped.repository.publications(), 1);
    });
}

#[test]
fn a_pull_request_the_provider_made_before_the_step_stopped_is_read_back_and_stays_the_only_one() {
    on_paused_clock(async || {
        let test = "reads back a PR the provider made before the step stopped";
        let Some(mut stopped) = Stopped::at(test, Stop::Created).await else { return };
        stopped.passes_after(STOPPED_ADMISSION_MS + 1_000, 2).await;
        let [pull] = &*stopped.change.list(Kind::Pulls).await else { panic!("one pull request") };
        let published = [
            ("status", "completed".into()),
            ("stage", "published".into()),
            ("resultId", pull.member("id").clone()),
        ];
        assert_holds(&stopped.change.record().await, &published);
        assert_holds(&stopped.receipt().await, &[("state", "confirmed".into())]);
        stopped.assert_wakes_in_vain().await;
        assert_eq!(stopped.repository.publications(), 1);
    });
}
