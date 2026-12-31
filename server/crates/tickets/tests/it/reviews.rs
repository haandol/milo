//! The reviews of tickets: what they are recognized by, their one record of each content and their recovery from the
//! ticket's own section.

use cstore::{
    EventConnection, EventConnectionWriteAccess, EventConnectionWriteAccessState, EventProvider, Nullable,
    RequestSourceProvider, TicketReview, TicketReviewBasis, TicketReviewItems, TicketReviewRequiredItem,
    TicketTicketReviewStatus, WorkRequest, WorkRequestOrigin, WorkRequestSource, WorkRequestState,
};
use jsjson::{JsStr, Object, Value, obj};
use platform::Dependencies;
use replaytest::failure;
use store::{Kind, atomic};
use tickets::{
    Sealed, apply_edits, label_signal, labelled_pass, needs_ticket_review, passed_ticket_review, redacted_review,
    release_review_hold, ticket_review_digest, ticket_review_id, ticket_review_of, ticket_review_seal,
    work_revision,
};
use workscope::ticket::{PayloadRecord, Shown, Tracker};

use crate::support::{
    REVIEWS, TICKETS, World, as_recorded, context, declared, dependencies, edited, edited_request, id, verdict,
};

fn text(value: &Value, key: &str) -> String {
    value.member(key).as_js().expect("a text").to_string()
}

/// The digest of a content and the id of its review are the recorded ones for every text, a lone surrogate included, and
/// so is the seal under the installation's key for every id a record can have.
#[tokio::test]
async fn digests_ids_and_seals_are_the_recorded_ones() {
    for recorded in REVIEWS.array("digests").expect("the digests") {
        let [title, body] = ["title", "body"].map(|key| recorded.member(key).as_js().expect("a text"));
        let digest = ticket_review_digest(title, body);
        assert_eq!(digest, text(recorded, "digest"), "{title:?}");
        assert_eq!(ticket_review_id("connection-1:701", &digest), text(recorded, "id"), "{title:?}");
    }
    let Some(world) = World::start(as_recorded).await else { return };
    for recorded in REVIEWS.array("seals").expect("the seals") {
        let sealed = recorded.member("sealed");
        if sealed.member("projectId").as_js().is_some_and(JsStr::has_lone_surrogate) {
            // The ids of the record contract are well formed.
            continue;
        }
        let seal = ticket_review_seal(
            &world.context,
            Sealed {
                digest: &text(sealed, "digest"),
                status: TicketTicketReviewStatus::parse(&text(sealed, "status")).expect("a verdict"),
                payload: sealed.member("payload").as_js().map(|payload| payload.to_string()).as_deref(),
                connection_id: &text(sealed, "connectionId"),
                object_id: &text(sealed, "objectId"),
                project_id: &text(sealed, "projectId"),
            },
        );
        assert_eq!(seal, text(recorded, "seal"), "{}", sealed.to_json());
    }
}

/// Settling, one request after the other: a pass is recovered from the ticket's section and Milo's label with the label
/// confirmed, a failure is recovered and moves its request to clarification, and neither a section sealed for another
/// ticket nor a pass whose label is gone is. Recording a verdict then writes the recorded record, without the project's
/// secrets.
#[tokio::test]
async fn settling_and_recording_write_the_recorded_records() {
    let Some(world) = World::start(as_recorded).await else { return };
    for name in TICKETS {
        let recorded = REVIEWS.member("settled").member(name);
        let review = world.settle(&world.request(name).await).await.unwrap();
        let review = match review {
            Some(review) => world.object(Kind::TicketReviews, &review.id).await.into(),
            None => Value::Null,
        };
        assert_eq!(review.to_json(), recorded.member("review").to_json(), "{name}");
        let request = world.object(Kind::Requests, &id(name)).await;
        assert_eq!(request.to_json(), recorded.member("request").to_json(), "{name}");
    }
    let logged: Vec<_> = world.logged().into_iter().map(|entry| (entry.event, entry.request_id)).collect();
    let recovered = |name| ("ticket_review_recovered".to_owned(), Some(id(name)));
    assert_eq!(logged, [recovered("recovered"), recovered("recoveredFailure")]);

    let recorded = world.record(&world.request("plain").await, "run-1", &verdict()).await.unwrap();
    assert_eq!(recorded.to_json(), REVIEWS.member("recorded").to_json());
    assert!(!recorded.to_json().contains("fixture-source-secret"));
    let audits =
        ["system ticket_review.recovered", "system ticket_review.recovered", "system ticket_review.passed"];
    assert_eq!(world.review_audits().await, audits);
}

