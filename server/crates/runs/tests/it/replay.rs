//! Every recorded call of the runs made again: admissions, pull request tasks, cancellations, resumptions, settlements, end
//! confirmations, restarts, ticks, dispatcher passes, stop judgements, conductor steps and handovers, and the executions a
//! spawn started.

use std::sync::{Arc, Mutex, PoisonError};

use base::Result;
use cstore::{Run, RunStatus, TaskKind, User};
use domain::TERMINATION_GRACE_MS;
use jsjson::{Object, Value, obj};
use platform::Dependencies;
use ports::{LISTED_REJUDGE_MS, StepOutcome};
use projects::DecisionApprovals;
use pull_tasks::{PullTask, PullTaskQueue};
use records::Entry;
use replaytest::ports::Trackers;
use replaytest::{RecordedSource, Time, World, on_threads};
use requests::relevant_decision_basis;
use runs::{ClaimPicks, Execution, ExecutionStep, Runs, Seams, Settlement};
use store::Kind;
use storetest::Table;
use tokio::runtime::Builder;
use work_domain::runs::ReviewWork;

use crate::comparison::compare;
use crate::followers::RecordedFollowers;
use crate::ports::{Notes, RecordedConductors, RecordedPicks, RecordedRunner, Turns, code, number};
use crate::recording::{Call, RECORDING, SettlementInput, Step, run, work_result};

/// The runs answer the same failures and answers, write the same records byte for byte and the same audit and operational log
/// entries, and ask their ports and tell their followers the same in the same order.
#[test]
fn every_call_answers_writes_and_asks_as_recorded() {
    // Unoptimized code moves the futures of a whole step over the stack.
    let runtime = Builder::new_multi_thread().thread_stack_size(8 << 20).enable_all().build().unwrap();
    let calls = (0..RECORDING.len()).collect();
    let differences = runtime.block_on(on_threads(calls, async |table, index| {
        let call = RECORDING.call(index);
        if excluded(&call).is_some() {
            return Vec::new();
        }
        let mut rig = Rig::on(table, &call).await;
        let result = rig.make(&call).await;
        let differences = rig.differences(&call, &result).await;
        let name = format!("#{index} {} / {}", call.case.test, call.case.call);
        differences.into_iter().map(|difference| format!("{name}: {difference}")).collect()
    }));
    assert!(differences.is_empty(), "{} differences\n{}", differences.len(), differences.join("\n"));
}

/// Why a recorded call says nothing of the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Excluded {
    /// The recorded test had stored a record that the contract refuses.
    RecordOutsideTheContract,
    /// The recorded runner answered a result that the runtime contract refuses.
    ResultOutsideTheContract,
    /// The termination grace of the recorded cancellation had ended before the call began.
    ///
    /// The grace is then over at once, and the execution's own answer to the stop races it: the end is recorded as cancelled
    /// (held for a hold) when the answer comes first, and as unconfirmed when the grace does. The recorded store answered in
    /// memory, so its answer always came first; a store that takes any time leaves the end unconfirmed. Either stands: work
    /// asked to stop ends, or is marked as having an unconfirmed end, within its grace.
    /// `a_stop_noticed_after_its_grace_ends_the_work_unconfirmed` covers the end here.
    GraceOverBefore,
}

#[test]
fn only_these_recorded_calls_are_left_out() {
    let mut excluded: Vec<Excluded> =
        (0..RECORDING.len()).filter_map(|index| excluded(&RECORDING.call(index))).collect();
    excluded.sort_unstable();
    let count = |reason: Excluded| excluded.iter().filter(|excluded| **excluded == reason).count();
    let counts =
        [Excluded::RecordOutsideTheContract, Excluded::ResultOutsideTheContract, Excluded::GraceOverBefore];
    assert_eq!(counts.map(count), [13, 4, 3]);
}

