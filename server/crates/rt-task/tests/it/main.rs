testmods::dir!("tests/it");

/// The readiness of a complete image.
fn ready() -> String {
    format!(
        r#"{{"runtime":true,"codex":"{}","adrWriter":"{tool}","ontologyWriter":"{tool}","modelConfigured":false}}"#,
        cruntime::CODEX_VERSION,
        tool = cruntime::TOOL_VERSION,
    )
}

/// A work result with these members besides the required ones.
fn work_result(more: &str) -> String {
    format!(
        r#"{{"candidate":{{"kind":"change","changes":[],"checks":[],"summary":"Verified candidate.","scopeChanged":false}},"model":"fixture-model","toolVersion":"{}","usage":{{"inputTokens":1,"outputTokens":2}}{more}}}"#,
        cruntime::CODEX_VERSION,
    )
}
