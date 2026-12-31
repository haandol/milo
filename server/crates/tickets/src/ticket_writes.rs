//! The write of one ticket: its status comment, its stage and its review marks.
//!
//! One write-back writes a ticket at a time, across processes. It takes the ticket by a conditional write on the status
//! record it worked the write out from, before anything is sent, and records the outcome only while it still holds the
//! ticket. A ticket another write-back holds, or whose record changed meanwhile, is left to that writer and written again
//! from the record it leaves, so a late or concurrent write never adds a second comment or moves a ticket backwards.

use base::Result;
use cstore::{EventConnection, Nullable, TicketReview, TicketStatusRecord, TicketTicketReviewStatus, WorkRequest};
use ctx::Ctx;
use domain::{Code, code_of};
use events::{
    Capabilities, Credential, LabelChange, TicketReviewOutcome, TicketReviewWrite, TicketWrite, TicketWriteOutcome,
};
use jsjson::{JsString, Object, Value, obj};
use platform::{hash_text, random_uuid, source_credential};
use records::{Entry, put, stored};
use store::atomic;
use workscope::ticket::{Tracker, TrackerStates, without_section};

use crate::review_records::{ticket_review_digest, ticket_review_id};
use crate::settings::{capabilities, is_set};
use crate::view::{Stage, TICKET_MARKER, TicketView, ViewedReview, ticket_body};
use crate::write_back::{TicketWriteBack, ticket_status_id};

/// How long after a failed write the ticket is written again.
const RETRY_MS: i64 = 60_000;

/// How many of the provider states a stage's attempts were sent towards are kept, the latest ones.
const TARGETS_MAX: usize = 5;

/// The longest name of such a state that is kept, in UTF-16 code units.
const TARGET_MAX: usize = 200;

/// How long a write-back holds the ticket it took before another may take it over. By then the invocation that took it
/// has ended, as one that admitted any external write has, so a write it left without an outcome is not sent any more.
const WRITER_MS: i64 = ports::STOPPED_ADMISSION_MS;

/// Whether a write-back holds the ticket of the record now.
fn is_held(record: &TicketStatusRecord, now: i64) -> bool {
    record.writer.get().is_some_and(|writer| now as f64 - writer.at < WRITER_MS as f64)
}

/// The order of the stages; 0 is for none.
fn rank(stage: Option<Stage>) -> u8 {
    match stage {
        None => 0,
        Some(Stage::TicketReviewed) => 1,
        Some(Stage::Started) => 2,
        Some(Stage::Review) => 3,
        Some(Stage::Done) => 4,
    }
}

/// The provider state the factory definition names for the stage.
fn state_name(states: &TrackerStates, stage: Stage) -> Option<&String> {
    match stage {
        Stage::Started => states.started.as_ref(),
        Stage::Review => states.review.as_ref(),
        Stage::Done => states.done.as_ref(),
        Stage::TicketReviewed => states.ticket_reviewed.as_ref(),
    }
}

/// The review marks a write still has to make.
struct Marks<'a> {
    review: &'a ViewedReview,
    /// Whether the section is written into the ticket's body.
    writes_section: bool,
    label: Option<LabelChange>,
}

impl<'a> Marks<'a> {
    /// The marks to make for the view; None when there is none. The section is due when what the ticket's body shows of
    /// it changed. The label is due for a pass whose label Milo has not confirmed yet, so a refused or unclear write is
    /// made again, and for taking off the one it put on once a later content failed.
    ///
    /// A section is not written again, so one a person removed stays removed. A label a person took off returns only with
    /// a later pass, of the review its removal started.
    fn due(
        view: &'a TicketView,
        record: Option<&TicketStatusRecord>,
        capabilities: Capabilities,
    ) -> Option<Marks<'a>> {
        let review = view.ticket_review.as_ref().filter(|_| capabilities.ticket_review_section)?;
        let shown = record.and_then(|record| record.ticket_review.get());
        let shown_section = shown.and_then(|shown| shown.section.as_ref());
        let writes_section = shown_section.is_none_or(|section| *section != hash_text(&review.section));
        let label = match review.status {
            _ if !capabilities.ticket_review_label => None,
            TicketTicketReviewStatus::Passed => (!review.label_confirmed).then_some(LabelChange::Add),
            TicketTicketReviewStatus::Failed => {
                shown.is_some_and(|shown| shown.labeled).then_some(LabelChange::Remove)
            }
        };
        (writes_section || label.is_some()).then_some(Marks { review, writes_section, label })
    }

    /// What the status record keeps of the marks once they are on the ticket.
    fn object(&self, status: &TicketStatusRecord) -> Object {
        let shown = status.ticket_review.get();
        let section = match self.writes_section {
            true => Some(hash_text(&self.review.section)),
            false => shown.and_then(|shown| shown.section.clone()),
        };
        let is_labelled = match self.label {
            Some(change) => change == LabelChange::Add,
            None => shown.is_some_and(|shown| shown.labeled),
        };
        obj! {
            "digest" => &self.review.digest,
            "status" => self.review.status.as_str(),
            "section" => Value::or_null(section),
            "labeled" => is_labelled,
        }
    }
}

