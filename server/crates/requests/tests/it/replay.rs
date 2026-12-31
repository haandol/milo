//! Every recorded call, made on the services over a store that holds the same records.

use std::collections::BTreeMap;
use std::fmt::Write;

use base::Result;
use cstore::{Analysis, Baseline, Decision, Document, Project, RunKind, WorkRequest, WorkRequestOrigin};
use ctx::Ctx;
use domain::Code;
use futures::StreamExt;
use jsjson::{Object, Value, obj};
use platform::StateStore;
use records::{Entry, listed, required};
use requests::{
    AnalysisHold, ChangedPremise, adoption_prerequisite_object, analysis_hold, assert_decision_scope,
    changed_premises, decision_adoptions, decision_adoptions_ready, decision_contract, decision_coverage_complete,
    decompose, decomposition_refusal, end_split_from, latest_adoption, model_reevaluation,
    preserve_decision_criteria, relevant_decision_basis, require_meaning_reconfirmation,
    require_premise_confirmation, settle_splits,
};
use store::{Kind, PAGE_SIZE, atomic};

use crate::support::{ACTOR, Case, DirectTickets, Harness, failure, kinds, recording};

/// How many cases run at once, each on a table of its own.
const PARALLEL: usize = 8;

#[tokio::test(flavor = "multi_thread")]
async fn every_call_answers_and_writes_as_recorded() {
    let cases = futures::stream::iter(recording().cases.iter().map(under_the_current_contract));
    let differences: Vec<String> = cases.map(replay).buffer_unordered(PARALLEL).concat().await;
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

/// The case with the outcome of today's contract where a decision changed the recorded one.
fn under_the_current_contract(case: &Case) -> Case {
    let mut case = case.clone();
    if returns_without_opinion(&case) {
        // A person who returns a candidate states their opinion: a return without one is refused and writes nothing.
        case.failure = Some(Code::InvalidInput.to_string());
        case.after = None;
        case.audits.clear();
    }
    if case.name == "create: unknown assignee" {
        // The caller is signed in; what is missing is the assignee.
        case.failure = Some(Code::NotFound.to_string());
    }
    case
}

fn returns_without_opinion(case: &Case) -> bool {
    let body = case.args.member("body");
    let is_return = body.member("action").as_js().is_some_and(|action| action != "approve");
    case.failure.is_none()
        && case.call.starts_with("reviewDecision")
        && is_return
        && body.member("opinion").is_undefined()
}

/// The stored records, each as its JSON, by kind and id.
type Stored = BTreeMap<(Kind, String), String>;

/// How the call's answer, records or audit entries differ from the recorded ones.
async fn replay(case: Case) -> Vec<String> {
    let Some(harness) = Harness::before(&case).await else { return Vec::new() };
    let result = harness.call(&case).await;
    let before = recorded_state(case.before);
    let wanted = case.after.map_or_else(|| before.clone(), recorded_state);
    let after = harness.stored(&kinds(case.before)).await;
    let renamed = Renamed::between(&before, &after, &wanted);

    let mut differences = String::new();
    let mut differ = |what: &str, got: &str, want: &str| {
        if got != want {
            writeln!(differences, "{}: {what}\n got {got}\nwant {want}", case.name).unwrap();
        }
    };
    let outcome = result.as_ref().map(|_| "an answer".to_owned()).unwrap_or_else(failure);
    differ("outcome", &outcome, case.failure.as_deref().unwrap_or("an answer"));
    if let (Ok(answer), None) = (&result, &case.failure) {
        let answer = if answer.is_undefined() { Value::Null } else { answer.clone() };
        differ("answer", &renamed.applied(&answer.to_json()), &case.result.to_json());
    }
    let after: Stored = after
        .into_iter()
        .map(|((kind, id), record)| ((kind, renamed.applied(&id)), renamed.applied(&record)))
        .collect();
    for key in after.keys().chain(wanted.keys().filter(|key| !after.contains_key(key))) {
        let of = |stored: &Stored| stored.get(key).map_or("nothing", String::as_str).to_owned();
        differ(&format!("{} {}", key.0, key.1), &of(&after), &of(&wanted));
    }
    let audits = harness.audits().await.iter().map(|audit| renamed.applied(audit)).collect();
    let recorded = case.audits.iter().map(|audit| {
        format!("{} {} {} {} {}", audit.project_id, audit.actor_id, audit.action, audit.target_id, audit.at)
    });
    differ("audit entries", &sorted(audits), &sorted(recorded.collect()));
    if differences.is_empty() { Vec::new() } else { vec![differences] }
}

fn sorted(mut lines: Vec<String>) -> String {
    lines.sort_unstable();
    lines.join("\n")
}

fn recorded_state(state: usize) -> Stored {
    let state = &recording().states[state];
    let records = state.iter().flat_map(|(kind, records)| {
        let kind = Kind::parse(kind).expect("a kind");
        records.iter().map(move |record| ((kind, record.text("id")), record.to_json()))
    });
    records.collect()
}

/// The ids that a call and its recording drew at random, each a new record of its kind.
struct Renamed(Vec<(String, String)>);

impl Renamed {
    fn between(before: &Stored, after: &Stored, wanted: &Stored) -> Renamed {
        let new = |stored: &Stored, kind: Kind| -> Vec<String> {
            let keys = stored.keys().filter(|key| key.0 == kind && !before.contains_key(*key));
            keys.map(|(_, id)| id.clone()).collect()
        };
        let mut kinds: Vec<Kind> = wanted.keys().map(|(kind, _)| *kind).collect();
        kinds.dedup();
        let pairs = kinds.into_iter().filter_map(|kind| {
            match (new(after, kind).as_slice(), new(wanted, kind).as_slice()) {
                ([ours], [recorded]) => Some((ours.clone(), recorded.clone())),
                _ => None,
            }
        });
        Renamed(pairs.collect())
    }

    fn applied(&self, text: &str) -> String {
        self.0.iter().fold(text.to_owned(), |text, (ours, recorded)| text.replace(ours, recorded))
    }
}

/// An argument as the record it is.
fn entry<T: Document>(args: &Object, key: &str) -> Entry<T> {
    Entry::read(args.member(key).to_json().into()).unwrap_or_else(|error| panic!("{key}: {error}"))
}

fn arg_object<'a>(args: &'a Object, key: &str) -> &'a Object {
    args.object(key).unwrap_or_else(|| panic!("no {key}"))
}

