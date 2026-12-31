//! What a tool's call and its answer say about the work: the files a patch changes and how a command exited.

use cruntime::{ModelMessagePartFile, ModelMessagePartFileChange};
use jsjson::Value;

use crate::messages::length;
use crate::record::{CHANGED_FILES_MAX, PATH_MAX};

/// The most lines of a text answer read for its exit code; the header ends at its `Output:` line, and nothing after it,
/// the command's own output, is read.
const HEADER_LINES: usize = 8;

/// The exit code a tool's answer reports: the `metadata.exit_code` (or `exit_code`) of a structured answer, or the exit
/// code line of a text answer's header. `output` is the answer as text.
pub(crate) fn exit_code(raw: &Value, output: &str) -> Option<i64> {
    let parsed = structured_text(raw);
    if let Some(answer) = parsed.as_ref().unwrap_or(raw).as_object() {
        let codes = [answer.member("metadata").member("exit_code"), answer.member("exit_code")];
        return codes.into_iter().find_map(integer);
    }
    output
        .split('\n')
        .take(HEADER_LINES)
        .map(|line| line.trim_end_matches('\r'))
        .take_while(|line| *line != "Output:")
        .find_map(reported_code)
}

/// The value a text answer states when it is JSON of an object.
fn structured_text(raw: &Value) -> Option<Value> {
    let text = raw.as_js()?.well_formed();
    if text.trim_start_matches([' ', '\t', '\r', '\n']).starts_with('{') { jsjson::parse(&text).ok() } else { None }
}

/// A number that is an exit code: an integer within 32 bits, signed or not.
fn integer(value: &Value) -> Option<i64> {
    let number = value.as_number()?;
    let fits = number.trunc() == number && (f64::from(i32::MIN)..=f64::from(u32::MAX)).contains(&number);
    fits.then_some(number as i64)
}

/// The exit code a header line reports, as Codex writes it in front of a command's output.
fn reported_code(line: &str) -> Option<i64> {
    let code = line.strip_prefix("Exit code: ").or_else(|| line.strip_prefix("Process exited with code "))?;
    let digits = code.strip_prefix('-').unwrap_or(code);
    if !(1..=10).contains(&digits.len()) || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    code.parse().ok().filter(|code| (i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(code))
}

/// The files a tool call changes, and how many more than those it lists.
#[derive(Default)]
pub(crate) struct Changed {
    pub listed: Vec<ModelMessagePartFile>,
    pub omitted: i64,
}

const BEGIN_PATCH: &str = "*** Begin Patch";
const END_PATCH: &str = "*** End Patch";

/// The files a tool call's patch changes, within [`CHANGED_FILES_MAX`] listed files of at most [`PATH_MAX`]. A patch is
/// the `apply_patch` envelope, which a call of the apply_patch tool or a shell command carries in its arguments; a call
/// without one, or whose patch cannot be read, changes none. `arguments` is `raw` as text.
pub(crate) fn changed_files(raw: &Value, arguments: &str) -> Changed {
    if !arguments.contains(BEGIN_PATCH) {
        return Changed::default();
    }
    if let Some(files) = read_patch(arguments) {
        return bounded(files);
    }
    let parsed = raw.as_js().and_then(|text| jsjson::parse(text).ok());
    let mut texts = Vec::new();
    collect_texts(parsed.as_ref().unwrap_or(raw), &mut texts);
    texts.iter().find_map(|text| read_patch(text)).map(bounded).unwrap_or_default()
}

/// Adds the strings a JSON value holds, in order.
fn collect_texts(value: &Value, texts: &mut Vec<String>) {
    match value {
        Value::String(text) => texts.push(text.well_formed().into_owned()),
        Value::Array(items) => items.iter().for_each(|item| collect_texts(item, texts)),
        Value::Object(object) => object.values().for_each(|member| collect_texts(member, texts)),
        _ => {}
    }
}

fn bounded(files: Vec<ModelMessagePartFile>) -> Changed {
    let long = |path: &str| length(path) > PATH_MAX as i64;
    let mut changed = Changed::default();
    for file in files {
        if changed.listed.len() == CHANGED_FILES_MAX
            || long(&file.path)
            || file.moved_to.as_deref().is_some_and(long)
        {
            changed.omitted += 1;
        } else {
            changed.listed.push(file);
        }
    }
    changed
}

/// Reads the files a patch envelope changes and the lines it adds to and removes from each: from `*** Begin Patch` to
/// `*** End Patch`, `*** Add File:` followed by added lines, `*** Delete File:`, and `*** Update File:` with an optional
/// `*** Move to:` and hunks of `@@` headers, context, removed and added lines. None for anything else.
fn read_patch(text: &str) -> Option<Vec<ModelMessagePartFile>> {
    let (_, body) = text.split_once(BEGIN_PATCH)?;
    let (body, _) = body.split_once(END_PATCH)?;
    let body = body.replace("\r\n", "\n");
    let mut lines: Vec<&str> = body.split('\n').collect();
    // The rest of the begin line is blank, and the text before the end marker on its line, which is another one.
    if !lines.pop()?.trim().is_empty() || !lines.first()?.trim().is_empty() {
        return None;
    }
    let mut files: Vec<ModelMessagePartFile> = Vec::new();
    let mut in_hunks = false;
    for line in &lines[1..] {
        if let Some((change, path)) = file_header(line) {
            if path.is_empty() {
                return None;
            }
            files.push(ModelMessagePartFile { path: path.to_owned(), ..ModelMessagePartFile::new(change) });
            in_hunks = false;
            continue;
        }
        let Some(file) = files.last_mut() else {
            if line.trim().is_empty() {
                continue;
            }
            return None;
        };
        if let Some(target) = line.strip_prefix("*** Move to:").map(str::trim) {
            let update = file.change == ModelMessagePartFileChange::Update;
            if !update || file.moved_to.is_some() || in_hunks || target.is_empty() {
                return None;
            }
            file.moved_to = Some(target.to_owned());
            continue;
        }
        match file.change {
            ModelMessagePartFileChange::Delete if line.trim().is_empty() => {}
            ModelMessagePartFileChange::Add if line.starts_with('+') => file.added += 1,
            ModelMessagePartFileChange::Update => {
                match line.as_bytes().first() {
                    None | Some(b' ') => {}
                    Some(b'-') => file.removed += 1,
                    Some(b'+') => file.added += 1,
                    _ if line.starts_with("@@") || *line == "*** End of File" => {}
                    _ => return None,
                }
                in_hunks = true;
            }
            _ => return None,
        }
    }
    (!files.is_empty()).then_some(files)
}

/// The change a line announces and the path of its file.
fn file_header(line: &str) -> Option<(ModelMessagePartFileChange, &str)> {
    use ModelMessagePartFileChange::{Add, Delete, Update};
    [("*** Add File:", Add), ("*** Delete File:", Delete), ("*** Update File:", Update)]
        .into_iter()
        .find_map(|(marker, change)| Some((change, line.strip_prefix(marker)?.trim())))
}
