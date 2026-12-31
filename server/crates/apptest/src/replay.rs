use std::sync::Arc;

use base::Result;
use jsjson::{Object, Value};
use replaytest::ports::{sorted_json, without_provider_order};
use replaytest::{RecordedSource, Records, RenamedIds, SourceCall, Time, on_threads};
use store::Kind;
use storetest::Table;

use crate::{Case, Installation, RECORDING, Runtime, Setup, Trackers};

/// The kinds that are compared after a request, in the order in which new records are matched.
const KINDS: [Kind; 30] = [
    Kind::Users,
    Kind::Memberships,
    Kind::Reviewers,
    Kind::Projects,
    Kind::Profiles,
    Kind::Baselines,
    Kind::Ontologies,
    Kind::Requests,
    Kind::Decisions,
    Kind::Runs,
    Kind::Pulls,
    Kind::Examples,
    Kind::Policies,
    Kind::EventConnections,
    Kind::EventReceipts,
    Kind::Operations,
    Kind::Feedback,
    Kind::Reviews,
    Kind::Evolutions,
    Kind::EvaluationCases,
    Kind::Benchmarks,
    Kind::PatternPeriods,
    Kind::FactoryDefinitions,
    Kind::FactoryLoopDefinitions,
    Kind::FactoryDrafts,
    Kind::ControlJobs,
    Kind::RuntimeExecutions,
    Kind::TicketStatuses,
    Kind::TicketReviews,
    Kind::Screens,
];

/// Sends every recorded request that `keep` selects again, each from the records it started from, and answers what came
/// of them differently: the questions to the source provider, the records, the audit entries, and the answer's status,
/// content type and body. The ids that both drew at random are matched first ([`RenamedIds`]); everything else must be the
/// same, except the order of what a provider answered.
///
/// The requests run side by side, those of a recorded test one after the other. Without a local DynamoDB none is sent.
pub async fn replay(keep: impl Fn(&Case) -> bool) -> Vec<String> {
    let tests = RECORDING.cases.chunk_by(|case, next| case.test == next.test);
    let tests = tests.map(|cases| cases.iter().filter(|case| keep(case)).collect::<Vec<&Case>>());
    let tests = tests.filter(|cases| !cases.is_empty()).collect();
    on_threads(tests, async |table, cases| {
        let mut found = Vec::new();
        for case in cases {
            let differences = send_again(table.clone(), case).await;
            found.extend(differences.into_iter().map(|text| format!("{} / {}: {text}", case.test, case.route)));
        }
        found
    })
    .await
}

async fn send_again(table: Arc<Table>, case: &Case) -> Vec<String> {
    let source = Arc::new(RecordedSource::in_any_order(source_calls(case), Time::new(case.now)));
    let (trackers, runtime) = (Arc::new(Trackers::default()), Arc::new(Runtime::default()));
    let setup = Setup {
        defers_long_work: case.options.long_work,
        web_origins: case.options.web_origins.clone(),
        origins: case.options.origins.clone(),
        concurrency: case.options.concurrency,
        source: source.clone(),
        events: Some(trackers.clone()),
        runner: Some(runtime.clone()),
        ..Setup::default()
    };
    let installation = RECORDING.start_on(table, case, setup).await;
    let answer = installation.app.serve(&installation.ctx, case.request()).await;

    let mut differences = source.differences();
    // No recorded request reached a tracker or the runtime.
    differences
        .extend(trackers.asked().into_iter().chain(runtime.asked()).map(|asked| format!("asked for {asked}")));
    let recorded = RECORDING.records(case.after).map(without_provider_order);
    let after = records(&installation).await.map(without_provider_order);
    let ids = RenamedIds::between(&KINDS, &RECORDING.records(case.before), &after, &recorded);
    differences.extend(after.renamed(&ids).differences(&recorded, &KINDS));
    let mut differ = |what: &str, got: &str, wanted: &str| {
        if got != wanted {
            differences.push(format!("{what}:\n got {got}\nwant {wanted}"));
        }
    };

    differ("audit entries", &ids.applied(&audits(&installation, case).await), &recorded_audits(case));
    differ("status", &answer.status.to_string(), &case.response.status.to_string());
    if let Some(content_type) = &case.response.content_type {
        differ("content type", answer.header("content-type").unwrap_or_default(), content_type);
    }
    let body = String::from_utf8_lossy(&answer.body);
    let is_dashboard = case.route == "GET /api/projects/:projectId/dashboard" && answer.status == 200;
    let body = if is_dashboard { without_later_measures(&body) } else { Ok(body.into_owned()) };
    match body {
        Ok(body) => differ("body", &normalized_body(&ids.applied(&body)), &normalized_body(&case.response.body)),
        Err(missing) => differences.push(missing),
    }
    differences
}

