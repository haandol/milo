use std::ops::Deref;
use std::sync::{Arc, Mutex, PoisonError};

use control::{SCHEDULE_MS, Status};
use control_testkit::{Call, Case, World, at, recorded, text_at};
use cstore::{CiCheck, CiCheckStatus, Pull, RemotePull, Role, User};
use jsjson::{Object, Value, obj};
use platform::Dependencies;
use ports::StepOutcome;
use projects::ReviewerInput;
use records::Entry;
use schemaset::Nullable;
use store::Kind;

use crate::provider::{Provider, Rule};
use crate::reviewer::Reviewer;

/// The time between two scheduled passes.
pub const MINUTE: i64 = SCHEDULE_MS;

/// The identities of the recorded project's reviewers.
pub const REVIEWERS: [&str; 2] = ["user:alice", "user:bob"];

pub fn rule(required: i64, members: &[&str]) -> Option<Rule> {
    Some(Rule { required, members: members.iter().map(ToString::to_string).collect() })
}

/// The project and the pull request of a recorded test, with the records and the provider as one of its passes met them,
/// and the scheduled passes that go on from there.
///
/// What the recorded test did before that pass is in the records and in the provider; a test only does what came after.
pub struct Scenario {
    pub world: World,
    pub provider: Arc<Provider>,
    pub reviewer: Arc<Reviewer>,
    pub case: &'static Case,
    /// The project's administrator while the test began.
    pub admin: User,
    pub project_id: String,
    /// The project's first pull request, by its record's id and its id at the provider; both empty when it has none.
    pub pull_id: String,
    pub remote_id: String,
    /// When the next pass comes.
    next_pass: Mutex<i64>,
}

impl Deref for Scenario {
    type Target = World;

    fn deref(&self) -> &World {
        &self.world
    }
}

/// An instant of a test, from which on it asks what Milo did at the provider.
pub struct Moment {
    pub at: i64,
    asked: usize,
    rule_writes: usize,
}

impl Scenario {
    /// The scenario of the one recorded test whose name contains `test`, from its first pass on; None skips the test.
    pub async fn at(test: &str) -> Option<Scenario> {
        let case = recorded().case(test);
        Scenario::from(case, case.call("dispatchPass", 0)).await
    }

    /// The scenario of the recorded test from this call on.
    pub async fn from(case: &'static Case, call: &'static Call) -> Option<Scenario> {
        let world = World::at(call, |all| all).await?;
        Some(Scenario::over(world, case, call).await)
    }

    /// The scenario of a world whose services a test changed.
    pub async fn over(world: World, case: &'static Case, call: &Call) -> Scenario {
        let provider = Provider::of(&world, case, call).await;
        let project = world.one(Kind::Projects, |_| true).await;
        let mut pulls = world.list(Kind::Pulls).await;
        // The provider counts its pull requests.
        pulls.sort_by_key(|pull| text_at(pull, "remote.remoteId").parse::<u64>().ok());
        let pull = pulls.first();
        Scenario {
            provider,
            reviewer: Reviewer::of(&world.runner),
            case,
            admin: world.user("admin").await,
            project_id: project.text("id"),
            pull_id: pull.map(|pull| pull.text("id")).unwrap_or_default(),
            remote_id: pull.map(|pull| text_at(pull, "remote.remoteId")).unwrap_or_default(),
            next_pass: Mutex::new(world.clock.now()),
            world,
        }
    }

    /// The same scenario once the installation runs with other dependencies, in processes of its own.
    pub fn deployed_with(&self, change: impl FnOnce(&mut Dependencies)) -> Scenario {
        let mut world = self.world.another();
        change(&mut world.dependencies);
        Scenario {
            world: world.another(),
            provider: self.provider.clone(),
            reviewer: self.reviewer.clone(),
            case: self.case,
            admin: self.admin.clone(),
            project_id: self.project_id.clone(),
            pull_id: self.pull_id.clone(),
            remote_id: self.remote_id.clone(),
            next_pass: Mutex::new(self.clock.now()),
        }
    }

