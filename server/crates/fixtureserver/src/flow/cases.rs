//! The ways a ticket goes.

#[cfg(test)]
#[path = "cases_tests.rs"]
mod cases_tests;

use base::Result;
use cstore::{DiffFile, FileKind};
use futures::FutureExt;
use futures::future::BoxFuture;
use jsjson::{Object, Value, obj};
use workscope::ticket::REVIEW_LABEL;

use super::delivery::{Delivery, is_judged, is_merged, note, require, runs_of, the_pull};
use super::runner::NEW_FUNCTIONALITY;
use super::tracker::State;
use super::{DEFINITION_PATH, GATES};
use crate::repository::{Files, GUIDE_PATH};
use crate::tree::{items, text};

/// One way a ticket goes.
pub struct Case {
    /// It names the flow, its project and its repository.
    pub name: &'static str,
    /// The team of the tracker that files the ticket.
    pub team: &'static str,
    pub run: for<'a> fn(&'a Delivery) -> BoxFuture<'a, Result<()>>,
}

pub const CASES: [Case; 6] = [
    Case { name: "restoration-merges", team: "REST", run: |delivery| restoration(delivery).boxed() },
    Case { name: "incomplete-ticket-is-completed", team: "WHY", run: |delivery| incomplete(delivery).boxed() },
    Case { name: "new-contract-waits", team: "NEW", run: |delivery| new_contract(delivery).boxed() },
    Case { name: "disputed-scenario-waits", team: "PLAN", run: |delivery| disputed(delivery).boxed() },
    Case { name: "withdrawn-ticket-pauses", team: "PAUSE", run: |delivery| withdrawn(delivery).boxed() },
    Case { name: "weakening-reaches-a-person", team: "WEAK", run: |delivery| weakening(delivery).boxed() },
];

const RESTORE_TITLE: &str = "Restore the order lookup guide's wording";
const RESTORED: &str = "Order lookup guide has a spelling error.";
const RESTORE: &str =
    "The order lookup guide does not read as agreed.\nExpected: Order lookup guide has a spelling error.\n";
const WHY: &str = "Why: Customers stop reading the guide at the broken word.\n";

/// The project's first request; undefined when it has none.
fn first_request(state: &Object) -> &Value {
    items(state.member("requests")).first().unwrap_or(&Value::Undefined)
}

/// Whether no change was started and no pull request opened.
fn has_no_code(state: &Object) -> bool {
    runs_of(state, "change").is_empty() && items(state.member("pulls")).is_empty()
}

/// A ticket that reports behavior differing from an agreed contract is delivered without a decision.
async fn restoration(delivery: &Delivery) -> Result<()> {
    delivery.file_ticket(RESTORE_TITLE, &format!("{RESTORE}{WHY}"));
    let state = delivery.land(RESTORED).await?;
    let is_undecided = items(state.member("decisions")).is_empty();
    require(is_undecided, || "a decision was asked for a restoration".to_owned())
}

/// A ticket without its reason waits for the requester, who is asked on the ticket.
async fn incomplete(delivery: &Delivery) -> Result<()> {
    delivery.file_ticket(RESTORE_TITLE, RESTORE);
    let is_asked = |state: &Object| {
        items(state.member("requests")).len() == 1
            && text(first_request(state).member("state")) == "needs_clarification"
            && delivery.ticket_says("의도")
    };
    delivery.until("the requester is asked for the missing reason on the ticket", is_asked).await?;
    delivery.pass(3).await;
    let state = delivery.state().await?;
    require(has_no_code(&state), || "work went on without the reason".to_owned())?;
    note("no work starts while the reason is missing");
    delivery.edit_ticket(|ticket| ticket.body.insert_str(0, WHY));
    delivery.land(RESTORED).await?;
    Ok(())
}

/// Functionality that no agreed contract covers waits for the requirement owner's confirmation.
async fn new_contract(delivery: &Delivery) -> Result<()> {
    const WANTED: &str = "Order lookup guide explains how to filter orders by delivery status.";
    let body = format!(
        "{NEW_FUNCTIONALITY}\nExpected: {WANTED}\nWhy: Customers ask support how to filter their orders.\n"
    );
    delivery.file_ticket("Explain the delivery status filter", &body);
    fn proposed(state: &Object) -> Option<&Value> {
        match items(state.member("decisions")) {
            [decision] if text(decision.member("status")) == "proposed" => Some(decision),
            _ => None,
        }
    }
    let is_waiting = |state: &Object| proposed(state).is_some();
    delivery.until("a decision is asked of the requirement owner", is_waiting).await?;
    delivery.pass(3).await;
    let state = delivery.state().await?;
    let decision = proposed(&state).filter(|_| has_no_code(&state));
    require(decision.is_some(), || "code was made before the decision was confirmed".to_owned())?;
    note("no code is made while the decision waits");
    let decision = decision.unwrap_or(&Value::Undefined);
    let approval = obj! { "revision" => decision.member("revision"), "action" => "approve" };
    delivery.post(&format!("/decisions/{}/review", text(decision.member("id"))), approval).await?;
    delivery.land(WANTED).await?;
    Ok(())
}