/// A write worked out from a ticket's status record and what the ticket shows.
struct Plan<'a> {
    connection: &'a EventConnection,
    /// The revision the ticket shows.
    request: &'a WorkRequest,
    status_id: String,
    /// The revision of the status record it was worked out from, 0 without one.
    revision: f64,
    comment_id: Option<String>,
    body: JsString,
    digest: String,
    /// The stage to move the ticket to.
    stage: Option<Stage>,
    states: TrackerStates,
    marks: Option<Marks<'a>>,
    /// Whether the ticket starts a new cycle of stages: it was reopened with a new revision after Milo completed it.
    starts_over: bool,
}

/// The hold of a write on its ticket.
struct Hold {
    writer_id: String,
    /// Whether an earlier attempt at the same stage was sent whose outcome is not known.
    was_attempted: bool,
}

/// What the tracker answered.
struct Answers {
    written: Result<TicketWriteOutcome, Code>,
    /// The outcome of the review marks; None when there were none to make.
    marked: Option<Result<TicketReviewOutcome, Code>>,
}

impl TicketWriteBack {
    /// Writes the ticket of the request as the view shows it, unless it shows that already, another write-back holds it or
    /// its last write failed a moment ago.
    pub(crate) async fn write(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        request: &WorkRequest,
        view: &TicketView,
        settings: Option<&Tracker>,
    ) -> Result<()> {
        let (context, store) = (&*self.context, &*self.context.store);
        let status_id = ticket_status_id(&request.logical_key);
        let status = stored::<TicketStatusRecord>(ctx, store, &status_id).await?;
        let status = status.map(|status| status.value);
        let declared = capabilities(context, connection.provider);
        let plan = Plan::new(connection, request, view, status.as_ref(), status_id, settings, declared);
        if !plan.is_due(status.as_ref(), context.now()) {
            return Ok(());
        }
        let secret = store.secret(ctx, &connection.project_id, &connection.credential_id).await?;
        let Some(hold) = self.take(ctx, &plan).await? else { return Ok(()) };
        let answers = self.send(ctx, &plan, &source_credential(secret)).await?;
        self.record_outcome(ctx, &plan, &hold, &answers, declared).await
    }

    /// Takes the ticket for the write on the record it was worked out from. None when another write-back holds the ticket
    /// or the record changed since: it is left as it is.
    ///
    /// A transition is recorded with it, before it is sent, so that a refresh which reads the ticket meanwhile does not
    /// take Milo's own state change for a person's. A retry of the same stage keeps the first attempt's time: the refresh
    /// waits a bounded while after that attempt, however often the write keeps failing.
    async fn take(&self, ctx: &Ctx, plan: &Plan<'_>) -> Result<Option<Hold>> {
        let (context, store) = (&*self.context, &*self.context.store);
        let writer_id = &random_uuid()?;
        let taken = atomic(store, ctx, |ctx| async move {
            let status = stored::<TicketStatusRecord>(&ctx, store, &plan.status_id).await?;
            let revision = status.as_ref().map_or(0.0, |status| status.value.revision);
            if revision != plan.revision
                || status.as_ref().is_some_and(|status| is_held(&status.value, context.now()))
            {
                return Ok(None);
            }
            let writing = status.as_ref().and_then(|status| status.value.writing.get());
            let was_attempted = plan.stage.is_some() && writing.map(|writing| writing.stage) == plan.stage;
            let mut record = match &status {
                Some(status) => status.object().clone(),
                None => plan.first_record(context.entity(&plan.connection.project_id, &plan.status_id).object()),
            };
            record = record.with("writer", obj! { "id" => writer_id, "at" => context.now() });
            if let Some(stage) = plan.stage.filter(|_| !was_attempted) {
                record = record.with("writing", obj! { "stage" => stage.as_str(), "at" => context.now() });
            }
            put::<TicketStatusRecord>(&ctx, store, record, revision).await?;
            Ok(Some(Hold { writer_id: writer_id.clone(), was_attempted }))
        });
        taken.await
    }