    /// Runs the next scheduled passes, which come a minute apart.
    pub async fn passes(&self, count: usize) {
        for _ in 0..count {
            let next = *self.next_pass.lock().unwrap_or_else(PoisonError::into_inner);
            self.clock.until(next).await;
            *self.next_pass.lock().unwrap_or_else(PoisonError::into_inner) = self.clock.now() + MINUTE;
            let status = Box::pin(self.scheduled_pass()).await;
            assert_eq!(status.expect("a pass that ends"), Status::Dispatched);
        }
    }

    /// Runs the queued work to its end in this process.
    pub async fn work(&self) {
        let runs = &self.services.runs;
        Box::pin(runs.tick(&self.ctx)).await.expect("the queued work to start");
        runs.idle(&self.ctx).await.expect("the queued work to end");
    }

    /// Runs the next scheduled pass, the steps of every conductor that follows a run, and then the queued work.
    pub async fn reconcile(&self, times: usize) {
        for _ in 0..times {
            self.passes(1).await;
            // Each round of the loop takes a step of every conductor; the recorded work ends within a few.
            for _ in 0..20 {
                if !self.step_conductors().await {
                    break;
                }
            }
            self.work().await;
        }
    }

    /// Takes a step of every conductor that follows a run, and answers whether one goes on.
    async fn step_conductors(&self) -> bool {
        let mut goes_on = false;
        for run in self.list(Kind::Runs).await {
            let conductor = text_at(&run, "conductor.id");
            if conductor.is_empty() || !matches!(&*run.text("status"), "queued" | "running") {
                continue;
            }
            let step = Box::pin(self.services.runs.advance(&self.ctx, &run.text("id"), &conductor, 5_000)).await;
            goes_on |= matches!(step, Ok(StepOutcome::Continue));
        }
        goes_on
    }

    /// Changes one field of the record the store holds.
    pub async fn set(&self, kind: Kind, id: &str, key: &str, value: impl Into<Value>) {
        let change = |record: &mut Object| {
            record.set(key, value);
        };
        self.edit(kind, id, change).await;
    }

    /// The record of the pull request.
    pub async fn pull(&self) -> Object {
        self.record(Kind::Pulls, &self.pull_id).await
    }

    /// The same as the features read it.
    pub async fn pull_entry(&self) -> Entry<Pull> {
        records::required(&self.ctx, &*self.store, &self.pull_id).await.expect("the pull request")
    }

    /// The pull request as the provider shows it.
    pub fn shown(&self) -> RemotePull {
        self.provider.pull(&self.remote_id)
    }

    /// Changes what the provider shows of the pull request.
    pub fn show(&self, change: impl FnOnce(&mut RemotePull)) {
        self.provider.edit(&self.remote_id, change);
    }

    /// Shows the required check of the pull request's head in this status, on a head that contains its target.
    pub fn show_check(&self, status: CiCheckStatus) {
        self.show(|pull| {
            pull.up_to_date = Nullable::Value(true);
            pull.checks = vec![CiCheck {
                name: "test".to_owned(),
                head_sha: pull.head_sha.clone(),
                base_sha: Some(pull.base_sha.clone()),
                trusted: true,
                enforced: true,
                ..CiCheck::new(status)
            }];
        });
    }

    /// Adds a commit of carol, who is nobody Milo knows, to the pull request and answers its id.
    pub fn push(&self) -> String {
        self.provider.push(&self.remote_id, "user:carol", None)
    }

    /// Approves the pull request's head as the provider's user `identity`.
    pub fn approve(&self, identity: &str) {
        self.provider.approve_commit(&self.remote_id, identity, &self.shown().head_sha);
    }

    /// The provider's approval rule of the pull request.
    pub fn rule(&self) -> Option<Rule> {
        self.provider.rule(&self.remote_id)
    }

    /// How many approvals that rule requires; 0 without a rule.
    pub fn required(&self) -> i64 {
        self.rule().map_or(0, |rule| rule.required)
    }

    pub fn moment(&self) -> Moment {
        let (asked, rule_writes) = (self.source.asked().len(), self.provider.rule_writes().len());
        Moment { at: self.clock.now(), asked, rule_writes }
    }

