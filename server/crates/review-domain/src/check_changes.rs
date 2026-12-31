//! What a change takes away from the checks a repository runs: package scripts, required CI jobs and the gates of the
//! factory definition.

use std::collections::HashSet;
use std::sync::LazyLock;

use cruntime::FactoryDefinition;
use cstore::DiffFile;
use domain::FACTORY_PATH;
use js::Regexp;
use jsjson::{JsStr, Object, Value};

/// The parsers the review facts read pipelines and factory definitions with.
#[derive(Clone, Copy)]
pub struct Readers<'a> {
    /// A YAML document as a JSON value, its keys in document order; None when it cannot be parsed.
    pub yaml: &'a dyn Fn(&str) -> Option<Value>,
    /// The front matter of a product factory definition; None when the text is no valid definition.
    pub definition: &'a dyn Fn(&str) -> Option<FactoryDefinition>,
}

/// The `scripts` of a package manifest, null for a missing manifest or one without scripts; None when the manifest cannot
/// be read.
fn scripts(manifest: Option<&str>) -> Option<Value> {
    let Some(text) = manifest else { return Some(Value::Null) };
    match jsjson::parse(text).ok()? {
        Value::Null => None,
        Value::Object(mut manifest) => Some(manifest.delete("scripts").unwrap_or_default()),
        _ => Some(Value::Null),
    }
}

/// The `scripts` of a package manifest as JSON text (see [`scripts`]).
pub(crate) fn scripts_text(manifest: Option<&str>) -> Option<String> {
    scripts(manifest).map(|scripts| scripts.to_json())
}

/// The script names of a package manifest in property order, none for a missing manifest; None when the manifest cannot be
/// read.
pub(crate) fn package_scripts(manifest: Option<&str>) -> Option<Vec<String>> {
    Some(match scripts(manifest)? {
        Value::Object(scripts) => scripts.keys().map(name).collect(),
        Value::Array(scripts) => (0..scripts.len()).map(|index| index.to_string()).collect(),
        _ => Vec::new(),
    })
}

fn name(key: &JsStr) -> String {
    key.well_formed().into_owned()
}

/// The pipelines whose jobs are read.
enum Pipeline {
    GitHub,
    GitLab,
    CircleCi,
}

impl Pipeline {
    fn of(path: &str) -> Option<Pipeline> {
        static GITHUB: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^\.github\/workflows\/[^/]+\.ya?ml$", ""));
        static GITLAB: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"(^|\/)\.gitlab-ci\.ya?ml$", ""));
        static CIRCLECI: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"^\.circleci\/config\.ya?ml$", ""));
        if GITHUB.test(path) {
            Some(Pipeline::GitHub)
        } else if GITLAB.test(path) {
            Some(Pipeline::GitLab)
        } else if CIRCLECI.test(path) {
            Some(Pipeline::CircleCi)
        } else {
            None
        }
    }
}

/// The top-level GitLab pipeline keys that configure the pipeline instead of naming a job.
const GITLAB_KEYWORDS: [&str; 10] = [
    "default",
    "include",
    "stages",
    "variables",
    "workflow",
    "image",
    "services",
    "cache",
    "before_script",
    "after_script",
];

/// The jobs a GitHub Actions workflow, a GitLab pipeline or a CircleCI configuration declares, by id and by display name;
/// None when the file is none of these, cannot be read as one, or names a job at run time.
pub(crate) fn pipeline_jobs(path: &str, content: &str, readers: Readers<'_>) -> Option<HashSet<String>> {
    let kind = Pipeline::of(path)?;
    let document = (readers.yaml)(content)?;
    let document = document.as_object()?;
    let mut jobs = HashSet::new();
    match kind {
        Pipeline::GitLab => {
            for (id, job) in document.iter() {
                let keyword = GITLAB_KEYWORDS.iter().any(|keyword| id == JsStr::new(keyword));
                if !keyword && !id.starts_with(".") && job.as_object().is_some() {
                    add_job(&mut jobs, id, job);
                }
            }
        }
        Pipeline::GitHub => add_jobs(&mut jobs, document.object("jobs")?),
        Pipeline::CircleCi => {
            add_jobs(&mut jobs, document.object("jobs")?);
            for workflow in document.object("workflows").iter().flat_map(|workflows| workflows.values()) {
                for job in workflow.member("jobs").as_array().unwrap_or_default() {
                    match job {
                        Value::String(id) => {
                            jobs.insert(name(id));
                        }
                        Value::Object(named) => add_jobs(&mut jobs, named),
                        _ => {}
                    }
                }
            }
        }
    }
    let known = !jobs.iter().any(|job| job.contains("${{"));
    known.then_some(jobs)
}

