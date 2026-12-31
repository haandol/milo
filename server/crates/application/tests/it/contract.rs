//! The application against its document: the operations, who may use them, what they take and what they answer.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;

use apptest::{ADMIN_TOKEN, Call, Case, Installation, RECORDING, Setup, Trackers, token};
use jsjson::{Value, obj};
use platform::membership_id;
use regex::Regex;
use store::Kind;

use crate::document::{DOCUMENT, Operation, with_parameters};

#[tokio::test]
async fn the_document_has_exactly_the_operations_the_application_serves() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let served: BTreeSet<String> = installation.app.routes().into_iter().collect();
    let documented: BTreeSet<String> = DOCUMENT.operations.keys().cloned().collect();
    assert_eq!(served, documented);
}

#[tokio::test]
async fn the_installation_agent_may_use_exactly_the_operations_the_document_marks() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let allowed: BTreeSet<String> = installation.access.agent_routes().into_iter().collect();
    let marked = DOCUMENT.operations.iter().filter(|(_, operation)| operation.is_agents);
    assert_eq!(allowed, marked.map(|(route, _)| route.clone()).collect());
}

/// Who asks, from the least authority to the most: no session, no member, each role of the project, and the operator of
/// the installation.
const CALLERS: [&str; 6] = ["nobody", "outsider", "viewer", "contributor", "manager", "operator"];

/// The caller with no more than the role.
fn least(role: &str) -> usize {
    let caller = match role {
        "none" => "nobody",
        "user" => "outsider",
        "admin" => "manager",
        role => role,
    };
    CALLERS.iter().position(|known| *known == caller).unwrap_or_else(|| panic!("{role} is no role"))
}

