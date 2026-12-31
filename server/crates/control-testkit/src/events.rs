use jsjson::{Object, Value, arr, obj};

/// The conductor state machine of the tests' installation.
pub const MACHINE: &str = "arn:aws:states:ap-northeast-1:000000000000:stateMachine:milo-conductor";

/// The execution of the state machine that a conductor's name names.
pub fn execution_arn(conductor: &str, state_machine: &str) -> String {
    format!("{}:{conductor}", state_machine.replace(":stateMachine:", ":execution:"))
}

/// The end of `conductor-1`'s execution as EventBridge delivers it, with these members of the detail and of the event in
/// the place of its own.
pub fn execution_change(detail: Object, event: Object) -> Vec<u8> {
    let changed = |mut value: Object, members: Object| {
        for (key, member) in members.iter() {
            value.set(key, member.clone());
        }
        value
    };
    let own_detail = obj! {
        "executionArn" => execution_arn("conductor-1", MACHINE), "stateMachineArn" => MACHINE, "name" => "conductor-1",
        "status" => "FAILED", "startDate" => 1, "stopDate" => 2,
        "input" => r#"{"runId":"run-1","conductor":"conductor-1","loop":0}"#, "output" => Value::Null,
    };
    let own_event = obj! {
        "version" => "0", "id" => "event-id", "detail-type" => "Step Functions Execution Status Change",
        "source" => "aws.states", "account" => "000000000000", "time" => "2026-11-26T00:00:00Z",
        "region" => "ap-northeast-1", "resources" => arr![execution_arn("conductor-1", MACHINE)],
        "detail" => changed(own_detail, detail),
    };
    changed(own_event, event).to_json().into_bytes()
}

/// The end of a conductor's execution.
pub fn execution_end(conductor: &str) -> Vec<u8> {
    let detail = obj! { "name" => conductor, "executionArn" => execution_arn(conductor, MACHINE) };
    execution_change(detail, Object::new())
}