fn excluded(call: &Call) -> Option<Excluded> {
    if RECORDING.uncanonical(call).is_some() {
        return Some(Excluded::RecordOutsideTheContract);
    }
    if is_grace_over_before(call) {
        return Some(Excluded::GraceOverBefore);
    }
    let mut answers = call.replay.runner.iter().filter(|asked| asked.operation == "perform");
    let is_refused = answers.any(|asked| asked.failed.failure.is_none() && work_result(&asked.answer).is_err());
    is_refused.then_some(Excluded::ResultOutsideTheContract)
}

fn is_grace_over_before(call: &Call) -> bool {
    let is_execution = matches!(&*call.case.call, "advance" | "execute");
    let states = [call.case.before, call.case.after].map(|state| RECORDING.run(call, state));
    let [Some(before), Some(after)] = states else { return false };
    let cancelled_at = before.cancel_requested_at.get().filter(|_| before.cancel_requested);
    is_execution
        && before.status == RunStatus::Running
        && after.status != RunStatus::Unknown
        && cancelled_at.is_some_and(|at| at + TERMINATION_GRACE_MS as f64 <= call.case.now as f64)
}

/// A service on the records a call started from, whose ports and followers answer as recorded.
struct Rig {
    world: Arc<World>,
    runs: Arc<Runs>,
    runner: Arc<RecordedRunner>,
    conductors: RecordedConductors,
    picks: RecordedPicks,
    followers: Arc<RecordedFollowers>,
    notes: Arc<Notes>,
    logged: Lines,
    spawned: Lines,
}

/// Lines noted in order; its clones share them.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl Lines {
    fn note(&self, line: String) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(line);
    }

    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

fn spawn_line(run_id: &str, is_resuming: bool, attach: Option<&str>) -> String {
    format!("{run_id} {is_resuming} {}", attach.unwrap_or_default())
}

impl Rig {
    async fn on(table: Arc<Table>, call: &Call) -> Rig {
        let Call { case, replay, .. } = call;
        let (notes, time, logged) = (Arc::new(Notes::default()), Time::new(case.now), Lines::default());
        let source = Arc::new(RecordedSource::new(case.source.clone(), time.clone()));
        let runner = RecordedRunner::new(replay, time.clone(), table.clone(), notes.clone());
        let runner = Arc::new(runner);
        let noting = notes.clone();
        let note = Arc::new(move |difference| noting.note(difference));
        let trackers = Trackers { capabilities: replay.capabilities.clone(), note };
        let (clock, log) = (time.clone(), logged.clone());
        let mut world = World::on(table, &RECORDING.fixture, case, |all| Dependencies {
            source: Some(source.clone()),
            runner: Some(runner.clone()),
            events: Some(Arc::new(trackers)),
            clock: Arc::new(move || clock.now()),
            decision_basis: Some(Arc::new(relevant_decision_basis)),
            operations_log: Some(Arc::new(move |entry| log.note(entry.object().to_json()))),
            ..all
        })
        .await;
        (world.time, world.source) = (time.clone(), source);
        for earlier in &replay.revisions {
            world.table.write_history(&[earlier.document(earlier.record.to_json())]).await;
        }

        let world = Arc::new(world);
        let followers = Arc::new(RecordedFollowers::new(call, world.clone(), notes.clone()));
        let (runs, spawned) = service(&world, &followers, &runner);
        let conductors = RecordedConductors::new(replay, time.clone(), notes.clone());
        let picks = RecordedPicks { turns: Turns::new(replay.picks.clone(), notes.clone()), time };
        Rig { world, runs, runner, conductors, picks, followers, notes, logged, spawned }
    }

