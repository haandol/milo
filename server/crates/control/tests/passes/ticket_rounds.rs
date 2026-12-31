//! A ticket's work whose round goes on while a person moves or deletes the ticket.

use std::ops::Deref;
use std::sync::Arc;

use control::{PassOptions, Status};
use control_testkit::{
    ConductedWork, Dispatch, Gate, Happening, Repository, Schedule, World, assert_holds, at, on_paused_clock,
    recorded, text_at, ticket,
};
use domain::{Code, code_of, fail};
use jsjson::{Object, Value, arr};
use ports::{Observation, StepOutcome};
use store::Kind;

use crate::next_passes;

const CHANGES: &str = "a followed round whose ticket changes > ";
const UNCONFIRMED: &str = "held work whose end is not confirmed yet > ";

/// The recorded tests' one ticket.
const TICKET: &str = "701";

/// How long after a pass began the conductor of the work takes its next step.
const NEXT_STEP_MS: i64 = 10_000;

/// Code work of a ticket. The first pass gave it its conductor, whose first step started a round that goes on.
struct TicketRound {
    work: Arc<ConductedWork>,
    request: String,
    /// When the first pass came.
    first: i64,
}

impl Deref for TicketRound {
    type Target = ConductedWork;

    fn deref(&self) -> &ConductedWork {
        &self.work
    }
}

impl TicketRound {
    async fn new(test: &str) -> Option<TicketRound> {
        let case = recorded().case(test);
        let world = World::at(case.call("dispatchPass", 0), |all| all).await?;
        world.answer_source_of(case);
        world.tracker.set_ticket(TICKET, ticket("In Progress", 7));
        let request = world.one(Kind::Requests, |request| text_at(request, "source.objectId") == TICKET).await;
        let first = world.clock.now();
        assert_eq!(world.scheduled_pass().await.expect("a pass that ends"), Status::Dispatched);
        let work = ConductedWork::over(world, case).await;
        Some(TicketRound { work, request: text_at(&request, "id"), first })
    }

    /// Makes the next publication go on only until it is admitted and nothing of it is sent yet. Answers what tells that it
    /// is, and what lets it go on.
    fn stop_before_sending(&self) -> (Gate, Gate) {
        let (admitted, goes_on) = (Gate::closed(), Gate::closed());
        let gates = (admitted.clone(), goes_on.clone());
        self.dispatch.source.writing.wait(move |_| {
            let (admitted, goes_on) = gates.clone();
            async move {
                admitted.open();
                goes_on.passed().await;
                Ok(())
            }
        });
        (admitted, goes_on)
    }

    /// Moves the ticket to the state, or deletes it.
    fn move_ticket(&self, state: Option<&str>) {
        let tracker = &self.dispatch.tracker;
        match state {
            Some(state) => tracker.set_ticket(TICKET, ticket(state, 7)),
            None => tracker.remove_ticket(TICKET),
        }
    }

    /// The scheduled pass that comes next, alone.
    fn next_pass(&self) -> Schedule {
        next_passes(&self.dispatch, self.first, 1)
    }

    /// Runs it.
    async fn pass(&self) {
        self.dispatch.schedule(self.next_pass()).await.assert_handed_over();
    }

    /// Runs it while the first conductor goes on, whose next step ends the work.
    async fn pass_with_last_step(&self) {
        let (work, pass) = (self.work.clone(), self.next_pass());
        let step = Happening::new(pass.start + NEXT_STEP_MS, async move {
            assert_eq!(work.dispatch.step(&work.run, &work.conductor, 5_000).await, StepOutcome::End);
        });
        self.dispatch.schedule(Schedule { happenings: vec![step], ..pass }).await.assert_handed_over();
    }

    async fn request(&self) -> Object {
        self.dispatch.record(Kind::Requests, &self.request).await
    }

    /// Fails unless the request holds its work for this reason, or holds nothing.
    async fn assert_hold(&self, reason: Option<&str>) {
        let request = self.request().await;
        assert_eq!(request.object("hold").map(|hold| hold.text("reason")).as_deref(), reason);
    }

    /// Fails unless the work ended with a change that is published or needs no more.
    async fn assert_finished(&self) {
        let status = self.record().await.text("status");
        assert!(matches!(&*status, "completed" | "awaiting_external"), "the work is {status}");
    }

