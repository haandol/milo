use std::net::TcpListener;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use bytes::Bytes;
use cruntime::{TOOL_VERSION, UiTest};
use domain::{UiAccountValue, accounts_json};
use http::header::{CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE};
use http::{HeaderValue, Request, Response, StatusCode};
use httpc::{Body, Client, HttpClient};
use rt_evidence::evaluationfiles::{UiTestScope, read_ui_tests};
use tempfile::TempDir;
use tokio::process::Command;

use crate::scripts::{
    PROBES_WRITTEN, UI_ACCOUNT, UI_PASSWORD, UI_PORT, UI_PROBE_FILE, UI_USERNAME, repository, seed,
    ui_probe_writer, ui_test, web_app,
};

/// This machine's Bun, which stands for the one of the isolation.
static BUN: LazyLock<String> = LazyLock::new(|| {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let bun = std::env::split_paths(&path).map(|directory| directory.join("bun")).find(|bun| bun.is_file());
    bun.expect("the fixture's scripts need Bun on the PATH").into_os_string().into_string().unwrap()
});

/// Bun with these arguments in the directory. It has no accounts and ends with the test.
fn bun(directory: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(&*BUN);
    command.args(args).current_dir(directory).env_remove("MILO_UI_ACCOUNTS").kill_on_drop(true);
    command
}

async fn exit_code(mut command: Command) -> i32 {
    command.status().await.unwrap().code().unwrap()
}