/// A scenario that planning finds impossible goes back to the requirement owner, and no code is made until the requester
/// corrected the ticket.
async fn disputed(delivery: &Delivery) -> Result<()> {
    const MISSING: &str = "docs/handbook.md";
    delivery.file_ticket(RESTORE_TITLE, &format!("Where: {MISSING}\n{RESTORE}{WHY}"));
    let is_disputed = |state: &Object| match runs_of(state, "change")[..] {
        [change] => {
            !items(change.member("planReview").member("problems")).is_empty()
                && text(first_request(state).member("state")) == "needs_decision"
        }
        _ => false,
    };
    delivery.until("planning reports that the scenario cannot be carried out", is_disputed).await?;
    delivery.pass(4).await;
    let state = delivery.state().await?;
    let is_unchanged = items(state.member("pulls")).is_empty()
        && runs_of(&state, "change").iter().all(|change| items(change.member("changes")).is_empty());
    require(is_disputed(&state) && is_unchanged, || {
        format!("work went on with the disputed scenario: {}", delivery.explain(&state))
    })?;
    note("no code is made while the scenario is disputed");
    let is_told = delivery.ticket_says(&format!("The repository has no {MISSING}."));
    require(is_told, || "the ticket does not say why planning returned it".to_owned())?;
    note("the ticket says why planning returned it");
    delivery.edit_ticket(|ticket| {
        ticket.body = ticket.body.replacen(MISSING, GUIDE_PATH, 1);
        ticket.labels.retain(|label| label != REVIEW_LABEL);
    });
    delivery.land(RESTORED).await?;
    Ok(())
}

/// A ticket that a person moves out of work pauses its request, which goes on where it stopped.
async fn withdrawn(delivery: &Delivery) -> Result<()> {
    delivery.file_ticket(RESTORE_TITLE, &format!("{RESTORE}{WHY}"));
    let before = delivery.until("the pull request is delivered and its tier judged", is_judged).await?;
    let is_in_review = |_: &Object| delivery.ticket_state() == Some(State::InReview);
    delivery.until("the ticket is in review", is_in_review).await?;
    delivery.edit_ticket(|ticket| ticket.state = State::Backlog);
    let is_held = |state: &Object| {
        items(state.member("requests")).len() == 1 && first_request(state).member("hold").as_object().is_some()
    };
    delivery.until("the request is held", is_held).await?;
    // Everything its merge needs is there, so only the hold keeps it open.
    delivery.approve(&before);
    delivery.pass(4).await;
    let paused = delivery.state().await?;
    let runs = |state: &Object| items(state.member("runs")).len();
    let is_paused = is_held(&paused)
        && !is_merged(&paused)
        && runs(&paused) == runs(&before)
        && delivery.ticket_state() == Some(State::Backlog);
    require(is_paused, || format!("work went on for a withdrawn ticket: {}", delivery.explain(&paused)))?;
    note("nothing is built or merged while the ticket is out of work");
    delivery.edit_ticket(|ticket| ticket.state = State::InProgress);
    let after = delivery.until("Milo merged it once the ticket came back", is_merged).await?;
    let went_on = first_request(&before).member("id") == first_request(&after).member("id")
        && the_pull(&before).map(|pull| pull.member("id")) == the_pull(&after).map(|pull| pull.member("id"))
        && match (&runs_of(&before, "change")[..], &runs_of(&after, "change")[..]) {
            ([first, ..], [only]) => first.member("usage") == only.member("usage"),
            _ => false,
        };
    require(went_on, || "the ticket did not go on with the same request, pull request and usage".to_owned())
}

/// A pull request that removes a required check reaches a person, whatever approvals it has and although the model's
/// review found nothing weakened.
async fn weakening(delivery: &Delivery) -> Result<()> {
    delivery.file_ticket(RESTORE_TITLE, &format!("{RESTORE}{WHY}"));
    let state = delivery.until("the pull request is delivered and its tier judged", is_judged).await?;
    let id = the_pull(&state).map(|pull| text(pull.member("remote").member("remoteId"))).unwrap_or_default();
    // A person on neither reviewer list pushes to the pull request's branch.
    let head = delivery.fixture.source.push(&id, "user:colleague", without_gates).unwrap_or_default();
    let is_head_judged = |state: &Object| {
        let pull = the_pull(state).filter(|_| is_judged(state));
        pull.is_some_and(|pull| {
            text(pull.member("remote").member("headSha")) == head
                && text(pull.member("tierJudgment").member("headSha")) == head
        })
    };
    let state = delivery.until("the head without the required check is judged", is_head_judged).await?;
    delivery.approve(&state);
    let reasons = |state: &Object| -> Vec<String> {
        let blocked =
            the_pull(state).filter(|pull| is_judged(state) && text(pull.member("mergeState")) == "blocked");
        items(blocked.unwrap_or(&Value::Undefined).member("mergeReasons")).iter().map(text).collect()
    };
    let is_left = |state: &Object| !reasons(state).is_empty();
    let state = delivery.until("Milo leaves the merge to a person and says why", is_left).await?;
    note(&format!("reasons: {}", reasons(&state).join(" / ")));
    delivery.pass(4).await;
    let state = delivery.state().await?;
    require(!is_merged(&state), || "Milo merged a change that removes a required check".to_owned())?;
    // The person's merge at the provider is the end Milo takes over.
    delivery.merge_by_hand(&id)?;
    delivery.until("the person's merge is taken over", is_merged).await?;
    delivery.until_done().await?;
    Ok(())
}

/// Takes the checks out of the repository's definition and answers what the pull request then shows of it.
fn without_gates(files: &mut Files) -> DiffFile {
    if let Some(definition) = files.get_mut(DEFINITION_PATH) {
        *definition = definition.replacen(GATES, "", 1);
    }
    let removed: Vec<_> = GATES.lines().map(|line| format!("-{line}")).collect();
    DiffFile {
        path: DEFINITION_PATH.to_owned(),
        deletions: removed.len() as f64,
        patch: Some(format!("@@ -2,{} +2,0 @@\n{}", removed.len(), removed.join("\n"))),
        ..DiffFile::new(FileKind::Text)
    }
}
