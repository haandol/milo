use std::collections::HashSet;

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use ports::{CONDUCTOR_FIRST_STEP_MS, ConductorPort, STOPPED_ADMISSION_MS, StepOutcome};

struct Conductors;

#[async_trait]
impl ConductorPort for Conductors {
    async fn start(&self, _: &Ctx, _: &str, _: &str) -> Result<()> {
        Ok(())
    }

    async fn live(&self, _: &Ctx) -> Result<Option<HashSet<String>>> {
        Ok(Some(HashSet::new()))
    }
}

struct SlowConductors;

#[async_trait]
impl ConductorPort for SlowConductors {
    async fn start(&self, _: &Ctx, _: &str, _: &str) -> Result<()> {
        Ok(())
    }

    async fn live(&self, _: &Ctx) -> Result<Option<HashSet<String>>> {
        Ok(None)
    }

    fn first_step_ms(&self) -> i64 {
        45_000
    }
}

#[test]
fn a_port_that_states_no_first_step_time_has_the_common_one() {
    assert_eq!(Conductors.first_step_ms(), CONDUCTOR_FIRST_STEP_MS);
    assert_eq!(SlowConductors.first_step_ms(), 45_000);
}

#[test]
fn stopped_admission_outlasts_the_lambda_limit() {
    const LAMBDA_LIMIT_MS: i64 = 15 * 60_000;
    assert_eq!(STOPPED_ADMISSION_MS, LAMBDA_LIMIT_MS + 60_000);
    assert_eq!((ports::CONTROL_EVENT_SOURCE, ports::CONTROL_EVENT_TYPE), ("milo.control", "Milo state changed"));
}

#[test]
fn a_step_names_what_comes_next_as_the_state_machine_reads_it() {
    let names = [StepOutcome::Continue, StepOutcome::Wait { until: 1 }, StepOutcome::End].map(StepOutcome::next);
    assert_eq!(names, ["continue", "wait", "end"]);
}