    /// Fails unless the work is the request's only one.
    async fn assert_only_change(&self) {
        let changes = self.dispatch.matching(Kind::Runs, |run| run.text("kind") == "change").await;
        assert_eq!(changes.iter().map(|run| run.text("id")).collect::<Vec<_>>(), [&*self.run]);
    }

    /// Lets each read of the work's execution show this.
    fn show_execution(&self, shows: Observation) {
        self.dispatch.runner.observed.set(move |_| Ok(shows));
    }
}

fn held() -> [(&'static str, Value); 3] {
    [("status", "cancelled".into()), ("stage", "held".into()), ("rounds", 1.into())]
}

/// The recorded test's round after a pass that saw the ticket in this state, or gone, and the conductor's step that held
/// the work for this reason.
async fn held_round(test: &str, state: Option<&str>, reason: &str) -> Option<TicketRound> {
    let round = TicketRound::new(test).await?;
    round.move_ticket(state);
    round.pass_with_last_step().await;
    round.assert_hold(Some(reason)).await;
    assert_holds(&round.record().await, &held());
    round.assert_execution_stopped();
    round.assert_nothing_else();
    Some(round)
}

const LEFT_AND_BACK: &str = "stops at its next step once the ticket left the active states, and continues";

#[test]
fn a_round_stops_at_its_next_step_once_its_ticket_left_the_work_states_and_goes_on_once_it_is_back() {
    on_paused_clock(async || {
        for (test, state, reason) in [
            (LEFT_AND_BACK, Some("Backlog"), "inactive"),
            ("stops when the ticket moves back to a state the profile does not select", Some("Todo"), "inactive"),
            ("stops when its ticket is deleted, and continues if the ticket is seen again", None, "missing"),
        ] {
            let Some(round) = held_round(&format!("{CHANGES}{test}"), state, reason).await else { return };
            round.move_ticket(Some("In Progress"));
            round.pass().await;
            round.assert_hold(None).await;
            let resumed = round.record().await;
            assert_holds(&resumed, &[("status", "running".into()), ("rounds", 1.into())]);
            let started = round.conductors_started();
            assert_eq!(started.len(), 2, "{started:?}");
            assert_holds(&resumed, &[("conductor.id", (&*started[1]).into())]);
        }
    });
}

#[test]
fn work_that_was_held_ends_with_another_round_of_a_new_conductor() {
    on_paused_clock(async || {
        let test = format!("{CHANGES}{LEFT_AND_BACK}");
        let Some(round) = held_round(&test, Some("Backlog"), "inactive").await else { return };
        round.move_ticket(Some("In Progress"));
        round.dispatch.runner.release();
        round.work.schedule(round.next_pass()).await.assert_handed_over();
        round.assert_finished().await;
        assert_holds(&round.record().await, &[("rounds", 2.into())]);
        round.assert_only_change().await;
    });
}

/// Someone resumes the work once a publication of what it made, asked for by a person, is admitted, before anything of it is
/// sent: the resumed work stays as it is, and is not taken for published.
#[test]
fn work_that_is_resumed_as_its_change_is_about_to_be_published_goes_on_unpublished() {
    on_paused_clock(async || {
        let Some(round) = TicketRound::new(&format!("{CHANGES}{LEFT_AND_BACK}")).await else { return };
        let (dispatch, repository) = (&round.dispatch, Repository::of(&round.dispatch));
        dispatch.source.writing.set(|_| fail(Code::ProviderUnavailable));
        dispatch.runner.release();
        assert_eq!(dispatch.step(&round.run, &round.conductor, 5_000).await, StepOutcome::End);
        assert_holds(&round.record().await, &[("status", "awaiting_external".into()), ("resultId", Value::Null)]);

        let (admitted, goes_on) = round.stop_before_sending();
        let (actor, project) = (dispatch.user("admin").await, text_at(&round.record().await, "projectId"));
        let work = round.work.clone();
        let publishing = tokio::spawn(async move {
            let dispatch = &work.dispatch;
            dispatch.services.delivery.publish_run(&dispatch.ctx, &actor, &project, &work.run).await.map(drop)
        });
        admitted.passed().await;
        let resumed = dispatch.edit(Kind::Runs, &round.run, |run| {
            run.set("status", "queued").set("stage", "queued").set("reason", Value::Null);
        });
        let resumed = resumed.await;
        goes_on.open();
        let refused = publishing.await.expect("the publication").expect_err("resumed work");
        assert_eq!(code_of(&refused), Code::NotReady);
        assert_eq!(round.record().await, resumed);
        assert_eq!(repository.publications(), 0);
    });
}

/// The ticket leaves once the publication is admitted, before anything of it is sent.
#[test]
fn a_change_that_finished_as_its_ticket_left_the_work_states_is_published_once_it_is_back() {
    on_paused_clock(async || {
        let Some(round) = TicketRound::new(&format!("{CHANGES}{LEFT_AND_BACK}")).await else { return };
        let (dispatch, repository) = (&round.dispatch, Repository::of(&round.dispatch));
        let (admitted, goes_on) = round.stop_before_sending();
        dispatch.runner.release();
        let work = round.work.clone();
        let step = tokio::spawn(async move { work.dispatch.step(&work.run, &work.conductor, 5_000).await });
        admitted.passed().await;
        round.move_ticket(Some("Backlog"));
        round.pass().await;
        round.assert_hold(Some("inactive")).await;
        goes_on.open();
        assert_eq!(step.await.expect("the step"), StepOutcome::End);
        dispatch.conductors.end(&round.conductor);

        // No pass publishes it, or starts a conductor for it, while the hold lasts.
        dispatch.schedule(next_passes(dispatch, round.first, 5)).await.assert_handed_over();
        let unpublished = [
            ("status", "completed".into()),
            ("stage", "publication_waiting".into()),
            ("resultId", Value::Null),
            ("rounds", 1.into()),
        ];
        assert_holds(&round.record().await, &unpublished);
        round.assert_first_conductor_kept().await;
        assert_eq!(repository.publications(), 0);
        assert!(dispatch.list(Kind::Pulls).await.is_empty());

        round.move_ticket(Some("In Progress"));
        round.work.schedule(next_passes(dispatch, round.first, 2)).await.assert_handed_over();
        round.assert_hold(None).await;
        let [pull] = &*dispatch.list(Kind::Pulls).await else { panic!("one pull request") };
        let published =
            [("status", "completed".into()), ("resultId", pull.member("id").clone()), ("rounds", 1.into())];
        assert_holds(&round.record().await, &published);
        assert_eq!(repository.publications(), 1);
        round.assert_only_change().await;
    });
}

#[test]
fn a_round_goes_on_when_its_ticket_moves_to_another_work_state() {
    on_paused_clock(async || {
        let test = format!("{CHANGES}keeps running when a person moves the ticket back to another active state");
        let Some(round) = TicketRound::new(&test).await else { return };
        round.move_ticket(Some("Todo"));
        round.pass().await;
        round.assert_hold(None).await;
        assert_holds(&round.request().await, &[("ticket.state", "Todo".into())]);
        round.dispatch.runner.release();
        let outcome = round.dispatch.step(&round.run, &round.conductor, 5_000).await;
        assert_eq!(outcome, StepOutcome::End);
        round.assert_finished().await;
        assert_holds(&round.record().await, &[("rounds", 1.into())]);
    });
}

#[test]
fn a_round_is_cancelled_once_its_ticket_reached_an_end_state_and_never_starts_again() {
    on_paused_clock(async || {
        let test = format!("{CHANGES}cancels the work once the ticket reaches a terminal state");
        let Some(round) = TicketRound::new(&test).await else { return };
        round.move_ticket(Some("Done"));
        round.pass_with_last_step().await;
        assert_holds(&round.request().await, &[("state", "cancelled".into())]);
        round.assert_ended("cancelled").await;
        round.pass().await;
        round.assert_ended("cancelled").await;
        round.assert_only_change().await;
    });
}

/// The recorded test's round once no conductor could follow it any more and the ticket left the work states: the hold asked
/// the work to stop, and its end was not confirmed. New conductors start again, and a read of the execution shows nothing.
async fn unconfirmed_round(test: &str) -> Option<TicketRound> {
    let round = TicketRound::new(&format!("{UNCONFIRMED}{test}")).await?;
    let conductors = &round.dispatch.conductors;
    round.show_execution(Observation::Unknown);
    conductors.end(&round.conductor);
    conductors.lose_starts(true);
    round.move_ticket(Some("Backlog"));
    round.pass().await;
    round.assert_hold(Some("inactive")).await;
    round.pass().await;
    round.assert_marked().await;
    assert_holds(&round.record().await, &[("cancelRequested", true.into()), ("stoppedByHold", true.into())]);
    conductors.lose_starts(false);
    Some(round)
}

/// Fails unless the work goes on within the allowance it had when its end was unconfirmed, as the administrator's.
async fn assert_resumed(round: &TicketRound, unconfirmed: &Object) {
    round.assert_hold(None).await;
    let resumed = round.record().await;
    let status = resumed.text("status");
    assert!(matches!(&*status, "queued" | "running"), "the work is {status}");
    let goes_on = [
        ("rounds", 1.into()),
        ("cancelRequested", false.into()),
        ("stoppedByHold", false.into()),
        ("activeMs", at(unconfirmed, "activeMs").clone()),
        ("resumedBy", arr!["admin"]),
    ];
    assert_holds(&resumed, &goes_on);
    round.assert_only_change().await;
}

#[test]
fn held_work_goes_on_once_its_end_shows_after_its_ticket_came_back() {
    on_paused_clock(async || {
        let test = "continues the same run once its end shows after the ticket came back";
        let Some(round) = unconfirmed_round(test).await else { return };
        let unconfirmed = round.record().await;
        // The hold ends while the end is still open, which nothing can resume.
        round.move_ticket(Some("In Progress"));
        round.pass().await;
        round.assert_hold(None).await;
        round.assert_marked().await;

        round.show_execution(Observation::Ended);
        round.pass().await;
        assert_resumed(&round, &unconfirmed).await;
    });
}

#[test]
fn held_work_ends_as_held_once_its_end_shows_and_goes_on_when_its_ticket_is_back() {
    on_paused_clock(async || {
        let test = "ends held once its end shows while the hold lasts, and continues when the ticket is back";
        let Some(round) = unconfirmed_round(test).await else { return };
        let unconfirmed = round.record().await;
        round.show_execution(Observation::Ended);
        round.pass().await;
        assert_holds(&round.record().await, &held());

        round.move_ticket(Some("In Progress"));
        round.pass().await;
        assert_resumed(&round, &unconfirmed).await;
    });
}

#[test]
fn held_work_that_its_owner_cancelled_ends_as_cancelled_and_does_not_go_on_when_its_ticket_is_back() {
    on_paused_clock(async || {
        let test = "ends cancelled when its owner cancels it after the hold stopped it";
        let Some(round) = unconfirmed_round(test).await else { return };
        round.cancel().await;
        round.assert_marked().await;
        assert_holds(&round.record().await, &[("cancelRequested", true.into()), ("stoppedByHold", false.into())]);

        round.move_ticket(Some("In Progress"));
        round.show_execution(Observation::Ended);
        round.pass().await;
        round.pass().await;
        round.assert_hold(None).await;
        let cancelled = [("status", "cancelled".into()), ("stage", "cancelled".into()), ("rounds", 1.into())];
        assert_holds(&round.record().await, &cancelled);
        round.assert_nothing_else();
    });
}

#[test]
fn work_whose_ticket_was_closed_since_the_last_pass_never_starts() {
    on_paused_clock(async || {
        let test =
            "reads tickets again before it claims, so work whose ticket closed since the last pass never starts";
        let Some(dispatch) = Dispatch::at(test, "dispatchPass", |all| all).await else { return };
        let is_queued = |run: &Object| run.text("kind") == "change" && run.text("status") == "queued";
        let queued = dispatch.one(Kind::Runs, is_queued).await.text("id");
        let object_id = text_at(&dispatch.one(Kind::Requests, |_| true).await, "source.objectId");
        dispatch.tracker.set_ticket(&object_id, ticket("Done", 7));
        dispatch.pass(PassOptions::default()).await;
        assert!(dispatch.conductors.started().is_empty());
        assert_holds(&dispatch.record(Kind::Runs, &queued).await, &[("status", "cancelled".into())]);
    });
}
