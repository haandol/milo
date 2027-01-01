//! A flaky required check between tier processing and landing: whether the passes of the control loop merge the pull request
//! or leave it to people.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::Result;
use control_loop::RemoteOptions;
use cstore::{Pull, PullMergeState, PullState};
use delivery::FLAKY_LEFT;
use jsjson::{Object, Value, arr, obj};
use records::required;
use replaytest::ports::{Bystander, Case, Fixture, Question, Rules, World};
use services::Services;
use store::Kind;

/// The recording of tier processing is kept with it.
static TIERS: LazyLock<Fixture> = LazyLock::new(|| {
    let rules = Rules {
        kinds: &[Kind::Pulls],
        created: &[],
        own_actions: None,
        configure: |dependencies| dependencies,
        asked: |_, input| input,
    };
    Fixture::read(include_bytes!("../../../automation/testdata/typescript-automation.json.gz"), rules)
});

/// Shows one pull request as the test and the writes leave it, and answers any other read as the recorded provider did.
struct Provider {
    answers: Object,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    remote: Object,
    comment: Object,
    sent: Vec<&'static str>,
}

impl Provider {
    fn of(case: &Case, remote: &Object) -> Provider {
        let answers = case.source.iter().map(|call| (&*call.operation, &call.answer)).collect();
        Provider { answers, state: Mutex::new(State { remote: remote.clone(), ..State::default() }) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Shows the head's required check as it ended in another execution.
    fn show_check(&self, status: &str, execution: &str) {
        let mut state = self.state();
        let checks = state.remote.get_mut("checks").and_then(Value::as_array_mut).expect("the checks");
        let [check] = &mut checks[..] else { panic!("more than one check") };
        check.as_object_mut().expect("the check").set("status", status).set("execution", execution);
    }

    fn merges(&self) -> usize {
        self.state().sent.iter().filter(|sent| **sent == "merge").count()
    }
}

#[async_trait]
impl Bystander for Provider {
    async fn asked(&self, question: Question<'_>) -> Option<Result<Value>> {
        let Question { ctx, operation, input, authority, .. } = question;
        let Some(authority) = authority else {
            let state = self.state();
            return match operation {
                "pull" => Some(Ok(state.remote.clone().into())),
                "tierComment" => Some(Ok(state.comment.clone().into())),
                _ => self.answers.get(operation).cloned().map(Ok),
            };
        };
        if let Err(refused) = authority.check(ctx).await {
            return Some(Err(refused));
        }
        let mut state = self.state();
        state.sent.push(operation);
        match operation {
            "merge" => {
                state.remote.set("state", "merged");
            }
            "upsertTierComment" => {
                let body = input.as_array().and_then(|input| input.last()).expect("the comment's text");
                state.comment = obj! { "id" => "comment", "body" => body };
                return Some(Ok("comment".into()));
            }
            _ => {}
        }
        Some(Ok(Value::Null))
    }
}

/// The merge conditions are those of any required check: the pull request is not merged while its flaky check fails on the
/// head, which is left to people as flaky. Once it passes there again the pass that reads it merges the pull request, whose
/// other conditions hold, and nothing is left to people: also when its request, held meanwhile, is back in that very pass.
#[tokio::test]
async fn a_failing_flaky_check_holds_the_merge_until_it_passes_on_the_head_again() {
    let is_sent = |case: &&Case| {
        case.test.contains("needs the protection count of qualified approvals for a medium PR")
            && case.source.iter().any(|call| call.operation == "merge")
    };
    let case = TIERS.cases.iter().find(is_sent).expect("a recorded merge");
    for was_held in [false, true] {
        let Some(world) = World::start(&TIERS, case).await else { return };
        let (project, id) = (case.args.text("projectId"), case.args.text("id"));
        let recorded = world.records().await.object(Kind::Pulls, &id);
        let remote = recorded.object("remote").expect("the pull request's remote");
        let head = remote.text("headSha");
        let rerun = obj! {
            "headSha" => &head,
            "names" => arr!["test"],
            "replaced" => obj! { "test" => "run-1" },
            "rerun" => arr!["test"],
        };
        let flaky =
            obj! { "name" => "test", "headSha" => &head, "first" => "failed", "rerun" => "passed", "at" => 1 };
        world
            .edit(|_, pull| {
                pull.set("ciReruns", arr![&head]).set("ciRerun", &rerun).set("ciFlaky", arr![&flaky]);
            })
            .await;
        let provider = Arc::new(Provider::of(case, remote));
        world.recording.watch(provider.clone());
        let services = Services::new(world.context.clone());
        let due = HashSet::from([project]);
        let pass = async || {
            let passed = services.control_loop.remote(&world.ctx, Some(&due), RemoteOptions::default()).await;
            passed.expect("the pass");
            assert_eq!(world.recording.unexpected(), Vec::<String>::new());
            required::<Pull>(&world.ctx, &*world.context.store, &id).await.expect("the pull request").value
        };

        provider.show_check("failed", "run-3");
        let pull = pass().await;
        assert_eq!((provider.merges(), pull.merge_state), (0, PullMergeState::Blocked));
        let mark = pull.ci_repair.get().expect("why the failure is left");
        assert_eq!((&mark.head_sha, mark.state, &*mark.reason), (&head, PullState::Unresolved, FLAKY_LEFT));

        if was_held {
            let paused = obj! { "headSha" => &head, "state" => "paused", "reason" => "The request is held." };
            world
                .edit(|_, pull| {
                    pull.set("ciRepair", &paused);
                })
                .await;
        }
        provider.show_check("passed", "run-4");
        let pull = pass().await;
        assert_eq!((pull.merge_state, pull.ci_repair.get()), (PullMergeState::Merged, None));
        pass().await;
        assert_eq!(provider.merges(), 1);
    }
}
