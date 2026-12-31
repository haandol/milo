//! Requests entered directly, and answers to the questions of an analysis.

use std::sync::Arc;

use base::Result;
use cruntime::RequestInput;
use cstore::{Role, WorkRequest, WorkRequestState};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{JsStr, Value, obj};
use platform::{Context, hash_text, random_uuid};
use records::{Entry, listed, put, required};
use rules::request_answers::body_with_answers;

use crate::decomposition::source_body;
use crate::input::{contract_value, positive_integer, strict_object, text};
use crate::new_requests::direct_source;
use crate::ports::{Approvals, TicketReviews};
use crate::revisions::{dropped_by_parent_revision, successor_revision};

/// The longest idempotency key, in UTF-16 code units.
const MAX_IDEMPOTENCY_KEY: usize = 200;

/// The longest answer, in code points.
const MAX_ANSWER: usize = 20_000;

/// Records requests entered directly and their answers, and reviews and revises their decisions.
pub struct Requests {
    pub(crate) context: Arc<Context>,
    pub(crate) tickets: Arc<dyn TicketReviews>,
    pub(crate) approvals: Arc<dyn Approvals>,
}

impl Requests {
    pub fn new(context: Arc<Context>, tickets: Arc<dyn TicketReviews>, approvals: Arc<dyn Approvals>) -> Requests {
        Requests { context, tickets, approvals }
    }

    /// Records a request entered directly, a `requestInput`, as the first input revision of a new logical request.
    ///
    /// The actor needs current contributor access to the project and becomes its requester; an assignee, when named,
    /// must be an enabled project member above viewer. Title and body are stored with known credentials redacted and
    /// stay business input, never approval or authority. The request waits as received and is analysed through the same
    /// path as a ticket request.
    ///
    /// A retry with the same idempotency key (a new one without one) answers the request already recorded, its title
    /// and body compared after the same redaction; a different title or body under that key is a `conflict`.
    pub async fn create(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        input: &Value,
        idempotency_key: Option<&str>,
    ) -> Result<Entry<WorkRequest>> {
        let input: RequestInput = contract_value("requestInput", input)?;
        let key = match idempotency_key {
            Some(key) => key.to_owned(),
            None => random_uuid()?,
        };
        ensure(JsStr::new(&key).length() <= MAX_IDEMPOTENCY_KEY, Code::InvalidInput)?;
        let logical_key = hash_text(format!("{project_id}:direct:{actor_id}:{key}"));
        let context = &*self.context;
        let (input, logical_key) = (&input, &logical_key);
        let created = context.write(ctx, actor_id, project_id, "request.created", logical_key, |ctx| async move {
            let ctx = &ctx;
            context.project(ctx, actor_id, project_id, Role::Contributor).await?;
            // A retry is compared as it would be stored, so redacted text still matches the recorded request.
            let redactor = context.store.redactor(ctx, project_id).await?;
            let (title, body) = (redactor.redact(&input.title), redactor.redact(&input.body));
            let requests: Vec<Entry<WorkRequest>> = listed(ctx, &*context.store, Some(project_id)).await?;
            let recorded = requests.into_iter().find(|request| request.value.logical_key == *logical_key);
            if let Some(recorded) = recorded {
                ensure(recorded.value.title == title && recorded.value.body == body, Code::Conflict)?;
                return Ok(recorded);
            }
            let assignee_id = input.assignee_id.as_deref();
            if let Some(assignee_id) = assignee_id {
                let assignee = context.named(ctx, assignee_id).await?;
                let role = context.role(ctx, &assignee.id, project_id).await?;
                ensure(role != Role::Viewer, Code::Forbidden)?;
            }
            let record = context
                .new_entity(project_id)?
                .object()
                .with("title", title)
                .with("body", body)
                .with("initiatorId", actor_id)
                .with("assigneeId", Value::or_null(assignee_id))
                .with("logicalKey", logical_key)
                .with("predecessorId", Value::Null)
                .with("source", direct_source(logical_key, "1"))
                .with("state", WorkRequestState::Received.as_str())
                .with("analysis", Value::Null)
                .with("decisionIds", Value::Array(Vec::new()));
            put(ctx, &*context.store, record, 0.0).await
        });
        created.await
    }

