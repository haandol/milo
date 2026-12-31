//! Requests for the work an analysis or a pull request review found beside the work it was made for.

use std::collections::{HashMap, HashSet};

use base::Result;
use cstore::{AnalysisDiscovery, ReviewDefect, WorkRequest, WorkRequestOrigin};
use ctx::Ctx;
use jsjson::{JsStr, Value, format_number, is_space, obj};
use platform::{Context, hash_text};
use records::{Entry, listed, put, stored};

use crate::new_requests::{child_id, child_record, direct_source};
use crate::project_work::ProjectRecords;
use crate::revisions::replaced_revisions;

/// The most discovered requests one analysis creates, and the pull request reviews of one logical request together.
pub(crate) const DISCOVERIES_MAX: usize = 3;

/// What found the work of a discovered request; its source object id says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Finder {
    Analysis,
    Review,
}

impl Finder {
    fn marker(self) -> &'static str {
        match self {
            Finder::Analysis => "discovery",
            Finder::Review => "review-discovery",
        }
    }
}

/// Creates a discovered request of the parent for each discovered work item, in the caller's transaction. The records
/// are the project's as the caller found them.
///
/// Discovered work is one request per title, whatever its case and spacing (see [`same_title`]), whether an analysis or
/// a pull request review found it: its parent never creates it twice, and work the project already has open, from
/// whichever request, is not created again. Such a skip is recorded with the open request it repeats.
pub(crate) async fn discover(
    ctx: &Ctx,
    context: &Context,
    parent: &WorkRequest,
    discoveries: &[AnalysisDiscovery],
    records: &ProjectRecords,
    finder: Finder,
) -> Result<()> {
    if discoveries.is_empty() {
        return Ok(());
    }
    let store = &*context.store;
    let WorkRequest { project_id, initiator_id, .. } = parent;
    let redactor = store.redactor(ctx, project_id).await?;
    // Read now, so requests created earlier in the caller's transaction count as they are.
    let latest: Vec<Entry<WorkRequest>> = listed(ctx, store, Some(project_id)).await?;
    let open = open_titles(&latest, records);
    let mut known: HashSet<String> =
        records.requests.iter().map(|request| request.value.logical_key.clone()).collect();
    for discovery in discoveries {
        let title = redactor.redact(&discovery.title);
        let normal = same_title(&title);
        let logical_key = discovery_key(parent, &normal);
        if !known.insert(logical_key.clone()) {
            continue;
        }
        if let Some(repeated) = open.get(&normal) {
            store.audit(ctx, project_id, initiator_id, "request.discovery_duplicate", repeated, context.now())?;
            continue;
        }
        let id = child_id(obj! { "discovery" => &parent.id, "title" => normal });
        let summary = redactor.redact(&discovery.summary);
        let object_id = format!("{}:{}:{id}", parent.id, finder.marker());
        let record = child_record(context, parent, &id)
            .with("title", title)
            .with("body", format!("Milo 발견 작업: {summary}\n\n발견한 요청: {}", parent.title))
            .with("logicalKey", logical_key)
            .with("source", direct_source(object_id, format_number(parent.revision)))
            .with("origin", WorkRequestOrigin::Discovery.as_str())
            .with("dependsOn", Value::Array(Vec::new()));
        put::<WorkRequest>(ctx, store, record, 0.0).await?;
        store.audit(ctx, project_id, initiator_id, "request.discovered", &id, context.now())?;
    }
    Ok(())
}

/// The current revisions that have not ended, by their compared titles.
fn open_titles<'a>(latest: &'a [Entry<WorkRequest>], records: &ProjectRecords) -> HashMap<String, &'a str> {
    let work = records.work();
    let replaced = replaced_revisions(latest.iter().map(|request| &request.value));
    let requests = latest.iter().map(|request| &request.value);
    let open = requests.filter(|request| {
        !replaced.contains(request.id.as_str()) && request.unapplied != Some(true) && !work.is_finished(request)
    });
    open.map(|request| (same_title(&request.title), request.id.as_str())).collect()
}

/// The logical key of the work the parent discovered under the compared title.
fn discovery_key(parent: &WorkRequest, title: &str) -> String {
    hash_text(format!("{}:discovery:{title}", parent.logical_key))
}

/// A request title as discovered work is compared: trimmed, with runs of white space as one space, in lower case.
pub(crate) fn same_title(title: &str) -> String {
    let words = title.split(|c| is_space(u32::from(c))).filter(|word| !word.is_empty());
    js::to_lower_case(&words.collect::<Vec<_>>().join(" "))
}

/// Turns the pre-existing defects a pull request review confirmed into discovered requests of the request whose change
/// the pull request delivers, in the caller's transaction.
///
/// The pull request reviews of one logical request create at most three of them together, counted over its revisions;
/// titles compare and repeat as an analysis's discovered work does. A subtask, a discovered request and a factory canary
/// request create none: their confirmed pre-existing defects are only shown. A defect without a title creates nothing.
pub async fn discover_pre_existing(
    ctx: &Ctx,
    context: &Context,
    request_id: &str,
    defects: &[ReviewDefect],
) -> Result<()> {
    if defects.is_empty() {
        return Ok(());
    }
    let Some(request) = stored::<WorkRequest>(ctx, &*context.store, request_id).await? else { return Ok(()) };
    let request = request.value;
    if request.parent_id.is_value() || request.origin.is_value() || request.canary.is_some() {
        return Ok(());
    }
    let records = ProjectRecords::read(ctx, &*context.store, &request.project_id).await?;
    let discoveries = untracked_defects(&request, defects, &records);
    discover(ctx, context, &request, &discoveries, &records, Finder::Review).await
}

/// The titled defects no request of the project was created for yet, as many as the logical request may still create.
fn untracked_defects(
    request: &WorkRequest,
    defects: &[ReviewDefect],
    records: &ProjectRecords,
) -> Vec<AnalysisDiscovery> {
    let requests = || records.requests.iter().map(|request| &request.value);
    let revisions: HashSet<&str> = requests()
        .filter(|other| other.logical_key == request.logical_key)
        .map(|other| other.id.as_str())
        .collect();
    let marker = format!(":{}:", Finder::Review.marker());
    let made = requests().filter(|other| {
        other.parent_id.as_deref().is_some_and(|id| revisions.contains(id))
            && other.source.object_id.contains(&marker)
    });
    let left = DISCOVERIES_MAX.saturating_sub(made.count());
    let mut known: HashSet<String> = requests().map(|other| other.logical_key.clone()).collect();
    let titled = defects.iter().filter_map(|defect| {
        let title = defect.title.as_deref().filter(|title| !JsStr::new(title).trim().is_empty())?;
        known
            .insert(discovery_key(request, &same_title(title)))
            .then(|| AnalysisDiscovery { summary: located_summary(defect), title: title.to_owned() })
    });
    titled.take(left).collect()
}

fn located_summary(defect: &ReviewDefect) -> String {
    match defect.path.as_deref().filter(|path| !path.is_empty()) {
        Some(path) => format!("{} ({path})", defect.summary),
        None => defect.summary.clone(),
    }
}
