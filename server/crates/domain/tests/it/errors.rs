use base::ResultExt;
use domain::{
    Code, Failure, ModelOutputRejected, SnapshotTooLarge, WriteContention, code_of, contended, ensure, safe,
};

#[test]
fn every_category_has_a_status_and_a_message() {
    let statuses = [
        (Code::Unauthenticated, 401),
        (Code::Forbidden, 403),
        (Code::NotFound, 404),
        (Code::Conflict, 409),
        (Code::InvalidInput, 400),
        (Code::NotReady, 409),
        (Code::BudgetExhausted, 409),
        (Code::ProviderUnavailable, 502),
        (Code::ProviderDenied, 403),
        (Code::OutcomeUnknown, 409),
        (Code::ToolUnavailable, 503),
        (Code::Cancelled, 409),
        (Code::InternalError, 500),
    ];
    assert_eq!(statuses.map(|(code, _)| code), Code::ALL);
    for (code, status) in statuses {
        assert_eq!(code.status(), status, "{code}");
        assert!(!code.message().is_empty(), "{code}");
        assert_eq!(code.error().to_string(), code.message());
    }
}

#[test]
fn a_failure_is_its_category_and_never_another_text() {
    for code in Code::ALL {
        let error = Err::<(), _>(code.error()).context("reading project p").unwrap_err();
        assert_eq!(safe(&error), Failure { code: *code });
        assert_eq!(safe(&error).to_string(), code.message());
    }
    let secret = base::err!("token abc was refused");
    assert_eq!(safe(&secret), Failure { code: Code::InternalError });
    assert!(ensure(true, Code::Conflict).is_ok());
    assert_eq!(code_of(&ensure(false, Code::Conflict).unwrap_err()), Code::Conflict);
}

#[test]
fn a_failure_that_says_more_is_still_public() {
    let rejected = base::Error::new(ModelOutputRejected { unverified: vec!["cause".to_owned()] });
    assert_eq!(
        (code_of(&rejected), rejected.to_string()),
        (Code::InvalidInput, Code::InvalidInput.message().to_owned())
    );
    assert_eq!(rejected.find::<ModelOutputRejected>().unwrap().unverified, ["cause"]);
    assert_eq!(code_of(&SnapshotTooLarge.into()), Code::InvalidInput);
    let lost = base::Error::from(WriteContention).context("saving a run");
    assert!(contended(&lost) && code_of(&lost) == Code::Conflict);
    assert!(!contended(&Code::Conflict.error()));
}
