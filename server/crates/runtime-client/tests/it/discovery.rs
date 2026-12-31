//! What a deployment gives a component directly or through a record.

use std::sync::Mutex;

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use domain::Code;
use jsjson::obj;
use runtime_client::{ParameterReader, RecordReader, code_runtime_arn, recorded_setting};

use crate::controls::answer;
use crate::fixture::{assert_code, background, locked};
use crate::services::{called, refusal, service};

const REGION: &str = "ap-northeast-1";
const ARN: &str = "arn:aws:bedrock-agentcore:ap-northeast-1:123456789012:runtime/milo_code-AbC123xyZ0";
const ELSEWHERE: &str = "arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/milo_code-AbC123xyZ0";
const RECORD: &str = "/milo/runtime/code-arn";

/// Records that all hold the same, or that cannot be read, and the names that were asked for.
struct Records {
    value: Result<Option<&'static str>, &'static str>,
    read: Mutex<Vec<String>>,
}

#[async_trait]
impl RecordReader for Records {
    async fn read(&self, _: &Ctx, name: &str) -> Result<Option<String>> {
        locked(&self.read).push(name.to_owned());
        self.value.map(|value| value.map(str::to_owned)).map_err(|text| base::err!("{text}"))
    }
}

impl Records {
    fn holding(value: &'static str) -> Records {
        Records { value: Ok(Some(value)), read: Mutex::default() }
    }

    /// Records that hold no value, an empty one, and that cannot be read.
    fn unusable() -> [Records; 3] {
        [Ok(None), Ok(Some("")), Err("AccessDeniedException: secret provider detail")]
            .map(|value| Records { value, read: Mutex::default() })
    }

    fn read(&self) -> Vec<String> {
        locked(&self.read).clone()
    }
}

type Settings<'a> = &'a [(&'a str, &'a str)];

fn lookup(settings: Settings<'_>) -> impl Fn(&str) -> Option<String> {
    move |name| settings.iter().find(|(set, _)| *set == name).map(|(_, value)| (*value).to_owned())
}

async fn runtime(settings: Settings<'_>, records: &Records) -> Result<String> {
    code_runtime_arn(&background(), &lookup(settings), REGION, records).await
}

async fn public_url(settings: Settings<'_>, records: &Records) -> Result<Option<String>> {
    recorded_setting(&background(), &lookup(settings), "MILO_PUBLIC_URL", records).await
}

#[track_caller]
fn assert_not_ready<T>(answer: &Result<T>) {
    assert_code(answer, Code::NotReady);
    let error = answer.as_ref().err().unwrap();
    assert!(!format!("{error} {error:?}").contains("secret provider detail"), "{error:?}");
}

#[tokio::test]
async fn a_runtime_named_directly_is_used_without_reading_a_record() {
    let records = Records::holding(ARN);
    // A setting that is set to nothing is not set.
    for settings in
        [&[("MILO_RUNTIME_ARN", ARN)][..], &[("MILO_RUNTIME_ARN", ARN), ("MILO_RUNTIME_ARN_PARAMETER", "")]]
    {
        assert_eq!(runtime(settings, &records).await.unwrap(), ARN);
    }
    assert!(records.read().is_empty());
}

#[tokio::test]
async fn a_runtime_named_by_its_record_is_read_once() {
    let records = Records::holding(ARN);
    let settings = [("MILO_RUNTIME_ARN_PARAMETER", RECORD), ("MILO_RUNTIME_ARN", "")];
    assert_eq!(runtime(&settings, &records).await.unwrap(), ARN);
    assert_eq!(records.read(), [RECORD]);
}

#[tokio::test]
async fn a_runtime_is_not_ready_without_exactly_one_source_in_the_region() {
    let refused: [Settings<'_>; 7] = [
        &[],
        &[("MILO_RUNTIME_ARN", ""), ("MILO_RUNTIME_ARN_PARAMETER", "")],
        &[("MILO_RUNTIME_ARN", ARN), ("MILO_RUNTIME_ARN_PARAMETER", RECORD)],
        &[("MILO_RUNTIME_ARN_PARAMETER", "milo/runtime/code-arn")],
        &[("MILO_RUNTIME_ARN_PARAMETER", "/milo//code-arn")],
        &[("MILO_RUNTIME_ARN", ELSEWHERE)],
        &[("MILO_RUNTIME_ARN", "arn:aws:lambda:ap-northeast-1:123456789012:function:x")],
    ];
    for settings in refused {
        let records = Records::holding(ARN);
        assert_not_ready(&runtime(settings, &records).await);
        assert!(records.read().is_empty(), "{settings:?}");
    }
}

