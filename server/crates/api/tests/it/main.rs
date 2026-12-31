//! The program as it is started: a process of its own over a development installation.

testmods::dir!("tests/it");

const API: &str = env!("CARGO_BIN_EXE_api");