    /// How often the provider was asked for the operation since then.
    pub fn asked_since(&self, moment: &Moment, operation: &str) -> usize {
        self.source.operations()[moment.asked..].iter().filter(|asked| **asked == operation).count()
    }

    /// Fails when Milo asked the provider to change anything since then.
    #[track_caller]
    pub fn assert_nothing_written_since(&self, moment: &Moment) {
        const WRITES: [&str; 9] = [
            "publish",
            "rerunChecks",
            "setTierLabel",
            "upsertTierComment",
            "requestReview",
            "withdrawReview",
            "merge",
            "cancelMerge",
            "closePull",
        ];
        let operations = &self.source.operations()[moment.asked..];
        let written: Vec<_> = operations.iter().filter(|operation| WRITES.contains(operation)).collect();
        assert!(written.is_empty(), "{written:?}");
    }

    /// How long after then Milo first left the pull request with such a rule.
    #[track_caller]
    pub fn ruled_after(&self, moment: &Moment, remote_id: &str, is_wanted: impl Fn(Option<&Rule>) -> bool) -> i64 {
        let writes = self.provider.rule_writes().split_off(moment.rule_writes);
        let wanted = writes.iter().find(|write| write.remote_id == remote_id && is_wanted(write.rule.as_ref()));
        wanted.unwrap_or_else(|| panic!("no such rule of {remote_id} was written: {writes:?}")).at - moment.at
    }

    /// How long after then Milo first held the pull request to two approvals.
    #[track_caller]
    pub fn held_after(&self, moment: &Moment) -> i64 {
        self.ruled_after(moment, &self.remote_id, |rule| rule.is_some_and(|rule| rule.required == 2))
    }

    /// Fails unless Milo held the pull request to the approvals of two of its reviewers within the minute after then, and
    /// still does.
    #[track_caller]
    pub fn assert_held_since(&self, moment: &Moment) {
        assert_eq!(self.rule(), rule(2, &REVIEWERS));
        assert!(self.held_after(moment) <= MINUTE, "held {} ms after", self.held_after(moment));
    }

    /// Fails when Milo merged something.
    #[track_caller]
    pub fn assert_no_merge(&self) {
        assert_eq!(self.provider.merges(), 0, "Milo merged");
    }

    /// Whether the pull request's head has a judged tier.
    pub async fn is_judged(&self) -> bool {
        text_at(&self.pull().await, "tierJudgment.status") == "judged"
    }

    /// Whether that judgment is of the pull request's current state and inputs.
    pub async fn is_current(&self) -> bool {
        let pull = self.pull_entry().await;
        self.services.automation.is_current(&self.ctx, &pull).await.expect("an answer")
    }

    /// Runs scheduled passes, each followed by the work it queued, until the head has a judgment of its current state, and
    /// answers the rules met before each pass.
    pub async fn until_judged(&self) -> Vec<Option<Rule>> {
        let mut rules = Vec::new();
        for _ in 0..20 {
            if self.is_judged().await && self.is_current().await {
                return rules;
            }
            rules.push(self.rule());
            self.passes(1).await;
            self.work().await;
        }
        panic!("the head was not judged: {:?}", at(&self.pull().await, "tierJudgment"));
    }

    /// Runs scheduled passes until the head is judged again, and fails unless each of them, one at least, meets the pull
    /// request under this rule.
    pub async fn assert_ruled_until_judged(&self, rule: Option<Rule>) {
        let met = self.until_judged().await;
        assert!(!met.is_empty(), "the head has its judgment already");
        assert!(met.iter().all(|met| *met == rule), "{met:?}");
    }

    /// Reconciles until the head has a judged tier.
    pub async fn reconcile_until_judged(&self) {
        for _ in 0..8 {
            if self.is_judged().await {
                return;
            }
            self.reconcile(1).await;
        }
        panic!("the head was not judged: {:?}", at(&self.pull().await, "tierJudgment"));
    }