    /// Makes the recorded call.
    async fn make(&mut self, call: &Call) -> Result<Value> {
        let (runs, ctx, args) = (&self.runs, &self.world.ctx, &call.args);
        let actor = &args.actor.text("id");
        let (project, run_id) = (&args.project_id, &args.run_id);
        let done = |(): ()| Value::Null;
        let instant = |at: Option<f64>| Value::or_null(at);
        match &*call.case.call {
            "enqueue" => {
                let kind = TaskKind::parse(&args.kind).expect("the kind of the work");
                let review = ReviewWork {
                    review_id: args.options.review_id.clone(),
                    review_revision: args.options.review_revision,
                };
                runs.enqueue(ctx, actor, project, kind, args.request_id.as_deref(), review).await.map(answer)
            }
            "enqueuePullTask" => {
                let actor: User = jsjson::from_value(args.actor.clone().into()).expect("the actor");
                let task = args.task.clone();
                let task = PullTask {
                    pull_id: task.pull_id,
                    kind: task.kind.expect("the kind of the task"),
                    head_sha: task.head_sha,
                    base_sha: task.base_sha,
                    fingerprint: task.fingerprint,
                    failures: task.failures,
                };
                let admitted = runs.enqueue_pull_task(ctx, &actor, project, task).await?;
                Ok(admitted.object().expect("the admitted run").into())
            }
            "cancel" => runs.cancel(ctx, actor, project, run_id, args.revision).await.map(answer),
            "resume" => runs.resume(ctx, actor, project, run_id, args.revision).await.map(answer),
            "resumeHeld" => Ok(runs.resume_held(ctx, run_id).await?.map_or(Value::Null, answer)),
            "settleEnd" => {
                let SettlementInput { revision, reason } = args.input.clone();
                runs.settle_end(ctx, actor, project, run_id, &Settlement { revision, reason }).await.map(answer)
            }
            "confirmEnds" => runs.confirm_ends(ctx).await.map(done),
            "recover" => runs.recover(ctx).await.map(done),
            "recoverPublications" => runs.recover_publications(ctx, number(&args.admitted_before)).await.map(done),
            "tick" => runs.tick(ctx).await.map(done),
            "dispatch" => {
                let picks = args.picks.then_some(&mut self.picks as &mut dyn ClaimPicks);
                runs.dispatch(ctx, &self.conductors, picks).await.map(instant)
            }
            "judgeStops" => runs.judge_stops(ctx, &self.conductors, args.horizon).await.map(instant),
            "advance" => {
                let outcome = runs.advance(ctx, run_id, &args.conductor, args.slice_ms).await?;
                let mut answer = obj! { "next" => outcome.next() };
                if let StepOutcome::Wait { until } = outcome {
                    answer.set("until", until);
                }
                Ok(answer.into())
            }
            "handover" => runs.handover(ctx, run_id, &args.conductor, &self.conductors).await.map(Value::from),
            "conductorsEnded" => runs.conductors_ended(ctx, &args.ended).await.map(done),
            "unconfirmedEnd" => {
                runs.unconfirmed_end(ctx, run_id).await;
                Ok(Value::Null)
            }
            "execute" => {
                let execution = Execution::new(ctx);
                runs.register(run_id, execution.clone());
                let Step { resuming, attach } = args.step.clone();
                let step = ExecutionStep { is_resuming: resuming, attach, ..ExecutionStep::default() };
                runs.execute(ctx, run_id, &execution, step).await.map(done)
            }
            call => panic!("an unknown call {call}"),
        }
    }

