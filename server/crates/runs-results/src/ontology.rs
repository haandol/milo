use base::Result;
use cstore::{Ontology, OntologyChangeKind, OntologyStatus, SourceVerdict};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Value};
use platform::Context;
use records::{Entry, put};
use requests::latest_adoption;
use workscope::scope::{
    business_model_problems, concept_evidence_problems, ontology_meaning, same_ontology_evidence,
};

use crate::results::Answer;
use crate::values::{is_text, items, read};

const PARTIAL_ONTOLOGY: &str = "중단된 분석의 부분 결과입니다.";

/// Records a business model candidate on its run's baseline (`not_ready` without one) and answers its id. The write is the
/// caller's transaction's.
///
/// It never adopts itself, and its status is computed here, not taken from the generator: it can be reviewed only when the
/// run finished, it names at least one concept, no concept or relation is conflicting or unconfirmed, it states no
/// uncertainty, and the checks of its evidence and of its business model find no problem. Anything else is incomplete, each
/// problem recorded as an uncertainty, and so is a partial result, which is still stored.
///
/// `previousId` is the project's most recent adoption on any baseline, and `changeKind` compares the candidate with it
/// (see [`change_kind`]).
pub(crate) async fn accept_ontology(
    ctx: &Ctx,
    context: &Context,
    answer: Answer<'_>,
    is_partial: bool,
) -> Result<String> {
    let Answer { run, candidate, snapshot, .. } = answer;
    let baseline_id = run.value.baseline_id.as_deref().filter(|id| !id.is_empty()).ok_or(Code::NotReady)?;
    let proposal = proposed_ontology(candidate)?;
    let mut problems = concept_evidence_problems(&proposal, snapshot);
    problems.extend(business_model_problems(&proposal, snapshot));

    let mut uncertainties = items(candidate.member("uncertainties")).to_vec();
    let is_complete = !is_partial
        && !items(candidate.member("concepts")).is_empty()
        && is_settled(candidate.member("concepts"))
        && is_settled(candidate.member("relations"))
        && uncertainties.is_empty()
        && problems.is_empty();
    uncertainties.extend(problems.into_iter().map(Value::from));
    if is_partial {
        uncertainties.push(PARTIAL_ONTOLOGY.into());
    }

    let previous = latest_adoption(ctx, &*context.store, &run.value.project_id).await?;
    let status = if is_complete { OntologyStatus::Candidate } else { OntologyStatus::Incomplete };
    let mut record = context
        .new_entity(&run.value.project_id)?
        .object()
        .with("baselineId", baseline_id)
        .with("turtle", candidate.member("turtle"))
        .with("sourceSha", &run.value.source_sha)
        .with("status", status.as_str())
        .with("concepts", candidate.member("concepts"))
        .with("relations", candidate.member("relations"));
    if candidate.truthy("businessModel") {
        record.set("businessModel", candidate.member("businessModel"));
    }
    let record = record
        .with("previousId", Value::or_null(previous.as_ref().map(|previous| &previous.value.id)))
        .with("changeKind", change_kind(previous.as_ref(), &proposal).as_str())
        .with("uncertainties", uncertainties)
        .with("toolVersion", candidate.member("toolVersion"))
        .with("adoptedBy", Value::Null);
    Ok(put::<Ontology>(ctx, &*context.store, record, 0.0).await?.value.id)
}

/// The candidate as the model it proposes. A candidate states no status, which the model's type needs.
fn proposed_ontology(candidate: &Object) -> Result<Ontology> {
    let proposed = candidate.clone().with("status", OntologyStatus::Candidate.as_str());
    Ok(read(&proposed.into()).ok_or(Code::InvalidInput)?)
}

/// Whether the source confirms every item of the list.
fn is_settled(list: &Value) -> bool {
    let is_open = |item: &Value| {
        let verdict = item.member("sourceVerdict");
        [SourceVerdict::Conflicting, SourceVerdict::Unconfirmed].iter().any(|open| is_text(verdict, open.as_str()))
    };
    !items(list).iter().any(is_open)
}

/// How a candidate differs from the project's latest adoption: `initial` without one, `relocation` when the meaning and
/// every cited byte and quotation are the same and only the files' locations differ, `meaning` otherwise.
fn change_kind(previous: Option<&Entry<Ontology>>, proposal: &Ontology) -> OntologyChangeKind {
    match previous.map(|previous| &previous.value) {
        None => OntologyChangeKind::Initial,
        Some(previous)
            if ontology_meaning(previous) == ontology_meaning(proposal)
                && same_ontology_evidence(previous, proposal) =>
        {
            OntologyChangeKind::Relocation
        }
        Some(_) => OntologyChangeKind::Meaning,
    }
}
