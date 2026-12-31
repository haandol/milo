//! Renewals of an inherited adoption over commits that are not only merged Milo changes.

use cstore::{Baseline, Project};
use jsjson::{Object, Value, obj};

use crate::baselines::replay;
use crate::recorded_baselines::{Scene, recorded_at, recorded_call, recorded_calls, starting_record, with_file_at};

/// The recorded calls whose candidate waited for an administrator before human commits were renewed over, each with the
/// paths those commits changed. What they started from and what the provider answered stand as recorded; the changed files
/// are ordinary documents, so each now renews.
pub const OVER_OTHER_COMMITS: [(&str, &[&str]); 9] = [
    ("waits when the merge contains other changes", &["docs/guide.md", "docs/outside.md"]),
    ("waits when the merged tree flips the executable bit of a Milo-changed file", &["docs/guide.md"]),
    ("waits when a human commit restores the content of a Milo PR merged earlier", &["docs/guide.md"]),
    ("waits when the merged Milo PR is without a merge commit", &["docs/guide.md"]),
    ("waits when the merged Milo PR is with history the provider cannot answer", &["docs/guide.md"]),
    (
        "waits when a Milo PR merged since the adopted version is only partly in it",
        &["docs/guide.md", "docs/second.md"],
    ),
    ("waits when two merged Milo PRs change the same path", &["docs/guide.md"]),
    ("confirms the merge with the provider and waits when the PR is open", &["docs/guide.md"]),
    ("confirms the merge with the provider and waits when the PR is closed", &["docs/guide.md"]),
];

#[tokio::test(flavor = "multi_thread")]
async fn other_commits_that_leave_reviewed_documents_alone_are_renewed_over() {
    for (scenario, changed) in OVER_OTHER_COMMITS {
        for call in recorded_calls().iter().filter(|call| call.text("scenario") == scenario) {
            assert_branch_renewal(call, changed).await;
        }
    }
}

/// The candidate is adopted at its own version by the actor with the inherited baseline, no pull request of Milo and every
/// changed path; the project's baseline moves to it in a new authority epoch; and the renewal is audited apart from one by
/// merged Milo changes.
async fn assert_branch_renewal(recorded: &Object, changed: &[&str]) {
    let Some(scene) = Scene::of(recorded).await else { return };
    let scenario = recorded.text("scenario");
    let (call, world) = (&scene.call, &scene.world);
    let mut recorded = recorded.clone();
    let project = starting_record(&mut recorded, "projects", &call.project_id).clone();
    let previous = starting_record(&mut recorded, "baselines", &project.text("baselineId")).clone();
    let candidate = starting_record(&mut recorded, "baselines", &call.id).clone();

    let renewed = scene.perform().await.unwrap_or_else(|error| panic!("{scenario}: {error}")).expect(&scenario);
    let next = |record: &Object, member: &str| record.number(member).expect("a number") + 1.0;
    let renewal = obj! {
        "previousBaselineId" => previous.text("id"), "pullIds" => Vec::<Value>::new(), "changedPaths" => changed,
    };
    let adopted = candidate
        .clone()
        .with("revision", next(&candidate, "revision"))
        .with("status", "adopted")
        .with("adoptedSha", candidate.text("sourceSha"))
        .with("adoptedBy", &call.actor)
        .with("renewal", renewal)
        .with("updatedAt", recorded_at());
    assert_eq!(renewed.to_json(), adopted.to_json(), "{scenario}");
    let moved = project
        .clone()
        .with("revision", next(&project, "revision"))
        .with("baselineId", &call.id)
        .with("authorityEpoch", next(&project, "authorityEpoch"))
        .with("updatedAt", recorded_at());
    assert_eq!(world.record::<Project>(&call.project_id).await.object().to_json(), moved.to_json(), "{scenario}");
    assert_eq!(previous.text("status"), "stale", "{scenario}");
    let inherited = world.record::<Baseline>(&previous.text("id")).await;
    assert_eq!(inherited.object().to_json(), previous.to_json(), "{scenario}");
    let audit = format!("{} {} baseline.renewed_branch {} {}", call.project_id, call.actor, call.id, recorded_at());
    assert_eq!(world.audits().await, [audit], "{scenario}");
}

/// The call waits for an administrator: it renews nothing, changes no record and audits nothing.
pub async fn assert_waits(call: &Object) -> Option<Scene> {
    let scene = Scene::of(call).await?;
    let before = scene.world.table.everything().await;
    let renewed = scene.perform().await.expect("a judgement");
    assert_eq!(renewed, None);
    assert_eq!(scene.world.table.everything().await, before);
    Some(scene)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reviewed_document_a_person_adds_waits_for_an_administrator() {
    let call = recorded_call("waits when the merge contains other changes");
    let reviewed = [
        "docs/adr/orders/0002-outside.md",
        "MILO.md",
        ".milo/factory/MILO.md",
        "docs/development.md",
        ".codex/config.toml",
    ];
    for path in reviewed {
        assert_waits(&with_file_at(call, "docs/outside.md", path)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_decision_document_a_person_restores_waits_for_an_administrator() {
    let call = recorded_call("waits when a human commit restores the content of a Milo PR merged earlier");
    assert_waits(&with_file_at(call, "docs/guide.md", "docs/adr/guide.md")).await;
}

/// Those changes went through Milo's own review.
#[tokio::test(flavor = "multi_thread")]
async fn merged_milo_changes_to_reviewed_documents_renew() {
    let call = recorded_call("renews the adopted tree plus the merged Milo change");
    for path in ["docs/adr/guide.md", "MILO.md"] {
        assert_eq!(replay(&with_file_at(call, "docs/guide.md", path)).await, Vec::<String>::new(), "{path}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_incomplete_candidate_waits_over_other_commits_too() {
    let recorded = recorded_call("waits when the merge contains other changes");
    let conflict = |candidate: &mut Object| {
        let conflicts = vec!["승인된 결정 문서의 변경은 별도 결정이 필요합니다: docs/adr/x.md"];
        candidate.set("status", "incomplete").set("conflicts", conflicts);
    };
    let unknown = |candidate: &mut Object| {
        let coverage = candidate.get_mut("coverage").and_then(Value::as_array_mut).expect("the coverage");
        let last = coverage.last_mut().and_then(Value::as_object_mut).expect("an entry");
        last.set("status", "unknown");
        candidate.set("status", "incomplete");
    };
    let change = |candidate: &mut Object| {
        let change = obj! {
            "path" => "DESIGN.md", "content" => "# Design\n", "encoding" => "utf8", "executable" => false,
            "artifact" => "preparation",
        };
        candidate.set("changes", vec![change]);
    };
    for edit in [&conflict as &dyn Fn(&mut Object), &unknown, &change] {
        let mut call = recorded.clone();
        edit(starting_record(&mut call, "baselines", &recorded.text("id")));
        assert_waits(&call).await;
    }
}