/// A second verdict on a content fails and changes nothing, unless a person withdrew the first by taking Milo's label off:
/// the new one replaces that.
#[tokio::test]
async fn a_verdict_is_written_once_unless_it_was_withdrawn() {
    let Some(world) = World::start(as_recorded).await else { return };
    let request = world.request("plain").await;
    let first = world.record(&request, "run-2", &verdict()).await.unwrap();
    let failed = Shown { status: TicketTicketReviewStatus::Failed, ..verdict() };
    let second = world.record(&request, "run-2", &failed).await;
    assert_eq!(failure(&second.unwrap_err()), "conflict");
    let review = ticket_review_of(&world.ctx, &world.context, &request).await.unwrap().expect("the verdict");
    assert_eq!(world.object(Kind::TicketReviews, &review.id).await, first);

    world.withdraw(&review.id).await;
    assert_eq!(ticket_review_of(&world.ctx, &world.context, &request).await.unwrap(), None);
    world.record(&request, "run-2", &failed).await.unwrap();
    let replaced = ticket_review_of(&world.ctx, &world.context, &request).await.unwrap().expect("the new verdict");
    assert_eq!((replaced.status, replaced.revision), (TicketTicketReviewStatus::Failed, review.revision + 2.0));
}

/// A section is a basis only with its own seal, a readable record, its connection and, where Milo's label is a signal,
/// the label.
#[tokio::test]
async fn recovers_only_what_milo_sealed_for_this_ticket() {
    type Edit = Box<dyn Fn(Kind, &mut Object)>;
    fn section(edit: impl Fn(&mut Object) + 'static) -> Edit {
        Box::new(edited_request("recovered", move |record| {
            let mut section = record.object("ticketReviewSection").expect("a section").clone();
            edit(&mut section);
            record.set("ticketReviewSection", section);
        }))
    }
    let cases: [(&str, &str, Edit); 8] = [
        (
            "an edited record",
            "recovered",
            section(|section| {
                let payload = section.text("payload");
                section.set("payload", format!("{}AAAA", &payload[..payload.len() - 4]));
            }),
        ),
        (
            "another verdict",
            "recovered",
            section(|section| {
                section.set("status", "failed");
            }),
        ),
        (
            "another seal",
            "recovered",
            section(|section| {
                section.set("seal", "0".repeat(32));
            }),
        ),
        (
            "no record",
            "recovered",
            section(|section| {
                section.set("payload", Value::Null);
            }),
        ),
        (
            "an unreadable record",
            "recovered",
            section(|section| {
                section.set("payload", "!!!");
            }),
        ),
        (
            "the label gone",
            "recovered",
            Box::new(edited_request("recovered", |record| {
                let ticket = record.object("ticket").expect("a ticket").clone();
                record.set("ticket", ticket.with("labels", Value::Array(Vec::new())));
            })),
        ),
        (
            "the connection gone",
            "recovered",
            Box::new(edited(Kind::EventConnections, |connection| {
                connection.set("id", "another-connection");
            })),
        ),
        (
            "another content",
            "recoveredFailure",
            Box::new(edited_request("recoveredFailure", |record| {
                record.set("title", "Another title");
            })),
        ),
    ];
    for (case, name, edit) in cases {
        let Some(world) = World::start(edit).await else { return };
        assert_eq!(world.settle(&world.request(name).await).await.unwrap(), None, "{case}");
        let reviews = world.store.list(&world.ctx, Kind::TicketReviews, Some(&id("project"))).await.unwrap();
        assert!(reviews.is_empty(), "{case}");
        assert_eq!(world.request(name).await.state, WorkRequestState::Received, "{case}");
    }
}

