//! The gate itself: the configuration the image's tools accept, the probe of the isolation, and then the rounds.

use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use base::{Error, Result, err, system_now};
use cruntime::{CODEX_VERSION, RuntimeError};
use ctx::Ctx;
use futures::FutureExt;
use jsjson::{Object, Value, obj};
use rt_app::MODEL_CATALOG_FILE;
use rt_gateway::{Gateway, ResponsesKeyBackend, ResponsesKeyOptions};
use rt_process::ExitResult;
use rt_runner::{IMAGE_ONTOLOGY_VALIDATOR, Runner};
use rt_sandbox::languagetools::MISE_VERSION;
use rt_sandbox::sandbox::{
    CodexModel, Isolation, LANGUAGE_TOOLS_ROOT, MISE_EXECUTABLE, Options, Sandbox, Tools, codex_installation_roots,
    write_model_catalog,
};

use crate::descriptors::pass_descriptors;
use crate::expectation::{Unmet, ensure, expected, failure_code};
use crate::fixture;
use crate::provider::{KEY, Provider};
use crate::rounds::Rounds;
use crate::scripts::repository;
use crate::ui_lane::verify_ui_lane;

/// The directory below the gate's root that has the rounds' task roots.
const TASKS: &str = "tasks";

const FAILED: &str = "Native AgentCore validation failed; no simulated isolation was substituted.";

/// Runs the gate and answers whether it passed. With `expect_unavailable` it passes only when the actual isolation probe
/// fails as `tool_unavailable`.
///
/// It prints one JSON line of what it observed, or fixed lines on standard error when it failed: the step, and which
/// expectation did not hold or only the failure's runtime code. The temporary task root is kept only when a process's end
/// could not be confirmed.
pub async fn verify(ctx: &Ctx, expect_unavailable: bool) -> bool {
    let private = Permissions::from_mode(0o700);
    let made = tempfile::Builder::new().prefix("milo-native-validation-").permissions(private).tempdir();
    let Ok(root) = made else {
        eprintln!("{FAILED}");
        return false;
    };
    let mut steps = Steps::start("configuration");
    let gate = AssertUnwindSafe(run(ctx, root.path(), expect_unavailable, &mut steps)).catch_unwind();
    let observed = gate.await.unwrap_or_else(|_| Err(err!("the gate panicked")));
    let (is_passed, code) = match observed {
        Ok(Observed::Passed(report)) => {
            print(&report);
            (true, None)
        }
        Ok(Observed::Unavailable(code)) => {
            print(&obj! {
                "validation" => "native-agentcore-runtime",
                "status" => "unavailable",
                "error" => code.as_str(),
                "modelKeyReads" => 0,
                "reason" => "Actual bwrap/unshare and pinned Codex permission-profile probe did not pass.",
            });
            (expect_unavailable && code == RuntimeError::ToolUnavailable, Some(code))
        }
        Err(error) => {
            let code = failure_code(&error).unwrap_or(RuntimeError::InternalError);
            report_failure(&steps, &error, code);
            (false, Some(code))
        }
    };
    if code == Some(RuntimeError::OutcomeUnknown) {
        let _ = root.keep();
    }
    is_passed
}

/// What the gate observed when nothing contradicted it.
enum Observed {
    /// Every round passed, with the report of them.
    Passed(Object),
    /// The isolation probe did not pass, so no round ran and no model key was read.
    Unavailable(RuntimeError),
}

/// The report is the program's answer; nobody hears that it cannot be written.
fn print(report: &Object) {
    let _ = writeln!(std::io::stdout(), "{}", report.to_json());
}

fn report_failure(steps: &Steps, error: &Error, code: RuntimeError) {
    let cause = match error.find::<Unmet>() {
        Some(unmet) => format!("Failed expectation: {unmet}"),
        None => format!("Failure: {code}"),
    };
    eprintln!("{FAILED}\nStage: {} after {} ms\n{cause}", steps.name, steps.since.elapsed().as_millis());
}

/// The gate's steps by their fixed names: the one in progress, and how long each finished one took.
struct Steps {
    name: &'static str,
    since: Instant,
    finished: BTreeMap<&'static str, u64>,
}

impl Steps {
    fn start(name: &'static str) -> Steps {
        Steps { name, since: Instant::now(), finished: BTreeMap::new() }
    }

    /// Ends the step in progress and starts the named one.
    fn enter(&mut self, name: &'static str) {
        self.finished.insert(self.name, self.since.elapsed().as_millis() as u64);
        (self.name, self.since) = (name, Instant::now());
    }
}

