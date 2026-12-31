use std::sync::{Arc, Mutex};

use cstore::{Project, ProjectStatus, Provider, Run, RunKind, RunStatus, SourceConnection};
use ctx::Ctx;
use domain::Code;
use jsjson::{Value, obj};
use platform::Dependencies;
use store::Kind;

use crate::support::{Memory, cases, code, context, context_of, decode, recorded};

fn project() -> Project {
    let connection = SourceConnection::new(Provider::Github);
    Project { id: "p-1".to_owned(), ..Project::new(connection, ProjectStatus::Active) }
}

/// Runs and decisions keep the digest: it is compared with what earlier releases stored for the same records.
#[tokio::test]
async fn the_basis_is_the_recorded_digest_of_the_same_records() {
    for case in cases(&recorded("typescript-context.json"), "basis") {
        let store = Arc::new(Memory::default());
        store.add(Kind::Baselines, case.member("baseline"));
        store.add(Kind::Ontologies, case.member("ontology"));
        let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
        let (seen, relevant) = (calls.clone(), case.get("relevant").cloned());
        let context = context(Dependencies {
            decision_basis: Some(Arc::new(move |request, ontology| {
                seen.lock()
                    .unwrap()
                    .push(obj! { "request" => request, "ontology" => Value::or_null(ontology) }.into());
                relevant.clone()
            })),
            ..Dependencies::new(store)
        });
        let project = decode(case.member("project"));
        let basis = context.basis(&Ctx::background(), &project, case.object("request")).await.unwrap();
        let name = case.text("name");
        assert_eq!(basis, case.text("digest"), "{name}");
        let calls = Value::from(std::mem::take(&mut *calls.lock().unwrap()));
        assert_eq!(calls.to_json(), case.member("calls").to_json(), "{name}");
    }
}

#[tokio::test]
async fn the_basis_of_a_request_needs_the_rule_of_the_requests() {
    let context = context_of(&Arc::default());
    let ctx = Ctx::background();
    context.basis(&ctx, &project(), None).await.expect("a project alone needs no rule");
    let request = obj! { "id" => "r-1" };
    assert_eq!(code(&context.basis(&ctx, &project(), Some(&request)).await), Some(Code::NotReady));
}

#[tokio::test]
async fn the_basis_of_a_run_is_its_requests() {
    let store = Arc::new(Memory::default());
    let request = obj! { "id" => "r-1", "projectId" => "p-1", "revision" => 0, "title" => "T", "body" => "B" };
    store.add(Kind::Requests, &request);
    let context = context(Dependencies { decision_basis: Some(Arc::new(|_, _| None)), ..Dependencies::new(store) });
    let (ctx, project) = (Ctx::background(), project());
    let run = |request: Option<&str>| Run {
        request_id: request.map(str::to_owned),
        ..Run::new(RunKind::Change, RunStatus::Queued)
    };
    let of_request = context.basis(&ctx, &project, Some(&request)).await.unwrap();
    assert_eq!(context.run_basis(&ctx, &project, &run(Some("r-1"))).await.unwrap(), of_request);
    let of_project = context.basis(&ctx, &project, None).await.unwrap();
    assert_eq!(context.run_basis(&ctx, &project, &run(None)).await.unwrap(), of_project);
    assert_ne!(of_request, of_project);
    assert_eq!(code(&context.run_basis(&ctx, &project, &run(Some("r-missing"))).await), Some(Code::NotFound));
}
