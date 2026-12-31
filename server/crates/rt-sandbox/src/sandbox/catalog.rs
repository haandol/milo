//! The Codex model catalog of the installation's model.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use base::{Result, ResultExt, bail};
use serde::Deserialize;
use serde_json::json;
use serde_json::value::{RawValue, to_raw_value};

use crate::files::private_directory;

/// Where Codex reads the catalog entry of the installation's model inside the isolation.
pub const MODEL_CATALOG_PATH: &str = "/run/milo/models.json";

/// Keeps a conversation below the input length from which a model costs a multiple of its price for the whole request.
/// Codex compacts the conversation before it instead.
const MAX_CONTEXT_WINDOW: i64 = 272_000;

/// The tool of Codex's code mode, which the catalog turns off.
const CODE_MODE_TOOL: &str = "functions.exec";

/// An object of the catalog, whose members keep the text they were written with.
type Members = BTreeMap<String, Box<RawValue>>;

#[derive(Deserialize)]
struct Catalog {
    models: Vec<Members>,
}

/// The Codex model catalog of one model, made from the catalog bundled with the pinned Codex; None for a model that Codex
/// does not bundle, which then runs with Codex's fallback metadata.
///
/// Codex finds a model's metadata by its OpenAI name, so without this it does not know an inference profile such as
/// `<geography>.openai.<name>` and falls back to generic metadata without the patch tool. The entry keeps the model's own
/// instructions and limits and changes only what the runtime does not provide: the model gateway forwards only tools the
/// request itself declares and none of Codex's private headers, a task runs one agent, and nobody answers it while it
/// works.
pub fn model_catalog(bundled: &[u8], model: &str) -> Result<Option<String>> {
    let catalog: Catalog = serde_json::from_slice(bundled).context("read the bundled model catalog")?;
    if catalog.models.is_empty() {
        bail!("read the bundled model catalog: it has no model");
    }
    let name = model.split_once(".openai.").map_or(model, |(_, name)| name);
    let named = |entry: &Members| {
        let slug = entry.get("slug").and_then(|slug| serde_json::from_str::<String>(slug.get()).ok());
        slug.as_deref() == Some(name)
    };
    let Some(mut entry) = catalog.models.into_iter().find(named) else { return Ok(None) };
    adapt(&mut entry, model).with_context(|| format!("adapt the catalog entry of {name}"))?;
    Ok(Some(serde_json::to_string(&BTreeMap::from([("models", [entry])]))?))
}

/// Makes a bundled entry the one this runtime uses for the model.
fn adapt(entry: &mut Members, model: &str) -> Result<()> {
    let own: Option<i64> = member(entry, "context_window").context("context window")?;
    let window = own.map_or(MAX_CONTEXT_WINDOW, |own| own.min(MAX_CONTEXT_WINDOW));
    let mut messages = match entry.get("model_messages") {
        Some(messages) => serde_json::from_str::<Option<Members>>(messages.get()).context("model messages")?,
        None => Some(Members::new()),
    };
    if let Some(messages) = &mut messages
        && let Some(template) = member::<String>(messages, "instructions_template").context("instructions")?
    {
        messages.insert("instructions_template".to_owned(), to_raw_value(&without_code_mode(&template))?);
        // The older copy of the same instructions, which Codex reads only without a template.
        entry.remove("base_instructions");
    }
    entry.insert("model_messages".to_owned(), to_raw_value(&messages)?);
    let none: [&str; 0] = [];
    let changes = [
        ("slug", json!(model)),
        ("context_window", json!(window)),
        ("max_context_window", json!(window)),
        // The lite request form needs a private header, and moves the tools into the input.
        ("use_responses_lite", json!(false)),
        // Tools are called directly, not from JavaScript that a further host process runs.
        ("tool_mode", json!("direct")),
        // The entry's own value overrides features.multi_agent=false.
        ("multi_agent_version", json!("disabled")),
        // Tool search is a tool of the provider, which the gateway refuses, and the others wait for a person.
        ("supports_search_tool", json!(false)),
        ("experimental_supported_tools", json!(none)),
        ("web_search_tool_type", json!("text")),
        // Tiers with another price are never chosen by default.
        ("additional_speed_tiers", json!(none)),
        ("service_tiers", json!(none)),
        ("default_service_tier", json!(null)),
        ("availability_nux", json!(null)),
        ("upgrade", json!(null)),
    ];
    for (key, value) in changes {
        entry.insert(key.to_owned(), to_raw_value(&value)?);
    }
    Ok(())
}

/// The member as a `T`; None when it is absent or null.
fn member<T: for<'a> Deserialize<'a>>(members: &Members, key: &str) -> serde_json::Result<Option<T>> {
    members.get(key).map_or(Ok(None), |value| serde_json::from_str(value.get()))
}

/// Drops the instruction lines about the code mode tool, which this runtime does not offer.
fn without_code_mode(instructions: &str) -> String {
    instructions.split_inclusive('\n').filter(|line| !line.contains(CODE_MODE_TOOL)).collect()
}

/// Writes the model's catalog into `directory` from the bundled catalog file, and answers its path for
/// [`Options::model_catalog`](super::Options::model_catalog); None for a model that Codex does not bundle.
pub fn write_model_catalog(bundled: &Path, directory: &Path, model: &str) -> Result<Option<PathBuf>> {
    let bundled = fs::read(bundled).context("read the bundled model catalog")?;
    let Some(catalog) = model_catalog(&bundled, model)? else { return Ok(None) };
    let path = directory.join("codex-model-catalog.json");
    private_directory(directory)
        .and_then(|()| OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path))
        .and_then(|mut file| file.write_all(catalog.as_bytes()))
        .context("write the model catalog")?;
    Ok(Some(path))
}
