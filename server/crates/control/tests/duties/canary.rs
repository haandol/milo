//! The factory canary's duty at scheduled dispatcher passes: the day's request, its judgment by its deadline, and its
//! cleanup.
//!
//! The worlds are the recorded pull requests of a project whose administrator is back, which Milo would merge once their
//! check passed.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use control_testkit::{Lines, assert_holds, at, json, number_at, on_paused_clock, read, recorded, text_at};
use cstore::{CiCheckStatus, RemotePull, RemotePullState};
use domain::{Code, code_of, fail};
use events::TicketWriteOutcome;
use futures::future::join_all;
use jsjson::{Object, Value, arr, obj};
use observability_domain::{CANARY_BOUND_MS, canary_day, canary_request};
use platform::membership_id;
use review_domain::CANARY_UNMERGED;
use store::{Kind, atomic};

use crate::administrators::{PROVIDERS, left_without_administrator};
use crate::scenario::{REVIEWERS, Scenario, reasons, revision_of};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

impl Scenario {
    /// The provider's recorded pull request once its project's administrator is back.
    async fn administered(provider: &str) -> Option<Scenario> {
        let scenario = Scenario::at(&left_without_administrator(provider)).await?;
        scenario.reinstate_administrator().await;
        Some(scenario)
    }

    /// The same installation with the canary on for its project.
    fn with_canary(&self) -> Scenario {
        self.deployed_with(|dependencies| dependencies.canary_project = Some(self.project_id.clone()))
    }

    /// The canary requests, the first day's first.
    async fn canaries(&self) -> Vec<Object> {
        let mut canaries = self.matching(Kind::Requests, |request| !at(request, "canary").is_nullish()).await;
        canaries.sort_by_key(|request| text_at(request, "canary.day"));
        canaries
    }

    /// Makes the request of the pull request today's canary, due at the deadline, and answers its id.
    async fn mark_canary(&self, deadline: i64) -> String {
        let run = self.run(&self.pull().await.text("runId")).await;
        let id = run.request_id.expect("the delivering request");
        let canary = obj! {
            "day" => canary_day(self.clock.now()), "deadline" => deadline, "outcome" => "running",
            "judgedAt" => Value::Null, "cleanedAt" => Value::Null,
        };
        self.set(Kind::Requests, &id, "canary", canary).await;
        id
    }

    /// The canary's part of the request.
    async fn canary(&self, id: &str) -> Object {
        self.record(Kind::Requests, id).await.object("canary").expect("a canary").clone()
    }

    /// Reconciles until the canary's cleanup is recorded, and fails when it never is.
    async fn reconcile_until_cleaned(&self, id: &str) {
        for _ in 0..12 {
            if self.canary(id).await.number("cleanedAt").is_some() {
                return;
            }
            self.reconcile(1).await;
        }
        panic!("the canary was not cleaned up: {:?}", self.canary(id).await);
    }

    /// Fails unless the canary's work ended and its pull request is closed unmerged.
    async fn assert_ended(&self, id: &str) {
        assert_eq!(self.record(Kind::Requests, id).await.text("state"), "cancelled");
        assert_eq!(self.shown().state, RemotePullState::Closed);
        self.assert_no_merge();
    }

