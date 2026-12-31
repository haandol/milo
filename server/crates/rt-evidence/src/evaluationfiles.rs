//! The files of an independent evaluation: the plan file that is the evaluator's whole workspace, the probe files and UI
//! test files the evaluator writes under its evaluation directory, and the judgement of whether the probe writer stayed
//! inside that directory.
//!
//! Probe files and UI test files are model output: they are read back only from inside the evaluation directory, within a
//! size limit, and probe files are placed only inside the workspace a probe runs in. A UI test file never makes an
//! evaluation invalid; what the runner cannot take is reported as refused.

mod plan;
mod probes;
mod ui_reports;

pub use plan::{PLAN_FILE, evaluation_document, plan_snapshot};
pub use probes::{
    MalformedProbe, PROBE_BYTES, PROBE_OUTPUT_CHARS, PROBE_TIMEOUT, confined, place_probe, read_probes,
    validate_probe,
};
pub use ui_reports::{UI_TEST_DIRECTORY, UiRefusal, UiTestScope, WrittenUiTests, read_ui_tests, remove_ui_tests};