/// Where Milo's label is no signal, because the connection or the factory definition writes nothing back or the
/// credential's write permission is not confirmed, a passed section is recovered without the label, and a label there
/// confirms nothing.
#[tokio::test]
async fn recovers_a_pass_without_the_label_where_it_is_no_signal() {
    async fn recovered(world: &World, name: &str) -> TicketReview {
        world.settle(&world.request(name).await).await.unwrap().expect("a recovered pass")
    }
    let cases: [(&str, Box<dyn Fn(Kind, &mut Object)>); 3] = [
        (
            "connection write-back off",
            Box::new(edited(Kind::EventConnections, |connection| {
                connection.set("writeBack", false);
            })),
        ),
        (
            "write permission unknown",
            Box::new(edited(Kind::EventConnections, |connection| {
                let access = obj! { "state" => "unknown", "reason" => Value::Null, "checkedAt" => 1000 };
                connection.set("writeAccess", access);
            })),
        ),
        (
            "factory write-back off",
            Box::new(edited(Kind::Profiles, |profile| {
                profile.set("factory", obj! { "tracker" => obj! { "writeBack" => false } });
            })),
        ),
    ];
    for (case, edit) in cases {
        let Some(world) = World::start(edit).await else { return };
        for name in ["unlabelled", "recovered"] {
            let review = recovered(&world, name).await;
            assert_eq!(review.basis, TicketReviewBasis::Ticket, "{case}: {name}");
            assert!(!review.label_confirmed_at.is_value(), "{case}: {name}");
            assert!(!labelled_pass(Some(&review)), "{case}: {name}");
        }
    }
    let Some(world) = World::start(as_recorded).await else { return };
    assert!(labelled_pass(Some(&recovered(&world, "recovered").await)));
}

/// A withdrawn record is no record and its section no basis; a recorded failure waits for the requester's edit without
/// another analysis; a recorded pass is answered as it is and nothing is written.
#[tokio::test]
async fn settles_a_recorded_content() {
    let Some(world) = World::start(as_recorded).await else { return };
    let recovered = world.settle(&world.request("recovered").await).await.unwrap().expect("a recovered pass");
    let before = world.object(Kind::TicketReviews, &recovered.id).await;
    let again = world.settle(&world.request("recovered").await).await.unwrap();
    assert_eq!(again, Some(recovered.clone()));
    assert_eq!(world.object(Kind::TicketReviews, &recovered.id).await, before);
    world.withdraw(&recovered.id).await;
    assert_eq!(world.settle(&world.request("recovered").await).await.unwrap(), None);

    let failed = Shown {
        status: TicketTicketReviewStatus::Failed,
        record: PayloadRecord {
            items: TicketReviewItems::default(),
            scenarios: Vec::new(),
            missing: vec![TicketReviewRequiredItem::Intent],
            questions: vec!["Why?".to_owned()],
        },
    };
    world.record(&world.request("plain").await, "run-1", &failed).await.unwrap();
    let settled = world.settle(&world.request("plain").await).await.unwrap().expect("the failure");
    assert_eq!(settled.status, TicketTicketReviewStatus::Failed);
    assert_eq!(world.request("plain").await.state, WorkRequestState::NeedsClarification);

    // A request that changed since it was read is not moved.
    let mut stale = world.request("recoveredFailure").await;
    stale.revision -= 1.0;
    assert_eq!(failure(&world.settle(&stale).await.unwrap_err()), "conflict");
}