    /// Answers writes to the project's tracker, which a canary never makes, and counts them.
    fn ticket_writes(&self) -> Arc<AtomicUsize> {
        let writes = Arc::<AtomicUsize>::default();
        let counted = writes.clone();
        self.tracker.written.set(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
            Ok(TicketWriteOutcome::default())
        });
        writes
    }

    /// Stores a copy of the record under another id.
    async fn copy(&self, kind: Kind, id: &str, copy_id: &str, change: impl FnOnce(Object) -> Object) {
        let copy = self.record(kind, id).await.with("id", copy_id).with("revision", 0);
        self.put(kind, change(copy)).await;
    }

    /// Adds the project "canaries" of the same administrator, whose canary passed and waits for its pull request to be
    /// closed.
    async fn add_canary_project(&self) {
        let project_id = "canaries";
        let credential_id =
            text_at(&self.record(Kind::Projects, &self.project_id).await, "connection.credentialId");
        let (store, ctx) = (&self.store, &self.ctx);
        let credential = store.secret(ctx, &self.project_id, &credential_id).await.expect("the credential");
        let saved = atomic(&**store, ctx, |ctx| {
            let credential = &credential;
            async move { store.save_secret(&ctx, project_id, "canary-credential", credential).await }
        });
        saved.await.expect("the credential of the canary project");
        self.copy(Kind::Projects, &self.project_id, project_id, |project| {
            let connection = project.object("connection").expect("its connection").clone();
            project
                .with("projectId", project_id)
                .with("connection", connection.with("credentialId", "canary-credential"))
        })
        .await;
        let membership = |project_id: &str| membership_id(project_id, &self.admin.id);
        self.copy(Kind::Memberships, &membership(&self.project_id), &membership(project_id), |membership| {
            membership.with("projectId", project_id)
        })
        .await;
        let pull = self.pull().await;
        let run = self.record(Kind::Runs, &pull.text("runId")).await;
        let canary = obj! {
            "day" => canary_day(self.clock.now()), "deadline" => self.clock.now() + CANARY_BOUND_MS,
            "outcome" => "passed", "judgedAt" => self.clock.now(), "cleanedAt" => Value::Null,
        };
        let of_canary = |record: Object, key: &str| record.with("projectId", project_id).with("logicalKey", key);
        self.copy(Kind::Requests, &run.text("requestId"), "canary-request", |request| {
            of_canary(request, "canary-request").with("canary", canary).with("state", "cancelled")
        })
        .await;
        self.copy(Kind::Runs, &run.text("id"), "canary-run", |run| {
            of_canary(run, "canary-run").with("requestId", "canary-request")
        })
        .await;
        let remote = RemotePull { remote_id: "99".to_owned(), branch: "milo/canary".to_owned(), ..self.shown() };
        self.copy(Kind::Pulls, &self.pull_id, "canary-pull", |pull| {
            of_canary(pull, "canary-pull").with("runId", "canary-run").with("remote", json(&remote))
        })
        .await;
        self.provider.add_pull(remote);
    }

    /// What each minute's reconciliation leaves of the pull request until Milo merges it, once its check passed and its
    /// reviewers approved it: its tier, its merge state and why it waits.
    pub async fn course(&self) -> Vec<[String; 3]> {
        self.show_check(CiCheckStatus::Passed);
        let mut course = Vec::new();
        for _ in 0..12 {
            self.reconcile(1).await;
            let pull = self.pull().await;
            course.push([text_at(&pull, "tierJudgment.tier"), text_at(&pull, "mergeState"), reasons(&pull)]);
            if self.is_judged().await {
                REVIEWERS.iter().for_each(|reviewer| self.approve(reviewer));
            }
            if self.provider.merges() > 0 {
                return course;
            }
        }
        panic!("Milo never merged it: {course:?}");
    }
}

#[test]
fn a_day_gets_one_canary_request_and_an_installation_without_a_canary_project_none() {
    on_paused_clock(async || {
        let Some(off) = Scenario::administered("GitHub").await else { return };
        let writes = off.ticket_writes();
        off.services.canary.due(&off.ctx).await.expect("a pass without a canary project");
        assert_eq!(off.canaries().await, []);

        let scenario = off.with_canary();
        let due = || scenario.services.canary.due(&scenario.ctx);
        // Of passes that overlap, one makes the request; the others may fail.
        join_all((0..3).map(|_| due())).await;
        due().await.expect("a pass of a day that has its canary");
        let [first] = &*scenario.canaries().await else { panic!("not one canary request") };
        let day = canary_day(scenario.clock.now());
        let text = canary_request(&day);
        let requested = [
            ("title", text.title.into()),
            ("body", text.body.into()),
            ("source.provider", "direct".into()),
            ("initiatorId", (&scenario.admin.id).into()),
            ("state", "received".into()),
            ("ticket", Value::Null),
            ("canary.day", day.into()),
            ("canary.deadline", (scenario.clock.now() + CANARY_BOUND_MS).into()),
            ("canary.outcome", "running".into()),
            ("canary.judgedAt", Value::Null),
            ("canary.cleanedAt", Value::Null),
        ];
        assert_holds(first, &requested);

        // The next day has a request of its own; the earlier one, past its deadline without a pull request, failed.
        scenario.clock.pass(DAY_MS).await;
        due().await.expect("the next day's pass");
        assert_eq!(scenario.canaries().await.len(), 2);
        assert_eq!(scenario.canary(&first.text("id")).await.text("outcome"), "failed");

        // A paused project gets none, and the duty says why.
        scenario.clock.pass(DAY_MS).await;
        scenario.set(Kind::Projects, &scenario.project_id, "status", "paused").await;
        assert_eq!(code_of(&due().await.expect_err("a paused project")), Code::NotReady);
        assert_eq!(scenario.canaries().await.len(), 2);
        assert_eq!(writes.load(Ordering::Relaxed), 0);
    });
}