    /// Sends the comment with the transition, and then the review marks.
    async fn send(&self, ctx: &Ctx, plan: &Plan<'_>, credential: &Credential) -> Result<Answers> {
        let context = &*self.context;
        let events = context.events.as_deref().ok_or(Code::NotReady)?;
        let input = TicketWrite {
            object_id: plan.request.source.object_id.clone(),
            url: plan.request.source.url.clone(),
            comment_id: plan.comment_id.clone(),
            body: plan.body.clone(),
            marker: TICKET_MARKER.to_owned(),
            stage: plan.stage,
            states: plan.states.clone(),
        };
        let before = |ctx: Ctx, state: String| async move {
            match plan.stage {
                Some(stage) => self.record_target(&ctx, &plan.status_id, stage, &state).await,
                None => Ok(()),
            }
        };
        let before = plan.stage.is_some().then_some(&before as &dyn events::BeforeTransition);
        let written = events.ticket_write(ctx, plan.connection, credential, &input, before).await;
        let written = written.map_err(|error| code_of(&error));
        let marked = match &plan.marks {
            Some(marks) if written.is_ok() => {
                Some(self.mark(ctx, plan, marks, credential).await.map_err(|error| code_of(&error)))
            }
            _ => None,
        };
        Ok(Answers { written, marked })
    }

    /// Writes the review marks, only while the ticket, read right before, still holds the reviewed content.
    async fn mark(
        &self,
        ctx: &Ctx,
        plan: &Plan<'_>,
        marks: &Marks<'_>,
        credential: &Credential,
    ) -> Result<TicketReviewOutcome> {
        let context = &*self.context;
        let events = context.events.as_deref().ok_or(Code::NotReady)?;
        let redactor = context.store.redactor(ctx, &plan.connection.project_id).await?;
        let input = TicketReviewWrite {
            object_id: plan.request.source.object_id.clone(),
            url: plan.request.source.url.clone(),
            section: marks.writes_section.then(|| marks.review.section.clone()),
            label: marks.label,
        };
        let unchanged = |title: &str, body: &str| {
            let body = redactor.redact(&without_section(body).well_formed());
            ticket_review_digest(redactor.redact(title), body) == marks.review.digest
        };
        events.ticket_review(ctx, plan.connection, credential, &input, &unchanged).await
    }

    /// Records the provider state a transition to the stage is about to be sent towards, so that the ticket read back
    /// there is Milo's own write, however late the attempt lands or whatever became of its answer.
    async fn record_target(&self, ctx: &Ctx, status_id: &str, stage: Stage, state: &str) -> Result<()> {
        let store = &*self.context.store;
        let target = &js::prefix_utf16(state, TARGET_MAX);
        let recorded = atomic(store, ctx, |ctx| async move {
            let Some(status) = stored::<TicketStatusRecord>(&ctx, store, status_id).await? else { return Ok(()) };
            let writing = status.object().object("writing").cloned().unwrap_or_default();
            let mut targets = writing.array("targets").unwrap_or_default().to_vec();
            let is_known = targets.iter().any(|known| known.as_js().is_some_and(|known| target == known));
            if status.value.writing.get().is_none_or(|writing| writing.stage != stage) || is_known {
                return Ok(());
            }
            targets.push(target.into());
            targets.drain(..targets.len().saturating_sub(TARGETS_MAX));
            let record = status.object().clone().with("writing", writing.with("targets", targets));
            put::<TicketStatusRecord>(&ctx, store, record, status.value.revision).await?;
            Ok(())
        });
        recorded.await
    }

