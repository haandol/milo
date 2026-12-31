//! A component's environment, and what development keeps in files.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base::Result;
use domain::Code;

/// The variables a component is configured with. Some are secrets, so they are never printed.
#[derive(Clone, Default)]
pub struct Environment {
    variables: HashMap<String, String>,
}

impl Environment {
    /// The variables of this process.
    pub fn of_process() -> Environment {
        let text = |value: std::ffi::OsString| value.to_string_lossy().into_owned();
        std::env::vars_os().map(|(name, value)| (text(name), text(value))).collect()
    }

    /// The variable's value; None when it is not set.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.variables.get(name).map(String::as_str)
    }

    /// The variable's value, or `fallback` when it is not set. A variable that is set and empty is empty.
    pub fn or<'a>(&'a self, name: &str, fallback: &'a str) -> &'a str {
        self.get(name).unwrap_or(fallback)
    }
}

impl<N: Into<String>, V: Into<String>> FromIterator<(N, V)> for Environment {
    fn from_iter<I: IntoIterator<Item = (N, V)>>(variables: I) -> Environment {
        let variables = variables.into_iter().map(|(name, value)| (name.into(), value.into())).collect();
        Environment { variables }
    }
}

/// The nearest directory up from the working directory that holds the server's workspace, where the development data
/// directory lives; the working directory when there is none.
pub fn repository_root() -> PathBuf {
    let directory = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let root = directory.ancestors().find(|candidate| candidate.join("server/Cargo.toml").exists());
    root.unwrap_or(&directory).to_owned()
}

/// A secret of a development installation: the variable, the file that the variable with `_FILE` names, or the data
/// directory's file `filename`. A missing or blank one is `not_ready`.
pub fn local_secret(
    environment: &Environment,
    name: &str,
    filename: &str,
    data_directory: &Path,
) -> Result<String> {
    let stated = |value: &str| Some(value.trim().to_owned()).filter(|value| !value.is_empty());
    if let Some(secret) = environment.get(name).and_then(stated) {
        return Ok(secret);
    }
    let file =
        environment.get(&format!("{name}_FILE")).map_or_else(|| data_directory.join(filename), PathBuf::from);
    let content = std::fs::read_to_string(file).unwrap_or_default();
    Ok(stated(&content).ok_or(Code::NotReady)?)
}
