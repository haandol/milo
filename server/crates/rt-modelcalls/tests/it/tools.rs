use std::sync::Arc;

use cruntime::{ModelMessagePart, ModelMessagePartFile, ModelMessagePartFileChange, Nullable, Type};
use jsjson::{Object, Value, arr, obj};
use rt_modelcalls::{CHANGED_FILES_MAX, PATH_MAX, Recorder};

use crate::{SECRET, answer, assert_absent, assert_valid, completed, request, said};

/// An apply_patch envelope that adds a file, updates and moves another and deletes a third.
const PATCH: &str = "*** Begin Patch
*** Add File: src/new.ts
+export const token = 'fixture-source-secret'
+export const answer = 42
*** Update File: src/old.ts
*** Move to: src/renamed.ts
@@ export function greet() {
 const name = 'world'
-return 'hello ' + name
+return `hello ${name}`
+// generated comment

*** End of File
*** Delete File: src/gone.ts
*** End Patch
";

/// Records a call whose response makes the tool call, and one whose request answers it: the parts of both.
fn tool_call(call: Object, output: Value) -> (ModelMessagePart, ModelMessagePart) {
    let recorder = Arc::new(Recorder::default());
    let user = said("user", "Fix it.");
    answer(&recorder, request(vec![user.clone()]), completed(vec![call.clone().into()], 1, 1), true);
    let kind = call.text("type") + "_output";
    let answered = obj! { "type" => kind, "call_id" => call.member("call_id"), "output" => output };
    answer(&recorder, request(vec![user, call.into(), answered.into()]), completed(vec![], 1, 1), true);
    let calls = recorder.calls();
    assert_valid(&calls);
    assert_absent(&calls, &[SECRET, "export", "hello", "generated", "FAIL", "expected 42"]);
    (calls[0].output[0].parts[0].clone(), calls[1].input[0].parts[0].clone())
}

fn custom_call(input: &str) -> Object {
    obj! { "type" => "custom_tool_call", "call_id" => "c1", "name" => "apply_patch", "input" => input }
}

fn function_call(name: &str, arguments: Object) -> Object {
    obj! { "type" => "function_call", "call_id" => "c1", "name" => name, "arguments" => arguments.to_json() }
}

fn file(path: &str, change: ModelMessagePartFileChange, added: i64, removed: i64) -> ModelMessagePartFile {
    ModelMessagePartFile { path: path.to_owned(), added, removed, ..ModelMessagePartFile::new(change) }
}

#[test]
fn records_the_files_a_patch_changes_and_never_its_lines() {
    use ModelMessagePartFileChange::{Add, Delete, Update};
    let moved =
        ModelMessagePartFile { moved_to: Some("src/renamed.ts".to_owned()), ..file("src/old.ts", Update, 2, 1) };
    let patched = vec![file("src/new.ts", Add, 2, 0), moved, file("src/gone.ts", Delete, 0, 0)];
    let heredoc = format!("apply_patch <<'EOF'\n{PATCH}EOF\n");
    let action = obj! { "type" => "exec", "command" => ["bash", "-lc", heredoc.as_str()] };
    for (name, call) in [
        ("apply_patch tool, freeform", custom_call(PATCH)),
        ("apply_patch tool, function", function_call("apply_patch", obj! { "input" => PATCH })),
        ("shell running apply_patch", function_call("shell", obj! { "command" => ["apply_patch", PATCH] })),
        ("shell with a heredoc", function_call("shell", obj! { "command" => ["bash", "-lc", heredoc.as_str()] })),
        (
            "local shell with a heredoc",
            obj! { "type" => "local_shell_call", "call_id" => "c1", "action" => action },
        ),
        ("patch with CRLF line ends", custom_call(&PATCH.replace('\n', "\r\n"))),
    ] {
        let (part, _) = tool_call(call, "Done!".into());
        assert_eq!(part.files.as_ref(), Some(&patched), "{name}");
        assert_eq!(part.omitted_files, None, "{name}");
        assert!(part.length > 0, "{name}");
    }
}

#[test]
fn a_patch_that_cannot_be_read_has_its_length_only() {
    for (name, input) in [
        ("no end", "*** Begin Patch\n*** Add File: a.txt\n+a\n"),
        ("unknown line", "*** Begin Patch\n*** Update File: a.txt\nnot a hunk line\n*** End Patch"),
        ("added line apart", "*** Begin Patch\n*** Add File: a.txt\n context\n*** End Patch"),
        ("no file", "*** Begin Patch\n*** End Patch"),
        ("one line", "*** Begin Patch *** End Patch"),
        ("empty path", "*** Begin Patch\n*** Add File: \n+a\n*** End Patch"),
        ("lines before", "*** Begin Patch\n+a\n*** Add File: a.txt\n*** End Patch"),
        ("move without", "*** Begin Patch\n*** Add File: a.txt\n*** Move to: b.txt\n*** End Patch"),
        ("not a patch", "echo hello"),
    ] {
        let (part, _) = tool_call(custom_call(input), "error".into());
        assert_eq!((part.files, part.omitted_files, part.length as usize), (None, None, input.len()), "{name}");
    }
}

#[test]
fn lists_at_most_the_bound_of_files_and_counts_the_rest_and_long_paths() {
    let long = "d/".repeat(PATH_MAX / 2) + "x.txt";
    let files: String =
        (0..CHANGED_FILES_MAX + 2).map(|index| format!("*** Add File: src/file-{index}.txt\n+line\n")).collect();
    let patch = format!("*** Begin Patch\n*** Add File: {long}\n+x\n{files}*** End Patch\n");
    let (part, _) = tool_call(custom_call(&patch), "Done!".into());
    let listed: Vec<_> = part.files.unwrap_or_default().into_iter().map(|file| file.path).collect();
    let expected: Vec<_> = (0..CHANGED_FILES_MAX).map(|index| format!("src/file-{index}.txt")).collect();
    assert_eq!(listed, expected);
    assert_eq!(part.omitted_files, Some(3));
}

#[test]
fn records_the_exit_code_a_tool_reports_and_never_its_output() {
    let shell = function_call("shell", obj! { "command" => ["npm", "test"] });
    let listed = arr![obj! { "type" => "input_text", "text" => "Exit code: 4\nOutput:\nFAIL" }];
    let cases: [(&str, Value, Option<i64>); 11] = [
        (
            "structured metadata",
            r#"{"output":"FAIL src/a.test.ts\nexpected 42","metadata":{"exit_code":1,"duration_seconds":0.5}}"#.into(),
            Some(1),
        ),
        ("exit code header", "Exit code: 2\nWall time: 0.4 seconds\nOutput:\nFAIL src/a.test.ts\n".into(), Some(2)),
        (
            "unified exec header",
            "Chunk ID: 9f\nWall time: 0.1 seconds\nProcess exited with code 127\nOriginal token count: 4\nOutput:\nFAIL: not found\n".into(),
            Some(127),
        ),
        ("negative exit code", "Exit code: -1\nOutput:\n".into(), Some(-1)),
        ("zero exit code", r#"{"output":"","metadata":{"exit_code":0}}"#.into(), Some(0)),
        (
            "still running",
            "Chunk ID: 9f\nWall time: 10 seconds\nProcess running with session ID 3\nOutput:\nFAIL\n".into(),
            None,
        ),
        ("code in the output", "Wall time: 0.1 seconds\nOutput:\nExit code: 3\nFAIL\n".into(), None),
        ("plain answer", "FAIL src/a.test.ts".into(), None),
        ("content list", listed, Some(4)),
        ("structured no code", r#"{"output":"FAIL\nExit code: 5"}"#.into(), None),
        ("no exit code", "Exit code: 99999999999\nExit code: 4294967296\nExit code: +1\n".into(), None),
    ];
    for (name, output, code) in cases {
        let (_, answered) = tool_call(shell.clone(), output);
        assert_eq!(answered.exit_code, code, "{name}");
        assert_eq!(answered.r#type, Type::ToolCallResponse, "{name}");
        assert_eq!(answered.id, Nullable::Value("c1".to_owned()), "{name}");
        assert!(answered.length > 0, "{name}");
    }
}
