//! The programs are where a test looks for them. As a test of this package, it also makes a build of the whole
//! workspace's tests build them.

#[test]
fn every_program_is_found_where_a_test_looks_for_it() {
    for (name, built) in [
        ("codex-app-server", env!("CARGO_BIN_EXE_codex-app-server")),
        ("isolation-stand-in", env!("CARGO_BIN_EXE_isolation-stand-in")),
        ("launch-recorder", env!("CARGO_BIN_EXE_launch-recorder")),
        ("process-helper", env!("CARGO_BIN_EXE_process-helper")),
        ("worker-stand-in", env!("CARGO_BIN_EXE_worker-stand-in")),
    ] {
        assert_eq!(rt_testkit::program(name).canonicalize().unwrap(), std::fs::canonicalize(built).unwrap());
    }
}
