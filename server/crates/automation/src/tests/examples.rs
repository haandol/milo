//! What contradicts a judged tier becomes a validation case.

use domain::Code;
use jsjson::{Object, Value, obj};
use replaytest::ports::{Case, World, sorted_json};
use store::Kind;

use super::provider::Provider;
use super::support::{FIXTURE, Services, Shared, after, find};
use crate::automation::code_of;

/// The case keeps the diff and the judgment the objection contradicts. Feedback of an incident is refused before the merge,
/// as is any about a diff that is not the judged one, and neither leaves a case.
#[tokio::test]
async fn an_objection_keeps_the_judged_diff_and_the_judgment_it_contradicts() {
    let judged = |case: &Case| {
        let pull = FIXTURE.records(case.after).object(Kind::Pulls, &case.args.text("id"));
        let judgment = pull.member("tierJudgment");
        case.failure.is_none() && judgment.member("status").as_js() == Some("judged".as_ref())
    };
    let case = find("", "classify", judged);
    let Some(world) = World::start(&FIXTURE, &after(case)).await else { return };
    let (project_id, pull_id) = (&case.args.text("projectId"), &case.args.text("id"));
    let services = Services::of(&world, case);
    let provider = Provider::of(&world, &after(case), pull_id);
    let shared = Shared::of(&world);
    let actor = &world.user(&case.args.text("actor")).await;
    let feedback = |kind: &str| -> Value {
        obj! { "kind" => kind, "tier" => "medium", "explanation" => "It changes a contract." }.into()
    };
    let contradict = async |kind: &str| {
        services.automation.counterexample(&world.ctx, actor, project_id, pull_id, &feedback(kind)).await
    };
    let remote = provider.remote().await;
    let earlier = shared.objects(Kind::Examples, project_id).await.len();

    let kept = contradict("objection").await.unwrap();
    let kept = kept.object();
    assert_eq!((kept.text("purpose"), kept.text("tier")), ("validation".to_owned(), "medium".to_owned()));
    assert_eq!(sorted_json(kept.member("remote")), sorted_json(&remote.into()));
    let contradicted = kept.object("counterexample").expect("what it contradicts");
    assert_eq!((contradicted.text("kind"), &contradicted.text("pullId")), ("objection".to_owned(), pull_id));
    let judgment = contradicted.object("judgment").expect("the judgment");
    let stored = shared.object(Kind::Pulls, pull_id).await;
    let of_stored: Object =
        judgment.keys().map(|name| (name, stored.member("tierJudgment").member(name))).collect();
    assert_eq!(judgment.to_json(), of_stored.to_json());
    assert_eq!(judgment.len(), 9);

    assert_eq!(contradict("revert").await.err().as_ref().and_then(code_of), Some(Code::InvalidInput));
    provider.show("headSha", "1111111111111111111111111111111111111111");
    assert_eq!(contradict("objection").await.err().as_ref().and_then(code_of), Some(Code::Conflict));
    assert_eq!(shared.objects(Kind::Examples, project_id).await.len(), earlier + 1);
}
