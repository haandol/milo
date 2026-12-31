use lambda::Failure;

use crate::runtime_api::invoked;

/// A function that cannot start.
#[tokio::test]
#[ignore = "run by the other test as a Lambda function"]
async fn function() {
    assert!(lambda::is_function());
    lambda::report_start_failure(&Failure::new("ConfigurationFailure", "not_ready")).await.unwrap();
}

#[tokio::test]
async fn a_function_that_cannot_start_says_why() {
    let (told, _) = invoked("start::function", &[]).await;
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].uri().path(), "/2018-06-01/runtime/init/error");
    assert_eq!(told[0].headers()["lambda-runtime-function-error-type"], "ConfigurationFailure");
    let body = std::str::from_utf8(told[0].body()).unwrap();
    assert_eq!(body, r#"{"errorType":"ConfigurationFailure","errorMessage":"not_ready"}"#);
}

#[tokio::test]
async fn a_process_outside_lambda_is_no_function() {
    assert!(!lambda::is_function());
    assert!(lambda::report_start_failure(&Failure::new("ConfigurationFailure", "not_ready")).await.is_err());
}