    /// Reconciles until Milo merged the pull request, and fails when it did not or merged more.
    pub async fn reconcile_until_merged(&self) {
        for _ in 0..8 {
            if self.provider.merges() > 0 {
                break;
            }
            self.reconcile(1).await;
        }
        let pull = self.pull().await;
        assert_eq!(self.provider.merges(), 1, "merge reasons: {}", reasons(&pull));
        assert_eq!(text_at(&pull, "mergeState"), "merged");
    }

    /// The runs of a task of the pull request at the head, such as its review.
    pub async fn tasks_of(&self, head: &str) -> Vec<Object> {
        let is_task = |run: &Object| {
            text_at(run, "pullTask.pullId") == self.pull_id && text_at(run, "pullTask.headSha") == head
        };
        self.matching(Kind::Runs, is_task).await
    }

    /// The states of the project's write receipts that match.
    pub async fn receipts(&self, matches: impl Fn(&Object) -> bool) -> Vec<String> {
        let receipts = self.matching(Kind::Operations, matches).await;
        receipts.iter().map(|receipt| receipt.text("state")).collect()
    }

    /// The project's administrator who may act; None without one.
    pub async fn administrator(&self) -> Option<User> {
        let context = &self.services.context;
        context.administrator(&self.ctx, &self.project_id).await.expect("an answer")
    }

    /// Makes the administrator the test began with one again, as an operator writes it.
    pub async fn reinstate_administrator(&self) {
        let is_admins = |membership: &Object| membership.text("userId") == self.admin.id;
        let membership = self.one(Kind::Memberships, is_admins).await;
        self.set(Kind::Memberships, &membership.text("id"), "role", "admin").await;
    }

    /// Adds a user of the installation who is in no project.
    pub async fn add_user(&self, id: &str) {
        let now = self.clock.now();
        let user = obj! {
            "id" => id, "projectId" => "installation", "revision" => 0, "createdAt" => now, "updatedAt" => now,
            "name" => id, "operator" => false, "enabled" => true,
        };
        self.put(Kind::Users, user).await;
    }

    /// Gives the user the role in the project as its administrator does, or takes the user out of it.
    pub async fn set_role(&self, user_id: &str, role: Option<Role>) {
        let projects = &self.services.projects;
        let changed = projects.member(&self.ctx, &self.admin.id, &self.project_id, user_id, role, None).await;
        changed.expect("the change of a member");
    }

    /// Links the member to the provider's user with the commit emails, or removes the link.
    pub async fn set_reviewer(&self, user_id: &str, identity: Option<&str>, commit_emails: &[&str]) {
        let identity = identity.map(str::to_owned);
        let commit_emails = commit_emails.iter().map(ToString::to_string).collect();
        let input = ReviewerInput { identity, commit_emails };
        let projects = &self.services.projects;
        let changed = projects.reviewer(&self.ctx, &self.admin.id, &self.project_id, user_id, &input).await;
        changed.expect("the change of a reviewer");
    }

    /// The active revision of the project's rubric.
    pub async fn active_policy(&self) -> Object {
        self.one(Kind::Policies, |policy| policy.text("status") == "active").await
    }

    /// Pauses that revision as the administrator does.
    pub async fn pause_policy(&self) {
        let policy = self.active_policy().await;
        let (id, revision) = (policy.text("id"), revision_of(&policy));
        let automation = &self.services.automation;
        let paused = automation.pause(&self.ctx, &self.admin, &self.project_id, &id, revision).await;
        paused.expect("the pause of the active revision");
    }

    /// Raises the pull request's tier floor as the administrator does, and answers the pull request.
    pub async fn raise(&self, tier: &str) -> Object {
        let (automation, input) = (&self.services.automation, Value::from(obj! { "tier" => tier }));
        let raised = automation.raise(&self.ctx, &self.admin, &self.project_id, &self.pull_id, &input).await;
        raised.expect("the raise").object().clone()
    }
}

/// The revision of a record, as the features expect it of a caller.
pub fn revision_of(record: &Object) -> f64 {
    record.number("revision").unwrap_or_default()
}

/// Why Milo does not merge the pull request, one reason a line.
pub fn reasons(pull: &Object) -> String {
    records::string_list(pull.member("mergeReasons")).join("\n")
}
