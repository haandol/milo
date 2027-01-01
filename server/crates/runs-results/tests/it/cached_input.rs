use jsjson::obj;
use store::Kind;

use crate::recording::{accepted, is_of_kind, with_argument};
use crate::scene::Scene;

/// Each phase of a change adds the cached input it reported to the earlier rounds', and one that reported more of it than
/// input adds none.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_records_the_cached_part_of_its_rounds_input() {
    for call in ["acceptPlan", "accept", "acceptEvaluation"] {
        let recorded = accepted(call, |case| call != "accept" || is_of_kind(case, "change"));
        for (reported, cached) in [(300, 700.0), (501, 400.0)] {
            let case = with_argument(recorded, "result", |result| {
                let usage = obj! { "inputTokens" => 500, "outputTokens" => 5, "cachedInputTokens" => reported };
                result.set("usage", usage);
            });
            let scene = Scene::edited(&case, |kind, record| {
                if kind == Kind::Runs && record.text("id") == case.args.text("id") {
                    let earlier = obj! { "inputTokens" => 1_000, "outputTokens" => 10, "cachedInputTokens" => 400 };
                    record.set("model", "model").set("toolVersion", "tool").set("usage", earlier);
                }
            });
            let Some(scene) = scene.await else { return };
            scene.make(&case).await.expect("the recorded round");
            let run = scene.run(&case).await;
            let usage = run.object("usage").expect("its usage");
            let counted = (usage.number("inputTokens"), usage.number("cachedInputTokens"));
            assert_eq!(counted, (Some(1_500.0), Some(cached)), "{call} with {reported} cached");
        }
    }
}
