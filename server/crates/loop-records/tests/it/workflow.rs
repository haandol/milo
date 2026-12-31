use cruntime::Workflow;
use loop_records::workflow_object;

/// A record is compared by its bytes, so the order of its members is part of it.
#[test]
fn a_workflow_is_written_in_the_order_of_the_record() {
    let text = concat!(
        r#"{"entries":[{"stage":"analysis","stepId":"p"}],"steps":[{"id":"p","stage":"analysis","purpose":"Plan","#,
        r#""responsibility":"Planner","inputs":["request"],"outputs":["plan"],"preconditions":["fixed_basis"],"#,
        r#""requiredChecks":[{"name":"lint","command":["npm","run","lint"],"kind":"lint","timeoutMs":300000},"#,
        r#"{"name":"test","command":["npm","test"]}],"stopRules":["budget_exhausted"],"contextIds":["c"],"#,
        r#""ruleIds":["r"],"adrPaths":["docs/adr/a.md"],"decisionIds":["d"]}],"#,
        r#""handoffs":[{"from":"p","to":"b","artifacts":["plan"]}],"references":{"#,
        r#""baseline":{"id":"b1","revision":2,"sourceSha":"sha"},"ontology":{"id":"o1","revision":3},"#,
        r#""contextIds":["c"],"ruleIds":["r"],"adrs":[{"path":"docs/adr/a.md","digest":"x","quote":"q"}],"#,
        r#""decisions":[{"id":"d","revision":1,"digest":"y"}]}}"#
    );
    let workflow: Workflow = jsjson::decode(text.as_bytes()).expect("a workflow");
    assert_eq!(workflow_object(&workflow).to_json(), text);
}
