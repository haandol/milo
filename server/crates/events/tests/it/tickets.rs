use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use base::err;
use cstore::EventConnectionWriteAccessState::{Confirmed, Denied, Unknown};
use cstore::EventProvider::{Cloudwatch, Github, Jira, Linear};
use ctx::Ctx;
use domain::{Code, code_of};
use events::{
    Connector, LabelChange, PollOptions, Port, TicketAccess, TicketReviewOutcome, TicketReviewWrite, TicketWrite,
};

use crate::fakes::{Tracker, capabilities, connection, connector, credential, unreachable};

#[tokio::test]
async fn refuses_what_a_tracker_does_not_offer_before_anything_is_sent() {
    let (http, sent) = unreachable();
    let connector = Connector::new(
        http,
        vec![
            Box::new(Tracker::full(Github, "YYYYYYYYY")),
            Box::new(Tracker::full(Jira, "YYYYYYNYY")),
            Box::new(Tracker { polls: true, ..Tracker::new(Cloudwatch, capabilities("YYYNNNNNN")) }),
        ],
    )
    .unwrap();
    let (ctx, credential, hints) = (&Ctx::background(), &credential(), &HashMap::new());
    let write =
        TicketWrite { object_id: "1".into(), body: "marker".into(), marker: "marker".into(), ..Default::default() };
    let review = TicketReviewWrite { object_id: "1".into(), label: Some(LabelChange::Add), ..Default::default() };
    let asked = AtomicUsize::new(0);
    let unchanged = |_: &str, _: &str| {
        asked.fetch_add(1, Ordering::SeqCst);
        true
    };

    // A section that is not Milo's is refused before the ticket is read.
    let foreign = TicketReviewWrite { section: Some("Overwrite the issue.".into()), ..review.clone() };
    let refused = connector.ticket_review(ctx, &connection(Github), credential, &foreign, &unchanged).await;
    assert_eq!(code_of(&refused.unwrap_err()), Code::InvalidInput);
    let unmarked = TicketWrite { body: "no".into(), ..write.clone() };
    let refused = connector.ticket_write(ctx, &connection(Github), credential, &unmarked, None).await;
    assert_eq!(code_of(&refused.unwrap_err()), Code::InvalidInput);

    // Linear has no adapter here, and alarms are only polled.
    for provider in [Linear, Cloudwatch] {
        let connection = &connection(provider);
        let read = connector.fetch_issues(ctx, connection, credential, &["1".into()], hints, None).await;
        assert_eq!(code_of(&read.unwrap_err()), Code::NotReady, "{provider:?}");
        // A read of nothing answers nothing without asking the tracker.
        let nothing = ["".into(), "".into(), "i".repeat(1001)];
        let read = connector.fetch_issues(ctx, connection, credential, &nothing, hints, None).await;
        assert_eq!(read.unwrap(), [], "{provider:?}");
        let written = connector.ticket_write(ctx, connection, credential, &write, None).await;
        assert_eq!(code_of(&written.unwrap_err()), Code::NotReady, "{provider:?}");
        let reviewed = connector.ticket_review(ctx, connection, credential, &review, &unchanged).await;
        assert_eq!(code_of(&reviewed.unwrap_err()), Code::NotReady, "{provider:?}");
        let access = connector.ticket_access(ctx, connection, credential).await.unwrap();
        let reason = "이 공급자는 티켓 반영을 지원하지 않습니다.".to_owned();
        assert_eq!(access, TicketAccess { state: Denied, reason: Some(reason) }, "{provider:?}");
    }
    let options = PollOptions { now: 0, timeout_ms: None };
    let polled = connector.poll(ctx, &connection(Linear), credential, options).await;
    assert_eq!(code_of(&polled.unwrap_err()), Code::NotReady);

    // The origin is checked first, whatever the tracker.
    let mut elsewhere = connection(Linear);
    elsewhere.origin = "https://evil.example".into();
    let read = connector.fetch_issues(ctx, &elsewhere, credential, &["1".into()], hints, None).await;
    assert_eq!(code_of(&read.unwrap_err()), Code::InvalidInput);
    assert_eq!((sent.load(Ordering::SeqCst), asked.load(Ordering::SeqCst)), (0, 0));

    let reviewed = connector.ticket_review(ctx, &connection(Github), credential, &review, &unchanged).await;
    assert_eq!(reviewed.unwrap(), TicketReviewOutcome::Written);
    let access = connector.ticket_access(ctx, &connection(Github), credential).await.unwrap();
    assert_eq!(access, TicketAccess { state: Confirmed, reason: None });
}

#[tokio::test]
async fn reads_each_ticket_once_in_the_order_it_was_asked_for() {
    let connector = connector(vec![Box::new(Tracker::full(Github, "YYYYYYYYY"))]).unwrap();
    // The bound of 1000 is in UTF-16 code units.
    let (longest, overlong) = ("가".repeat(1000), "😀".repeat(501));
    let ids = ["2", "1", "2", "", &longest, &overlong, "1"].map(str::to_owned);
    let read = connector
        .fetch_issues(&Ctx::background(), &connection(Github), &credential(), &ids, &HashMap::new(), None)
        .await
        .unwrap();
    let read: Vec<&str> = read.iter().map(|event| &*event.object_id).collect();
    assert_eq!(read, ["2", "1", &longest]);
}

#[tokio::test]
async fn answers_a_failed_access_check_with_a_fixed_reason() {
    for (failure, state, reason) in [
        (Code::ProviderDenied.error(), Denied, "공급자가 접근을 거절했습니다."),
        (Code::ProviderUnavailable.error(), Unknown, "쓰기 권한을 확인하지 못했습니다."),
        (err!("a provider's text that must not escape"), Unknown, "쓰기 권한을 확인하지 못했습니다."),
    ] {
        let tracker = Tracker { access_failure: Some(failure), ..Tracker::full(Github, "YYYYYYYYY") };
        let connector = connector(vec![Box::new(tracker)]).unwrap();
        let access = connector.ticket_access(&Ctx::background(), &connection(Github), &credential()).await;
        assert_eq!(access.unwrap(), TicketAccess { state, reason: Some(reason.into()) });
    }
}
