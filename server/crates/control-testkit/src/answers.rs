use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base::{Error, Result};
use cruntime::RuntimeWorkResult;
use domain::{Code, fail};
use jsjson::{Object, Value};
use ports::InfrastructureFailure;

use crate::{Case, Hook, PortCall, SourceQuestion, World, read};

/// The repository of a recorded question's connection, and its arguments when each is a text.
fn question(asked: &PortCall) -> Option<(String, Vec<String>)> {
    let connection = asked.args.first()?.as_object()?;
    Some((connection.text("repository"), texts(asked.args.get(2..)?)?))
}

fn texts(input: &[Value]) -> Option<Vec<String>> {
    input.iter().map(|value| value.as_js().map(ToString::to_string)).collect()
}

fn failure(code: &str) -> Error {
    Code::parse(code).map_or_else(|| Error::msg("the port failed"), Code::error)
}

impl World {
    /// Answers the operations of the source provider that the test asked with texts alone, such as a probe, a snapshot or
    /// a pull request, as they were last answered for the same repository and texts; another such question is `not_found`.
    pub fn answer_source_of(&self, case: &Case) {
        let mut recorded: HashMap<&str, HashMap<(String, Vec<String>), Result<Value>>> = HashMap::new();
        let calls = case.calls.iter().flat_map(|call| &call.ports);
        for asked in calls.filter(|asked| asked.port == "source" && !asked.pending) {
            let Some(question) = question(asked) else { continue };
            let answer =
                asked.failure.as_deref().map_or_else(|| Ok(asked.answer.clone()), |code| Err(failure(code)));
            recorded.entry(&asked.operation).or_default().insert(question, answer);
        }
        for (operation, answers) in recorded {
            self.source.on(operation).set(move |asked: SourceQuestion| {
                let input = texts(&asked.input).ok_or(Code::ProviderUnavailable)?;
                let answer = answers.get(&(asked.connection.repository.clone(), input));
                answer.cloned().unwrap_or_else(|| fail(Code::NotFound))
            });
        }
    }

    /// Answers the work of each phase as the test's was answered, in order, and with the last answer from then on. Work of
    /// a phase the recording does not answer stays unanswered.
    pub fn answer_work_of(&self, case: &Case) {
        let mut answers: HashMap<String, Vec<Value>> = HashMap::new();
        for asked in case.asked("runner", "perform").filter(|asked| asked.failure.is_none() && !asked.pending) {
            answers.entry(phase(asked)).or_default().push(asked.answer.clone());
        }
        let given: Mutex<HashMap<String, usize>> = Mutex::default();
        self.runner.performed.set(move |work| {
            let phase = work.phase();
            let answers = answers.get(&phase).ok_or(InfrastructureFailure::new(Code::ToolUnavailable))?;
            let mut given = given.lock().unwrap_or_else(PoisonError::into_inner);
            let given = given.entry(phase).or_default();
            *given += 1;
            Ok(read(answers[(*given).min(answers.len()) - 1].clone()))
        });
    }
}

fn input(asked: &PortCall) -> Option<&Object> {
    asked.args.first()?.as_object()
}

fn phase(asked: &PortCall) -> String {
    input(asked).map(|input| input.text("phase")).unwrap_or_default()
}

/// What a recorded test's source provider and runner answer whenever they are asked, in whatever order, and what a test
/// changes of it.
#[derive(Default)]
pub struct Provider {
    state: Mutex<State>,
    /// Runs before a snapshot of the commit is answered.
    pub reading: Hook<String, ()>,
}

#[derive(Default)]
struct State {
    /// The probe's answers by the repository, and the repository probed first, whose branch the test moves.
    probes: HashMap<String, Object>,
    main: String,
    snapshots: HashMap<String, Object>,
    failure: Option<Error>,
}