async fn run(ctx: &Ctx, root: &Path, expect_unavailable: bool, steps: &mut Steps) -> Result<Observed> {
    let options = installed_tools(root)?;
    let model = fixture_model()?;
    let model_catalog = write_model_catalog(Path::new(MODEL_CATALOG_FILE), root, &model)?;
    ensure(model_catalog.is_some(), "The image's model catalog must know the fixture model.")?;
    // Outside the isolation the catalog's path does not exist, so this configuration names none.
    verify_configuration(ctx, root, &options).await?;
    let isolation = Arc::new(Sandbox::new(Options { model_catalog, ..options }));

    steps.enter("readiness probe");
    let readiness = match isolation.probe(ctx).await {
        Ok(readiness) => readiness,
        Err(error) => {
            return Ok(Observed::Unavailable(failure_code(&error).unwrap_or(RuntimeError::ToolUnavailable)));
        }
    };
    ensure(!expect_unavailable, "Native isolation is available; run the full gate instead of asserting failure.")?;
    ensure(readiness.codex.as_deref() == Some(CODEX_VERSION), "Readiness must report the pinned Codex.")?;

    // The fixture repository's commands run with Bun as well: the gate passes in an image whose Node.js is unusable, so
    // nothing of Milo needs it.
    let bun = isolation.options().bun_command(&[]).swap_remove(0);
    let provider = Provider::start(&bun).await;
    let key_reads = Arc::new(AtomicUsize::new(0));
    let counted = key_reads.clone();
    let backend = ResponsesKeyBackend::new(ResponsesKeyOptions {
        model: model.clone(),
        load_key: Arc::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
            Ok(KEY.to_owned())
        }),
        endpoint: Some(format!("{}/v1/", provider.url())),
        allow_local_test_urls: true,
    });
    let models = Gateway::start(ctx, &model, Arc::new(backend)).await?;
    let runner = Runner::new(rt_runner::Options {
        isolation: isolation.clone(),
        readiness: readiness.clone(),
        model,
        gateway_url: models.base_url().to_owned(),
        network: None,
        workspace_cache: None,
        verification_check_timeout: None,
        ontology_validator: Some(IMAGE_ONTOLOGY_VALIDATOR.into()),
    });
    let rounds = Rounds { ctx, runner, provider: &provider };
    let seen = run_rounds(&rounds, &*isolation, root, &bun, steps).await;
    models.close().await;
    let seen = seen?;

    let tool_calls = provider.tool_calls();
    ensure(tool_calls == 7, "Every command job must call the real command tool once.")?;
    ensure(provider.authorized() >= 2, "The gateway must authenticate the provider requests.")?;
    steps.enter("report");
    Ok(Observed::Passed(obj! {
        "validation" => "native-cli-with-local-provider",
        "status" => "passed",
        "codex" => Value::or_null(readiness.codex),
        "adrWriter" => Value::or_null(readiness.adr_writer),
        "ontologyWriter" => Value::or_null(readiness.ontology_writer),
        "modelKeyReads" => key_reads.load(Ordering::Relaxed),
        "toolCalls" => tool_calls,
        "cancellationMs" => seen.cancellation.as_nanos().div_ceil(1_000_000) as u64,
        "stageMs" => steps.finished.iter().map(|(name, took)| (*name, *took)).collect::<Object>(),
        "independentChecks" => "passed",
        "appServer" => "readiness started codex app-server in the isolation; the modifying round ran one thread turn",
        "workflowHandoff" => "native-write -> native-check passed in one frozen iteration",
        "ontologyCheck" => "the image's validator accepted a sound candidate and refused one that contradicts its model",
        "readOnlyReview" => "actual review command denied writes and returned a public candidate",
        "businessVerification" => "native read-only plan; probes written from the plan alone and run on the base and the candidate; read-only judge",
        "extraDescriptors" => seen.descriptors,
        "uiTestLane" => seen.ui_lane,
    }))
}

/// What the rounds show beyond that they passed.
struct Seen {
    descriptors: String,
    ui_lane: Object,
    cancellation: Duration,
}

/// Runs the rounds one after another, as the later ones work on what the earlier ones answered.
async fn run_rounds(
    rounds: &Rounds<'_>,
    isolation: &dyn Isolation,
    root: &Path,
    bun: &str,
    steps: &mut Steps,
) -> Result<Seen> {
    let private_file = root.join("signed-grant-private");
    std::fs::write(&private_file, "private-grant-marker")?;
    let now = system_now();
    let files = repository(&private_file.display().to_string(), rounds.provider.url());
    let change = fixture::change(now, bun, &files);

    steps.enter("modifying round");
    let completed = rounds.modify(&change).await?;

    steps.enter("staged workflow round");
    rounds.run_staged_workflow(&change).await?;

    steps.enter("business verification round");
    let analysis = fixture::analysis();
    cruntime::check("candidate", &obj! { "kind" => "analysis", "analysis" => &analysis }.into())?;
    let business = fixture::business(&change, &analysis);
    let built = rounds.build(&business).await?;

    steps.enter("planning round");
    let plan = rounds.plan(&business).await?;

    steps.enter("evaluation round");
    let evaluation = fixture::evaluation(&business, &plan, &built, now)?;
    let assessed = rounds.evaluate(&evaluation).await?;

    steps.enter("judged round");
    rounds.evaluate_again(&evaluation, &assessed).await?;

    let tasks = root.join(TASKS);
    steps.enter("extra descriptors");
    let descriptors = pass_descriptors(rounds.ctx, isolation, &tasks).await?;

    steps.enter("UI lane round");
    let ui_lane = verify_ui_lane(rounds, &fixture::ui_evaluation(&evaluation, bun)).await?;

    steps.enter("review round");
    rounds.review(&change, &completed).await?;

    steps.enter("ontology rounds");
    rounds.prepare_ontology(&change).await?;

    steps.enter("cancellation round");
    let cancellation = rounds.cancel(&change, &tasks).await?;
    Ok(Seen { descriptors, ui_lane, cancellation })
}

