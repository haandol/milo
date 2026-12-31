//! The routes of projects, their settings, their people and the reads of their records, where no recorded request went.

use std::collections::BTreeMap;
use std::sync::Arc;

use apptest::{Installation, Repositories, Runtime, Setup, get, post, put};
use domain::MAX_TOKEN_LIMIT;
use futures::future::join_all;
use jsjson::{Object, Value, arr, obj};
use ports::{CheckedReadiness, ToolReadiness};
use store::Kind;

use crate::objects;

#[tokio::test]
async fn an_input_the_route_states_first_is_refused_before_the_actor() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project = format!("/projects/{}", installation.create_project("Orders", "team/orders").await.text("id"));
    let refused = [
        ("a kind no project read shows", get(&format!("{project}/collections/users"))),
        ("a revision of such a kind", get(&format!("{project}/revisions/memberships/x"))),
        (
            "a reviewer without an identity",
            put(&format!("{project}/reviewers/admin")).json(obj! { "commitEmails" => arr![] }),
        ),
        ("a member without a role", put(&format!("{project}/members/admin")).json(Object::new())),
        ("a profile without its settings", post(&format!("{project}/profiles")).json(obj! { "revision" => 1 })),
    ];
    for (name, call) in refused {
        let reply = installation.send(call.with_token("not-a-token")).await;
        assert_eq!((reply.status, &*reply.code()), (400, "invalid_input"), "{name}");
    }

    // An input that the route reads after the actor is not looked at.
    let activation = post(&format!("{project}/profiles/x/activate")).json(obj! { "revision" => "1" });
    let draft = put(&format!("{project}/factory-draft")).text("{");
    for call in [activation, draft] {
        installation.send(call.with_token("not-a-token")).await.expect(401, "unauthenticated");
    }
}

/// A character outside the Basic Multilingual Plane is one, and surrounding space is none.
#[tokio::test]
async fn a_text_is_as_long_as_its_characters_are_many() {
    let repositories = Arc::new(Repositories::default());
    let setup = Setup { source: repositories.clone(), ..Setup::default() };
    let Some(installation) = Installation::new(setup).await else { return };
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    let reviewer = |input: Object| put(&format!("/projects/{project_id}/reviewers/admin")).json(input);

    let longest = "😀".repeat(2048);
    let too_long = reviewer(obj! { "identity" => format!("{longest}😀") });
    installation.send(too_long).await.expect(400, "invalid_input");
    assert_eq!(repositories.verified(), Vec::<String>::new());
    installation.send(reviewer(obj! { "identity" => format!("  {longest}\n") })).await.expect(200, "");
    assert_eq!(repositories.verified(), [longest]);

    let addresses: Value = (0..11).map(|n| Value::from(format!("person{n}@example.com"))).collect();
    let refused = [
        obj! { "identity" => " \t " },
        obj! { "identity" => Value::Null, "commitEmails" => addresses },
        obj! { "identity" => Value::Null, "commitEmails" => arr!["a..b@example.com"] },
    ];
    for input in refused {
        installation.send(reviewer(input)).await.expect(400, "invalid_input");
    }
}

#[tokio::test]
async fn the_audit_cursor_is_read_as_javascript_reads_a_number() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    let path = format!("/projects/{project_id}/audit");
    let whole = installation.send(get(&path)).await.given();
    let whole: Vec<&Object> = objects(&whole, "items").collect();
    assert!(!whole.is_empty(), "the project's creation is audited");
    let first = whole[0].number("sequence").expect("a sequence");

    let read = [
        ("after=", whole.len()),
        ("after=%200%20", whole.len()),
        ("after=0x0", whole.len()),
        ("other=1", whole.len()),
        (&format!("after={first}"), whole.len() - 1),
    ];
    for (query, count) in read {
        let answer = installation.send(get(&format!("{path}?{query}"))).await.given();
        assert_eq!(objects(&answer, "items").count(), count, "{query}");
    }
    for query in ["after=1e400", "after=-1", "after=1.5", "after=x", "after=1&after=2"] {
        installation.send(get(&format!("{path}?{query}"))).await.expect(400, "invalid_input");
    }
    installation.send(get(&path).by("nobody")).await.expect(401, "unauthenticated");
}

