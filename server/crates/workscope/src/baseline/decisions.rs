use std::collections::HashSet;
use std::sync::LazyLock;

use cruntime::RuntimeSnapshot;
use regex::Regex;

use super::trees::file_text;
use crate::scope::{MAPPING_PATH, snapshot_files_by_path};
use crate::text::is_space;

static ACCEPTED: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^Accepted\b"));

/// A document's first Status section. A line starts after any line terminator (LF, CR, U+2028, U+2029), and the status
/// runs to the next one.
static STATUS: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(concat!(
        r"(?m)(?:^|[\r\x{2028}\x{2029}])##[ \t]+Status[ \t]*\r?\n",
        r"(?:[ \t]*\r?\n)*[ \t]*([^\n\r\x{2028}\x{2029}]+)"
    ))
});

/// The decision documents under `docs/adr/` that are currently Accepted, by their own Status section or by the decision
/// index. Editing or deleting one changes an approved decision, which needs its own decision.
pub fn accepted_decision_paths(snapshot: &RuntimeSnapshot) -> HashSet<String> {
    let files = snapshot_files_by_path(snapshot);
    let index = files.get(MAPPING_PATH).and_then(|index| file_text(index));
    let mut paths = index.map(|index| indexed_paths(&index)).unwrap_or_default();
    let documents = files.iter().filter(|(path, _)| path.starts_with("docs/adr/") && path.ends_with(".md"));
    let accepted = documents.filter(|(_, file)| file_text(file).is_some_and(|content| states_accepted(&content)));
    paths.extend(accepted.map(|(path, _)| (*path).to_owned()));
    paths
}

/// Whether the document's own Status section says it is Accepted.
fn states_accepted(content: &str) -> bool {
    let status = STATUS.captures(content).and_then(|captures| captures.get(1)).map(|status| status.as_str());
    status.is_some_and(|status| {
        ACCEPTED.is_match(status.trim_start_matches(['*', '_', '`']).trim_start_matches(is_space))
    })
}

/// The paths the decision index records as Accepted. Reading stops at the first part that is no list of records, which
/// keeps the paths found before it: each document's own Status section still applies. Absent decisions and a text in
/// their place add nothing.
fn indexed_paths(index: &str) -> HashSet<String> {
    let mut paths = HashSet::new();
    let Ok(mapping) = jsjson::parse(index) else { return paths };
    for category in js::object_values(mapping.member("categories")) {
        if category.is_null() {
            return paths;
        }
        let decisions = category.member("adrs");
        if decisions.is_nullish() || decisions.as_js().is_some() {
            continue;
        }
        let Some(records) = decisions.as_array() else { return paths };
        for record in records {
            if record.is_null() {
                return paths;
            }
            let (path, status) = (record.member("path").as_js(), record.member("status").as_js());
            if let (Some(path), Some(status)) = (path.and_then(|path| path.to_str()), status)
                && ACCEPTED.is_match(&status.well_formed())
            {
                paths.insert(path.to_owned());
            }
        }
    }
    paths
}
