//! What a rubric draft may be named, and how the revisions are shown.

use domain::Code;
use jsjson::{JsString, Object, from_utf16};
use replaytest::ports::World;
use store::Kind;

use super::calls::{policy, texts};
use super::provider::Provider;
use super::support::{FIXTURE, Services, Shared, after, entry, find};
use crate::automation::code_of;

/// A name is bounded in code points, of which half a surrogate pair is one.
#[tokio::test]
async fn the_name_of_a_draft_is_bounded_in_code_points() {
    let case = find("", "draft", |case| case.failure.is_none());
    let Some(world) = World::start(&FIXTURE, &after(case)).await else { return };
    let services = Services::of(&world, case);
    let actor = world.user(&case.args.text("actor")).await;
    let half = |count: usize| {
        let mut name = JsString::from("a".repeat(count));
        name.push_str(from_utf16(&[0xD800]));
        name
    };
    let cases = [
        (half(199), None),
        ("\u{1F600}".repeat(200).into(), None),
        (half(200), Some(Code::InvalidInput)),
        ("".into(), Some(Code::InvalidInput)),
    ];
    for (name, refusal) in cases {
        let input = case.args.object("raw").expect("the input").clone().with("name", name.clone());
        let drafted =
            services.automation.draft(&world.ctx, &actor, &case.args.text("projectId"), &input.into()).await;
        assert_eq!(drafted.as_ref().err().and_then(code_of), refusal, "{} code points", name.code_point_count());
    }
}

/// Before a draft is activated, its view states the low and medium conditions of complexity and what each comes from.
#[tokio::test]
async fn a_draft_is_shown_with_the_conditions_of_complexity_and_their_rationale() {
    let case = find("", "draft", |case| case.failure.is_none());
    let Some(world) = World::start(&FIXTURE, &after(case)).await else { return };
    let services = Services::of(&world, case);
    let actor = world.user(&case.args.text("actor")).await;
    let project_id = &case.args.text("projectId");
    let mut input = case.args.object("raw").expect("the input").clone();
    input.delete("rubric");
    let draft = services.automation.draft(&world.ctx, &actor, project_id, &input.into()).await.unwrap();
    let views = services.automation.views(&world.ctx, project_id, &[draft]).await.unwrap();
    let [view] = &views[..] else { panic!("{} views", views.len()) };
    assert_eq!(view.text("status"), "draft");
    let (rationale, complexity) = (view.text("rationale"), view.member("rubric").member("complexity"));
    for tier in ["low", "medium"] {
        let [lines, files, contexts] = ["maxLines", "maxFiles", "maxContexts"]
            .map(|measure| complexity.member(tier).member(measure).as_number().expect("a condition"));
        let stated = format!("복잡도 {tier}: 최대 {lines}행 · {files}개 파일 · 업무 경계 {contexts}개 — ");
        assert!(rationale.contains(&stated), "{stated} is not in {rationale}");
    }
}

/// A revision that judged a case under its tier is shown with why it is not activated, and every revision with the cases
/// its next validation must include.
#[tokio::test]
async fn the_revisions_are_shown_with_what_keeps_them_from_activation() {
    let barred = |policies: Vec<Object>| policies.into_iter().find(|policy| policy.truthy("underTier"));
    let case = find("", "validate", |case| barred(FIXTURE.records(case.after).objects(Kind::Policies)).is_some());
    let Some(world) = World::start(&FIXTURE, &after(case)).await else { return };
    let services = Services::of(&world, case);
    let project_id = &case.args.text("projectId");
    let policies = Shared::of(&world).objects(Kind::Policies, project_id).await;
    let policy = barred(policies).expect("the barred revision");
    let views = services.automation.views(&world.ctx, project_id, &[entry(&policy.clone().into())]).await.unwrap();
    let [view] = &views[..] else { panic!("{} views", views.len()) };
    let under = policy.array("underCases").expect("the cases");
    assert!(!under.is_empty());
    assert_eq!(view.member("requiredCases").to_json(), policy.member("underCases").to_json());
    assert!(view.array("activationProblems").is_some_and(|problems| !problems.is_empty()));
}

/// A case the draft was derived from, or another example of the same pull request, tells nothing new of the draft. The
/// recorded validation of the same cases without it passed, and the revision was activated on it.
#[tokio::test]
async fn a_draft_is_neither_validated_nor_activated_with_what_it_was_derived_from() {
    let test = "activates a validated rubric for an administrator only";
    let case = find(test, "validate", |_| true);
    let probe = &find(test, "activate", |case| case.failure.is_none()).source[0].answer;
    for reuses_the_example in [true, false] {
        let Some(world) = World::start(&FIXTURE, case).await else { return };
        let (services, shared) = (Services::of(&world, case), Shared::of(&world));
        Provider::of(&world, case, "").answer("probe", probe);
        let asked = policy(case);
        let draft = shared.object(Kind::Policies, &asked.id).await;
        let trained = texts(draft.member("trainingIds")).remove(0);
        let mut cases = texts(case.args.member("exampleIds"));
        if reuses_the_example {
            cases.push(trained);
        } else {
            let validated = shared.object(Kind::Examples, &cases[0]).await;
            let url = validated.member("remote").member("url");
            let of_same_pull = |example: &mut Object| {
                example.object_mut("remote").expect("the pull request").set("url", url);
            };
            shared.change(Kind::Examples, &trained, of_same_pull).await;
        }

        let (automation, ctx) = (&services.automation, &world.ctx);
        let actor = world.user(&case.args.text("actor")).await;
        let validated = automation.validate(ctx, &actor, &asked, &cases, None).await;
        assert_eq!(validated.err().as_ref().and_then(code_of), Some(Code::InvalidInput));
        let activated = automation.activate(ctx, &actor, &asked.project_id, &asked.id, asked.revision).await;
        assert_eq!(activated.err().as_ref().and_then(code_of), Some(Code::NotReady));
        assert_eq!(shared.object(Kind::Policies, &asked.id).await.to_json(), draft.to_json());
    }
}
