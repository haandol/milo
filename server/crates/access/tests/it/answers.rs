//! The answers against the documents of the HTTP contract.

use httpapp::Method;
use jsjson::obj;

use crate::support::*;

/// Each route answers as its document states in each outcome that has a body: the local and the Cognito sign-in, a person
/// and the installation agent. The two request documents are those the routes read.
#[tokio::test]
async fn every_route_answers_as_its_document_states() {
    let Some(local) = Fixture::new(Mode::Local).await else { return };
    let Some(cognito) = Fixture::new(Mode::CognitoWithAgent).await else { return };
    let body = format!(r#"{{"token":"{ADMIN_TOKEN}"}}"#);
    let signed = local.send(Method::POST, "/api/session", &[("content-type", "application/json")], &body).await;
    let cookie = [("cookie", first_cookie(&signed)), ("origin", WEB_ORIGIN)];
    let bearer = format!("Bearer {ADMIN_TOKEN}");
    let bearer = [("authorization", bearer.as_str())];
    let callback = cognito.log_in(obj! { "sub" => "person-subject", "email" => "person@example.test" }).await;
    let person = [("cookie", first_cookie(&callback))];
    let agent = agent_token(obj! {});
    let agent = cognito.get("/api/session", &[("x-milo-agent-token", &agent)]).await;
    // The agent is a user of the installation now, with the optional member that says so.
    let users = cognito.get("/api/users", &bearer).await;
    assert!(String::from_utf8_lossy(&users.body).contains(r#""agent":true"#));

    let answers = [
        ("healthResponse", local.get("/health", &[]).await),
        ("authConfigResponse", local.get("/api/auth/config", &[]).await),
        ("authConfigResponse", cognito.get("/api/auth/config", &[]).await),
        ("sessionResponse", local.get("/api/session", &cookie).await),
        ("sessionResponse", cognito.get("/api/session", &person).await),
        ("sessionResponse", agent),
        ("sessionResponse", signed.clone()),
        ("usersResponse", local.get("/api/users", &bearer).await),
        ("usersResponse", users),
        ("sessionEndResponse", local.send(Method::DELETE, "/api/session", &cookie, "").await),
        ("sessionEndResponse", local.send(Method::DELETE, "/api/session", &[], "").await),
    ];
    for (document, answer) in &answers {
        assert_eq!(answer.status, 200, "{document}");
        chttp::validate(document, &answer.body).unwrap();
    }
    let covered = |name: &str| {
        ["authCallbackQuery", "sessionRequest"].contains(&name)
            || answers.iter().any(|(document, _)| *document == name)
    };
    assert!(chttp::names().all(covered));
}
