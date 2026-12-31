//! The definition checker as a WebAssembly module the installation plugin calls like a function, so a push is judged by
//! the parser and the rules a merged definition is observed with. The module imports nothing: it can open no file and no
//! network connection, and its caller hands it the bytes of one definition file.
//!
//! One check is `reserve(size)`, which answers where in the module's memory to write the path and the content after it,
//! `check(path size, size, absent)`, which answers where the judgement's JSON starts, and `length()`, which gives its
//! size. A call that traps leaves the module's stack as it was at the trap, so its caller starts a new instance.
//!
//! The most deeply nested definition the parsers accept (1000 levels of YAML, 500 of the template) needs less than a
//! third of the 1 MiB stack the target gives a module.

mod exports;
#[cfg(test)]
mod judgement_tests;

use definition_check::check_definition;

/// The JSON of what the file named by the first `path_size` bytes of the input, whose content is the rest, is judged to
/// be. A file the commit does not have has no content and is `absent`; an empty file has none either and is judged.
fn judgement(input: &[u8], path_size: usize, absent: bool) -> String {
    let (path, content) = input.split_at(path_size);
    let check = check_definition(&String::from_utf8_lossy(path), (!absent).then_some(content));
    jsjson::encode(&check).expect("a check is strings and numbers")
}