fn record_of<T>(entry: &Entry<T>) -> Value {
    entry.object().into()
}

fn records_of<T>(entries: &[Entry<T>]) -> Value {
    entries.iter().map(record_of).collect()
}

impl Harness {
    async fn stored(&self, kinds: &[Kind]) -> Stored {
        let mut stored = Stored::new();
        for kind in kinds {
            for raw in self.store.list(&self.ctx, *kind, None).await.expect("the stored records") {
                let record = raw.object().expect("a stored record");
                stored.insert((*kind, record.text("id")), record.to_json());
            }
        }
        stored
    }

    async fn audits(&self) -> Vec<String> {
        let project_id = self.project_id().await;
        let entries = self.store.history(&self.ctx, &project_id, 0, PAGE_SIZE).await.expect("the audit entries");
        let audit = |entry: &store::AuditEntry| {
            format!("{project_id} {} {} {} {}", entry.actor_id, entry.action, entry.target_id, entry.at)
        };
        entries.iter().map(audit).collect()
    }

    /// Makes the recorded call. A service opens its own transactions; a rule runs in one, as its callers run it.
    async fn call(&self, case: &Case) -> Result<Value> {
        match self.call_service(case).await {
            Some(answer) => answer,
            None => atomic(&*self.store, &self.ctx, |ctx| async move { self.call_rule(&ctx, case).await }).await,
        }
    }

