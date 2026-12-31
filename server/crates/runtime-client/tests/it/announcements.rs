//! The announcement of a committed change.

use std::time::Duration;

use jsjson::{arr, obj};
use runtime_client::{NotAnnounced, change_announcer};

use crate::controls::answer;
use crate::fixture::{background, locked};
use crate::services::{called, refusal, service, silent};

#[tokio::test]
async fn an_announcement_names_its_installation_and_carries_nothing_else() {
    let (config, requests) =
        service(|_| Ok(answer(200, &[], r#"{"FailedEntryCount":0,"Entries":[{"EventId":"1"}]}"#)));
    let announce = change_announcer(&config, "milo-prod");
    announce(&background()).await.unwrap();
    let requests = locked(&requests);
    let [request] = &requests[..] else { panic!("{requests:?}") };
    let (operation, input) = called(request);
    assert_eq!(operation, "PutEvents");
    // The entry names no bus, which is the default one, and no resources.
    let entry = obj! {
        "Source" => "milo.control",
        "DetailType" => "Milo state changed",
        "Detail" => r#"{"version":1,"namespace":"milo-prod"}"#,
    };
    assert_eq!(input, obj! { "Entries" => arr![entry] }.into());
}

#[tokio::test]
async fn an_announcement_the_bus_does_not_accept_fails_without_what_the_provider_said() {
    let (refused, _) = service(|_| {
        let entry = r#"{"ErrorCode":"InternalFailure","ErrorMessage":"secret provider detail"}"#;
        Ok(answer(200, &[], format!(r#"{{"FailedEntryCount":1,"Entries":[{entry}]}}"#)))
    });
    let (denied, _) = service(|_| Ok(refusal(400, "AccessDeniedException")));
    for config in [refused, denied] {
        let failure = change_announcer(&config, "milo")(&background()).await.unwrap_err();
        assert!(failure.is(&NotAnnounced), "{failure:?}");
        assert!(!format!("{failure} {failure:?}").contains("secret provider detail"));
    }
}

#[tokio::test(start_paused = true)]
async fn an_announcement_takes_no_longer_than_its_caller_allows() {
    let bounded = background().with_timeout(Duration::from_millis(500));
    let started = tokio::time::Instant::now();
    let failure = change_announcer(&silent(), "milo")(&bounded).await.unwrap_err();
    assert!(failure.is(&NotAnnounced), "{failure:?}");
    assert_eq!(started.elapsed(), Duration::from_millis(500));
}
