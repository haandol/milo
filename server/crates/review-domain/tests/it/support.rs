//! Reading recordings and building what the facts are read from.

use cruntime::{EEncoding, FactoryDefinition, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use cstore::{
    DevelopmentCheck, DiffFile, EChangeEncoding, Evidence, FileChange, FileKind, Ontology, RemotePull,
    RemotePullState, ReviewDefect, SimilarLocation, TierFacts, TierFactsBehaviors, TierRubric, WorkScope,
};
use jsjson::{JsStr, Object, Value, obj};
use review_domain::{FactInput, Readers, review_facts};
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// The non-empty list a recording holds under the key.
pub fn cases<'a>(recording: &'a Value, key: &str) -> &'a [Value] {
    let cases = recording.member(key).as_array().unwrap_or_else(|| panic!("no {key}"));
    assert!(!cases.is_empty(), "no case of {key}");
    cases
}

pub fn read<T: DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).unwrap_or_else(|error| panic!("{error}: {value:?}"))
}

pub fn texts(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// The value with every object's keys sorted: facts compare by content, whatever their order of keys.
pub fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(members) => {
            let mut keys: Vec<&JsStr> = members.keys().collect();
            keys.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
            Value::Object(keys.into_iter().map(|key| (key, sorted(members.member(key)))).collect::<Object>())
        }
        _ => value.clone(),
    }
}

/// A business model or scope as the contract requires it. A recording holds only the members the rules read; the others,
/// which change nothing here, are filled in.
pub fn whole_model(recorded: &Value) -> Value {
    const WHOLE: &str = r#"{
        "status": "adopted", "basis": "source",
        "coverage": {"contexts": {"status": "complete"}, "flows": {"status": "complete"},
            "handoffs": {"status": "complete"}, "rules": {"status": "complete"}}
    }"#;
    const LISTS: [&str; 7] = ["contexts", "rules", "steps", "handoffs", "concepts", "workUnits", "sharedScope"];

    let fill = |value: &Value, members: &str| -> Value {
        let Some(recorded) = value.as_object() else { return value.clone() };
        let mut whole = jsjson::parse(members).unwrap().as_object().unwrap().clone();
        whole.extend(recorded.iter());
        whole.into()
    };
    let mut model = fill(recorded, WHOLE);
    if let Some(members) = model.as_object_mut() {
        for list in LISTS {
            if let Some(items) = members.array(list) {
                let stated = |item| fill(item, r#"{"sourceVerdict": "stated", "importance": "low"}"#);
                members.set(list, items.iter().map(stated).collect::<Value>());
            }
        }
        if let Some(business) = members.get("businessModel") {
            members.set("businessModel", whole_model(business));
        }
    }
    model
}

/// What a recorded judgment fixed, as [`FactInput`] borrows it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fixed {
    pub remote: RemotePull,
    pub base: RuntimeSnapshot,
    pub head: RuntimeSnapshot,
    pub rubric: Option<TierRubric>,
    pub harness_paths: Vec<String>,
    pub ontology: Option<Ontology>,
    pub work_scope: Option<WorkScope>,
    pub behaviors: TierFactsBehaviors,
    pub checks: Vec<DevelopmentCheck>,
    pub required_ci: Vec<String>,
    pub similar: Vec<SimilarLocation>,
    pub weakening_evidence: Vec<Evidence>,
    #[serde(default)]
    pub defects: Vec<ReviewDefect>,
    pub ontology_ready: bool,
    #[serde(default)]
    pub delivered: Vec<FileChange>,
    #[serde(default)]
    pub repaired: Vec<FileChange>,
    pub unread: Option<String>,
}