    /// The answer of a service; None when the call is of a rule.
    async fn call_service(&self, case: &Case) -> Option<Result<Value>> {
        let (ctx, args, requests) = (&self.ctx, &case.args, &self.requests);
        let project_id = &self.project_id().await;
        let (id, body) = (&args.text("id"), args.member("body"));
        Some(match case.call.as_str() {
            "create" => {
                let key = args.text("idempotencyKey");
                requests.create(ctx, ACTOR, project_id, body, Some(&key)).await.map(|request| record_of(&request))
            }
            "answer" => requests.answer(ctx, ACTOR, project_id, id, body).await.map(|request| record_of(&request)),
            "reviewDecision" => {
                let reviewed = requests.review_decision(ctx, ACTOR, project_id, id, body).await;
                reviewed.map(|decision| record_of(&decision))
            }
            "reviewDecisions" => {
                let reviewed = requests.review_decisions(ctx, ACTOR, project_id, body).await;
                reviewed.map(|decisions| records_of(&decisions))
            }
            "reviseDecision" => {
                let revised = requests.revise_decision(ctx, ACTOR, project_id, id, body).await;
                revised.map(|decision| record_of(&decision))
            }
            "settleSplits" => settle_splits(ctx, &self.context).await.map(|()| Value::Null),
            _ => return None,
        })
    }

