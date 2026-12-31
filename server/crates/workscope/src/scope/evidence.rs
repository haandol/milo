use std::cell::OnceCell;
use std::collections::HashMap;
use std::sync::LazyLock;

use cruntime::{RuntimeSnapshot, RuntimeSnapshotFile};
use regex::Regex;

/// The decision index, whose records say which decision documents are Accepted.
pub const MAPPING_PATH: &str = "docs/adr/.mapping.json";

/// A piece of evidence as either contract writes it: a path, the digest of the cited file and an exact quotation from
/// it.
pub trait Citation {
    fn path(&self) -> &str;
    fn digest(&self) -> &str;
    fn quote(&self) -> &str;
}

macro_rules! citation {
    ($($evidence:ty),*) => {$(
        impl Citation for $evidence {
            fn path(&self) -> &str {
                &self.path
            }

            fn digest(&self) -> &str {
                &self.digest
            }

            fn quote(&self) -> &str {
                &self.quote
            }
        }
    )*};
}

citation!(cstore::Evidence, cruntime::Evidence);

/// The snapshot's files by path. A repeated path keeps its first file.
pub fn snapshot_files_by_path(snapshot: &RuntimeSnapshot) -> HashMap<&str, &RuntimeSnapshotFile> {
    files_by_path(&snapshot.files)
}

fn files_by_path<'a>(
    files: impl IntoIterator<Item = &'a RuntimeSnapshotFile>,
) -> HashMap<&'a str, &'a RuntimeSnapshotFile> {
    let mut by_path = HashMap::new();
    for file in files {
        by_path.entry(file.path.as_str()).or_insert(file);
    }
    by_path
}

/// Whether evidence binds a claim to the snapshot's exact bytes: there is at least one citation, and each names a
/// readable file of the snapshot with the cited digest whose content contains the non-empty quotation.
pub fn valid_evidence(evidence: &[impl Citation], snapshot: &RuntimeSnapshot) -> bool {
    Sources::new(&snapshot.files).valid(evidence)
}

/// Whether some citation is valid evidence from an implemented contract: a decision document the decision index records
/// as Accepted, optionally with its date, whose own Status section states that same status. A proposal, a document
/// whose Status section disagrees with the index, or an index that cannot be read never counts.
pub fn has_accepted_contract_evidence(evidence: &[impl Citation], snapshot: &RuntimeSnapshot) -> bool {
    let sources = Sources::new(&snapshot.files);
    evidence.iter().any(|citation| sources.accepted_contract(citation))
}

/// The files evidence may cite, with the decision index among them read once.
pub(super) struct Sources<'a> {
    files: HashMap<&'a str, &'a RuntimeSnapshotFile>,
    accepted: OnceCell<Option<HashMap<String, String>>>,
}

impl<'a> Sources<'a> {
    pub(super) fn new(files: impl IntoIterator<Item = &'a RuntimeSnapshotFile>) -> Sources<'a> {
        Sources { files: files_by_path(files), accepted: OnceCell::new() }
    }

    pub(super) fn has(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    /// Whether there is evidence and every citation holds.
    pub(super) fn valid(&self, evidence: &[impl Citation]) -> bool {
        !evidence.is_empty() && evidence.iter().all(|citation| self.cited(citation).is_some())
    }

    /// Whether the citation holds and cites an Accepted decision.
    pub(super) fn accepted_contract(&self, citation: &impl Citation) -> bool {
        let Some(content) = self.cited(citation) else { return false };
        let accepted =
            self.accepted.get_or_init(|| accepted_statuses(self.files.get(MAPPING_PATH)?.content.as_deref()?));
        let status = accepted.as_ref().and_then(|accepted| accepted.get(citation.path()));
        status.is_some_and(|status| content.contains(&format!("## Status\n\n{status}")))
    }

    /// The content of the file the citation holds in.
    fn cited(&self, citation: &impl Citation) -> Option<&'a str> {
        let file = self.files.get(citation.path())?;
        let content = file.content.as_deref()?;
        let holds =
            file.digest == citation.digest() && !citation.quote().is_empty() && content.contains(citation.quote());
        holds.then_some(content)
    }
}

static ACCEPTED: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^Accepted(?: \(\d{4}-\d{2}-\d{2}\))?$"));

/// The status of each record of the decision index that is Accepted, by path, a later record of a path replacing an
/// earlier one. An index with a part that cannot be read (missing categories, a category without decisions or a missing
/// record) says nothing at all.
fn accepted_statuses(index: &str) -> Option<HashMap<String, String>> {
    let mapping = jsjson::parse(index).ok()?;
    let categories = mapping.as_object()?.get("categories").filter(|categories| !categories.is_null())?;
    let mut statuses = HashMap::new();
    for category in js::object_values(categories) {
        let decisions = category.member("adrs");
        for record in decisions.as_array().unwrap_or(std::slice::from_ref(decisions)) {
            if record.is_nullish() {
                return None;
            }
            let status = js::string(record.member("status")).well_formed().into_owned();
            if let Some(path) = record.member("path").as_js().and_then(|path| path.to_str())
                && ACCEPTED.is_match(&status)
            {
                statuses.insert(path.to_owned(), status);
            }
        }
    }
    Some(statuses)
}