    /// Records what became of the write and ends its hold. A write that outlived its hold leaves the record to the
    /// write-back that took the ticket over.
    async fn record_outcome(
        &self,
        ctx: &Ctx,
        plan: &Plan<'_>,
        hold: &Hold,
        answers: &Answers,
        declared: Capabilities,
    ) -> Result<()> {
        let (context, store) = (&*self.context, &*self.context.store);
        let recorded = atomic(store, ctx, |ctx| async move {
            let status = stored::<TicketStatusRecord>(&ctx, store, &plan.status_id).await?;
            let is_ours = |status: &Entry<TicketStatusRecord>| {
                status.value.writer.get().is_some_and(|writer| writer.id == hold.writer_id)
            };
            let Some(status) = status.filter(is_ours) else { return Ok(()) };
            if plan.added_label(answers) {
                self.confirm_label(&ctx, plan).await?;
            }
            let record = plan.outcome(&status, hold, answers, declared, context.now());
            put::<TicketStatusRecord>(&ctx, store, record, status.value.revision).await?;
            self.record_write_error(&ctx, &plan.connection.id, answers.failure()).await
        });
        recorded.await
    }

    /// Records that the label of this pass is on the ticket. From now on it gates the ticket, and its absence on a later
    /// read is a person taking it off.
    async fn confirm_label(&self, ctx: &Ctx, plan: &Plan<'_>) -> Result<()> {
        let (context, store) = (&*self.context, &*self.context.store);
        let Some(marks) = &plan.marks else { return Ok(()) };
        let id = ticket_review_id(&plan.request.logical_key, &marks.review.digest);
        let Some(review) = stored::<TicketReview>(ctx, store, &id).await? else { return Ok(()) };
        let TicketReview { status, withdrawn_at, label_confirmed_at, revision, .. } = &review.value;
        if *status == TicketTicketReviewStatus::Passed && !is_set(withdrawn_at) && !is_set(label_confirmed_at) {
            let record = review.object().clone();
            let record = record.with("labelConfirmedAt", context.now()).with("updatedAt", context.now());
            put::<TicketReview>(ctx, store, record, *revision).await?;
        }
        Ok(())
    }

    /// Keeps with the connection why its last write failed, as a bounded category, until a write succeeds.
    async fn record_write_error(&self, ctx: &Ctx, connection_id: &str, failure: Option<Code>) -> Result<()> {
        let (context, store) = (&*self.context, &*self.context.store);
        let Some(connection) = stored::<EventConnection>(ctx, store, connection_id).await? else {
            return Ok(());
        };
        if failure.is_none() && !connection.object().truthy("writeError") {
            return Ok(());
        }
        let error = failure.map(|code| obj! { "code" => code.as_str(), "at" => context.now() });
        let record = connection.object().clone();
        let record = record.with("writeError", Value::or_null(error)).with("updatedAt", context.now());
        put::<EventConnection>(ctx, store, record, connection.value.revision).await?;
        Ok(())
    }
}

impl Answers {
    /// Why the write or its marks failed, if one did.
    fn failure(&self) -> Option<Code> {
        let marked = self.marked.as_ref().and_then(|marked| marked.err());
        self.written.as_ref().err().copied().or(marked)
    }
}