    async fn call_rule(&self, ctx: &Ctx, case: &Case) -> Result<Value> {
        let (context, store, args) = (&*self.context, &*self.context.store, &case.args);
        let request = || arg_object(args, "request");
        let project = || entry::<Project>(args, "project").value;
        let baseline = || entry::<Baseline>(args, "baseline").value;
        Ok(match case.call.as_str() {
            "relevantDecisionBasis" => Value::or_null(relevant_decision_basis(request(), args.object("ontology"))),
            "basis" => context.basis(ctx, &project(), Some(request())).await?.into(),
            "decisionContract" => {
                let contract = decision_contract(request(), args.member("scope"))?;
                let proposed: Value = contract.proposed_contexts.iter().map(proposed_context).collect();
                obj! { "recorded" => contract.recorded(), "proposedContexts" => proposed }.into()
            }
            "preserveDecisionCriteria" => {
                let contract = decision_contract(request(), args.member("scope"))?;
                preserve_decision_criteria(args.text("body"), &contract)?.into()
            }
            "decisionCoverageComplete" => {
                let decisions = args.array("decisions").expect("the decisions").iter();
                let decisions: Vec<Decision> =
                    decisions.map(|decision| cstore::decode(decision.to_json().as_bytes()).unwrap()).collect();
                decision_coverage_complete(request(), &decisions.iter().collect::<Vec<_>>())?.into()
            }
            "assertDecisionScope" => {
                assert_decision_scope(ctx, context, &project(), &entry(args, "decision")).await?;
                Value::Null
            }
            "decisionAdoptions" => {
                let references = jsjson::from_value(args.member("refs").clone()).expect("the references");
                let references: Vec<requests::AdoptionReference> = references;
                let adoptions = decision_adoptions(ctx, store, &args.text("projectId"), &references).await?;
                adoptions.iter().map(adoption_prerequisite_object).collect()
            }
            "decisionAdoptionsReady" => {
                let decision = entry::<Decision>(args, "decision").value;
                decision_adoptions_ready(ctx, store, &project(), &decision).await?.into()
            }
            "changedPremises" => {
                let branch_sha = args.text("branchSha");
                let changed =
                    changed_premises(ctx, context, &project(), &entry(args, "request"), &branch_sha).await?;
                changed.iter().map(ChangedPremise::question).collect()
            }
            "requirePremiseConfirmation" => {
                let observed = entry::<WorkRequest>(args, "request").value;
                let (actor_id, branch_sha) = (args.text("actorId"), args.text("branchSha"));
                require_premise_confirmation(ctx, context, &DirectTickets, &observed, &actor_id, &branch_sha)
                    .await?
                    .into()
            }
            "latestAdoption" => {
                let model = latest_adoption(ctx, store, &args.text("projectId")).await?;
                Value::or_null(model.as_ref().map(record_of))
            }
            "modelReevaluation" => {
                let source_sha = args.text("sourceSha");
                let needed = model_reevaluation(ctx, store, &project(), &baseline(), &source_sha).await?;
                Value::or_null(needed.map(|needed| {
                    let run = Value::or_null(needed.run.as_ref().map(record_of));
                    obj! { "previous" => record_of(&needed.previous), "run" => run }
                }))
            }
            "analysisHold" => {
                let source_sha = args.text("sourceSha");
                let hold = analysis_hold(ctx, store, &project(), &baseline(), &source_sha).await?;
                Value::or_null(hold.map(|hold| match hold {
                    AnalysisHold::Pending => "pending",
                    AnalysisHold::Needed => "needed",
                }))
            }
            "requireMeaningReconfirmation" => {
                let only = args.array("only").map(|_| records::string_list(args.member("only")));
                let (project_id, actor_id) = (args.text("projectId"), args.text("actorId"));
                let approvals = &*self.approvals;
                let only = only.as_deref();
                let moved = require_meaning_reconfirmation(
                    ctx,
                    context,
                    &DirectTickets,
                    approvals,
                    &project_id,
                    &actor_id,
                    only,
                );
                moved.await?.into()
            }
            "decompose" => {
                let parent = decomposed(ctx, store, &args.text("parentId")).await?;
                let analysis: Analysis = jsjson::from_value(args.member("analysis").clone()).expect("the analysis");
                decompose(ctx, context, &parent, &analysis).await?.into()
            }
            "decompositionRefusal" => {
                let request = required::<WorkRequest>(ctx, store, &args.text("requestId")).await?.value;
                let kind = RunKind::parse(&args.text("kind")).expect("a run kind");
                let in_progress = args.bool("inProgress").unwrap_or_default();
                let refusal = decomposition_refusal(ctx, store, &request, kind, in_progress).await?;
                Value::or_null(refusal.map(Code::as_str))
            }
            "endSplitFrom" => {
                let mut parents = Vec::new();
                for id in records::string_list(args.member("parentIds")) {
                    parents.push(required::<WorkRequest>(ctx, store, &id).await?.value);
                }
                let parents: Vec<&WorkRequest> = parents.iter().collect();
                let ended = end_split_from(ctx, context, &args.text("projectId"), &parents).await?;
                obj! { "ended" => records_of(&ended.subtasks), "stopped" => ended.interrupted_run_ids }.into()
            }
            other => panic!("an unknown call: {other}"),
        })
    }
}

/// The request with the id; `a` stands for any subtask.
async fn decomposed(ctx: &Ctx, store: &dyn StateStore, id: &str) -> Result<Entry<WorkRequest>> {
    if id != "a" {
        return required(ctx, store, id).await;
    }
    let requests: Vec<Entry<WorkRequest>> = listed(ctx, store, None).await?;
    let subtask =
        requests.into_iter().find(|request| request.value.origin.get() == Some(&WorkRequestOrigin::Subtask));
    Ok(subtask.expect("a subtask"))
}

fn proposed_context(context: &cstore::BoundedContext) -> Object {
    let evidence = context.evidence.iter().map(|citation| {
        obj! { "path" => &citation.path, "digest" => &citation.digest, "quote" => &citation.quote }
    });
    obj! {
        "id" => &context.id,
        "name" => &context.name,
        "meaning" => &context.meaning,
        "evidence" => evidence.collect::<Value>(),
        "sourceVerdict" => context.source_verdict.as_str(),
        "responsibility" => &context.responsibility,
    }
}
