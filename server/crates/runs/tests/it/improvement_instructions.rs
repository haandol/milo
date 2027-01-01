//! What an improvement request is worked by: the body of the factory loop definition that was active when it was queued.

use std::sync::LazyLock;

use cstore::{Run, RunPhase};
use jsjson::Object;

use crate::recording::{Call, RECORDING};
use crate::work::{Work, conducted_by};

/// The first recorded step that plans an improvement request.
static IMPROVEMENT: LazyLock<Call> = LazyLock::new(|| {
    let is_planned = |run: Run| run.improvement.is_some() && run.phase == Some(RunPhase::Planning);
    RECORDING.first(|call| {
        let Call { case, replay, .. } = call;
        case.call == "advance"
            && !replay.runner.is_empty()
            && RECORDING.run(call, case.before).is_some_and(is_planned)
    })
});

#[tokio::test(flavor = "multi_thread")]
async fn a_body_of_the_factory_loop_reads_the_improvement_request_as_its_issue() {
    let edit = |run: &mut Object| {
        conducted_by("conductor")(run);
        run.object_mut("requestSnapshot").expect("the request").set("title", "Stop the repeated lint failures");
        let profile = run.object_mut("profile").expect("the profile");
        profile.set("harnessInstructions", "Solve {{ issue.title }} only.").set("instructionsTemplate", true);
    };
    let Some(work) = Work::start(&IMPROVEMENT, edit).await else { return };
    tokio::select! {
        _ = work.advance("conductor", 20_000) => panic!("the step ended before its execution"),
        () = work.runner.called(1) => {}
    }
    let [input] = &*work.runner.inputs() else { panic!("one execution") };
    let instructions = input.member("run").member("profile").member("harnessInstructions");
    assert_eq!(instructions, &"Solve Stop the repeated lint failures only.".into());
}