/// The questions to the source provider, each answered at the time of the request.
fn source_calls(case: &Case) -> Vec<SourceCall> {
    let calls = case.source.iter().map(|call| {
        jsjson::from_value(call.clone().with("now", case.now).into()).expect("a recorded question to the source")
    });
    calls.collect()
}

async fn records(installation: &Installation) -> Records {
    let mut records = Records::default();
    for kind in KINDS {
        for record in installation.list(kind).await {
            records.insert(kind, record.text("id"), record.to_json());
        }
    }
    records
}

/// The audit entries that the request wrote.
async fn audits(installation: &Installation, case: &Case) -> String {
    let before: Vec<i64> = case.history.iter().flatten().map(|recorded| recorded.sequence).collect();
    let entries = installation.table.state().await.audit.into_iter();
    let written = entries.filter(|entry| !before.contains(&entry.sequence));
    lines(written.map(|entry| {
        format!("{} {} {} {} {}", entry.project_id, entry.actor_id, entry.action, entry.target_id, entry.at)
    }))
}

fn recorded_audits(case: &Case) -> String {
    lines(case.audits.iter().map(|entry| {
        format!("{} {} {} {} {}", entry.project_id, entry.actor_id, entry.action, entry.target_id, entry.at)
    }))
}

fn lines(lines: impl Iterator<Item = String>) -> String {
    let mut lines: Vec<String> = lines.collect();
    lines.sort_unstable();
    lines.join("\n")
}

/// The dashboard without the measures it has gained since the recording, or that one of them is not there: the share of
/// the product loop's ended requests that their token limit stopped, a number or null, and how the activated improvements
/// of the factory loop were enforced, an object.
fn without_later_measures(body: &str) -> Result<String, String> {
    let mut dashboard: Object = jsjson::decode(body.as_bytes()).map_err(|_| format!("the dashboard is {body}"))?;
    let tension = dashboard.object_mut("tension").ok_or("the dashboard has no tension measures")?;
    let has_share = matches!(tension.member("productTokenLimitEnded"), Value::Null | Value::Number(_));
    if !has_share || tension.object("factoryEnforcement").is_none() {
        return Err(format!("the dashboard lacks a tension measure: {}", tension.to_json()));
    }
    tension.delete("productTokenLimitEnded");
    tension.delete("factoryEnforcement");
    Ok(dashboard.to_json())
}

/// The body with the members of what a provider answered in the order of their names: the remote of every pull request and
/// example, which are the objects with an id, and the result of every receipt. A body that is no JSON stays as it is.
pub(crate) fn normalized_body(body: &str) -> String {
    jsjson::parse(body).map_or_else(|_| body.to_owned(), |body| normalized(body).to_json())
}

fn normalized(value: Value) -> Value {
    match value {
        Value::Array(items) => items.into_iter().map(normalized).collect(),
        Value::Object(object) => {
            let mut object: Object = object.iter().map(|(key, value)| (key, normalized(value.clone()))).collect();
            if object.has("id")
                && let Some(remote) = object.object("remote")
            {
                let sorted = sorted_json(&remote.clone().into());
                object.set("remote", jsjson::parse(sorted).expect("the sorted remote"));
            }
            let result = object.string("result").and_then(|result| jsjson::parse(result).ok());
            if let Some(result @ Value::Object(_)) = result {
                object.set("result", sorted_json(&result));
            }
            object.into()
        }
        value => value,
    }
}