    /// Records the answer to a request waiting for clarification as the next input revision of the same logical
    /// request; the answered revision and its analysis remain unchanged history. The input is
    /// `{ revision, body }`: the revision the caller reviewed, and the answer (trimmed, 1 to 20000 code points,
    /// redacted), which carries the questions it answers and is plain request text: it grants no approval, role or
    /// policy.
    ///
    /// Only the requester or the assigned contributor answers, while holding contributor access to the project; anyone
    /// else, a project administrator included, is `forbidden`. The answered revision must be the latest one and the one
    /// reviewed (`conflict`) and still wait for clarification (`not_ready`). A request a ticket connection took in is
    /// answered only by editing its ticket, so its answer is `invalid_input`.
    ///
    /// The answer revision of a subtask or discovered request keeps its origin, parent and dependencies. One of a
    /// started subtask that the newest parent revision, once analysed, dropped keeps only its origin and continues as
    /// its owner's own work; while that newest revision waits for analysis the answer stays in the split, and the
    /// analysis settles it like any subtask of an earlier revision.
    ///
    /// Resending the identical answer returns the revision it created. A resend is recognized only when the newer
    /// revision is exactly the one this call would have created: a newer ticket revision that copied earlier answers is
    /// never mistaken for it.
    pub async fn answer(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        input: &Value,
    ) -> Result<Entry<WorkRequest>> {
        let input = strict_object(input, &["revision", "body"])?;
        let reviewed_revision = positive_integer(input, "revision")?;
        let answer = text(input.string("body").map(JsStr::trim), 1, MAX_ANSWER)?.well_formed();
        let (context, tickets, answer) = (&*self.context, &*self.tickets, &*answer);
        let answered = context.write(ctx, actor_id, project_id, "request.answered", id, |ctx| async move {
            let ctx = &ctx;
            let store = &*context.store;
            let request = required::<WorkRequest>(ctx, store, id).await?;
            let current = &request.value;
            ensure(current.project_id == project_id, Code::NotFound)?;
            context.project(ctx, actor_id, project_id, Role::Contributor).await?;
            let is_theirs = current.initiator_id == actor_id || current.assignee_id.as_deref() == Some(actor_id);
            ensure(is_theirs, Code::Forbidden)?;
            let successor = successor_revision(ctx, store, current).await?;
            let body = store.redact(ctx, project_id, answer).await?;
            let is_reviewed = current.revision == reviewed_revision;
            if let Some(successor) = successor {
                let is_resend = is_reviewed && is_answer_revision(&successor.value, current, actor_id, &body);
                return if is_resend { Ok(successor) } else { domain::fail(Code::Conflict) };
            }
            ensure(is_reviewed, Code::Conflict)?;
            // The ticket shows what was decided, and its review, seal and recovery cover the answer.
            ensure(!tickets.needs_ticket_review(current), Code::InvalidInput)?;
            let analysis = request.object().object("analysis");
            let analysis = analysis.filter(|_| current.state == WorkRequestState::NeedsClarification);
            let questions = analysis.ok_or(Code::NotReady)?.member("uncertainties");
            let mut answers = request.object().array("answers").unwrap_or_default().to_vec();
            let answer = obj! {
                "actorId" => actor_id,
                "at" => context.now(),
                "questions" => questions,
                "body" => body,
            };
            answers.push(answer.into());
            let keeps_parent = !dropped_by_parent_revision(ctx, store, current).await?;
            let source = request.object().object("source").ok_or(Code::InternalError)?;
            let mut record = context
                .new_entity(project_id)?
                .object()
                .with("title", &current.title)
                .with("body", body_with_answers(source_body(current), &answers)?)
                .with("sourceBody", source_body(current))
                .with("answers", answers)
                .with("initiatorId", &current.initiator_id)
                .with("assigneeId", Value::or_null(current.assignee_id.as_deref()))
                .with("logicalKey", &current.logical_key)
                .with("predecessorId", &current.id)
                .with("source", source.clone().with("revision", answer_revision(current)));
            // A subtask or discovered request stays one, so it never splits or discovers work itself.
            if let Some(origin) = current.origin.get() {
                record.set("origin", origin.as_str());
            }
            if let Some(parent_id) = current.parent_id.get().filter(|_| keeps_parent) {
                record.set("parentId", parent_id);
                record.set("dependsOn", current.depends_on.clone().unwrap_or_default());
            }
            let record = record
                .with("state", WorkRequestState::Received.as_str())
                .with("analysis", Value::Null)
                .with("decisionIds", Value::Array(Vec::new()));
            put(ctx, store, record, 0.0).await
        });
        answered.await
    }
}

/// The source revision of the next answer to the request.
fn answer_revision(request: &WorkRequest) -> String {
    let answers = request.answers.as_ref().map_or(0, Vec::len);
    format!("{}+answer.{}", request.source.revision, answers + 1)
}

/// Whether the newer revision is exactly the one the actor's answer to the request creates: the next answer revision of
/// the same source text, its last answer this actor's and this text.
fn is_answer_revision(newer: &WorkRequest, request: &WorkRequest, actor_id: &str, body: &str) -> bool {
    let answers = newer.answers.as_deref().unwrap_or_default();
    let given = request.answers.as_ref().map_or(0, Vec::len);
    newer.source.revision == answer_revision(request)
        && newer.source_body.as_deref() == Some(source_body(request))
        && answers.len() == given + 1
        && answers.last().is_some_and(|last| last.actor_id == actor_id && last.body == body)
}