#[tokio::test]
async fn a_record_that_holds_no_runtime_of_the_region_is_not_ready() {
    const ENDPOINT: &str = "arn:aws:bedrock-agentcore:ap-northeast-1:123456789012:runtime/milo_code-AbC123xyZ0/runtime-endpoint/DEFAULT";
    let records = Records::unusable().into_iter().chain([ELSEWHERE, ENDPOINT].map(Records::holding));
    for records in records {
        assert_not_ready(&runtime(&[("MILO_RUNTIME_ARN_PARAMETER", RECORD)], &records).await);
        assert_eq!(records.read(), [RECORD]);
    }
}

#[tokio::test]
async fn a_setting_is_the_value_itself_or_what_its_record_holds() {
    let records = Records::holding("https://recorded.example");
    let direct = public_url(&[("MILO_PUBLIC_URL", "https://direct.example")], &records).await.unwrap();
    assert_eq!(direct.as_deref(), Some("https://direct.example"));
    assert_eq!(public_url(&[("MILO_PUBLIC_URL", "")], &records).await.unwrap().as_deref(), Some(""));
    assert_eq!(public_url(&[], &records).await.unwrap(), None);
    assert!(records.read().is_empty());
    let named = [("MILO_PUBLIC_URL_PARAMETER", "/milo/console/public-url")];
    let recorded = public_url(&named, &records).await.unwrap();
    assert_eq!(recorded.as_deref(), Some("https://recorded.example"));
    assert_eq!(records.read(), ["/milo/console/public-url"]);
}

#[tokio::test]
async fn a_setting_with_two_sources_or_no_recorded_value_is_not_ready() {
    let refused: [Settings<'_>; 4] = [
        &[("MILO_PUBLIC_URL", "https://a.example"), ("MILO_PUBLIC_URL_PARAMETER", "/milo/console/public-url")],
        &[("MILO_PUBLIC_URL", ""), ("MILO_PUBLIC_URL_PARAMETER", "/milo/console/public-url")],
        &[("MILO_PUBLIC_URL_PARAMETER", "milo/console/public-url")],
        &[("MILO_PUBLIC_URL_PARAMETER", "")],
    ];
    for settings in refused {
        let records = Records::holding("https://recorded.example");
        assert_not_ready(&public_url(settings, &records).await);
        assert!(records.read().is_empty(), "{settings:?}");
    }
    for records in Records::unusable() {
        assert_not_ready(&public_url(&[("MILO_PUBLIC_URL_PARAMETER", "/milo/console/public-url")], &records).await);
    }
}

#[tokio::test]
async fn a_record_is_a_parameter_of_the_parameter_store() {
    let (config, requests) =
        service(|_| Ok(answer(200, &[], obj! { "Parameter" => obj! { "Value" => ARN } }.to_json())));
    let value = ParameterReader::new(&config).read(&background(), RECORD).await.unwrap();
    assert_eq!(value.as_deref(), Some(ARN));
    let asked: Vec<_> = locked(&requests).iter().map(|request| called(request).1).collect();
    assert_eq!(asked, [obj! { "Name" => RECORD }.into()]);
    for empty in [r#"{"Parameter":{}}"#, "{}"] {
        let (config, _) = service(move |_| Ok(answer(200, &[], empty)));
        assert_eq!(ParameterReader::new(&config).read(&background(), RECORD).await.unwrap(), None);
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_read_of_a_parameter_is_tried_three_times() {
    let (config, requests) = service(|_| Ok(refusal(500, "InternalServerError")));
    let failure = ParameterReader::new(&config).read(&background(), RECORD).await.unwrap_err();
    assert!(!failure.to_string().contains("secret provider detail"), "{failure}");
    assert_eq!(locked(&requests).len(), 3);
    let (config, requests) = service(|_| Ok(refusal(400, "AccessDeniedException")));
    assert!(ParameterReader::new(&config).read(&background(), RECORD).await.is_err());
    assert_eq!(locked(&requests).len(), 1);
}
