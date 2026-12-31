use cstore::Provider;
use rules::source_providers::*;

use crate::support::{cases, recorded};

#[test]
fn each_provider_has_the_recorded_labels_and_commit_limits() {
    let recording = recorded("providers.json");
    assert_eq!(recording.member("commitFiles").as_number(), Some(CODE_COMMIT_COMMIT_FILES as f64));
    assert_eq!(recording.member("commitFileBytes").as_number(), Some(CODE_COMMIT_COMMIT_FILE_BYTES as f64));
    for case in cases(&recording, "providers") {
        let provider: Provider = case.text("provider").parse().expect("a provider");
        assert_eq!(Some(supports_labels(provider)), case.bool("labels"), "{provider}");
        let files = case.member("limits").member("commitFiles").as_number();
        assert_eq!(commit_files(provider).map(|files| files as f64), files, "{provider}");
    }
}

#[test]
fn origins_roles_and_external_ids_have_the_recorded_shapes() {
    let recording = recorded("providers.json");
    let shapes: [(&str, fn(&str) -> bool); 3] = [
        ("origins", |text| code_commit_region(text).is_some()),
        ("roles", is_role_arn),
        ("externalIds", is_external_id),
    ];
    for (name, matches) in shapes {
        for case in cases(&recording, name) {
            let text = case.text("text");
            assert_eq!(Some(matches(&text)), case.bool("matches"), "{name}: {text:?}");
        }
    }
}

#[test]
fn a_codecommit_origin_names_its_region() {
    assert_eq!(code_commit_region("https://codecommit.us-gov-west-1.amazonaws.com"), Some("us-gov-west-1"));
    assert_eq!(code_commit_region("https://codecommit.us-east-1.amazonaws.com.example.test"), None);
}
