//! The run as the runner receives it: what an execution must not learn stays with the control service.

use domain::without_probe_text;
use jsjson::{JsStr, Object, Value, obj};
use rules::run_records::change_start;

use crate::support::items;

/// What the runner never reads: the control service's retry, rate-limit and redraft records; and what a build must not
/// learn: the evaluation probes, the fixed UI tests and their report. An evaluation receives its UI tests apart.
const WITHHELD: [&str; 6] =
    ["evaluationProbes", "evaluationUiTests", "uiTestReport", "retry", "rateLimits", "redraft"];

/// The run as the runner receives it, from the run's record in its stored order: the rendered work instructions in its
/// profile in place of the template, without [`WITHHELD`], and without any probe's text in a receipt's output (see
/// [`without_probe_text`]), its own and each attempt's business verification keeping no assessment probes. A change round's
/// changes are its fixed start point (see [`change_start`]), which the runner applies on the base commit; the runner never
/// chooses where a round starts. The usage keeps only its input and output tokens. Members it keeps stay where the record has
/// them and new ones follow; of the result, the context's runner sends only what the runtime contract defines.
pub(crate) fn runner_run(run: &Object, harness_instructions: &str) -> Object {
    let mut visible = run.clone();
    for key in WITHHELD {
        visible.delete(key);
    }
    let fixed = items(run.member("evaluationProbes"));
    blind_verification(&mut visible, fixed);
    let attempts = items(run.member("attempts")).iter().map(|attempt| {
        let Some(attempt) = attempt.as_object() else { return attempt.clone() };
        let mut attempt = attempt.clone();
        blind_verification(&mut attempt, fixed);
        attempt.into()
    });
    visible.set("attempts", attempts.collect::<Value>());
    if run.string("kind").is_some_and(|kind| *kind == *"change") {
        visible.set("changes", change_start(run).changes);
    }
    let profile = visible.object("profile").cloned().unwrap_or_default();
    visible.set("profile", profile.with("harnessInstructions", harness_instructions));
    let usage = run.object("usage").map(|usage| {
        obj! { "inputTokens" => usage.member("inputTokens"), "outputTokens" => usage.member("outputTokens") }
    });
    visible.with("usage", Value::or_null(usage))
}

/// Takes the probes out of the business verification the holder keeps, when it has one. An evaluation's probes stay with the
/// control service: no execution receives them through the run's records, neither as they are nor through the output of a
/// receipt that names their files or lines.
fn blind_verification(holder: &mut Object, fixed_probes: &[Value]) {
    let Some(verification) = holder.object("businessVerification") else { return };
    let assessment = verification.object("assessment");
    let probes: Vec<&Value> = assessment
        .map_or(&[][..], |assessment| items(assessment.member("probes")))
        .iter()
        .chain(fixed_probes)
        .collect();
    let mut blinded = verification.clone();
    if let Some(assessment) = assessment {
        let receipts: Value =
            items(assessment.member("receipts")).iter().map(|receipt| blind_receipt(receipt, &probes)).collect();
        blinded
            .set("assessment", assessment.clone().with("probes", Vec::<Value>::new()).with("receipts", receipts));
    }
    let scenarios = items(verification.member("scenarios")).iter().map(|scenario| match scenario.as_object() {
        Some(judged) if judged.truthy("probe") => {
            judged.clone().with("probe", blind_receipt(judged.member("probe"), &probes)).into()
        }
        _ => scenario.clone(),
    });
    let scenarios: Value = scenarios.collect();
    holder.set("businessVerification", blinded.with("scenarios", scenarios));
}

/// The receipt of a probe with both sides' output blinded.
fn blind_receipt(receipt: &Value, probes: &[&Value]) -> Value {
    let Some(receipt) = receipt.as_object() else { return receipt.clone() };
    let side = |key| blind_output(receipt.member(key), probes);
    receipt.clone().with("base", side("base")).with("candidate", side("candidate")).into()
}

fn blind_output(outcome: &Value, probes: &[&Value]) -> Value {
    let Some(outcome) = outcome.as_object() else { return outcome.clone() };
    let output = outcome.string("output").unwrap_or(JsStr::new(""));
    outcome.clone().with("output", without_probe_text(output, probes.iter().copied())).into()
}
