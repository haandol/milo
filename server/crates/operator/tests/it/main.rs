//! The program as it is started: a process of its own over a development installation.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use apitest::{Installation, OPERATOR_TOKEN};
use ctx::Ctx;
use store::{Kind, atomic};

/// What a command wrote to the standard output, or to the standard error when it failed.
async fn operator(installation: &Installation, arguments: &[&str]) -> Result<String, String> {
    let ended = installation.program(env!("CARGO_BIN_EXE_operator")).args(arguments).output().await.unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    match ended.status.code() {
        Some(0) => Ok(text(ended.stdout)),
        Some(1) => Err(text(ended.stderr)),
        status => panic!("{status:?}"),
    }
}

/// What follows `label` on a line of its own.
fn stated<'a>(report: &'a str, label: &str) -> &'a str {
    report.lines().find_map(|line| line.strip_prefix(label)).unwrap()
}

#[tokio::test]
async fn a_created_user_signs_in_with_the_private_token_until_it_is_disabled() {
    let Some(installation) = Installation::create().await else { return };
    let (ctx, store) = (Ctx::background(), apitest::store(&installation.table));
    let report = operator(&installation, &["create-user", " 홍", "길동 "]).await.unwrap();
    let (id, file) = (stated(&report, "User ID: "), Path::new(stated(&report, "Private token file: ")));
    assert!(report.ends_with("(PUT /api/projects/{projectId}/members/{id}).\n"), "{report}");

    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let directory = installation.data_directory().join("users");
    assert_eq!((file, mode(file)), (&*directory.join(format!("{id}.token")), 0o600));
    assert_eq!(mode(&directory), 0o700);
    let token = std::fs::read_to_string(file).unwrap();
    assert!(token.len() == 44 && token.ends_with('\n') && !report.contains(token.trim()));
    let user = store.authenticate(&ctx, token.trim(), 0).await.unwrap().unwrap();
    let user = jsjson::parse_bytes(&user).unwrap().as_object().unwrap().clone();
    assert_eq!((user.text("id"), user.text("name")), (id.to_owned(), "홍 길동".to_owned()));
    assert_eq!(user.get("operator"), Some(&false.into()));

    let report = operator(&installation, &["disable-user", id]).await.unwrap();
    assert_eq!(report, "User disabled. Existing sessions no longer authorize access.\n");
    assert!(store.authenticate(&ctx, token.trim(), 0).await.unwrap().is_none());
    let audited = store.history(&ctx, "installation", 0, 10).await.unwrap();
    let actions: Vec<_> =
        audited.iter().map(|entry| (&*entry.actor_id, &*entry.action, &*entry.target_id)).collect();
    assert_eq!(actions, [("local-operator", "user.created", id), ("local-operator", "user.disabled", id)]);
}

#[tokio::test]
async fn check_reports_the_operator_and_the_users() {
    let Some(installation) = Installation::create().await else { return };
    let check = async || operator(&installation, &["check"]).await.unwrap();
    assert_eq!(check().await, "Operator initialized: false\nUsers: 0\n");
    let created = operator(&installation, &["create-user", "A"]).await.unwrap();
    let id = stated(&created, "User ID: ");
    let (ctx, store) = (Ctx::background(), apitest::store(&installation.table));
    atomic(&*store, &ctx, |ctx| {
        let store = store.clone();
        async move { store.add_token(&ctx, OPERATOR_TOKEN, id, None).await }
    })
    .await
    .unwrap();
    assert_eq!(check().await, "Operator initialized: true\nUsers: 1\n");
}

#[tokio::test]
async fn a_command_that_cannot_run_changes_nothing() {
    let Some(installation) = Installation::create().await else { return };
    let usage = "Usage: bun run operator <create-user|disable-user|check|runtime-check> [arguments]\n";
    for (arguments, refusal) in [
        (&[][..], usage),
        (&["delete-user"], usage),
        (&["create-user", " "], "usage: bun run operator create-user <name>\n"),
        (&["disable-user"], "usage: bun run operator disable-user <id>\n"),
    ] {
        assert_eq!(operator(&installation, arguments).await.unwrap_err(), refusal);
    }
    assert!(operator(&installation, &["disable-user", "nobody"]).await.is_err());
    assert!(!installation.data_directory().join("users").exists());
    let store = apitest::store(&installation.table);
    assert!(store.list(&Ctx::background(), Kind::Users, None).await.unwrap().is_empty());
}

/// No Code Runtime answers at this address.
#[tokio::test]
async fn runtime_check_fails_without_a_ready_runtime() {
    let Some(installation) = Installation::create().await else { return };
    let mut program = installation.program(env!("CARGO_BIN_EXE_operator"));
    let ended = program.arg("runtime-check").env("MILO_RUNTIME_URL", "http://127.0.0.1:1").output().await.unwrap();
    let (report, error) = (String::from_utf8(ended.stdout).unwrap(), String::from_utf8(ended.stderr).unwrap());
    assert_eq!(ended.status.code(), Some(1), "{error}");
    assert!(report.starts_with("Runtime: false\nCodex: unavailable\n"), "{report}");
    assert_eq!(error, "the Code Runtime is not ready\n");

    std::fs::remove_file(installation.data_directory().join("runtime-token")).unwrap();
    let error = operator(&installation, &["runtime-check"]).await.unwrap_err();
    assert_eq!(error, "the platform could not be assembled from the API's settings\n");
}
