//! Answers to the questions of an analysis.

use cstore::{Role, WorkRequest};
use jsjson::{Value, obj};

use crate::support::{ACTOR, Case, Harness, failure, recorded_case};

/// A request waiting for clarification, its id, and the answer recorded for it.
struct Asked {
    harness: Harness,
    project_id: String,
    id: String,
    answer: Value,
}

async fn asked() -> Option<Asked> {
    let case: &Case = recorded_case("answer: answered");
    let harness = Harness::before(case).await?;
    let project_id = harness.project_id().await;
    Some(Asked { harness, project_id, id: case.args.text("id"), answer: case.args.member("body").clone() })
}

impl Asked {
    async fn answer(&self, actor_id: &str, answer: &Value) -> Result<String, String> {
        let requests = &self.harness.requests;
        let answered = requests.answer(&self.harness.ctx, actor_id, &self.project_id, &self.id, answer).await;
        answered.map(|request| request.value.id).map_err(|error| failure(&error))
    }

    async fn answer_revisions(&self) -> usize {
        let requests = self.harness.list::<WorkRequest>().await;
        requests.iter().filter(|request| request.value.predecessor_id.as_ref() == Some(&self.id)).count()
    }
}

#[tokio::test]
async fn concurrent_answers_record_one_revision() {
    let Some(asked) = asked().await else { return };
    let (first, second) = futures::join!(asked.answer(ACTOR, &asked.answer), asked.answer(ACTOR, &asked.answer));
    assert_eq!(first.expect("an answer"), second.expect("an answer"));
    assert_eq!(asked.answer_revisions().await, 1);

    let other = obj! { "revision" => asked.answer.member("revision"), "body" => "Within 14 days." }.into();
    assert_eq!(asked.answer(ACTOR, &other).await, Err("conflict".to_owned()));
    assert_eq!(asked.answer_revisions().await, 1);
}

#[tokio::test]
async fn only_the_requester_or_the_assignee_answers() {
    let Some(asked) = asked().await else { return };
    let harness = &asked.harness;
    harness.member("viewer", Role::Viewer).await;
    harness.member("contributor", Role::Contributor).await;
    harness.member("other-admin", Role::Admin).await;
    for actor_id in ["viewer", "contributor", "other-admin", "stranger"] {
        let refused = asked.answer(actor_id, &asked.answer).await;
        let expected = if actor_id == "stranger" { "unauthenticated" } else { "forbidden" };
        assert_eq!(refused, Err(expected.to_owned()), "{actor_id}");
    }
    assert_eq!(asked.answer_revisions().await, 0);

    let request = harness.record::<WorkRequest>(&asked.id).await;
    let assigned = harness.put::<WorkRequest>(&request.object().clone().with("assigneeId", "contributor")).await;
    let answer = obj! { "revision" => assigned.value.revision, "body" => "Within 30 days." }.into();
    asked.answer("contributor", &answer).await.expect("the assignee's answer");
    assert_eq!(asked.answer_revisions().await, 1);
}

#[tokio::test]
async fn a_request_of_another_project_is_not_found() {
    let Some(asked) = asked().await else { return };
    let requests = &asked.harness.requests;
    let answered = requests.answer(&asked.harness.ctx, ACTOR, "another-project", &asked.id, &asked.answer).await;
    assert_eq!(failure(&answered.expect_err("a refusal")), "not_found");
    assert_eq!(asked.answer_revisions().await, 0);
}
