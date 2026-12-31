use std::sync::Arc;

use base::Result;
use cstore::{
    Project, ProjectStatus, Provider, RequestSourceProvider, Role, SourceConnection, WorkRequest,
    WorkRequestSource, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::obj;
use platform::{Context, Dependencies, ensure_active, membership_id};
use store::{Kind, guard};

use crate::support::{Memory, cases, code, context, context_of, recorded};

/// A project with people of each kind.
fn people() -> (Context, Arc<Memory>) {
    let store = Arc::new(Memory::default());
    let user = |id: &str, enabled: bool| {
        obj! {
            "id" => id, "projectId" => "installation", "revision" => 0, "createdAt" => 1, "updatedAt" => 1,
            "name" => id, "operator" => false, "enabled" => enabled,
        }
    };
    store.add(Kind::Users, user("agent", true).with("agent", true));
    for person in ["admin", "expert", "contributor", "viewer", "outsider"] {
        store.add(Kind::Users, user(person, true));
    }
    store.add(Kind::Users, user("disabled", false));
    let member = |user: &str, role: Role| {
        obj! {
            "id" => membership_id("p-1", user), "projectId" => "p-1", "revision" => 0, "createdAt" => 1,
            "updatedAt" => 1, "userId" => user, "role" => role.as_str(),
        }
    };
    for administrator in ["agent", "admin", "disabled"] {
        store.add(Kind::Memberships, member(administrator, Role::Admin));
    }
    store.add(Kind::Memberships, member("expert", Role::Contributor).with("domainExpert", true));
    store.add(Kind::Memberships, member("contributor", Role::Contributor));
    store.add(Kind::Memberships, member("viewer", Role::Viewer));
    let recording = recorded("typescript-context.json");
    store.add(Kind::Projects, cases(&recording, "currentSource")[0].member("project"));
    (context_of(&store), store)
}

#[tokio::test]
async fn a_project_needs_the_actors_current_role() {
    let (context, store) = people();
    let ctx = Ctx::background();
    for (actor, minimum, refused) in [
        ("viewer", Role::Viewer, None),
        ("viewer", Role::Contributor, Some(Code::Forbidden)),
        ("contributor", Role::Contributor, None),
        ("contributor", Role::Admin, Some(Code::Forbidden)),
        ("admin", Role::Admin, None),
        ("outsider", Role::Viewer, Some(Code::Forbidden)),
        ("disabled", Role::Viewer, Some(Code::Unauthenticated)),
        ("nobody", Role::Viewer, Some(Code::Unauthenticated)),
    ] {
        let project = context.project(&ctx, actor, "p-1", minimum).await;
        assert_eq!(code(&project), refused, "{actor} as {minimum}");
        assert!(project.is_ok_and(|project| project.id == "p-1") == refused.is_none(), "{actor} as {minimum}");
    }
    store.remove(Kind::Memberships, &membership_id("p-1", "admin"));
    let removed = context.project(&ctx, "admin", "p-1", Role::Viewer).await;
    assert_eq!(code(&removed), Some(Code::Forbidden), "a removed member");
}

#[tokio::test]
async fn a_worker_without_lease_authority_is_admitted_to_nothing() {
    let (_, store) = people();
    let context = context(Dependencies {
        control_guard: Some(guard(|_| async { fail(Code::NotReady) })),
        ..Dependencies::new(store.clone())
    });
    let ctx = Ctx::background();
    assert_eq!(code(&context.project(&ctx, "admin", "p-1", Role::Viewer).await), Some(Code::NotReady));
    let written = context.write(&ctx, "admin", "p-1", "project.rename", "p-1", |_| async { Ok(()) }).await;
    assert_eq!(code(&written), Some(Code::NotReady));
    assert!(store.audits().is_empty());
}

#[tokio::test]
async fn a_named_person_who_is_missing_or_disabled_is_not_found() {
    let (context, _) = people();
    let ctx = Ctx::background();
    assert_eq!(context.named(&ctx, "viewer").await.unwrap().id, "viewer");
    for missing in ["disabled", "nobody"] {
        assert_eq!(code(&context.named(&ctx, missing).await), Some(Code::NotFound), "{missing}");
        assert_eq!(code(&context.user(&ctx, missing).await), Some(Code::Unauthenticated), "{missing}");
    }
}

#[tokio::test]
async fn business_model_meaning_is_owned_by_administrators_and_domain_experts() {
    let (context, _) = people();
    for (actor, refused) in [
        ("admin", None),
        ("expert", None),
        ("contributor", Some(Code::Forbidden)),
        ("viewer", Some(Code::Forbidden)),
        ("outsider", Some(Code::Forbidden)),
    ] {
        let owned = context.business_model_owner(&Ctx::background(), actor, "p-1").await;
        assert_eq!(code(&owned), refused, "{actor}");
    }
}

/// While the agent is the only administrator, Milo's own work has nobody to act for; once a person administers the
/// project, the work is that person's.
#[tokio::test]
async fn milos_own_work_acts_for_a_person_never_the_agent() {
    let (context, store) = people();
    let ctx = Ctx::background();
    let administrator = context.administrator(&ctx, "p-1").await.unwrap();
    assert_eq!(administrator.expect("a person administers the project").id, "admin");
    assert_eq!(context.on_behalf_of(&ctx, "agent", "p-1").await.unwrap().id, "admin");
    assert_eq!(context.on_behalf_of(&ctx, "contributor", "p-1").await.unwrap().id, "contributor");
    assert_eq!(code(&context.on_behalf_of(&ctx, "disabled", "p-1").await), Some(Code::Unauthenticated));

    store.remove(Kind::Memberships, &membership_id("p-1", "admin"));
    assert_eq!(
        context.administrator(&ctx, "p-1").await.unwrap(),
        None,
        "the agent and a disabled person do not count"
    );
    assert_eq!(code(&context.on_behalf_of(&ctx, "agent", "p-1").await), Some(Code::Forbidden));
}

#[tokio::test]
async fn the_work_of_a_request_belongs_to_its_administrator_requester_or_assignee() {
    let (context, _) = people();
    let ctx = Ctx::background();
    let request = |initiator: &str, assignee: Option<&str>| WorkRequest {
        project_id: "p-1".to_owned(),
        initiator_id: initiator.to_owned(),
        assignee_id: assignee.map(str::to_owned),
        ..WorkRequest::new(WorkRequestSource::new(RequestSourceProvider::Direct), WorkRequestState::Ready)
    };
    let contributors = request("contributor", Some("expert"));
    for (actor, refused) in
        [("admin", None), ("contributor", None), ("expert", None), ("viewer", Some(Code::Forbidden))]
    {
        assert_eq!(code(&context.own_request(&ctx, actor, &contributors).await), refused, "{actor}");
    }
    let anothers = request("admin", None);
    assert_eq!(code(&context.own_request(&ctx, "contributor", &anothers).await), Some(Code::Forbidden));
    // A requester whose access was lowered keeps no authority.
    assert_eq!(code(&context.own_request(&ctx, "viewer", &request("viewer", None)).await), Some(Code::Forbidden));
}

#[tokio::test]
async fn a_write_audits_only_what_it_did() {
    let (context, store) = people();
    let ctx = Ctx::background();
    let write = async |actor: &str, result: Result<u8>| {
        context.write(&ctx, actor, "p-1", "project.rename", "p-1", |_| async { result.clone() }).await
    };
    assert_eq!(write("admin", Ok(7)).await.unwrap(), 7);
    assert_eq!(code(&write("admin", fail(Code::Conflict)).await), Some(Code::Conflict));
    let disabled = context.write::<(), _, _>(&ctx, "disabled", "p-1", "project.rename", "p-1", |_| async {
        panic!("the operation of a disabled actor ran")
    });
    assert_eq!(code(&disabled.await), Some(Code::Unauthenticated));
    assert_eq!(store.audits(), ["p-1 admin project.rename p-1"]);
    for is_done in [false, true] {
        let again =
            context.write_once(&ctx, "admin", "p-1", "project.move", "p-1", |_| async move { Ok((7, is_done)) });
        assert_eq!(again.await.unwrap(), (7, is_done));
        assert_eq!(store.audits().len(), 1 + usize::from(is_done));
    }
}

#[test]
fn work_needs_an_active_project_of_a_provider_that_takes_work() {
    for (status, provider, refused) in [
        (ProjectStatus::Active, Provider::Github, None),
        (ProjectStatus::Active, Provider::Codecommit, None),
        (ProjectStatus::Active, Provider::Gitlab, Some(Code::NotReady)),
        (ProjectStatus::Paused, Provider::Github, Some(Code::NotReady)),
        (ProjectStatus::NeedsAttention, Provider::Github, Some(Code::NotReady)),
        (ProjectStatus::Disconnected, Provider::Github, Some(Code::NotReady)),
    ] {
        let project = Project::new(SourceConnection::new(provider), status);
        assert_eq!(code(&ensure_active(&project)), refused, "{status} on {provider}");
    }
}