impl Fixed {
    pub fn read(recorded: &Value) -> Fixed {
        let models = ["ontology", "workScope"].map(|key| (key, whole_model(recorded.member(key))));
        let mut input = recorded.as_object().unwrap().clone();
        input.extend(models);
        // A recording names the repaired files alone.
        if let Some(paths) = input.array("repaired") {
            let changed =
                |path: &Value| Value::from(obj! { "path" => path, "content" => "", "encoding" => "utf8" });
            let repaired: Value = paths.iter().map(changed).collect();
            input.set("repaired", repaired);
        }
        read(&input.into())
    }

    /// The change from the base to the head, which shows these files and about which nothing else is fixed.
    pub fn of(base: RuntimeSnapshot, head: RuntimeSnapshot, shown: &[&str]) -> Fixed {
        let mut remote = RemotePull::new(RemotePullState::Open);
        let file = |path: &&str| DiffFile { path: path.to_string(), ..DiffFile::new(FileKind::Text) };
        remote.files = shown.iter().map(file).collect();
        Fixed {
            remote,
            base,
            head,
            rubric: None,
            harness_paths: Vec::new(),
            ontology: None,
            work_scope: None,
            behaviors: Default::default(),
            checks: Vec::new(),
            required_ci: Vec::new(),
            similar: Vec::new(),
            weakening_evidence: Vec::new(),
            defects: Vec::new(),
            ontology_ready: false,
            delivered: Vec::new(),
            repaired: Vec::new(),
            unread: None,
        }
    }

    /// Its facts, with every pipeline and factory definition unreadable.
    pub fn plain_facts(&self) -> TierFacts {
        self.facts(Readers { yaml: &|_| None, definition: &|_| None })
    }

    pub fn facts(&self, readers: Readers<'_>) -> TierFacts {
        let input = FactInput {
            remote: &self.remote,
            base: &self.base,
            head: &self.head,
            rubric: self.rubric.as_ref(),
            harness_paths: &self.harness_paths,
            ontology: self.ontology.as_ref(),
            work_scope: self.work_scope.as_ref(),
            behaviors: &self.behaviors,
            checks: &self.checks,
            required_ci: &self.required_ci,
            similar: &self.similar,
            weakening_evidence: &self.weakening_evidence,
            defects: &self.defects,
            ontology_ready: self.ontology_ready,
            delivered: &self.delivered,
            repaired: &self.repaired,
            unread: self.unread.as_deref(),
        };
        review_facts(&input, readers)
    }
}

/// Runs with readers that answer the parses the recording holds; any other text fails the test.
pub fn with_readers<R>(recording: &Value, run: impl FnOnce(Readers<'_>) -> R) -> R {
    let parsed = |kind: &str, text: &str| {
        let parses = recording.member(kind).as_object().unwrap();
        parses.get(text).unwrap_or_else(|| panic!("no recorded parse of {text:?} in {kind}")).clone()
    };
    let yaml = |text: &str| {
        let parsed = parsed("yaml", text);
        parsed.member("ok").truthy().then(|| parsed.member("value").clone())
    };
    let definition = |text: &str| {
        let parsed = parsed("definitions", text);
        parsed.truthy().then(|| read::<FactoryDefinition>(parsed.member("definition")))
    };
    run(Readers { yaml: &yaml, definition: &definition })
}

/// A complete snapshot of text files, each with the digest `digest:<content>`.
pub fn snapshot(files: &[(&str, &str)]) -> RuntimeSnapshot {
    let file = |(path, content): &(&str, &str)| RuntimeSnapshotFile {
        path: path.to_string(),
        digest: format!("digest:{content}"),
        content: Some(content.to_string()),
        ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
    };
    RuntimeSnapshot { complete: true, files: files.iter().map(file).collect(), ..Default::default() }
}

/// Changes that leave each file with this text, or delete it.
pub fn file_changes(files: &[(&str, Option<&str>)]) -> Vec<FileChange> {
    let change = |(path, content): &(&str, Option<&str>)| FileChange {
        path: path.to_string(),
        content: content.map(str::to_owned),
        ..FileChange::new(EChangeEncoding::Utf8)
    };
    files.iter().map(change).collect()
}
