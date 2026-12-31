//! Reads the recorded behaviour the unit tests replay.

use std::collections::HashMap;

use cruntime::{FactoryDefinition, RuntimeSnapshot, RuntimeSnapshotFile};
use jsjson::Value;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::check_changes::Readers;

pub fn read<T: DeserializeOwned>(recording: &str) -> T {
    jsjson::decode(recording.as_bytes()).unwrap()
}

/// What the YAML and factory definition parsers made of the texts a recording parses.
#[derive(Deserialize)]
pub struct Parses {
    yaml: HashMap<String, ParsedYaml>,
    definitions: HashMap<String, Option<ParsedDefinition>>,
}

#[derive(Deserialize)]
struct ParsedYaml {
    ok: bool,
    #[serde(default)]
    value: Value,
}

#[derive(Deserialize)]
struct ParsedDefinition {
    definition: FactoryDefinition,
}

impl Parses {
    /// Runs with readers that answer the recorded parses; any other text fails the test.
    pub fn with_readers<R>(&self, run: impl FnOnce(Readers<'_>) -> R) -> R {
        let yaml = |text: &str| {
            let parsed = self.yaml.get(text).unwrap_or_else(|| panic!("no recorded YAML parse of {text:?}"));
            parsed.ok.then(|| parsed.value.clone())
        };
        let definition = |text: &str| {
            let parsed = self.definitions.get(text);
            let parsed = parsed.unwrap_or_else(|| panic!("no recorded definition parse of {text:?}"));
            parsed.as_ref().map(|parsed| parsed.definition.clone())
        };
        run(Readers { yaml: &yaml, definition: &definition })
    }
}

/// A complete snapshot with empty text files at the paths.
pub fn snapshot_of_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> RuntimeSnapshot {
    let file = |path: &str| RuntimeSnapshotFile {
        path: path.to_owned(),
        ..RuntimeSnapshotFile::new(cruntime::EEncoding::Utf8, cruntime::RuntimeSnapshotFileKind::Text)
    };
    RuntimeSnapshot { complete: true, files: paths.into_iter().map(file).collect(), ..Default::default() }
}
