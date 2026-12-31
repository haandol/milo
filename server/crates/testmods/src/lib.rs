//! The modules of a test program, taken from its directory instead of a list kept by hand.

use proc_macro::TokenStream;
use std::path::Path;
use std::{env, fs};

/// Declares every module that a directory of the crate holds, in the order of their names, for the root of a test
/// program: each `.rs` file, and each directory with a `mod.rs`.
///
/// ```ignore
/// testmods::dir!("tests/it");
/// ```
///
/// The root itself is left out. A file for one system says so on its own, with `#![cfg(target_os = "linux")]`.
///
/// The compiler does not watch the directory, so a file that is added alone compiles nothing anew. The macro therefore
/// declares a test, too, that fails when the directory holds a module this program was compiled without.
/// `bun run server:verify` compiles such a program again (`renewTimes` in scripts/cloud/build-server.mjs).
#[proc_macro]
pub fn dir(input: TokenStream) -> TokenStream {
    let written = input.to_string();
    let declared = match written.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) {
        Some(directory) => modules(directory).map(|names| declarations(directory, &names)),
        None => Err("name one directory of the crate, as a string".to_owned()),
    };
    declared.unwrap_or_else(|error| format!("compile_error!({error:?});")).parse().expect("these items are Rust")
}

/// The modules in the crate's `directory`, sorted.
fn modules(directory: &str) -> Result<Vec<String>, String> {
    let root = env::var_os("CARGO_MANIFEST_DIR").ok_or("cargo names the crate's directory")?;
    let entries =
        fs::read_dir(Path::new(&root).join(directory)).map_err(|error| format!("{directory}: {error}"))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("{directory}: {error}"))?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| format!("{directory}: {name:?} is not UTF-8"))?;
        if entry.path().join("mod.rs").is_file() {
            names.push(name.to_owned());
        } else {
            names.extend(name.strip_suffix(".rs").filter(|name| *name != "main").map(str::to_owned));
        }
    }
    names.sort_unstable();
    if names.is_empty() {
        return Err(format!("{directory} holds no module"));
    }
    Ok(names)
}

fn declarations(directory: &str, names: &[String]) -> String {
    let modules: String = names.iter().map(|name| format!("mod {name};\n")).collect();
    format!(
        r#"{modules}#[test]
#[allow(clippy::disallowed_methods, reason = "it reads the list of its own sources, also in a crate whose rules do no I/O")]
fn every_module_of_the_directory_is_in_this_program() {{
    let directory = ::std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join({directory:?});
    let compiled = {names:?};
    let missing: ::std::vec::Vec<_> = ::std::fs::read_dir(directory)
        .expect("the directory of this program")
        .filter_map(|entry| {{
            let entry = entry.expect("an entry");
            let file = entry.file_name().into_string().expect("a name in UTF-8");
            let name = if entry.path().join("mod.rs").is_file() {{ Some(&*file) }} else {{ file.strip_suffix(".rs") }};
            name.is_some_and(|name| name != "main" && !compiled.contains(&name)).then_some(file)
        }})
        .collect();
    assert!(
        missing.is_empty(),
        "{directory} holds {{missing:?}}, which this program was compiled without: \
         run `touch {directory}/main.rs` in the crate and the tests again"
    );
}}
"#
    )
}