impl<'a> Plan<'a> {
    fn new(
        connection: &'a EventConnection,
        request: &'a WorkRequest,
        view: &'a TicketView,
        status: Option<&TicketStatusRecord>,
        status_id: String,
        settings: Option<&Tracker>,
        declared: Capabilities,
    ) -> Plan<'a> {
        let reached = status.and_then(|status| status.stage);
        let starts_over =
            reached == Some(Stage::Done) && status.is_some_and(|status| status.request_id != request.id);
        let reached = reached.filter(|_| !starts_over);
        let states = settings.and_then(|settings| settings.states.clone()).unwrap_or_default();
        // Forward only: Milo transitions when its stage advances and never asserts a stage again or reverts one. A passed
        // review shows by Milo's label where the tracker takes one, and otherwise only by a state mapped to it.
        let shows_review =
            !declared.ticket_review_label && states.ticket_reviewed.as_ref().is_some_and(|state| !state.is_empty());
        let stage = view.stage.filter(|stage| {
            rank(Some(*stage)) > rank(reached) && (*stage != Stage::TicketReviewed || shows_review)
        });
        let body = ticket_body(view);
        Plan {
            connection,
            request,
            status_id,
            revision: status.map_or(0.0, |status| status.revision),
            comment_id: status.and_then(|status| status.comment_id.clone()),
            digest: hash_text(&body),
            body,
            stage,
            states,
            marks: Marks::due(view, status, declared),
            starts_over,
        }
    }

    /// Whether the write is to be made now.
    fn is_due(&self, status: Option<&TicketStatusRecord>, now: i64) -> bool {
        let Some(status) = status else { return true };
        let is_current =
            status.digest.as_ref() == Some(&self.digest) && self.stage.is_none() && self.marks.is_none();
        let has_failed = status.last_error.as_ref().is_some_and(|error| !error.is_empty());
        let is_retried_later = has_failed && status.attempted_at > (now - RETRY_MS) as f64;
        !is_held(status, now) && !is_current && !is_retried_later
    }

    /// The record of a ticket that was never written, from its identity.
    fn first_record(&self, entity: Object) -> Object {
        entity
            .with("connectionId", &self.connection.id)
            .with("objectId", &self.request.source.object_id)
            .with("logicalKey", &self.request.logical_key)
            .with("requestId", &self.request.id)
            .with("commentId", Value::Null)
            .with("digest", Value::Null)
            .with("stage", Value::Null)
            .with("transitions", Object::new())
            .with("lastError", Value::Null)
            .with("attemptedAt", 0)
    }

    /// Whether the write put Milo's label on the ticket.
    fn added_label(&self, answers: &Answers) -> bool {
        answers.marked == Some(Ok(TicketReviewOutcome::Written))
            && self.marks.as_ref().is_some_and(|marks| marks.label == Some(LabelChange::Add))
    }

    /// The status record after the write.
    fn outcome(
        &self,
        status: &Entry<TicketStatusRecord>,
        hold: &Hold,
        answers: &Answers,
        declared: Capabilities,
        now: i64,
    ) -> Object {
        let mut record = status.object().clone();
        if self.starts_over && status.value.stage == Some(Stage::Done) {
            record = record.with("stage", Value::Null).with("transitions", Object::new());
        }
        record = record.with("writer", Value::Null).with("requestId", &self.request.id);
        let is_marked = answers.marked == Some(Ok(TicketReviewOutcome::Written));
        if let Some(marks) = self.marks.as_ref().filter(|_| is_marked) {
            record = record.with("ticketReview", marks.object(&status.value));
        }
        let failure = match &answers.written {
            Ok(outcome) => {
                record = self.written(record, outcome, declared, now);
                match answers.marked {
                    // Marks that the ticket's moved content kept from being written wait like a failed write. They are
                    // worked out again from the revision that content becomes.
                    Some(Ok(TicketReviewOutcome::Skipped)) => Some(Code::Conflict),
                    Some(Err(code)) => Some(code),
                    Some(Ok(TicketReviewOutcome::Written)) | None => None,
                }
            }
            Err(code) => Some(*code),
        };
        record = record.with("lastError", Value::or_null(failure.map(|code| code.as_str())));
        // A write the provider refused outright left the ticket where it was. Only an unclear answer, to this attempt or to
        // an earlier one of the same stage, may have moved it.
        let is_refused = matches!(answers.written, Err(Code::ProviderDenied | Code::Conflict));
        if is_refused && self.stage.is_some() && !hold.was_attempted {
            record = record.with("writing", Value::Null);
        }
        record.with("attemptedAt", now).with("updatedAt", now)
    }

    /// The status record with a write the tracker confirmed.
    fn written(&self, record: Object, outcome: &TicketWriteOutcome, declared: Capabilities, now: i64) -> Object {
        let comment = |record: Object| record.with("commentId", &outcome.comment_id).with("digest", &self.digest);
        let Some(stage) = self.stage else { return comment(record) };
        let transitions = record.object("transitions").cloned().unwrap_or_default();
        let record = comment(record.with("writing", Value::Null))
            .with("stage", stage.as_str())
            .with("transitions", transitions.with(stage.as_str(), now));
        match self.written_state(outcome, stage, declared) {
            Some(state) => record.with("writtenState", state),
            None => record,
        }
    }

    /// The provider state Milo moved the ticket to; None when it is not known to have moved. A tracker that shows progress
    /// by labels changes its state only by closing; elsewhere a connector that does not report the state moved the ticket
    /// to the configured one.
    fn written_state(&self, outcome: &TicketWriteOutcome, stage: Stage, declared: Capabilities) -> Option<Value> {
        if !outcome.transitioned {
            return None;
        }
        match &outcome.state {
            Nullable::Value(state) => Some(state.into()),
            Nullable::Null => Some(Value::Null),
            Nullable::Absent if declared.label_progress => (stage == Stage::Done).then(|| "closed".into()),
            Nullable::Absent => state_name(&self.states, stage).map(Value::from),
        }
    }
}
