use std::collections::{HashMap, HashSet};

use base::Result;
use cruntime::{FactoryVerificationOutput, RuntimeSnapshot, RuntimeSnapshotFile};
use cstore::{Baseline, BaselineChangeArtifact, BaselineStatus, CoverageStatus, DevelopmentCheck, FileChange};
use ctx::Ctx;
use domain::{Code, check_identity, ensure};
use factory::LOOP_PATH;
use factory_loop_domain::DEFAULT_DEFINITION;
use js::prefix_utf16;
use jsjson::{JsStr, JsString, Object, Value, obj};
use platform::Context;
use profile::{AcceptedVerification, accepted_factory_verification};
use records::{put, stored, unique};
use work_domain::runs::{GUIDANCE_FILES, HARNESS_FILES, is_harness_path};
use workscope::baseline::{
    accepted_decision_paths, change_keeps_source, harness_artifact, resulting_text, undocumented_checks,
};
use workscope::scope::snapshot_files_by_path;

use crate::hooks::kept_step;
use crate::results::Answer;
use crate::values::{is_text, items, object, read, read_list, text};

/// The longest text a record keeps, in UTF-16 code units.
const TEXT_MAX: usize = 100_000;

const REPEATED_CHANGE: &str = "하네스 후보가 같은 파일을 여러 번 변경합니다: ";
const MISSING_HARNESS: &str = "하네스 후보에 필요한 산출물이 없습니다: ";
const UNDOCUMENTED_CHECK: &str = "AGENTS.md나 개발 안내에 등록된 개발 검사 명령이 없습니다: ";
const ACCEPTED_DELETED: &str = "승인된 결정 문서의 삭제는 별도 결정이 필요합니다: ";
const ACCEPTED_CHANGED: &str = "승인된 결정 문서의 변경은 별도 결정이 필요합니다: ";
const PARTIAL_BASELINE: &str = "중단된 분석의 부분 결과입니다. 남은 범위를 확인해야 합니다.";

/// Records a baseline candidate for an administrator's review and answers its id. The write is the caller's transaction's.
///
/// Every tracked source file must be listed once (`invalid_input`), and the proposed changes may touch only harness files
/// (`forbidden`). A change that keeps a file as it is is dropped; each other one is marked as the `/init` instructions or
/// an additional preparation output. A file the source excludes is excluded unless the model left it unknown, and both
/// reasons are kept.
///
/// The candidate is complete only when the resulting harness has `AGENTS.md`, `DESIGN.md` and the decision index, the
/// resulting `AGENTS.md` or development guide states every registered check's command, no file is unknown, no accepted
/// decision document is edited or deleted, and no file is changed more than once, since a repeated path would be judged by
/// one entry and published from another. Anything missing is recorded as a conflict.
///
/// The factory definition is the verification's alone (see [`accepted_factory_verification`]): the candidate may not
/// propose `MILO.md`. A verified draft adds its definition to the changes, with the factory loop's default definition
/// beside it unless the branch has one, and the checks it registers count among those the guidance must state. A candidate
/// recorded again replaces the run's earlier one and keeps no verification its run no longer establishes.
pub(crate) async fn accept_baseline(
    ctx: &Ctx,
    context: &Context,
    answer: Answer<'_>,
    is_partial: bool,
) -> Result<String> {
    let Answer { run, candidate, result, snapshot } = answer;
    let store = &*context.store;
    let coverage = items(candidate.member("coverage"));
    ensure(lists_every_file_once(coverage, snapshot), Code::InvalidInput)?;
    let proposed = items(candidate.member("changes"));
    ensure(proposed.iter().all(|change| is_harness_path(&path_of(change))), Code::Forbidden)?;

    let output = read::<FactoryVerificationOutput>(result.member("factoryVerification"));
    let verified =
        accepted_factory_verification(ctx, store, &run.value, snapshot, output.as_ref(), kept_step).await?;
    let source = snapshot_files_by_path(snapshot);
    let changes = harness_changes(proposed, &verified, &source)?;
    let mut conflicts = items(candidate.member("conflicts")).to_vec();
    conflicts.extend(
        harness_conflicts(proposed, &changes, &verified, &run.value.profile.checks, snapshot)?
            .into_iter()
            .map(Value::from),
    );
    if is_partial {
        conflicts.push(PARTIAL_BASELINE.into());
    }
    let is_unknown = |file: &Value| is_text(file.member("status"), CoverageStatus::Unknown.as_str());
    let is_complete = conflicts.is_empty() && !coverage.iter().any(is_unknown);
    let status = if is_complete { BaselineStatus::Candidate } else { BaselineStatus::Incomplete };

    let earlier = match run.value.result_id.as_deref() {
        Some(id) if !id.is_empty() => stored::<Baseline>(ctx, store, id).await?,
        _ => None,
    };
    let (record, expected) = match &earlier {
        Some(earlier) => (earlier.object().clone(), earlier.value.revision),
        None => (context.new_entity(&run.value.project_id)?.object(), 0.0),
    };
    let covered = coverage.iter().map(|file| covered_file(file, &source)).collect::<Result<Vec<Object>>>()?;
    let record = record
        .with("sourceSha", &run.value.source_sha)
        .with("adoptedSha", Value::Null)
        .with("status", status.as_str())
        .with("coverage", covered)
        .with("changes", changes)
        .with("conflicts", conflicts)
        .with("summary", candidate.member("summary"))
        .with("toolVersion", candidate.member("toolVersion"))
        .with("runId", &run.value.id)
        .with("ontologyId", Value::Null)
        .with("pullId", Value::Null)
        .with("adoptedBy", Value::Null)
        .with("factoryVerification", Value::or_undefined(verified.verification));
    Ok(put::<Baseline>(ctx, store, record, expected).await?.value.id)
}