#[test]
fn a_scheduled_pass_starts_the_day_s_canary() {
    on_paused_clock(async || {
        let Some(off) = Scenario::administered("CodeCommit").await else { return };
        let writes = off.ticket_writes();
        let scenario = off.with_canary();
        scenario.passes(2).await;
        assert_eq!(scenario.canaries().await.len(), 1);
        assert_eq!(writes.load(Ordering::Relaxed), 0);
    });
}

#[test]
fn a_canary_s_pull_request_is_never_merged_and_closed_once_it_passes() {
    on_paused_clock(async || {
        for (provider, approvers) in PROVIDERS {
            println!("{provider}");
            // The duty is off while the pull request becomes mergeable, so its request stays a running canary.
            let Some(off) = Scenario::administered(provider).await else { return };
            let writes = off.ticket_writes();
            let id = off.mark_canary(off.clock.now() + CANARY_BOUND_MS).await;
            off.reconcile_until_judged().await;
            approvers.iter().for_each(|approver| off.approve(approver));
            off.show_check(CiCheckStatus::Passed);
            off.reconcile(3).await;
            off.assert_no_merge();
            let held = off.pull().await;
            assert_eq!(text_at(&held, "mergeState"), "blocked");
            assert!(reasons(&held).contains(CANARY_UNMERGED), "{}", reasons(&held));

            // The provider refuses the first close: the canary is judged, and its cleanup waits for a later pass.
            let scenario = off.with_canary();
            scenario.source.on("closePull").set(|_| fail(Code::ProviderUnavailable));
            let began = scenario.moment();
            scenario.reconcile(1).await;
            assert_eq!(scenario.asked_since(&began, "closePull"), 1);
            let passed = scenario.canary(&id).await;
            assert_eq!((passed.text("outcome"), passed.number("cleanedAt")), ("passed".to_owned(), None));
            scenario.provider.serve(&scenario.source, "closePull");
            scenario.reconcile_until_cleaned(&id).await;
            scenario.assert_ended(&id).await;
            assert!(scenario.provider.is_branch_deleted(&scenario.remote_id));

            // A later pass changes neither the judgment nor the cleanup, and closes nothing more.
            let (cleaned, moment) = (scenario.canary(&id).await, scenario.moment());
            assert_eq!(cleaned.number("judgedAt"), passed.number("judgedAt"));
            assert_eq!(cleaned.text("outcome"), "passed");
            scenario.reconcile(1).await;
            assert_eq!(scenario.canary(&id).await, cleaned);
            assert_eq!(scenario.asked_since(&moment, "closePull"), 0);
            assert_eq!(writes.load(Ordering::Relaxed), 0);
        }
    });
}

