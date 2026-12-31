//! How every prompt writes the text of its data.

use cruntime::{
    Nullable, Record, RuntimeInput, RuntimeReviewEvidenceSessionProfileStage as Kind, RuntimeWorkInput,
};
use domain::WorkflowStep;
use rt_prompts::{WorkOptions, WorkflowContext, probe_writer_prompt, review_prompt, work_prompt};
use serde_json::json;

use crate::evaluation::document;
use crate::fixture::{assert_excludes, building, plan_text, repair_evidence, replanning, typed, work};
use crate::work::artifact;

const MARKUP: &str = "<b> & </b>";

/// A model quotes what it reads, so it reads the text of the data as it is.
#[test]
fn no_prompt_writes_markup_characters_as_escapes() {
    let text = || Nullable::Value(MARKUP.to_owned());
    let value = json!({"source": {"path": MARKUP}, "factory": {"tools": {"node": MARKUP}}});
    let artifacts = ["fixed_profile", "writer_note"].map(|id| artifact(id, value.clone()));
    let step = WorkflowStep::new(Kind::Change);
    let workflow = WorkflowContext { step: &step, artifacts: &artifacts, handoffs: &[], read_only: false };
    let options = WorkOptions { workflow: Some(workflow), ..WorkOptions::default() };
    let build = RuntimeWorkInput { evaluation_feedback: text(), ..building() };
    let replan = RuntimeWorkInput {
        evaluation_feedback: text(),
        plan_rejection: text(),
        repair_evidence: Nullable::Value(repair_evidence(MARKUP)),
        ..replanning()
    };
    let review: RuntimeInput = typed(json!({
        "kind": "assess",
        "pull": {"remoteId": "7", "title": MARKUP, "state": "open", "files": [], "checks": [], "labels": []},
        "request": {"title": MARKUP, "body": MARKUP},
        "remainingMs": 60_000,
    }));
    let tools: Record<String> = typed(json!({"node": MARKUP}));
    let prompts = [
        (work_prompt(&work(Kind::Change), &options), 4),
        (work_prompt(&build, &WorkOptions::default()), 1),
        (Ok(plan_text(&replan)), 3),
        (review_prompt(&review), 3),
        (probe_writer_prompt(&document(), Some(&tools), None), 1),
    ];
    for (number, (prompt, count)) in prompts.into_iter().enumerate() {
        let prompt = prompt.unwrap();
        assert_eq!(prompt.matches(&format!("\"{MARKUP}\"")).count(), count, "prompt {number}");
        assert_excludes(&prompt, &[r"\u003c", r"\u003e", r"\u0026"]);
    }
}