fn path_of(item: &Value) -> String {
    text(item.member("path"))
}

fn lists_every_file_once(coverage: &[Value], snapshot: &RuntimeSnapshot) -> bool {
    let listed: HashSet<String> = coverage.iter().map(path_of).collect();
    coverage.len() == snapshot.files.len()
        && listed.len() == snapshot.files.len()
        && snapshot.files.iter().all(|file| listed.contains(&file.path))
}

/// The proposed changes that change their file, each marked with what it is for, and the files a verified definition adds.
fn harness_changes(
    proposed: &[Value],
    verified: &AcceptedVerification,
    source: &HashMap<&str, &RuntimeSnapshotFile>,
) -> Result<Vec<Object>> {
    let mut changes = Vec::new();
    for change in proposed {
        let path = path_of(change);
        let value = read::<FileChange>(change).ok_or(Code::InvalidInput)?;
        if !change_keeps_source(&value, source.get(path.as_str()).copied()) {
            changes.push(object(change)?.clone().with("artifact", harness_artifact(&path).as_str()));
        }
    }
    if let Some(definition) = &verified.change {
        changes.push(definition.clone());
        if !source.contains_key(LOOP_PATH) {
            changes.push(obj! {
                "path" => LOOP_PATH,
                "content" => DEFAULT_DEFINITION.as_str(),
                "encoding" => "utf8",
                "artifact" => BaselineChangeArtifact::Preparation.as_str(),
            });
        }
    }
    Ok(changes)
}

/// What keeps the harness the changes result in from being complete.
fn harness_conflicts(
    proposed: &[Value],
    changes: &[Object],
    verified: &AcceptedVerification,
    checks: &[DevelopmentCheck],
    snapshot: &RuntimeSnapshot,
) -> Result<Vec<String>> {
    let mut conflicts = Vec::new();
    let paths: Vec<String> = proposed.iter().map(path_of).collect();
    let is_repeated = |(index, path): &(usize, &String)| paths[..*index].contains(path);
    let repeated = paths.iter().enumerate().filter(is_repeated).map(|(_, path)| path.clone());
    conflicts.extend(unique(repeated).into_iter().map(|path| format!("{REPEATED_CHANGE}{path}")));

    let resulting = resulting_paths(changes, snapshot);
    let missing = HARNESS_FILES.iter().filter(|path| !resulting.contains(**path));
    conflicts.extend(missing.map(|path| format!("{MISSING_HARNESS}{path}")));
    conflicts.extend(verified.conflict.map(str::to_owned));

    let values: Vec<FileChange> = read_list(&changes.iter().collect::<Value>())?;
    let guidance = GUIDANCE_FILES.map(|path| resulting_text(snapshot, &values, path));
    let guidance: Vec<Option<&str>> = guidance.iter().map(Option::as_deref).collect();
    let undocumented = undocumented_checks(&registered_checks(checks, &verified.registered), &guidance);
    conflicts.extend(undocumented.iter().map(|check| format!("{UNDOCUMENTED_CHECK}{}", check.command.join(" "))));

    let accepted = accepted_decision_paths(snapshot);
    for change in changes {
        let path = text(change.member("path"));
        if accepted.contains(&path) {
            let conflict = if change.member("content").is_null() { ACCEPTED_DELETED } else { ACCEPTED_CHANGED };
            conflicts.push(format!("{conflict}{path}"));
        }
    }
    Ok(conflicts)
}

/// The paths the source has once the changes are made.
fn resulting_paths(changes: &[Object], snapshot: &RuntimeSnapshot) -> HashSet<String> {
    let mut paths: HashSet<String> = snapshot.files.iter().map(|file| file.path.clone()).collect();
    for change in changes {
        let path = text(change.member("path"));
        if change.member("content").is_null() {
            paths.remove(&path);
        } else {
            paths.insert(path);
        }
    }
    paths
}

/// The profile's checks, then those a verified definition registers beside them.
fn registered_checks(checks: &[DevelopmentCheck], verified: &[DevelopmentCheck]) -> Vec<DevelopmentCheck> {
    let is_same = |a: &DevelopmentCheck, b: &DevelopmentCheck| {
        check_identity(&a.name, &a.command) == check_identity(&b.name, &b.command)
    };
    let is_new = |check: &&DevelopmentCheck| !checks.iter().any(|known| is_same(known, check));
    checks.iter().chain(verified.iter().filter(is_new)).cloned().collect()
}

/// A listed file with its source's digest. The source's exclusion wins over a claim to have analysed the file; a model's
/// unknown verdict stays visible.
fn covered_file(file: &Value, source: &HashMap<&str, &RuntimeSnapshotFile>) -> Result<Object> {
    let mut covered = object(file)?.clone();
    let source = source.get(path_of(file).as_str()).ok_or(Code::InvalidInput)?;
    if let Some(excluded) = source.reason.as_deref().filter(|reason| !reason.is_empty()) {
        if is_text(file.member("status"), CoverageStatus::Analyzed.as_str()) {
            covered.set("status", CoverageStatus::Excluded.as_str());
        }
        let mut reason = JsString::from(excluded);
        if !is_text(file.member("reason"), excluded) {
            reason.push_str(" · ");
            reason.push_str(file.member("reason").as_js().unwrap_or(JsStr::new("")));
        }
        covered.set("reason", prefix_utf16(reason, TEXT_MAX));
    }
    covered.set("digest", &source.digest);
    Ok(covered)
}