/// Edits recorded while the label gated the ticket become input of its work again, the newest the work revision. A pass
/// after the label came off releases the review holds of the logical request, and a hold for the ticket's state stays.
#[tokio::test]
async fn applies_edits_and_releases_review_holds() {
    let hold = |reason: &str| obj! { "reason" => reason, "since" => 1 };
    let edits = |kind: Kind, record: &mut Object| {
        let changes: [(&str, &str, Value); 3] = [
            ("recovered", "unapplied", true.into()),
            ("plain", "hold", hold("review").into()),
            ("unlabelled", "hold", hold("inactive").into()),
        ];
        for (name, member, value) in changes {
            if kind == Kind::Requests && record.text("id") == id(name) {
                record.set(member, value);
            }
        }
    };
    let Some(world) = World::start(edits).await else { return };
    let context = &*world.context;
    let group = [world.request("plain").await, world.request("recovered").await];
    let group: Vec<&WorkRequest> = group.iter().collect();
    assert_eq!(work_revision(group.iter().copied()).map(|request| &*request.id), Some(&*id("plain")));

    let apply = || {
        let group = &group;
        atomic(&*context.store, &world.ctx, move |ctx| async move { apply_edits(&ctx, context, group).await })
    };
    let before = world.object(Kind::Requests, &id("recovered")).await;
    let revision = before.number("revision").unwrap();
    assert!(apply().await.unwrap());
    let applied = before.with("revision", revision + 1.0).with("unapplied", false).with("updatedAt", context.now());
    assert_eq!(world.object(Kind::Requests, &id("recovered")).await.to_json(), applied.to_json());
    assert!(!apply().await.unwrap(), "an edit was applied twice");

    // Each recorded request has a logical key of its own, so only the plain one's hold is released.
    let held = &world.request("plain").await;
    let release = atomic(&*context.store, &world.ctx, |ctx| async move {
        release_review_hold(&ctx, context, held, "admin").await
    });
    release.await.unwrap();
    assert!(!world.request("plain").await.hold.is_value());
    let held = world.object(Kind::Requests, &id("unlabelled")).await;
    assert_eq!(held.member("hold").to_json(), r#"{"reason":"inactive","since":1}"#);
    let audits = world.audits().await;
    let last = audits.last().expect("the release's audit entry");
    assert_eq!((&*last.actor_id, &*last.action, &*last.target_id), ("admin", "request.released", &*id("plain")));
}

fn request(id: &str, created_at: f64) -> WorkRequest {
    let source = WorkRequestSource::new(RequestSourceProvider::Github);
    WorkRequest { id: id.to_owned(), created_at, ..WorkRequest::new(source, WorkRequestState::Received) }
}

#[test]
fn the_work_revision_leaves_recorded_edits_aside() {
    let edit = WorkRequest { unapplied: Some(true), ..request("b", 3.0) };
    let group = [request("a", 1.0), edit, request("c", 2.0), request("d", 2.0)];
    assert_eq!(work_revision(&group).map(|request| &*request.id), Some("c"));
    assert_eq!(work_revision(&group[1..2]), None);
    assert_eq!(work_revision(&[]), None);
}

#[test]
fn a_labelled_pass_is_one_whose_label_is_confirmed_and_not_taken_off() {
    let review = |status, label_confirmed_at, withdrawn_at| TicketReview {
        label_confirmed_at,
        withdrawn_at,
        ..TicketReview::new(TicketReviewBasis::Analysis, status)
    };
    let (passed, failed) = (TicketTicketReviewStatus::Passed, TicketTicketReviewStatus::Failed);
    let (at, never) = (Nullable::Value(5.0), Nullable::Null);
    assert!(labelled_pass(Some(&review(passed, at, Nullable::Absent))));
    assert!(!labelled_pass(None));
    assert!(!labelled_pass(Some(&review(passed, never, Nullable::Absent))), "unconfirmed");
    assert!(!labelled_pass(Some(&review(passed, at, Nullable::Value(6.0)))), "withdrawn");
    assert!(!labelled_pass(Some(&review(failed, at, Nullable::Absent))), "failed");
}

/// Milo's label is a signal only where Milo can write it: every condition is needed.
#[tokio::test]
async fn the_label_is_a_signal_only_under_every_condition() {
    let Some(world) = World::start(as_recorded).await else { return };
    let recorded = world.connection().await;
    assert!(label_signal(&world.context, &recorded, None));
    assert!(label_signal(&world.context, &recorded, Some(&Tracker::default())));

    let access = |write_access| EventConnection { write_access, ..recorded.clone() };
    let denied = EventConnectionWriteAccess::new(EventConnectionWriteAccessState::Denied);
    let connections = [
        ("disabled", EventConnection { enabled: false, ..recorded.clone() }),
        ("write-back off", EventConnection { write_back: Some(false), ..recorded.clone() }),
        ("no write access", access(Nullable::Null)),
        ("denied access", access(Nullable::Value(denied))),
        ("another provider", EventConnection { provider: EventProvider::Cloudwatch, ..recorded.clone() }),
    ];
    for (case, connection) in connections {
        assert!(!label_signal(&world.context, &connection, None), "{case}");
    }
    let factory_off = Tracker { write_back: Some(false), ..Tracker::default() };
    assert!(!label_signal(&world.context, &recorded, Some(&factory_off)), "factory off");
    let without_trackers = context(Dependencies { events: None, ..dependencies(world.store.clone()) });
    assert!(!label_signal(&without_trackers, &recorded, None), "no trackers");

    for (provider, declared) in declared() {
        let can = declared.ticket_review_label && declared.ticket_review_section && declared.write_back;
        let connection = EventConnection { provider, ..recorded.clone() };
        assert!(can || !label_signal(&world.context, &connection, None), "{provider} declares no label");
    }
}

/// Ticket requests are the ones a ticket connection took in: Milo's own subtasks, direct requests and alarms are analysed
/// without a review. Only a passed review fixes what an analysis works from.
#[tokio::test]
async fn only_a_ticket_request_has_a_review_and_only_a_pass_is_fixed() {
    let Some(world) = World::start(as_recorded).await else { return };
    let (ctx, context) = (&world.ctx, &*world.context);
    let ticket = world.request("recovered").await;
    assert!(needs_ticket_review(context, &ticket));
    let from = |provider| WorkRequest {
        source: WorkRequestSource { provider, ..ticket.source.clone() },
        ..ticket.clone()
    };
    let others = [
        ("a subtask", WorkRequest { origin: Nullable::Value(WorkRequestOrigin::Subtask), ..ticket.clone() }),
        ("a direct request", from(RequestSourceProvider::Direct)),
        ("an alarm", from(RequestSourceProvider::Cloudwatch)),
    ];

    assert_eq!(passed_ticket_review(ctx, context, &ticket).await.unwrap(), None);
    world.settle(&ticket).await.unwrap();
    let fixed = passed_ticket_review(ctx, context, &ticket).await.unwrap().expect("the passed review");
    assert!(fixed.items.intent.is_some());
    let scenarios: Vec<&str> = fixed.scenarios.iter().map(|scenario| &*scenario.id).collect();
    assert_eq!(scenarios, ["one-step"]);
    for (case, other) in &others {
        assert!(!needs_ticket_review(context, other), "{case}");
        assert_eq!(passed_ticket_review(ctx, context, other).await.unwrap(), None, "{case}");
    }

    let failed = world.request("recoveredFailure").await;
    assert!(world.settle(&failed).await.unwrap().is_some());
    assert_eq!(passed_ticket_review(ctx, context, &failed).await.unwrap(), None);
}

/// A review's texts lose the project's secrets; its verdict items, sources and ids stay.
#[test]
fn a_redacted_review_has_no_secret_in_any_text() {
    let mut review = verdict().record;
    let secret = |what: &str| format!("sk-1 {what}");
    let scenario = &mut review.scenarios[0];
    (scenario.criterion, scenario.input) = (secret("criterion"), secret("input"));
    (scenario.expected_outcome, scenario.verification.detail) = (secret("outcome"), secret("check"));
    let items = &mut review.items;
    for item in [&mut items.intent, &mut items.goal, &mut items.kpi, &mut items.tension].into_iter().flatten() {
        item.text = secret("item");
    }
    review.questions = vec![secret("question")];
    let given = review.clone();
    let redacted = redacted_review(|text| text.replace("sk-1", "[redacted]"), &review);
    assert_eq!(review, given);
    let shown = format!("{redacted:?}");
    assert!(!shown.contains("sk-1"), "{shown}");
    let restored = redacted_review(|text| text.replace("[redacted]", "sk-1"), &redacted);
    assert_eq!(restored, given, "something but the secrets changed");
}
