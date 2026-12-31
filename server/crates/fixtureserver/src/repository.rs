//! What every repository of the fixture holds.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use jsjson::{arr, obj};
use platform::hash_text;

/// The guide whose wording the fixture's changes correct.
pub const GUIDE_PATH: &str = "docs/guide.md";

/// The order lookup decision, the one agreed contract.
pub const ORDER_CONTRACT_PATH: &str = "docs/adr/orders/0001-order.md";

const DECISION_MAP_PATH: &str = "docs/adr/.mapping.json";

/// The order in which a snapshot lists the files of the base; a file that a change adds follows them, by its path.
const BASE_ORDER: [&str; 6] =
    ["AGENTS.md", "DESIGN.md", DECISION_MAP_PATH, ORDER_CONTRACT_PATH, "src/order.ts", GUIDE_PATH];

/// A repository's text files by path.
pub type Files = BTreeMap<String, String>;

/// The head of every default branch that has not moved.
pub static BASE: LazyLock<String> = LazyLock::new(|| commit("base"));

/// The name of the commit that this text stands for.
pub fn commit(text: &str) -> String {
    let mut name = hash_text(text);
    name.truncate(40);
    name
}

/// The files of every repository at its base.
pub fn base_files() -> Files {
    let decision = obj! {
        "path" => ORDER_CONTRACT_PATH, "status" => "Accepted (2026-01-01)", "summary" => "Authorized order lookup",
    };
    let orders = obj! { "adrs" => arr![decision], "dependsOn" => arr![] };
    let map = obj! { "categories" => obj! { "orders" => orders } };
    let files = [
        ("AGENTS.md", "Use node --test. Preserve the approved order lookup contract.\n"),
        ("DESIGN.md", "The order lookup screen uses labelled keyboard controls.\n"),
        (DECISION_MAP_PATH, &map.to_json()),
        (
            ORDER_CONTRACT_PATH,
            "# Order lookup\n\n## Status\n\nAccepted (2026-01-01)\n\nOnly authorized users may read orders.\n\
             The customer requests an order lookup and receives only the permitted order.\n",
        ),
        ("src/order.ts", "export const message = \"broken\"\n"),
        (GUIDE_PATH, "Order lookup guide has a spelling eror.\n"),
    ];
    files.map(|(path, content)| (path.to_owned(), content.to_owned())).into()
}

/// The complete snapshot of these files at the commit.
pub fn snapshot(files: &Files, commit: &str) -> RuntimeSnapshot {
    let place = |path: &str| BASE_ORDER.iter().position(|listed| *listed == path).unwrap_or(BASE_ORDER.len());
    let mut listed: Vec<_> = files.iter().collect();
    listed.sort_by_key(|(path, _)| place(path));
    let file = |(path, content): (&String, &String)| RuntimeSnapshotFile {
        path: path.clone(),
        content: Some(content.clone()),
        digest: hash_text(content),
        ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
    };
    RuntimeSnapshot { sha: commit.to_owned(), complete: true, files: listed.into_iter().map(file).collect() }
}

/// The text files of a snapshot.
pub fn files_of(snapshot: &RuntimeSnapshot) -> Files {
    let file = |file: &RuntimeSnapshotFile| (file.path.clone(), file.content.clone().unwrap_or_default());
    snapshot.files.iter().map(file).collect()
}
