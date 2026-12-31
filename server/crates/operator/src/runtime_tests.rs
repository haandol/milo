use ports::ToolReadiness;

use crate::runtime::check;

fn ready() -> ToolReadiness {
    ToolReadiness {
        runtime: true,
        codex: Some("codex-1".to_owned()),
        adr_writer: Some("adr-1".to_owned()),
        ontology_writer: Some("ontology-1".to_owned()),
        model_configured: true,
    }
}

fn reported(readiness: &ToolReadiness) -> (bool, String) {
    let mut out = Vec::new();
    let is_ready = check(readiness, &mut out).is_ok();
    (is_ready, String::from_utf8(out).unwrap())
}

#[test]
fn each_tool_is_reported_and_only_all_of_them_are_ready() {
    let report =
        "Runtime: true\nCodex: codex-1\nADR writer: adr-1\nOntology writer: ontology-1\nModel configured: true\n";
    assert_eq!(reported(&ready()), (true, report.to_owned()));
    let unreachable = "Runtime: false\nCodex: unavailable\nADR writer: unavailable\nOntology writer: unavailable\n\
                       Model configured: false\n";
    assert_eq!(reported(&ToolReadiness::default()), (false, unreachable.to_owned()));
    for missing in [
        ToolReadiness { runtime: false, ..ready() },
        ToolReadiness { model_configured: false, ..ready() },
        ToolReadiness { codex: None, ..ready() },
        ToolReadiness { adr_writer: None, ..ready() },
        ToolReadiness { ontology_writer: None, ..ready() },
    ] {
        let (is_ready, report) = reported(&missing);
        assert!(!is_ready && report.lines().count() == 5, "{report}");
    }
}
