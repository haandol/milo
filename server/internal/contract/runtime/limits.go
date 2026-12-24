package runtime

// InputMaxBytes bounds a runtime input and the files a start point or a workspace tree may hold together.
const InputMaxBytes = 64 * 1024 * 1024

// OutputMaxBytes bounds a runtime output.
const OutputMaxBytes = 64 * 1024 * 1024

// CodexVersion is what the runtime's pinned Codex CLI reports for `--version`.
const CodexVersion = "codex-cli 0.177.1"

// ToolVersion is the runtime's pinned release of the adr-writer and ontology-writer plugins.
const ToolVersion = "0.18.10"

// PreviewMaxBytes bounds one captured preview screen.
const PreviewMaxBytes = 1_000_000

// The UI test lane's bounds: tests per evaluation, steps and screenshot steps per test, the declared login's
// steps before a test that names an account, captures one evaluation returns, and the base64 length of the
// largest kept capture (PreviewMaxBytes encoded).
const (
	UITestsMax        = 5
	UITestStepsMax    = 30
	UITestShotsMax    = 3
	UILoginStepsMax   = 5
	UIScreensMax      = 16
	UIScreenBase64Max = (PreviewMaxBytes + 2) / 3 * 4
)