/// The image's own tools, with the rounds' task roots below `root`.
fn installed_tools(root: &Path) -> Result<Options> {
    let codex = expected(installed_codex(), "Pinned Codex must already be installed in the runtime image.")?;
    let tools = std::env::var_os("MILO_NATIVE_TOOLS_ROOT").unwrap_or_else(|| "/opt/milo/tools".into());
    Ok(Options {
        // The path stays as found, a link in the image, as the runtime gives its isolation that same path.
        runtime_read_roots: codex_installation_roots(&codex)?,
        codex_executable: codex,
        adr_writer_path: Path::new(&tools).join("adr-writer"),
        ontology_writer_path: Path::new(&tools).join("ontology-writer"),
        work_root: Some(root.join(TASKS)),
        ..Options::default()
    })
}

/// The named Codex or the first one on the PATH; None when nothing is installed.
fn installed_codex() -> Option<String> {
    let named = std::env::var("MILO_NATIVE_CODEX_EXECUTABLE").ok().filter(|named| !named.is_empty());
    named.or_else(|| {
        let path = std::env::var_os("PATH")?;
        let codex =
            std::env::split_paths(&path).map(|directory| directory.join("codex")).find(|codex| codex.exists());
        codex?.into_os_string().into_string().ok()
    })
}

/// An inference profile of the first model the image's Codex bundles, so the gate runs with an entry of the real catalog,
/// as an installation does.
fn fixture_model() -> Result<String> {
    let catalog: Object = jsjson::decode(&std::fs::read(MODEL_CATALOG_FILE)?)?;
    let models = catalog.array("models").unwrap_or_default();
    let first = expected(
        models.first().and_then(Value::as_object),
        "The image must carry the pinned Codex's model catalog.",
    )?;
    Ok(format!("native.openai.{}", first.text("slug")))
}

/// Verifies what does not need the isolation, also on a host that denies native namespaces: the pinned Codex accepts the
/// runtime's configuration, and the pinned mise and the sandbox helper are executable.
async fn verify_configuration(ctx: &Ctx, root: &Path, options: &Options) -> Result<()> {
    let home = root.join("configuration");
    let temporary = root.join("configuration-temp");
    std::fs::create_dir(&home)?;
    std::fs::create_dir(&temporary)?;
    // Installed language tools add a read grant and PATH entries.
    let tools = Tools {
        source: temporary.clone(),
        path: vec![format!("{LANGUAGE_TOOLS_ROOT}/installs/python/3.13.1/bin")],
    };
    let variables = [("CODEX_HOME", &home), ("TMPDIR", &temporary)];
    for (tools, expectation) in [
        (None, "Pinned Codex must accept the provider and permission configuration."),
        (Some(&tools), "Pinned Codex must accept the language tools configuration."),
    ] {
        let mut args = options.codex_configuration(false, CodexModel::PROBE, tools);
        args.extend(["features".to_owned(), "list".to_owned()]);
        let codex = run_native(ctx, &options.codex_executable, args, &variables).await?;
        ensure(codex.terminated, "Pinned Codex configuration check must terminate.")?;
        ensure(codex.code == Some(0), expectation)?;
    }
    let variables = [("HOME", &home), ("MISE_OFFLINE", &"1".into()), ("MISE_CACHE_DIR", &temporary)];
    let mise = run_native(ctx, MISE_EXECUTABLE, vec!["--version".to_owned()], &variables).await?;
    ensure(mise.code == Some(0), "The pinned mise must be executable at its absolute path.")?;
    ensure(mise.stdout.contains(MISE_VERSION), "The image must carry the pinned mise release.")?;
    let helper = run_native(ctx, "codex-linux-sandbox", vec!["--help".to_owned()], &[]).await?;
    ensure(helper.terminated, "Pinned Codex sandbox helper must terminate.")?;
    ensure(helper.code == Some(0), "The native sandbox helper must be executable on the fixed PATH.")?;
    ensure(helper.stdout.contains("Usage: codex-linux-sandbox"), "The sandbox helper must print its usage.")
}

/// Runs a tool of the image outside the isolation.
async fn run_native(ctx: &Ctx, command: &str, args: Vec<String>, env: &[(&str, &PathBuf)]) -> Result<ExitResult> {
    let env = env.iter().map(|(name, value)| (name.to_string(), value.display().to_string())).collect();
    let options = rt_process::Options {
        timeout: Duration::from_secs(10),
        max_output_bytes: Some(64 * 1024),
        env,
        ..rt_process::Options::default()
    };
    rt_process::run(ctx, command, args, options).await
}