/// The inputs of the operations that no recorded request succeeded at. Each passes the checks of the input, so that the
/// answer says something about the caller.
const BODIES: [(&str, &str); 13] = [
    ("publishBaseline", r#"{"revision":1}"#),
    (
        "createEventConnection",
        r#"{"provider":"github","origin":"https://api.github.com","scope":"example/orders","token":"token"}"#,
    ),
    ("confirmEvolution", r#"{"revision":1,"targetIds":["target"]}"#),
    ("activateEvolution", r#"{"revision":1,"projectRevision":1}"#),
    ("rejectEvolution", r#"{"revision":1}"#),
    ("activateFactoryLoopDefinition", r#"{"revision":1}"#),
    ("validatePolicy", r#"{"revision":1,"exampleIds":["example"]}"#),
    ("activatePolicy", r#"{"revision":1}"#),
    ("pausePolicy", r#"{"revision":1}"#),
    ("generateReviewCandidate", r#"{"revision":1,"kind":"decision"}"#),
    ("runReview", r#"{"revision":1}"#),
    ("setSoloOperation", r#"{"enabled":true,"revision":1}"#),
    ("setAgentEnabled", r#"{"enabled":true,"revision":1}"#),
];

/// An input of every operation that takes one, by the operation's id.
fn inputs() -> BTreeMap<&'static str, &'static str> {
    let mut inputs = BTreeMap::from(BODIES);
    for case in RECORDING.cases.iter().filter(|case| case.response.status < 300) {
        if let (Some(operation), Some(body)) = (DOCUMENT.operations.get(&case.route), &case.request.payload) {
            inputs.entry(&operation.id).or_insert(body);
        }
    }
    inputs
}

/// A caller below the documented role is refused and changes nothing, and one with it is not refused for the role. An
/// operation that reads its record first answers a caller without the role that there is none, as it answers everyone
/// here.
#[tokio::test]
async fn every_operation_needs_the_role_the_document_states() {
    let setup = Setup { events: Some(Arc::new(Trackers::default())), ..Setup::default() };
    let Some(installation) = Installation::new(setup).await else { return };
    let project_id = installation.create_project("Orders", "example/orders").await.text("id");
    for user in &CALLERS[1..5] {
        installation.user(user).await;
    }
    for (user, role) in [("viewer", "viewer"), ("contributor", "contributor"), ("manager", "admin")] {
        let now = installation.time.now();
        let membership = obj! {
            "id" => membership_id(&project_id, user), "projectId" => &project_id, "revision" => 0, "createdAt" => now,
            "updatedAt" => now, "userId" => user, "role" => role,
        };
        installation.put(Kind::Memberships, membership).await;
    }
    let inputs = inputs();
    for (route, operation) in &DOCUMENT.operations {
        let body = operation.takes_body.then(|| inputs.get(&*operation.id).copied().unwrap_or("{}"));
        let needed = least(&operation.role);
        let before = installation.everything().await;
        // A caller who may do it does it last and once: the answer of one with less authority must not depend on what the
        // operation changed, and one more success shows nothing.
        for caller in &CALLERS[..needed] {
            let reply = installation.send(call(operation, &project_id, caller, body)).await;
            let is_refused = matches!(reply.status, 401 | 403) || reply.code() == "not_found";
            assert!(is_refused, "{route}: {caller} got {} {}", reply.status, reply.body());
        }
        assert_eq!(installation.everything().await, before, "{route}: changed below {}", operation.role);

        let caller = CALLERS[needed];
        let reply = installation.send(call(operation, &project_id, caller, body)).await;
        // `x-milo-authority` narrows some roles further, and the login refuses for reasons of its own.
        let may_refuse = operation.has_authority || operation.role == "none";
        assert!(may_refuse || !matches!(reply.status, 401 | 403), "{route}: {caller} got {}", reply.body());
        if reply.status < 300 && operation.answers.get(&reply.status) == Some(&true) {
            let checked = DOCUMENT.check_answer(operation, reply.status, reply.body());
            assert_eq!(checked, Ok(()), "{route}: the answer is not as documented");
        }
    }
}

fn call(operation: &Operation, project_id: &str, caller: &str, body: Option<&str>) -> Call {
    let path = with_parameters(&operation.path, |name| match name {
        "projectId" => project_id.to_owned(),
        "kind" => "requests".to_owned(),
        _ => "11111111-1111-4111-8111-111111111111".to_owned(),
    });
    let call = Call::to(operation.method.parse().expect("a method"), &path);
    let call = match caller {
        "nobody" => call.with_token("no-token"),
        "operator" => call.with_token(ADMIN_TOKEN),
        user => call.with_token(&token(user)),
    };
    body.into_iter().fold(call, Call::text)
}

/// The dashboard has gained measures since the recording; its answer now is checked with the roles above.
#[test]
fn recorded_requests_and_answers_keep_the_document() {
    let mut broken = Vec::new();
    for case in RECORDING.cases.iter().filter(|case| case.response.status < 300) {
        let operation = &DOCUMENT.operations[&documented(&case.route)];
        if operation.id == "getDashboard" || answers_what_no_store_holds(case, operation) {
            continue;
        }
        let (status, body) = (case.response.status, &case.response.body);
        match operation.answers.get(&status) {
            None => broken.push(format!("{} answered {status}, which the document does not state", case.route)),
            Some(true) if !body.is_empty() => {
                let checked = DOCUMENT.check_answer(operation, status, body);
                broken.extend(checked.err().map(|error| format!("{}: a recorded answer {error}", case.route)));
            }
            Some(_) => {}
        }
        if let Some(body) = case.request.payload.as_ref().filter(|_| operation.takes_body) {
            let checked = DOCUMENT.check_request(operation, body);
            broken.extend(checked.err().map(|error| format!("{}: a recorded request {error}", case.route)));
        }
    }
    broken.dedup();
    assert!(broken.is_empty(), "{}", broken.join("\n"));
}

/// The route as the document has it: a recorded read of a project's records names their kind.
fn documented(route: &str) -> String {
    let mut segments: Vec<&str> = route.split('/').collect();
    if matches!(segments.get(4), Some(&("collections" | "revisions"))) {
        segments[5] = ":kind";
    }
    segments.join("/")
}

/// Whether the recorded answer is a record that the store's contract refuses: some requests started from records with only
/// the members their test read.
fn answers_what_no_store_holds(case: &Case, operation: &Operation) -> bool {
    let answer = jsjson::parse(&case.response.body).expect("a JSON answer");
    let (kind, record) = match &*operation.id {
        "publishRun" => (Kind::Pulls, &answer),
        "addCounterexample" => (Kind::Examples, answer.member("counterexample")),
        "archiveEvaluationCase" => (Kind::EvaluationCases, &answer),
        _ => return false,
    };
    matches!(record, Value::Object(_)) && cstore::validate(kind.as_str(), record.to_json().as_bytes()).is_err()
}

/// SPEC.md names operations only by the document's paths, and every one with which a person changes something.
#[test]
fn the_screen_specification_names_the_operations_of_the_document() {
    let text = fs::read_to_string(apitest::repository().join("SPEC.md")).expect("the screen specification");
    let named = Regex::new("`(GET|POST|PUT|PATCH|DELETE) (/[^` ]+|P(?:/[^` ]*)?)").expect("an expression");
    let named: BTreeSet<String> = named
        .captures_iter(&text)
        .map(|found| {
            // `P` stands for the path of a project.
            let path = found[2]
                .strip_prefix('P')
                .map_or_else(|| found[2].to_owned(), |path| format!("/api/projects/{{projectId}}{path}"));
            let path = path.split('?').next().unwrap_or_default();
            format!("{} {}", &found[1], with_parameters(path, |_| "{}".to_owned()))
        })
        .collect();
    let documented: BTreeSet<String> = DOCUMENT.operations.values().map(Operation::name).collect();
    let unknown: Vec<&String> = named.difference(&documented).collect();
    assert!(unknown.is_empty(), "SPEC.md names what the document does not have: {unknown:?}");
    let unnamed: Vec<&String> = documented.difference(&named).filter(|name| !name.starts_with("GET ")).collect();
    assert!(unnamed.is_empty(), "SPEC.md does not name {unnamed:?}");
}
