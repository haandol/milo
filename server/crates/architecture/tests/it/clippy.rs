//! What clippy refuses in the crates of the domain layers. A `clippy.toml` in a crate's directory replaces the one of the
//! workspace for that crate, so it repeats its entries; every domain crate has the same file.

use std::collections::BTreeSet;

/// The settings of a `clippy.toml`: each `(name, value)`, and one for each item of a list, which is a line of its own.
pub fn settings(text: &str) -> BTreeSet<(String, String)> {
    let mut found = BTreeSet::new();
    let mut list = None;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')) {
        match (&list, line.split_once(" = ")) {
            (Some(_), _) if line == "]" => list = None,
            (Some(name), _) => _ = found.insert((String::clone(name), line.trim_end_matches(',').to_owned())),
            (None, Some((name, "["))) => list = Some(name.to_owned()),
            (None, Some((name, value))) => _ = found.insert((name.to_owned(), value.to_owned())),
            (None, None) => panic!("neither a setting nor an item of a list: {line}"),
        }
    }
    found
}

/// What the domain crates' files, by crate, lack: a crate without the file, one whose file is not the `shared` one, and
/// the workspace's settings that the shared file does not repeat.
pub fn differences(workspace: &str, shared: &str, files: &[(&str, Option<String>)]) -> Vec<String> {
    let mut found: Vec<_> = files
        .iter()
        .filter_map(|(name, file)| match file {
            Some(text) if text == shared => None,
            Some(_) => Some(format!("{name} has another clippy.toml")),
            None => Some(format!("{name} has no clippy.toml")),
        })
        .collect();
    let repeated = settings(shared);
    let lost = settings(workspace).into_iter().filter(|setting| !repeated.contains(setting));
    found.extend(lost.map(|(name, value)| format!("the domain crates' clippy.toml lacks {name}: {value}")));
    found
}
