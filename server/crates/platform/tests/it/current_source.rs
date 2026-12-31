use std::sync::Arc;

use connectors::source::ProbeResult;
use cstore::{Capabilities, Project};
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::{Value, obj};
use platform::Dependencies;
use store::Kind;

use crate::fakes::Provider;
use crate::support::{Memory, cases, code, context, decode, recorded};

/// The writes are the recorded ones byte for byte: other releases read and compare these records.
#[tokio::test]
async fn the_current_source_records_what_the_probe_saw() {
    let recording = recorded("typescript-context.json");
    let now = recording.member("now").as_number().unwrap() as i64;
    for case in cases(&recording, "currentSource") {
        let name = case.text("name");
        let store = Arc::new(Memory::default());
        store.add_all(recording.member("records"));
        store.add(Kind::Projects, case.member("project"));
        let failure = case.string("failure").map(|failure| Code::parse(&failure.lossy()).expect("a public code"));
        let answer = case.member("probe");
        let probe = match failure {
            Some(failure) => Err(failure.error()),
            None => Ok(ProbeResult {
                repository_id: answer.as_object().unwrap().text("repositoryId"),
                branch_sha: answer.as_object().unwrap().text("branchSha"),
                capabilities: jsjson::from_value::<Capabilities>(answer.member("capabilities").clone()).unwrap(),
                ..ProbeResult::default()
            }),
        };
        let provider = Arc::new(Provider { probe: Some(probe.clone()), ..Provider::default() });
        let context = context(Dependencies {
            source: Some(provider.clone()),
            clock: Arc::new(move || now),
            ..Dependencies::new(store.clone())
        });

        let found = context.current_source(&Ctx::background(), "user-1", "p-1").await;

        let refused = case.string("code").map(|code| Code::parse(&code.lossy()).expect("a public code"));
        assert_eq!(code(&found), refused, "{name}");
        if let Ok(found) = found {
            assert_eq!(found, probe.unwrap(), "{name}");
        }
        let project: Project = decode(case.member("project"));
        let asked = provider.asked();
        assert_eq!(asked.connections, [project.connection], "{name}");
        assert_eq!(asked.required_ci, [["test", "lint"]], "{name}");
        assert_eq!(asked.tokens, ["token-1"], "{name}");
        let puts = store.puts().into_iter();
        let puts: Value = puts
            .map(|(kind, value)| obj! { "kind" => kind.as_str(), "value" => String::from_utf8_lossy(&value) })
            .collect();
        assert_eq!(puts.to_json(), case.member("puts").to_json(), "{name}");
    }
}

#[tokio::test]
async fn a_disconnected_project_is_refused_before_a_probe() {
    let recording = recorded("typescript-context.json");
    let store = Arc::new(Memory::default());
    store.add_all(recording.member("records"));
    let project = cases(&recording, "currentSource")[0].object("project").unwrap().clone();
    store.add(Kind::Projects, project.with("status", "disconnected"));
    let provider = Arc::new(Provider::default());
    let context = context(Dependencies { source: Some(provider.clone()), ..Dependencies::new(store.clone()) });
    let found = context.current_source(&Ctx::background(), "user-1", "p-1").await;
    assert_eq!(code(&found), Some(Code::NotReady));
    assert!(provider.asked().calls.is_empty() && store.puts().is_empty());
}

#[tokio::test]
async fn capabilities_of_a_connection_replaced_during_the_probe_are_not_recorded() {
    let recording = recorded("typescript-context.json");
    let store = Arc::new(Memory::default());
    store.add_all(recording.member("records"));
    let observed = cases(&recording, "currentSource")[0].object("project").unwrap().clone();
    store.add(Kind::Projects, &observed);
    let mut replaced = observed;
    replaced.object_mut("connection").unwrap().set("repositoryId", "R_2");
    let administrator = store.clone();
    let provider = Provider {
        probe: Some(fail(Code::ProviderDenied)),
        meanwhile: Some(Box::new(move || administrator.add(Kind::Projects, &replaced))),
        ..Provider::default()
    };
    let context = context(Dependencies { source: Some(Arc::new(provider)), ..Dependencies::new(store.clone()) });
    let found = context.current_source(&Ctx::background(), "user-1", "p-1").await;
    assert_eq!(code(&found), Some(Code::ProviderDenied));
    assert!(store.puts().is_empty());
}
