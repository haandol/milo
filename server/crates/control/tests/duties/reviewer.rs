use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use base::Result;
use control_testkit::{Assessment, FakeRunner, at, read, text_at};
use cruntime::{RuntimeCheckResult, RuntimeReviewResult};
use domain::{Code, fail};
use jsjson::{Object, Value, arr, obj};
use platform::random_uuid;
use ports::{InfrastructureFailure, WorkDetached};

/// The runner's reviews and checks as the recorded tests had them: a review finds every perspective of the change low,
/// names the guide's first line as its evidence and claims the rubric's first fast lane, and every check passes. Each review
/// is an execution of its own, which later steps follow.
#[derive(Default)]
pub struct Reviewer {
    started: Mutex<HashSet<String>>,
    reviews: AtomicUsize,
    /// The defect each review reports of `DESIGN.md`, which no recorded change touches.
    defect: Mutex<Option<Defect>>,
}

/// A defect that a review reports.
#[derive(Clone, Copy)]
pub struct Defect {
    /// Whether the review says that the target already had it.
    pub is_pre_existing: bool,
}

impl Defect {
    pub const TITLE: &str = "Unlabelled order search control";
}

impl Reviewer {
    /// Lets it answer the runner's reviews and checks.
    pub fn of(runner: &FakeRunner) -> Arc<Reviewer> {
        let reviewer = Arc::<Reviewer>::default();
        let reviewing = reviewer.clone();
        runner.assessed.wait(move |asked| {
            let reviewer = reviewing.clone();
            async move { reviewer.review(asked).await }
        });
        runner.checked.set(|asked| Ok(passed_checks(&asked.input)));
        reviewer
    }

    pub fn report(&self, defect: Defect) {
        *self.defect.lock().unwrap_or_else(PoisonError::into_inner) = Some(defect);
    }

    /// How many reviews ended.
    pub fn reviews(&self) -> usize {
        self.reviews.load(Ordering::Relaxed)
    }

    /// Answers a review, for a test that delays some.
    pub async fn review(&self, asked: Assessment) -> Result<RuntimeReviewResult> {
        self.follow(&asked).await?;
        self.reviews.fetch_add(1, Ordering::Relaxed);
        let defect = *self.defect.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(review_of(&asked.input, defect))
    }

    /// Starts the review's execution, or finds the one an earlier step started. A review without a step has none.
    async fn follow(&self, asked: &Assessment) -> Result<()> {
        let is_started = |work_id: &String| self.started().contains(work_id);
        if let Some(work_id) = &asked.lifecycle.attach {
            return if is_started(work_id) {
                Ok(())
            } else {
                Err(InfrastructureFailure::new(Code::NotReady).into())
            };
        }
        let Some(detach) = &asked.lifecycle.detach else { return Ok(()) };
        if asked.ctx.is_ended() {
            return fail(Code::Cancelled);
        }
        if let Some(callbacks) = &asked.lifecycle.callbacks {
            callbacks.waiting(&asked.ctx).await?;
        }
        if detach.is_ended() {
            return Err(WorkDetached.into());
        }
        let work_id = random_uuid()?;
        if let Some(callbacks) = &asked.lifecycle.callbacks {
            callbacks.started(&asked.ctx, &work_id).await?;
        }
        self.started().insert(work_id);
        Ok(())
    }

    fn started(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.started.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The file at the path of the snapshot that the review reads.
fn file<'a>(input: &'a Object, path: &str) -> Option<&'a Object> {
    let mut files = at(input, "snapshot.files").as_array().unwrap_or_default().iter().filter_map(Value::as_object);
    files.find(|file| file.text("path") == path)
}

fn review_of(input: &Object, defect: Option<Defect>) -> RuntimeReviewResult {
    let guide = file(input, "docs/guide.md").expect("the guide in the snapshot of a review");
    let quoting = |file: &Object, quote: &str| {
        arr![obj! { "path" => file.text("path"), "digest" => file.text("digest"), "quote" => quote }]
    };
    let content = guide.text("content");
    let evidence = quoting(guide, content.trim().lines().next().unwrap_or_default());
    let perspectives = ["business", "complexity", "novelty", "verification"].map(|perspective| {
        obj! {
            "perspective" => perspective, "tier" => "low", "reasons" => arr!["Controlled fixture review."],
            "evidence" => &evidence,
        }
    });
    let lane = at(input, "rubric.fastLanes").as_array().and_then(<[Value]>::first).map(|lane| {
        obj! {
            "name" => lane.member("name"), "purposeMatches" => true, "changeTypeMatches" => true,
            "reason" => "Fixture lane.",
        }
    });
    let weakening = obj! {
        "weakens" => false, "reasons" => arr!["Controlled fixture review found no weakening."],
        "evidence" => &evidence,
    };
    let defects = defect.zip(file(input, "DESIGN.md")).map(|(defect, design)| {
        obj! {
            "title" => Defect::TITLE, "path" => "DESIGN.md", "preExisting" => defect.is_pre_existing,
            "summary" => "The order lookup screen names no label for its search control.",
            "evidence" => quoting(design, "labelled keyboard controls"),
        }
    });
    let review = obj! {
        "perspectives" => perspectives, "similar" => arr![], "fixedCategories" => arr![], "newStructure" => false,
        "newIntegration" => false, "newDependency" => false, "weakening" => weakening,
        "defects" => defects.into_iter().collect::<Value>(), "importance" => "low", "importanceEvidence" => &evidence,
        "effects" => arr!["documentation"], "fastLane" => Value::or_null(lane), "uncertainties" => arr![],
    };
    let usage = obj! { "inputTokens" => 1, "outputTokens" => 1 };
    let result =
        obj! { "review" => review, "model" => "fixture-only", "toolVersion" => "fixture", "usage" => usage };
    read(result.into())
}

fn passed_checks(input: &Object) -> RuntimeCheckResult {
    let checks = input.array("checks").unwrap_or_default().iter().filter_map(Value::as_object);
    let passed = checks.map(|check| {
        obj! {
            "name" => text_at(check, "name"), "command" => check.member("command"), "status" => "passed",
            "exitCode" => 0, "durationMs" => 1, "summary" => "Passed controlled fixture.",
        }
    });
    read(obj! { "checks" => passed.collect::<Value>() }.into())
}