#[test]
fn a_canary_fails_at_its_deadline_and_its_work_ends() {
    on_paused_clock(async || {
        let lines = Lines::new();
        let Some(off) = Scenario::administered("GitHub").await else { return };
        let writes = off.ticket_writes();
        let scenario = off.deployed_with(|dependencies| {
            dependencies.canary_project = Some(off.project_id.clone());
            dependencies.alarm_metrics = lines.alarm_metrics();
        });
        let deadline = scenario.clock.now() + 60_000;
        let id = scenario.mark_canary(deadline).await;
        // The required check fails, as the provider and Milo's record show it.
        scenario.show_check(CiCheckStatus::Failed);
        let unchecked = |pull: &mut Object| {
            let remote = pull.object("remote").expect("the provider's part").clone().with("checks", arr![]);
            pull.set("remote", remote);
        };
        scenario.edit(Kind::Pulls, &scenario.pull_id, unchecked).await;
        scenario.reconcile(1).await;
        assert_eq!(scenario.canary(&id).await.text("outcome"), "running");

        // The check passes only once the deadline came.
        scenario.clock.until(deadline).await;
        scenario.show_check(CiCheckStatus::Passed);
        scenario.reconcile_until_cleaned(&id).await;
        assert_eq!(scenario.canary(&id).await.text("outcome"), "failed");
        scenario.assert_ended(&id).await;
        for run in scenario.matching(Kind::Runs, |run| run.text("requestId") == id).await {
            let status = run.text("status");
            assert!(["completed", "failed", "cancelled"].contains(&&*status), "{} is {status}", run.text("id"));
        }
        // Each scheduled pass records whether the latest canary failed.
        let written = lines.take();
        let failing = written.iter().rfind(|line| line.get("CanaryFailing").is_some());
        assert_eq!(number_at(failing.expect("the canary's gauge"), "CanaryFailing"), 1);
        assert_eq!(writes.load(Ordering::Relaxed), 0);
    });
}

/// The canary project cannot be read, or the provider refuses to close its pull request: each pass says so and tries again,
/// and does for the other project what it does without a canary.
#[test]
fn a_pass_whose_canary_duty_fails_does_other_projects_work_as_ever() {
    on_paused_clock(async || {
        let Some(without) = Scenario::administered("GitHub").await else { return };
        let course = without.course().await;
        for (canary_project, code) in [("missing", "not_ready"), ("canaries", "provider_unavailable")] {
            let Some(off) = Scenario::administered("GitHub").await else { return };
            if canary_project == "canaries" {
                off.add_canary_project().await;
            }
            let failures: Arc<Mutex<Vec<String>>> = Arc::default();
            let failed = failures.clone();
            let scenario = off.deployed_with(|dependencies| {
                dependencies.canary_project = Some(canary_project.to_owned());
                dependencies.operations_log = Some(Arc::new(move |entry| {
                    if entry.event == "control.canary_failed" {
                        failed.lock().unwrap().extend(entry.code);
                    }
                }));
            });
            scenario.source.on("closePull").set(|_| fail(Code::ProviderUnavailable));
            assert_eq!(scenario.course().await, course, "{canary_project}");
            assert_eq!(*failures.lock().unwrap(), vec![code; course.len()], "{canary_project}");
        }
    });
}

impl Scenario {
    /// Lets the analysis of each request find a contract change and the decision of each be drafted. Any other work of a
    /// request fails.
    fn propose_decisions(&self) {
        let test = "goes to the priority-1 ticket after this process read that ticket within the interval before";
        let mut answers = recorded().case(test).asked("runner", "perform");
        let analysed = answers.find_map(|asked| asked.answer.as_object());
        let mut analysed = analysed.expect("a recorded analysis").clone();
        let candidate = analysed.object_mut("candidate").expect("its candidate");
        let analysis = candidate.object_mut("analysis").expect("the analysis");
        analysis.set("kind", "contract_change").set("contractChanges", true).delete("discrepancies");
        let owner = obj! {
            "path" => "docs/adr/orders/0001-order.md", "question" => "How is an order looked up?",
            "boundary" => "orders/order-lookup", "mode" => "amend", "rationale" => Value::Null,
            "branchOf" => Value::Null,
        };
        let scope = obj! {
            "contextIds" => arr!["orders"], "ruleIds" => arr!["authorized-lookup"], "handoffIds" => arr![],
            "scenarioIds" => arr!["lookup-guide-wording"], "owner" => owner,
        };
        let decision = obj! {
            "kind" => "decision", "title" => "Order lookup", "body" => "# Decision\n\nFix it.",
            "verification" => arr!["The lookup result is visible."], "prerequisites" => arr![], "scope" => scope,
            "adoptionPrerequisites" => arr![],
        };
        let observed = obj! {
            "stepId" => "decision", "outputs" => arr!["decision_candidate", "verification", "prerequisites"],
            "inputs" => arr!["fixed_source", "fixed_profile", "adopted_baseline", "fixed_request", "fixed_ontology",
                "fixed_analysis"],
            "checks" => arr![],
        };
        let drafted = analysed.clone().with("candidate", decision).with("workflowObservations", arr![observed]);
        self.runner.performed.set(move |work| match &*text_at(&work.input, "run.kind") {
            "analysis" => Ok(read(analysed.clone().into())),
            "decision" => Ok(read(drafted.clone().into())),
            _ => fail(Code::ToolUnavailable),
        });
    }

