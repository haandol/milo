//! The native gate of the runtime image: the real pinned CLI and kernel namespaces, never stand-ins for a missing
//! isolation.

#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::path::Path;

use cruntime::CODEX_VERSION;
use ctx::Ctx;
use rt_sandbox::sandbox::{CodexModel, FailedStep, Options, Sandbox, Tools, codex_installation_roots};

use crate::{SECOND, below, bin_path, directory};

#[tokio::test]
#[ignore = "it runs in the runtime image with MILO_NATIVE_CODEX_EXECUTABLE naming the pinned Codex"]
async fn the_pinned_cli_accepts_the_configuration_and_the_real_probe_passes() {
    let codex =
        std::env::var("MILO_NATIVE_CODEX_EXECUTABLE").expect("MILO_NATIVE_CODEX_EXECUTABLE names the Codex");
    let tools = std::env::var("MILO_NATIVE_TOOLS_ROOT").unwrap_or("/opt/milo/tools".to_owned());
    let root = directory();
    let options = Options {
        runtime_read_roots: codex_installation_roots(&codex).unwrap(),
        codex_executable: codex,
        adr_writer_path: Path::new(&tools).join("adr-writer"),
        ontology_writer_path: Path::new(&tools).join("ontology-writer"),
        work_root: Some(root.path().join("tasks")),
        ..Options::default()
    };
    // The configuration is also accepted on hosts that deny native namespaces.
    let home = below(root.path(), "configuration");
    let temporary = below(root.path(), "configuration-temp");
    let variables = [("CODEX_HOME", &home), ("TMPDIR", &temporary)];
    let env: BTreeMap<_, _> =
        variables.map(|(name, path)| (name.to_owned(), path.to_str().unwrap().to_owned())).into();
    let tools = Tools { source: temporary, path: vec![bin_path("python", "3.13.1")] };
    for tools in [None, Some(&tools)] {
        let mut args = options.codex_configuration(false, CodexModel::PROBE, tools);
        args.extend(["features".to_owned(), "list".to_owned()]);
        let limits = rt_process::Options {
            timeout: 10 * SECOND,
            max_output_bytes: Some(64 * 1024),
            env: env.clone(),
            ..rt_process::Options::default()
        };
        let result = rt_process::run(&Ctx::background(), &options.codex_executable, args, limits).await.unwrap();
        assert!(result.terminated && result.code == Some(0), "with tools: {}: {result:?}", tools.is_some());
    }
    let readiness = match Sandbox::new(options).probe(&Ctx::background()).await {
        Ok(readiness) => readiness,
        Err(error) => panic!("the probe did not pass: {error} at {:?}", error.find::<FailedStep>()),
    };
    assert!(readiness.runtime && !readiness.model_configured, "{readiness:?}");
    assert_eq!(readiness.codex.as_deref(), Some(CODEX_VERSION));
}