impl Provider {
    /// Answers the ports of the world: a probe by its repository, a snapshot by its commit, a publication and the reads of
    /// its pull request with the last one, and work by its phase and run, or by its phase for a run the test had not. Work
    /// that the test let not end fails with `tool_unavailable`.
    pub(crate) fn of(world: &World, case: &Case) -> Arc<Provider> {
        let provider = Arc::new(Provider::default());
        {
            let mut state = provider.state();
            for probe in answers(case, "source", "probe") {
                let repository = probe.text("repository");
                if state.main.is_empty() {
                    state.main.clone_from(&repository);
                }
                state.probes.insert(repository, probe.clone());
            }
            let snapshots = answers(case, "source", "snapshot");
            state.snapshots = snapshots.map(|snapshot| (snapshot.text("sha"), snapshot.clone())).collect();
        }
        let answering = provider.clone();
        world.source.on("probe").set(move |asked| answering.probe(&asked.connection.repository));
        let answering = provider.clone();
        world.source.on("snapshot").wait(move |asked| {
            let (provider, sha) = (answering.clone(), asked.text(0));
            async move { provider.snapshot(sha).await }
        });
        for operation in ["publish", "pull", "findPull"] {
            if let Some(pull) = answers(case, "source", operation).last().cloned() {
                world.source.on(operation).set(move |_| Ok(pull.clone().into()));
            }
        }
        provider.answer_work(world, case);
        provider
    }

    fn answer_work(self: &Arc<Self>, world: &World, case: &Case) {
        let mut works: HashMap<(String, String), RuntimeWorkResult> = HashMap::new();
        for asked in case.asked("runner", "perform") {
            let (Some(answer), Some(input)) = (asked.answered(), input(asked)) else { continue };
            let result: RuntimeWorkResult = read(answer.clone());
            let run_id = input.object("run").map(|run| run.text("id")).unwrap_or_default();
            works.entry((phase(asked), String::new())).or_insert_with(|| result.clone());
            works.insert((phase(asked), run_id), result);
        }
        let provider = self.clone();
        world.runner.performed.set(move |work| {
            let phase = work.phase();
            let failure = provider.state().failure.clone().filter(|_| !matches!(&*phase, "plan" | "evaluate"));
            if let Some(failure) = failure {
                return Err(failure);
            }
            let run_id = work.input.object("run").map(|run| run.text("id")).unwrap_or_default();
            let work = works.get(&(phase.clone(), run_id)).or_else(|| works.get(&(phase, String::new())));
            work.cloned().ok_or_else(|| InfrastructureFailure::new(Code::ToolUnavailable).into())
        });
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn probe(&self, repository: &str) -> Result<Value> {
        let state = self.state();
        let probe = state.probes.get(repository).or_else(|| state.probes.get(&state.main));
        probe.cloned().map(Value::from).ok_or(Error::msg("the recording has no probe"))
    }

    async fn snapshot(&self, sha: String) -> Result<Value> {
        if let Some(reading) = self.reading.asked(|| sha.clone()) {
            reading.await?;
        }
        let snapshot = self.state().snapshots.get(&sha).cloned();
        snapshot.map(Value::from).ok_or(Error::msg("the recording has no such snapshot"))
    }

    /// Moves the branch of the project's repository, the one the test probed first, to the commit.
    pub fn move_branch(&self, sha: &str) {
        let mut state = self.state();
        let main = state.main.clone();
        state.probes.get_mut(&main).expect("the recorded probe").set("branchSha", sha);
    }

    /// The recorded snapshots by their commits.
    pub fn snapshots(&self) -> HashMap<String, Object> {
        self.state().snapshots.clone()
    }

    /// Adds the snapshot of another commit.
    pub fn add_snapshot(&self, snapshot: Object) {
        self.state().snapshots.insert(snapshot.text("sha"), snapshot);
    }

    /// Lets work fail from now on, but for a change run's plans and evaluations; None lets it end as recorded again.
    pub fn fail_work(&self, failure: Option<Error>) {
        self.state().failure = failure;
    }
}

/// The objects the port answered the operation with, in order.
fn answers<'a>(case: &'a Case, port: &'a str, operation: &'a str) -> impl Iterator<Item = &'a Object> {
    case.asked(port, operation).filter_map(PortCall::answered).filter_map(Value::as_object)
}