    /// The request's runs of the kind.
    async fn runs_of(&self, request_id: &str, kind: &str) -> Vec<Object> {
        self.matching(Kind::Runs, |run| run.text("requestId") == request_id && run.text("kind") == kind).await
    }
}

/// What a run's work is bound to: the checks, the limits and the rest of the project's profile, the source and baseline.
fn bounds(run: &Object) -> Vec<Value> {
    ["status", "profile", "budget.limits", "execution", "sourceSha", "baselineId", "ontologyId", "rounds"]
        .map(|path| at(run, path).clone())
        .into()
}

#[test]
fn a_canary_waits_for_a_decision_as_a_direct_request_does_until_it_fails() {
    on_paused_clock(async || {
        let Some(off) = Scenario::administered("GitHub").await else { return };
        let scenario = off.with_canary();
        scenario.propose_decisions();
        let (ctx, admin, project_id) = (&scenario.ctx, &scenario.admin.id, &scenario.project_id);
        let requests = &scenario.services.requests;
        let typed = obj! { "title" => "Fix guide", "body" => "Fix the spelling." };
        let direct = requests.create(ctx, admin, project_id, &typed.into(), None).await;
        let direct = direct.expect("the direct request").value.id;
        scenario.reconcile(6).await;
        let [canary] = &scenario.canaries().await[..] else { panic!("not one canary") };
        let direct = &scenario.record(Kind::Requests, &direct).await;
        let mut decisions = Vec::new();
        for request in [canary, direct] {
            assert_eq!(request.text("state"), "needs_decision");
            let [decision] = &records::string_list(request.member("decisionIds"))[..] else {
                panic!("no decision")
            };
            decisions.push(scenario.record(Kind::Decisions, decision).await);
        }
        assert_eq!(at(canary, "analysis.workScope"), at(direct, "analysis.workScope"));
        let id = canary.text("id");
        for kind in ["analysis", "decision"] {
            let [own] = &scenario.runs_of(&id, kind).await[..] else { panic!("not one {kind}") };
            let [other] = &scenario.runs_of(&direct.text("id"), kind).await[..] else { panic!("not one {kind}") };
            assert_eq!(bounds(own), bounds(other), "{kind}");
        }

        // Its administrator approves the direct request's decision alone, and only that request's change starts.
        let approval = obj! { "revision" => revision_of(&decisions[1]), "action" => "approve" };
        let approved =
            requests.review_decision(ctx, admin, project_id, &decisions[1].text("id"), &approval.into()).await;
        approved.expect("the approval");
        scenario.clock.until(number_at(canary, "canary.deadline") - 60_000).await;
        scenario.reconcile(1).await;
        assert_ne!(scenario.runs_of(&direct.text("id"), "change").await, []);
        assert_eq!(scenario.record(Kind::Requests, &id).await.text("state"), "needs_decision");
        assert_eq!(scenario.canary(&id).await.text("outcome"), "running");

        scenario.clock.until(number_at(canary, "canary.deadline")).await;
        scenario.reconcile_until_cleaned(&id).await;
        assert_eq!(scenario.canary(&id).await.text("outcome"), "failed");
        assert_eq!(scenario.record(Kind::Requests, &id).await.text("state"), "cancelled");
        assert_eq!(scenario.record(Kind::Decisions, &decisions[0].text("id")).await.text("status"), "proposed");
        assert_eq!(scenario.runs_of(&id, "change").await, []);
    });
}
