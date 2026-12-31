use connectors::source::*;
use cstore::{Provider, SourceConnection};
use ctx::Ctx;
use domain::{Code, Failure, code_of};

fn connection(provider: Provider) -> SourceConnection {
    SourceConnection {
        branch: "main".into(),
        capabilities: Default::default(),
        clone_url: "https://fixture.invalid/repo.git".into(),
        credential_id: "fixture".into(),
        origin: "https://fixture.invalid".into(),
        provider,
        repository: "fixture/repo".into(),
        repository_id: "fixture".into(),
    }
}

#[tokio::test]
async fn a_provider_without_an_adapter_is_not_ready() {
    let providers = Providers::new([]);
    for provider in Provider::ALL {
        let connection = connection(*provider);
        let read = providers.read_branch(&Ctx::background(), &connection, &Credential::default(), "main").await;
        assert_eq!(code_of(&read.unwrap_err()), Code::NotReady);
        let probed = providers.probe(&Ctx::background(), (&connection).into(), &Credential::default()).await;
        assert_eq!(code_of(&probed.unwrap_err()), Code::NotReady);
    }
}

#[test]
fn a_credential_shows_nothing_of_itself() {
    let credential = Credential { token: "sentinel-token".into(), username: Some("sentinel-user".into()) };
    assert!(!format!("{credential:?}").contains("sentinel"));
}

#[test]
fn accepts_only_relative_repository_paths() {
    let longest = "가".repeat(2000);
    for path in ["a", "src/order.ts", ".github/workflows/ci.yml", "a b/..c", &longest] {
        assert_eq!(check_path(path), Ok(()), "{path}");
    }
    let too_long = "a".repeat(2001);
    let wide = "\u{1F600}".repeat(1001);
    let refused = ["", "/a", "a/", "a//b", ".", "..", "a/../b", "./a", r"a\b", "a\nb", "a\0b", &too_long, &wide];
    for path in refused {
        assert_eq!(check_path(path), Err(NotRelativePath), "{path:?}");
    }
    assert!(!base::Error::from(NotRelativePath).has::<Failure>());
}

#[test]
fn tells_the_identifiers_a_provider_is_asked_with() {
    let sha = "0123456789abcdef".repeat(4);
    assert!(is_sha(&sha) && is_sha(&sha[..40]));
    for other in [&sha[..39], &format!("{sha}0"), &sha.to_uppercase(), "main", &format!("{}\n", &sha[..40])] {
        assert!(!is_sha(other), "{other}");
    }
    assert!(is_digits("0123"));
    for other in ["", "-1", "1.0", "\u{0661}\u{0662}", "1\n"] {
        assert!(!is_digits(other), "{other}");
    }
    assert!(is_milo_branch("milo/Run-12"));
    for other in ["milo/", "milo/a/b", "milo/a_b", "milo/é", "main", "x/milo/a", "milo/a\n"] {
        assert!(!is_milo_branch(other), "{other}");
    }
}

#[test]
fn a_commit_past_the_providers_limits_is_an_invalid_input() {
    let error = base::Error::from(CommitLimitExceeded).context("publishing");
    assert!(error.has::<CommitLimitExceeded>());
    assert_eq!(code_of(&error), Code::InvalidInput);
}