fn add_jobs(jobs: &mut HashSet<String>, declared: &Object) {
    for (id, job) in declared.iter() {
        add_job(jobs, id, job);
    }
}

fn add_job(jobs: &mut HashSet<String>, id: &JsStr, job: &Value) {
    jobs.insert(name(id));
    jobs.extend(job.member("name").as_js().map(name));
}

/// Whether the text names `name` as a whole word, so `test` is not found in `latest` or `test-free`.
pub(crate) fn names(text: &str, name: &str) -> bool {
    let in_word = |character: char| character.is_ascii_alphanumeric() || matches!(character, '_' | '-');
    let starts = text.char_indices().map(|(at, _)| at).chain([text.len()]);
    starts.into_iter().any(|at| {
        text[at..].strip_prefix(name).is_some_and(|after| !after.starts_with(in_word))
            && !text[..at].ends_with(in_word)
    })
}

/// Whether a job set declares a required check, also by its bare name without a matrix or workflow part.
pub(crate) fn declares(jobs: &HashSet<String>, name: &str) -> bool {
    static MATRIX: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"\s*\([^)]*\)$", ""));
    static WORKFLOW: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r" \/ |: ", ""));
    let bare = MATRIX.replace_first(name, "");
    let job = WORKFLOW.split(&bare).pop().unwrap_or_default();
    [name, &bare, job].into_iter().any(|name| jobs.contains(name))
}

/// The lines a unified diff deletes, outside its file headers.
pub(crate) fn removed_lines(patch: &str) -> impl Iterator<Item = &str> {
    patch.split('\n').filter(|line| line.starts_with('-') && !line.starts_with("---"))
}

/// The lines a unified diff adds, outside its file headers.
pub(crate) fn added_lines(patch: &str) -> impl Iterator<Item = &str> {
    patch.split('\n').filter(|line| line.starts_with('+') && !line.starts_with("+++"))
}

/// The required CI checks a changed pipeline or check file no longer declares. `before` and `after` are None for a
/// version without the file or its text.
///
/// A file read by its jobs removes a required check that names one of the base's jobs when the head declares no such job,
/// whatever text still mentions the name. Any other file keeps a check its base names only when the head still names it
/// and no deleted line does: a removal that cannot be ruled out counts as one.
pub(crate) fn removed_required_ci(
    file: &DiffFile,
    before: Option<&str>,
    after: Option<&str>,
    required: &[String],
    readers: Readers<'_>,
) -> Vec<String> {
    let Some(before) = before else { return Vec::new() };
    let jobs = pipeline_jobs(&file.path, before, readers)
        .zip(after.and_then(|after| pipeline_jobs(&file.path, after, readers)));
    let removed = |name: &String| {
        if !names(before, name) {
            return None;
        }
        let removed = format!("{} {name}", file.path);
        if let Some((declared, kept)) = &jobs {
            return (declares(declared, name) && !declares(kept, name)).then_some(removed);
        }
        if after.is_some_and(|after| !names(after, name)) {
            return Some(removed);
        }
        let untouched = after.is_some()
            && file.patch.as_ref().is_some_and(|patch| !removed_lines(patch).any(|line| names(line, name)));
        (!untouched).then(|| removed + " (작업 단위로 판정하지 못함)")
    };
    required.iter().filter_map(removed).collect()
}

/// The required CI and registered check names a factory definition states, a list it omits being empty; None when the text
/// is no valid definition.
pub(crate) fn definition_gates(content: &str, readers: Readers<'_>) -> Option<Vec<String>> {
    let definition = (readers.definition)(content)?;
    let required = definition.required_ci.get().into_iter().flatten().map(|name| format!("requiredCi {name}"));
    let checks = definition.checks.get().into_iter().flatten().map(|check| format!("checks {}", check.name));
    Some(required.chain(checks).collect())
}

/// The required CI and registered checks the base's factory definition states and the head's no longer does. A deleted
/// definition (`kept` false) removes all of them, and one the head can no longer be read as removes what it stated.
pub(crate) fn removed_definition_gates(
    before: Option<&str>,
    after: Option<&str>,
    kept: bool,
    readers: Readers<'_>,
) -> Vec<String> {
    let stated = before.and_then(|before| definition_gates(before, readers)).unwrap_or_default();
    if stated.is_empty() {
        return Vec::new();
    }
    let next = if kept { after.and_then(|after| definition_gates(after, readers)) } else { Some(Vec::new()) };
    let Some(next) = next else { return vec![format!("{FACTORY_PATH} (정의를 읽지 못함)")] };
    stated.iter().filter(|gate| !next.contains(gate)).map(|gate| format!("{FACTORY_PATH} {gate}")).collect()
}
