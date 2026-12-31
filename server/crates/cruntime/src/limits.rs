/// Bounds a runtime input and the files a start point or a workspace tree may hold together.
pub const INPUT_MAX_BYTES: usize = 64 * 1024 * 1024;

/// Bounds a runtime output.
pub const OUTPUT_MAX_BYTES: usize = 64 * 1024 * 1024;

/// What the runtime's pinned Codex CLI reports for `--version`.
pub const CODEX_VERSION: &str = "codex-cli 0.177.1";

/// The runtime's pinned release of the adr-writer and ontology-writer plugins.
pub const TOOL_VERSION: &str = "0.18.10";

/// Bounds one captured preview screen.
pub const PREVIEW_MAX_BYTES: usize = 1_000_000;

/// Tests per evaluation of the UI test lane.
pub const UI_TESTS_MAX: usize = 5;

/// Steps per UI test.
pub const UI_TEST_STEPS_MAX: usize = 30;

/// Screenshot steps per UI test.
pub const UI_TEST_SHOTS_MAX: usize = 3;

/// The declared login's steps before a UI test that names an account.
pub const UI_LOGIN_STEPS_MAX: usize = 5;

/// Captures one evaluation returns.
pub const UI_SCREENS_MAX: usize = 16;

/// The base64 length of the largest kept capture ([`PREVIEW_MAX_BYTES`] encoded).
pub const UI_SCREEN_BASE64_MAX: usize = PREVIEW_MAX_BYTES.div_ceil(3) * 4;