#[tokio::test]
async fn a_collection_is_read_a_hundred_records_at_a_time() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    for n in 0..101 {
        let feedback = obj! {
            "id" => format!("feedback-{n:03}"), "projectId" => &project_id, "revision" => 0, "createdAt" => 1,
            "updatedAt" => 1, "targetType" => "run", "targetId" => "run", "body" => "note", "authorId" => "admin",
        };
        installation.put(Kind::Feedback, feedback).await;
    }
    let path = format!("/projects/{project_id}/collections/feedback");
    let page = installation.send(get(&path)).await.given();
    assert_eq!((objects(&page, "items").count(), page.text("nextCursor").as_str()), (100, "feedback-099"));
    let rest = installation.send(get(&format!("{path}?after=feedback-099"))).await.given();
    assert_eq!((objects(&rest, "items").count(), rest.member("nextCursor")), (1, &Value::Null));
    installation.send(get(&format!("{path}?after=a&after=b"))).await.expect(400, "invalid_input");
}

#[tokio::test]
async fn a_control_job_is_answered_with_its_state_and_its_result_or_failure_once_it_has_one() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project_id = installation.create_project("Orders", "team/orders").await.text("id");
    let other_id = installation.create_project("Refunds", "team/refunds").await.text("id");
    let counted = || Value::from(obj! { "count" => 2 });
    let jobs = [
        (&project_id, "completed", "completed", counted(), Value::Null),
        (&project_id, "running", "running", counted(), Value::Null),
        (&project_id, "failed", "failed", Value::Null, "provider_denied".into()),
        (&other_id, "elsewhere", "completed", Value::Null, Value::Null),
    ];
    for (project_id, id, state, result, error) in jobs {
        let job = obj! {
            "id" => id, "projectId" => project_id, "revision" => 0, "createdAt" => 1, "updatedAt" => 1,
            "action" => "pull_merge", "targetId" => "pull", "expectedRevision" => Value::Null,
            "exampleIds" => arr![], "actorId" => "admin", "state" => state, "result" => result, "error" => error,
            "startedAt" => Value::Null, "completedAt" => Value::Null,
        };
        installation.put(Kind::ControlJobs, job).await;
    }
    let job = |id: &str| get(&format!("/projects/{project_id}/control-jobs/{id}"));
    let answers = [
        ("completed", r#"{"state":"completed","result":{"count":2},"error":null}"#),
        ("running", r#"{"state":"running","result":null,"error":null}"#),
        (
            "failed",
            r#"{"state":"failed","result":null,"error":{"code":"provider_denied","message":"외부 서비스 접근 권한을 확인해 주세요."}}"#,
        ),
    ];
    for (id, answer) in answers {
        assert_eq!(installation.send(job(id)).await.expect(200, "").body(), answer);
    }
    for id in ["elsewhere", "missing"] {
        installation.send(job(id)).await.expect(404, "not_found");
    }
}

/// Reading the settings starts no session of the runtime: they show what its probes last recorded.
#[tokio::test]
async fn the_settings_show_what_was_last_recorded_of_the_tools() {
    let recorded = CheckedReadiness {
        readiness: ToolReadiness {
            runtime: true,
            codex: Some("0.1.0".to_owned()),
            model_configured: true,
            ..ToolReadiness::default()
        },
        image_revision: "a".repeat(40),
        observed_at: 1_700_000_000_000,
    };
    let runtimes = [
        (
            Runtime::checked(recorded),
            r#""tools":{"runtime":true,"codex":"0.1.0","adrWriter":null,"ontologyWriter":null,"modelConfigured":true},"toolsCheckedAt":1700000000000}"#,
        ),
        (Runtime::default(), r#""tools":null,"toolsCheckedAt":null}"#),
    ];
    for (runtime, tools) in runtimes {
        let runtime = Arc::new(runtime);
        let setup = Setup { runner: Some(runtime.clone()), ..Setup::default() };
        let Some(installation) = Installation::new(setup).await else { return };
        installation.send(get("/settings").with_token("not-a-token")).await.expect(401, "unauthenticated");
        let settings = installation.send(get("/settings")).await.expect(200, "");
        let origins = r#""origins":["https://api.github.com","https://codecommit.ap-northeast-1.amazonaws.com"]"#;
        assert_eq!(settings.body(), format!("{{{origins},{tools}"));
        assert_eq!(runtime.asked(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn a_member_who_is_added_again_goes_on_from_the_removed_membership() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project = format!("/projects/{}", installation.create_project("Orders", "team/orders").await.text("id"));
    installation.user("contributor").await;
    let member = |role: Value| put(&format!("{project}/members/contributor")).json(obj! { "role" => role });
    let reviewer = put(&format!("{project}/reviewers/contributor"));
    for call in [
        member("contributor".into()),
        reviewer.json(obj! { "identity" => "contributor-login" }),
        member(Value::Null),
        member("viewer".into()),
    ] {
        installation.send(call).await.expect(200, "");
    }
    let state = installation.send(get(&format!("{project}/state"))).await.given();
    let member =
        objects(&state, "members").find(|member| member.text("userId") == "contributor").expect("the member");
    assert_eq!((member.number("revision"), member.text("role").as_str()), (Some(2.0), "viewer"));
}

#[tokio::test]
async fn a_member_or_an_assignee_who_is_no_enabled_user_is_not_found() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project = format!("/projects/{}", installation.create_project("Orders", "team/orders").await.text("id"));
    installation.user("left").await;
    let left = installation.record(Kind::Users, "left").await.with("enabled", false);
    installation.put(Kind::Users, left).await;
    let before = installation.everything().await;
    for user in ["nobody", "left"] {
        let member = put(&format!("{project}/members/{user}")).json(obj! { "role" => "viewer" });
        let request = obj! { "title" => "Title", "body" => "Body", "assigneeId" => user };
        for call in [member, post(&format!("{project}/requests")).json(request)] {
            installation.send(call).await.expect(404, "not_found");
        }
    }
    assert_eq!(installation.everything().await, before);
}

#[tokio::test]
async fn a_profile_takes_the_total_tokens_of_a_request_within_their_bounds() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project = installation.create_project("Orders", "team/orders").await;
    let (project_id, active) = (project.text("id"), project.text("profileId"));
    let create = async |tokens: Value| {
        let revision = installation.record(Kind::Projects, &project_id).await.number("revision");
        let profile = obj! {
            "name" => "Limited", "checks" => arr![], "requiredCi" => arr![],
            "limits" => obj! { "activeMs" => 60_000, "rounds" => 3, "tokens" => tokens },
            "stages" => arr!["baseline", "ontology", "analysis", "decision", "change"], "harnessInstructions" => "",
            "extensions" => arr![], "parentId" => &active, "revision" => revision.expect("the revision"),
        };
        installation.send(post(&format!("/projects/{project_id}/profiles")).json(profile)).await
    };
    for refused in [0.into(), 1.5.into(), (MAX_TOKEN_LIMIT + 1).into(), "1000".into()] {
        create(refused).await.expect(400, "invalid_input");
    }
    for tokens in [1, MAX_TOKEN_LIMIT] {
        let created = create(tokens.into()).await.given();
        let stored = installation.record(Kind::Profiles, &created.text("id")).await;
        assert_eq!(stored.object("limits").expect("limits").number("tokens"), Some(tokens as f64));
    }
}

/// How soon a screen shows a change is then only how often it asks.
#[tokio::test]
async fn the_next_state_holds_a_change_for_every_reader() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project = format!("/projects/{}", installation.create_project("Orders", "team/orders").await.text("id"));
    let readers = ["one", "two", "three", "four", "five"];
    for reader in readers {
        installation.user(reader).await;
        let member = put(&format!("{project}/members/{reader}")).json(obj! { "role" => "viewer" });
        installation.send(member).await.expect(200, "");
    }
    for change in 0..10 {
        let title = format!("Request {change}");
        let request = post(&format!("{project}/requests")).json(obj! { "title" => &title, "body" => "Body" });
        installation.send(request).await.expect(200, "");
        let reads = readers.map(|reader| installation.send(get(&format!("{project}/state")).by(reader)));
        for (reader, state) in readers.into_iter().zip(join_all(reads).await) {
            let state = state.given();
            assert!(objects(&state, "requests").any(|request| request.text("title") == title), "{reader}: {title}");
        }
    }
}

#[tokio::test]
async fn the_state_names_every_member_by_its_user() {
    let Some(installation) = Installation::new(Setup::default()).await else { return };
    let project = format!("/projects/{}", installation.create_project("Orders", "team/orders").await.text("id"));
    for user in ["carol", "bob"] {
        installation.user(user).await;
        let member = put(&format!("{project}/members/{user}")).json(obj! { "role" => "contributor" });
        installation.send(member).await.expect(200, "");
    }
    let state = get(&format!("{project}/state"));
    let state = installation.send(state).await.given();
    let names = objects(&state, "members").map(|member| (member.text("userId"), member.text("name")));
    let named = [("admin", "Test operator"), ("bob", "bob"), ("carol", "carol")];
    assert_eq!(names.collect::<BTreeMap<_, _>>(), named.map(|(id, name)| (id.to_owned(), name.to_owned())).into());

    // A member without a user fails the read instead of being left out.
    installation.table.remove(Kind::Users, "bob").await;
    installation.send(get(&format!("{project}/state"))).await.expect(404, "not_found");
}