fn write(directory: &Path, name: &str, content: &str) {
    let path = directory.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// A loopback port nothing listens on right now.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// A workspace with the web app and its seed.
fn workspace(is_candidate: bool, port: u16) -> TempDir {
    let directory = TempDir::new().unwrap();
    write(directory.path(), "app/server.mjs", &web_app(is_candidate, port));
    write(directory.path(), "scripts/seed.mjs", &seed(port));
    directory
}

/// The same after the project's `afterCreate` hook.
fn prepared_workspace(is_candidate: bool, port: u16) -> TempDir {
    let directory = workspace(is_candidate, port);
    write(directory.path(), ".prepared", "ok\n");
    directory
}

#[test]
fn the_commands_of_the_task_look_for_the_private_file_and_the_provider() {
    let files = repository(r#"/tmp/it's "here""#, "http://127.0.0.1:4321");
    let content = |name: &str| &files.iter().find(|(path, _)| *path == name).unwrap().1;
    for command in ["command.mjs", "check.mjs", "review.mjs"] {
        let script = content(command);
        assert!(script.contains(r#"fs.existsSync("/tmp/it's \"here\"")"#), "{command}: {script}");
        assert!(script.contains("fetch('http://127.0.0.1:4321'"), "{command}: {script}");
        assert!(script.contains(&format!(".version,\"{TOOL_VERSION}\"")), "{command}: {script}");
    }
}

#[tokio::test]
async fn the_ui_lanes_probe_writer_writes_a_probe_and_an_accepted_ui_test() {
    let directory = TempDir::new().unwrap();
    let root = directory.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::create_dir(root.join(".codex")).unwrap();
    write(root, "PLAN.json", "{}");
    // The writer reads the evaluator's workspace, which here is the directory.
    let script = ui_probe_writer().replace("'/workspace", &format!("'{}", root.display()));
    let output = bun(root, &["-e", &script]).output().await.unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, PROBES_WRITTEN.as_bytes());

    let (scenarios, accounts) = (["answer-after".to_owned()], [UI_ACCOUNT.to_owned()]);
    let scope = UiTestScope { scenarios: &scenarios, accounts: &accounts, login: true };
    let written = read_ui_tests(root, scope, &[UI_PROBE_FILE.to_owned()]);
    let expected: UiTest = jsjson::from_value(ui_test().into()).unwrap();
    assert_eq!((written.tests, written.refused.len()), (vec![expected], 0));

    // Only the candidate's app passes the probe.
    for (is_candidate, code) in [(false, 1), (true, 0)] {
        write(root, "app/server.mjs", &web_app(is_candidate, UI_PORT));
        assert_eq!(exit_code(bun(root, &[UI_PROBE_FILE])).await, code, "the candidate: {is_candidate}");
    }
}

#[tokio::test]
async fn a_probe_writer_that_sees_more_than_the_plan_writes_nothing() {
    for (seen, code) in [("answer.txt", 3), (".codex/config.toml", 4)] {
        let directory = TempDir::new().unwrap();
        let root = directory.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        write(root, "PLAN.json", "{}");
        write(root, seen, "before");
        let script = ui_probe_writer().replace("'/workspace", &format!("'{}", root.display()));
        assert_eq!(exit_code(bun(root, &["-e", &script])).await, code, "{seen}");
        assert!(!root.join(".milo-evaluation").exists());
    }
}

#[tokio::test]
async fn the_app_starts_only_prepared_and_without_the_accounts() {
    let unprepared = workspace(false, free_port());
    assert_eq!(exit_code(bun(unprepared.path(), &["app/server.mjs"])).await, 1);
    let prepared = prepared_workspace(false, free_port());
    let mut given = bun(prepared.path(), &["app/server.mjs"]);
    given.env("MILO_UI_ACCOUNTS", "[]");
    assert_eq!(exit_code(given).await, 3);
}

#[tokio::test]
async fn the_seed_needs_the_app_which_then_signs_the_seeded_account_in() {
    let account = UiAccountValue {
        name: UI_ACCOUNT.to_owned(),
        username: UI_USERNAME.to_owned(),
        password: UI_PASSWORD.to_owned(),
    };
    let accounts = accounts_json(&[account]);
    for is_candidate in [false, true] {
        let port = free_port();
        let directory = prepared_workspace(is_candidate, port);
        let seeding = || {
            let mut seeding = bun(directory.path(), &["scripts/seed.mjs"]);
            seeding.env("MILO_UI_ACCOUNTS", &accounts);
            seeding
        };
        assert_ne!(exit_code(seeding()).await, 0, "the seed passed before the app answered");
        let _app = bun(directory.path(), &["app/server.mjs"]).spawn().unwrap();
        let site =
            Site { url: format!("http://127.0.0.1:{port}"), client: HttpClient::new(httpc::Options::default()) };

        let form = site.first_page("/login").await;
        for part in [
            "<label for=u>Email</label><input id=u name=u>",
            "<label for=p>Password</label><input id=p name=p type=password>",
            "<button>Sign in</button>",
        ] {
            assert!(form.contains(part), "{part}: {form}");
        }
        let seeded = seeding().output().await.unwrap();
        assert!(seeded.status.success(), "{seeded:?}");
        assert!(String::from_utf8(seeded.stdout).unwrap().contains(UI_PASSWORD));

        assert_eq!(site.sign_in("other").await, ("/login".to_owned(), None));
        let (route, session) = site.sign_in(UI_PASSWORD).await;
        assert_eq!(route, "/dashboard");
        assert_eq!(site.dashboard(None).await.0, StatusCode::SEE_OTHER);
        let (status, page) = site.dashboard(session.as_deref()).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains(&format!("<h1>Welcome, {UI_USERNAME}</h1>")), "{page}");
        assert_eq!(page.contains("New order"), is_candidate, "{page}");
    }
}

/// The running app as a browser without its own redirects sees it.
struct Site {
    url: String,
    client: HttpClient,
}

impl Site {
    async fn send(&self, request: http::request::Builder, body: String) -> Option<Response<Body>> {
        self.client.send(request.body(Bytes::from(body)).unwrap()).await.ok()
    }

    /// The page of the route once the app answers.
    async fn first_page(&self, route: &str) -> String {
        for _ in 0..200 {
            if let Some(answer) = self.send(Request::get(format!("{}{route}", self.url)), String::new()).await {
                return text(answer).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the app never answered");
    }

    /// Where the sign-in with the password leads, and the session it starts.
    async fn sign_in(&self, password: &str) -> (String, Option<String>) {
        let form = format!("u={}&p={password}", UI_USERNAME.replace('@', "%40"));
        let request =
            Request::post(format!("{}/login", self.url)).header(CONTENT_TYPE, "application/x-www-form-urlencoded");
        let answer = self.send(request, form).await.unwrap();
        assert_eq!(answer.status(), StatusCode::SEE_OTHER);
        let header =
            |name| answer.headers().get(name).map(|value: &HeaderValue| value.to_str().unwrap().to_owned());
        let session = header(SET_COOKIE).map(|cookie| cookie.split(';').next().unwrap().to_owned());
        (header(LOCATION).unwrap(), session)
    }

    async fn dashboard(&self, session: Option<&str>) -> (StatusCode, String) {
        let mut request = Request::get(format!("{}/dashboard", self.url));
        if let Some(session) = session {
            request = request.header(COOKIE, session);
        }
        let answer = self.send(request, String::new()).await.unwrap();
        (answer.status(), text(answer).await)
    }
}

async fn text(answer: Response<Body>) -> String {
    String::from_utf8(answer.into_body().read_all(1 << 20).await.unwrap().to_vec()).unwrap()
}