    /// How what came of the call differs from what was recorded.
    async fn differences(&self, call: &Call, result: &Result<Value>) -> Vec<String> {
        let Call { case, replay, .. } = call;
        self.runner.end();
        self.conductors.end();
        self.picks.turns.end();
        let (ids, mut differences) = compare(&self.world, case.before, case.after).await;
        differences.extend(self.notes.differences(&ids));
        differences.extend(self.world.source.differences());
        let mut differ = |what: &str, got: Vec<String>, recorded: Vec<String>| {
            let got: Vec<String> = got.iter().map(|text| ids.applied(text)).collect();
            if got != recorded {
                differences.push(format!("{what}:\n got {}\nwant {}", got.join("\n"), recorded.join("\n")));
            }
        };
        let failure = result.as_ref().err().map(|error| format!("{} ({error})", code(error)));
        let is_same = result.as_ref().err().map(code) == case.failure;
        if !is_same {
            differ("failure", failure.into_iter().collect(), case.failure.iter().cloned().collect());
        }
        if let (Ok(answer), None) = (result, &case.failure)
            && !(case.result.is_null() && judges_again(call, answer))
        {
            differ("answer", vec![answer.to_json()], vec![case.result.to_json()]);
        }
        let started = replay.conductors.iter().filter(|asked| asked.operation == "start");
        let started = started.map(|asked| format!("{} {}", asked.run_id, asked.conductor));
        differ("conductor starts", self.conductors.started(), started.collect());
        differ("followers", self.followers.called(), case.hooks());
        differ("operational log", self.logged.all(), replay.logs.iter().map(Object::to_json).collect());
        let spawned = replay.spawned.iter();
        let spawned = spawned.map(|spawn| spawn_line(&spawn.id, spawn.step.resuming, spawn.step.attach.as_deref()));
        differ("executions spawned", self.spawned.all(), spawned.collect());
        if let Some(recorded) = case.audits() {
            let mut audits: Vec<String> =
                self.world.audits().await.iter().map(|entry| ids.applied(entry)).collect();
            audits.sort_unstable();
            differ("audit entries", audits, recorded);
        }
        differences
    }
}

fn answer(run: Entry<Run>) -> Value {
    run.object().clone().into()
}

/// The runs over the world, which note the executions they would spawn and take a runner's and an executor's answers as they
/// were recorded.
fn service(world: &World, followers: &Arc<RecordedFollowers>, runner: &Arc<RecordedRunner>) -> (Arc<Runs>, Lines) {
    let runs = Runs::new(world.context.clone(), Arc::new(DecisionApprovals::new(world.context.clone())));
    runs.follow(Arc::downgrade(followers) as _);
    if followers.has_executor() {
        runs.run_pull_tasks_with(followers.clone());
    }
    let spawned = Lines::default();
    let noting = spawned.clone();
    let (runner, followers) = (runner.clone(), followers.clone());
    let seams = Seams {
        spawn: Some(Box::new(move |run_id, step| {
            noting.note(spawn_line(run_id, step.is_resuming, step.attach.as_deref()));
        })),
        result_object: Some(Box::new(move |result| runner.result_object(result))),
        pull_task_object: Some(Box::new(move |outcome| followers.outcome_object(outcome))),
    };
    assert!(runs.seams.set(seams).is_ok());
    (runs, spawned)
}

/// Whether the answer is the judgement the contract added since the recording: the call handed running work that has to stop to
/// a conductor it started again and confirmed, or put in the place of one that ended. That conductor's execution may end
/// before its first step and the notice of its end be lost, so the work is judged again soon, as work that a listed conductor
/// follows is; the recorded call answered no next judgement.
fn judges_again(call: &Call, answer: &Value) -> bool {
    let now = call.case.now as f64;
    let is_soon = answer.as_number().is_some_and(|next| next > now && next <= now + LISTED_REJUDGE_MS as f64);
    if !matches!(&*call.case.call, "dispatch" | "judgeStops") || !is_soon {
        return false;
    }
    let (before, after) = (RECORDING.fixture.records(call.case.before), RECORDING.fixture.records(call.case.after));
    before.of(Kind::Runs).any(|(id, json)| {
        let (before, Some(after)) = (run(json), after.json(Kind::Runs, id).map(run)) else { return false };
        let (Some(was), Some(is)) = (before.conductor.get(), after.conductor.get()) else { return false };
        let is_handed_over = is.id != was.id || !was.confirmed;
        let is_running = before.status == RunStatus::Running && after.status == RunStatus::Running;
        is_running && is.confirmed && is_handed_over
    })
}
